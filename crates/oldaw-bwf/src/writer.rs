//! The recording writer.

use crate::convert::encode_from_f32;
use crate::format::{BextInfo, Layout, U32_LIMIT, WavSpec, build_header, patch_sizes};
use crate::sys::{self, SyncMode};
use crate::{BwfError, Result};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

/// What to do when a file outgrows the 4 GB limit of plain WAV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Rf64Mode {
    /// Write plain WAV and convert to RF64 in place only if the file exceeds 4 GB.
    #[default]
    Auto,
    /// Write RF64 from the first byte.
    Always,
    /// Never write RF64: writes that would exceed 4 GB fail with
    /// [`BwfError::SizeLimit`] and the caller must start a new file.
    Never,
}

/// Options for [`BwfWriter::create`].
#[derive(Clone, Debug)]
pub struct WriterOptions {
    /// Broadcast WAV metadata. `None` writes a plain WAV without a `bext` chunk.
    pub bext: Option<BextInfo>,
    /// Complete iXML document (see [`crate::ixml`]).
    pub ixml: Option<String>,
    pub rf64: Rf64Mode,
    /// The first audio byte is placed on a multiple of this many bytes (0 or 1
    /// disables padding).
    pub data_alignment: u32,
    /// File size at which RF64 becomes necessary. Only tests change this.
    #[doc(hidden)]
    pub rf64_threshold: u64,
}

impl Default for WriterOptions {
    fn default() -> Self {
        WriterOptions {
            bext: None,
            ixml: None,
            rf64: Rf64Mode::Auto,
            data_alignment: 4096,
            rf64_threshold: U32_LIMIT,
        }
    }
}

/// Writes one audio file. See the [crate documentation](crate) for the guarantees.
///
/// The writer does not buffer audio: each `write_*` call is one positioned write, so
/// callers should hand it reasonably large blocks (tens of kilobytes or more).
#[derive(Debug)]
pub struct BwfWriter {
    path: PathBuf,
    file: File,
    spec: WavSpec,
    layout: Layout,
    rf64: Rf64Mode,
    rf64_threshold: u64,
    is_rf64: bool,
    /// Audio bytes written (whole frames only).
    data_bytes: u64,
    /// Audio bytes covered by the size fields currently on disk.
    header_bytes: u64,
    scratch: Vec<u8>,
    poisoned: bool,
    finalized: bool,
}

impl BwfWriter {
    /// Create a new file. Fails if `path` already exists: a recorder must never
    /// overwrite audio.
    pub fn create(path: &Path, spec: WavSpec, options: WriterOptions) -> Result<Self> {
        spec.validate()?;
        let start_rf64 = options.rf64 == Rf64Mode::Always;
        let (header, layout) = build_header(
            &spec,
            options.bext.as_ref(),
            options.ixml.as_deref(),
            options.data_alignment,
            start_rf64,
        );
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| BwfError::io(path, e))?;
        sys::write_all_at(&file, &header, 0).map_err(|e| BwfError::io(path, e))?;
        Ok(BwfWriter {
            path: path.to_path_buf(),
            file,
            spec,
            layout,
            rf64: options.rf64,
            rf64_threshold: options.rf64_threshold,
            is_rf64: start_rf64,
            data_bytes: 0,
            header_bytes: 0,
            scratch: Vec::new(),
            poisoned: false,
            finalized: false,
        })
    }

    /// The file being written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Audio parameters.
    pub fn spec(&self) -> WavSpec {
        self.spec
    }

    /// Frames written so far.
    pub fn frames(&self) -> u64 {
        self.data_bytes / self.layout.block_align
    }

    /// Frames covered by the header as of the last checkpoint: what a reader (or a
    /// crash) would see without running recovery.
    pub fn checkpointed_frames(&self) -> u64 {
        self.header_bytes / self.layout.block_align
    }

    /// Whether the file has been converted to RF64.
    pub fn is_rf64(&self) -> bool {
        self.is_rf64
    }

    /// Whether an earlier write failed. A poisoned writer only accepts
    /// [`finalize`](Self::finalize).
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Reserve disk space for `frames` more frames without changing the file length.
    /// Returns `Ok(false)` where the file system cannot preallocate.
    pub fn preallocate(&mut self, frames: u64) -> Result<bool> {
        let offset = self.layout.data_offset + self.data_bytes;
        sys::preallocate(&self.file, offset, frames * self.layout.block_align)
            .map_err(|e| BwfError::io(&self.path, e))
    }

    /// Append already-encoded audio: interleaved, little-endian, whole frames.
    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        if self.poisoned || self.finalized {
            return Err(BwfError::Poisoned {
                path: self.path.clone(),
            });
        }
        if !(bytes.len() as u64).is_multiple_of(self.layout.block_align) {
            return Err(BwfError::InvalidArgument(format!(
                "{} bytes is not a whole number of {}-byte frames",
                bytes.len(),
                self.layout.block_align
            )));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let new_len = self.data_bytes + bytes.len() as u64;
        if self.rf64 == Rf64Mode::Never
            && self.layout.data_offset + new_len + (new_len & 1) - 8 > self.rf64_threshold
        {
            return Err(BwfError::SizeLimit {
                path: self.path.clone(),
            });
        }
        let offset = self.layout.data_offset + self.data_bytes;
        if let Err(e) = sys::write_all_at(&self.file, bytes, offset) {
            // Part of the block may be on disk. Stop accepting audio; `finalize`
            // reconciles the header with what the file really contains.
            self.poisoned = true;
            return Err(BwfError::io(&self.path, e));
        }
        self.data_bytes = new_len;
        Ok(())
    }

    /// Append interleaved `f32` samples, converting to the file's sample format.
    pub fn write_f32(&mut self, interleaved: &[f32]) -> Result<()> {
        if !interleaved
            .len()
            .is_multiple_of(self.spec.channels as usize)
        {
            return Err(BwfError::InvalidArgument(format!(
                "{} samples is not a whole number of {}-channel frames",
                interleaved.len(),
                self.spec.channels
            )));
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        encode_from_f32(self.spec.format, interleaved, &mut scratch);
        let result = self.write_bytes(&scratch);
        self.scratch = scratch;
        result
    }

    /// Make everything written so far part of a valid file: rewrite the size fields
    /// in the header, then sync at the requested level.
    ///
    /// Call this every few seconds while recording. Between checkpoints a crash
    /// costs nothing that reached the disk ([`crate::recover`] finds it), but only
    /// checkpointed audio is visible to software that trusts the header.
    pub fn checkpoint(&mut self, sync: SyncMode) -> Result<()> {
        if self.poisoned || self.finalized {
            return Err(BwfError::Poisoned {
                path: self.path.clone(),
            });
        }
        self.update_header()?;
        sys::sync_file(&self.file, sync).map_err(|e| BwfError::io(&self.path, e))
    }

    fn update_header(&mut self) -> Result<()> {
        self.is_rf64 = patch_sizes(
            &self.file,
            &self.path,
            &self.layout,
            self.data_bytes,
            self.rf64_threshold,
            self.is_rf64,
        )?;
        self.header_bytes = self.data_bytes;
        Ok(())
    }

    /// Finish the file: trim any partial frame left by a failed write, add the RIFF
    /// pad byte if the audio length is odd, write the final sizes and sync. Returns
    /// the number of frames in the file.
    ///
    /// Works on a poisoned writer too, so that a take interrupted by a disk error
    /// still ends up as a valid file containing everything that was stored.
    pub fn finalize(mut self, sync: SyncMode) -> Result<u64> {
        self.finish(sync)
    }

    fn finish(&mut self, sync: SyncMode) -> Result<u64> {
        if self.finalized {
            return Ok(self.frames());
        }
        self.finalized = true;
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |e| BwfError::Io { path, source: e }
        };
        if self.poisoned {
            // Trust the file, not our bookkeeping.
            let len = self.file.metadata().map_err(io(&self.path))?.len();
            let avail = len.saturating_sub(self.layout.data_offset);
            self.data_bytes = avail - avail % self.layout.block_align;
        }
        let audio_end = self.layout.data_offset + self.data_bytes;
        // Drop anything past the last whole frame, then pad to an even length.
        self.file.set_len(audio_end).map_err(io(&self.path))?;
        if self.data_bytes & 1 == 1 {
            sys::write_all_at(&self.file, &[0u8], audio_end).map_err(io(&self.path))?;
        }
        self.update_header()?;
        sys::sync_file(&self.file, sync).map_err(io(&self.path))?;
        Ok(self.frames())
    }

    /// Close the file **without** finalizing it, leaving the header as of the last
    /// checkpoint. This is what a crash or power cut looks like; it exists for tests
    /// and fault-injection tools.
    pub fn abandon(mut self) {
        self.finalized = true;
    }
}

impl Drop for BwfWriter {
    fn drop(&mut self) {
        // A writer dropped without `finalize` (early return, panic unwinding) still
        // leaves a complete file behind. Errors cannot be reported from here;
        // `recover` exists for the cases where this fails too.
        if !self.finalized {
            let _ = self.finish(SyncMode::Flush);
        }
    }
}
