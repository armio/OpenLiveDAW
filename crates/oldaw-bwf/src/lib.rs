//! Crash-safe Broadcast WAV / RF64 I/O for a live recorder.
//!
//! # What makes these files safe to record for hours
//!
//! * **Valid at every checkpoint.** [`BwfWriter::checkpoint`] rewrites the size
//!   fields in the header in place and (optionally) syncs to stable storage. If the
//!   machine dies, the file on disk is a valid WAV up to the last checkpoint and the
//!   audio written after it is still physically in the file.
//! * **Recoverable after a crash.** [`recover`] recomputes the audio length from the
//!   file length and repairs the header, so nothing that reached the disk is lost.
//! * **No 4 GB limit.** The header reserves a `JUNK` chunk exactly where an RF64
//!   `ds64` chunk goes (EBU Tech 3306). When the file outgrows 32-bit sizes the
//!   writer flips `RIFF`→`RF64` and `JUNK`→`ds64` in place; files that stay small
//!   remain plain WAV for maximum compatibility.
//! * **Never overwrites audio.** Files are created with `create_new`.
//! * **Aligned audio.** All metadata (`bext`, `iXML`, `fmt `) precedes the audio and
//!   is padded so the first sample sits on a 4096-byte boundary: metadata can be
//!   rewritten later without moving audio and large writes stay block-aligned.
//!
//! # Layout written
//!
//! ```text
//! RIFF/RF64  size  WAVE
//! JUNK (28 bytes)            <- becomes ds64 when the file exceeds 4 GB
//! bext                       <- Broadcast WAV: origination date/time, TimeReference
//! iXML                       <- optional: project/take/track names, file family
//! fmt
//! fact                       <- float files only
//! PAD                        <- filler up to the alignment boundary
//! data                       <- interleaved little-endian samples
//! ```
//!
//! The crate is independent of the rest of OpenLiveDAW and has no audio-device or UI
//! dependencies.

mod convert;
mod format;
pub mod ixml;
mod reader;
mod recover;
pub mod sys;
mod writer;

pub use convert::{
    decode_to_f32, encode_from_f32, f32_to_pcm16, f32_to_pcm24, pcm16_to_f32, pcm24_to_f32,
};
pub use format::{BextInfo, SampleFormat, WavSpec};
pub use reader::BwfReader;
#[doc(hidden)]
pub use recover::recover_with_threshold;
pub use recover::{RecoveryReport, recover};
pub use sys::SyncMode;
pub use writer::{BwfWriter, Rf64Mode, WriterOptions};

use std::path::PathBuf;

/// Result alias for this crate.
pub type Result<T> = std::result::Result<T, BwfError>;

/// Errors from reading, writing or repairing audio files.
#[derive(Debug, thiserror::Error)]
pub enum BwfError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{path} is not a RIFF/WAVE or RF64 file")]
    NotWave { path: PathBuf },

    #[error("{path} is malformed: {reason}")]
    Malformed { path: PathBuf, reason: String },

    #[error("{path}: unsupported audio format ({reason})")]
    Unsupported { path: PathBuf, reason: String },

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("{path}: the 4 GB WAV size limit was reached and RF64 is disabled")]
    SizeLimit { path: PathBuf },

    #[error(
        "{path}: file exceeds 4 GB but has no reserved ds64 space, so it cannot be converted to RF64"
    )]
    CannotPromote { path: PathBuf },

    #[error("{path}: a previous write failed; the file must be finalized, not written to")]
    Poisoned { path: PathBuf },
}

impl BwfError {
    pub(crate) fn io(path: &std::path::Path, source: std::io::Error) -> Self {
        BwfError::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    pub(crate) fn malformed(path: &std::path::Path, reason: impl Into<String>) -> Self {
        BwfError::Malformed {
            path: path.to_path_buf(),
            reason: reason.into(),
        }
    }

    /// Whether the underlying cause is a full disk.
    pub fn is_disk_full(&self) -> bool {
        match self {
            BwfError::Io { source, .. } => {
                source.kind() == std::io::ErrorKind::StorageFull
                    || source.raw_os_error() == Some(28) // ENOSPC
            }
            _ => false,
        }
    }
}
