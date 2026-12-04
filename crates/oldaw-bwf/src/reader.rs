//! A tolerant WAV / Broadcast WAV / RF64 reader for playback and export.

use crate::convert::decode_to_f32;
use crate::format::{BextInfo, Parsed, WavSpec, parse};
use crate::sys;
use crate::{BwfError, Result};
use std::fs::File;
use std::path::{Path, PathBuf};

/// Reads audio from a WAV, Broadcast WAV or RF64 file by absolute frame position.
///
/// The reader copes with files a strict parser would reject: unknown chunks,
/// odd-sized chunks, and recordings whose header was never finalized (data size 0 or
/// `0xFFFFFFFF`, or larger than the file). For files that were being recorded when
/// the machine died, run [`crate::recover`] first so the header covers all audio.
#[derive(Debug)]
pub struct BwfReader {
    path: PathBuf,
    file: File,
    parsed: Parsed,
    data_bytes: u64,
    length_inferred: bool,
    scratch: Vec<u8>,
}

impl BwfReader {
    /// Open a file for reading.
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| BwfError::io(path, e))?;
        let parsed = parse(&file, path)?;
        let (data_bytes, length_inferred) = parsed.readable_data_bytes();
        Ok(BwfReader {
            path: path.to_path_buf(),
            file,
            parsed,
            data_bytes,
            length_inferred,
            scratch: Vec::new(),
        })
    }

    /// The file being read.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Audio parameters.
    pub fn spec(&self) -> WavSpec {
        self.parsed.spec
    }

    /// Number of frames available.
    pub fn frames(&self) -> u64 {
        self.data_bytes / self.parsed.layout.block_align
    }

    /// Whether the file is RF64.
    pub fn is_rf64(&self) -> bool {
        self.parsed.is_rf64
    }

    /// Whether the length had to be derived from the file size because the header
    /// was missing or implausible.
    pub fn length_inferred(&self) -> bool {
        self.length_inferred
    }

    /// Broadcast WAV metadata, if the file has a `bext` chunk.
    pub fn bext(&self) -> Option<&BextInfo> {
        self.parsed.bext.as_ref()
    }

    /// The raw iXML document, if present.
    pub fn ixml(&self) -> Option<&str> {
        self.parsed.ixml.as_deref()
    }

    /// Byte offset of the first audio sample in the file.
    pub fn data_offset(&self) -> u64 {
        self.parsed.layout.data_offset
    }

    /// Read interleaved samples starting at `frame` into `out` (whose length should
    /// be a multiple of the channel count). Returns the number of **frames** read,
    /// which is short only at the end of the audio.
    pub fn read_f32(&mut self, frame: u64, out: &mut [f32]) -> Result<usize> {
        let channels = self.parsed.spec.channels as usize;
        let block = self.parsed.layout.block_align;
        let total = self.frames();
        if frame >= total || out.len() < channels {
            return Ok(0);
        }
        let frames = ((out.len() / channels) as u64).min(total - frame) as usize;
        let bytes = frames * block as usize;
        self.scratch.resize(bytes, 0);
        let offset = self.parsed.layout.data_offset + frame * block;
        let got = sys::read_at(&self.file, &mut self.scratch, offset)
            .map_err(|e| BwfError::io(&self.path, e))?;
        // A short read means the file shrank underneath us; return what is whole.
        let whole = got - got % block as usize;
        let samples = decode_to_f32(
            self.parsed.spec.format,
            &self.scratch[..whole],
            &mut out[..frames * channels],
        );
        Ok(samples / channels)
    }

    /// Read raw on-disk bytes for `frames` frames starting at `frame` (used by
    /// consolidation/export, which copies audio without decoding it).
    pub fn read_raw(&mut self, frame: u64, frames: usize, out: &mut Vec<u8>) -> Result<usize> {
        let block = self.parsed.layout.block_align;
        let total = self.frames();
        out.clear();
        if frame >= total {
            return Ok(0);
        }
        let frames = (frames as u64).min(total - frame) as usize;
        out.resize(frames * block as usize, 0);
        let offset = self.parsed.layout.data_offset + frame * block;
        let got = sys::read_at(&self.file, out, offset).map_err(|e| BwfError::io(&self.path, e))?;
        let whole = got - got % block as usize;
        out.truncate(whole);
        Ok(whole / block as usize)
    }
}
