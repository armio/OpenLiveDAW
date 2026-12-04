//! Header repair for recordings that were interrupted.

use crate::format::{U32_LIMIT, parse, patch_sizes};
use crate::sys::{self, SyncMode};
use crate::{BwfError, Result};
use std::fs::OpenOptions;
use std::path::Path;

/// What [`recover`] found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryReport {
    /// Frames the header claimed before the repair.
    pub frames_before: u64,
    /// Frames in the file after the repair.
    pub frames_after: u64,
    /// The header was already consistent; nothing was changed.
    pub was_consistent: bool,
    /// The file was converted to RF64 because the audio exceeds 4 GB.
    pub promoted_to_rf64: bool,
    /// Bytes removed from the end because they did not form a whole frame.
    pub trimmed_bytes: u64,
}

impl RecoveryReport {
    /// Frames gained (positive) or lost (negative) relative to what the header said.
    pub fn frames_delta(&self) -> i64 {
        self.frames_after as i64 - self.frames_before as i64
    }
}

/// Repair the header of a recording that was not closed properly (crash, power
/// loss, pulled drive), so that it covers all the audio physically in the file.
///
/// The audio length is derived from the file length: everything after the `data`
/// chunk header is audio, because the writer in this crate never appends chunks
/// after the audio and never lets the file length run ahead of written data. A file
/// whose header is already consistent with its length is left untouched, which makes
/// `recover` safe to run on every file of an interrupted take, and on foreign files.
///
/// Fails with [`BwfError::Malformed`] or [`BwfError::NotWave`] when the header itself
/// is damaged (for example a zero-length file); such a file cannot be repaired here.
pub fn recover(path: &Path) -> Result<RecoveryReport> {
    recover_with_threshold(path, U32_LIMIT)
}

/// [`recover`] with an adjustable RF64 threshold, so tests can exercise the RF64
/// conversion without writing 4 GB.
#[doc(hidden)]
pub fn recover_with_threshold(path: &Path, rf64_threshold: u64) -> Result<RecoveryReport> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| BwfError::io(path, e))?;
    let parsed = parse(&file, path)?;
    let block = parsed.layout.block_align;
    let avail = parsed.available();
    let frames_before = parsed.header_data_bytes.min(avail) / block;

    // Consistent means: the header's audio length fits in the file, and the header's
    // total length is the file length. Trailing chunks written by other software are
    // covered by the second condition, so their files are never "repaired".
    let padded = parsed.header_data_bytes + (parsed.header_data_bytes & 1);
    let consistent = parsed.header_data_bytes <= avail
        && parsed.header_total == parsed.file_len
        && parsed.layout.data_offset + padded <= parsed.file_len
        && !(parsed.header_data_bytes == 0 && avail >= block);
    if consistent {
        return Ok(RecoveryReport {
            frames_before,
            frames_after: frames_before,
            was_consistent: true,
            promoted_to_rf64: false,
            trimmed_bytes: 0,
        });
    }

    let io = |e| BwfError::io(path, e);
    let data_bytes = avail - avail % block;
    let trimmed_bytes = avail - data_bytes;
    let audio_end = parsed.layout.data_offset + data_bytes;
    file.set_len(audio_end).map_err(io)?;
    if data_bytes & 1 == 1 {
        sys::write_all_at(&file, &[0u8], audio_end).map_err(io)?;
    }
    let is_rf64 = patch_sizes(
        &file,
        path,
        &parsed.layout,
        data_bytes,
        rf64_threshold,
        parsed.is_rf64,
    )?;
    sys::sync_file(&file, SyncMode::Full).map_err(io)?;
    Ok(RecoveryReport {
        frames_before,
        frames_after: data_bytes / block,
        was_consistent: false,
        promoted_to_rf64: is_rf64 && !parsed.is_rf64,
        trimmed_bytes,
    })
}
