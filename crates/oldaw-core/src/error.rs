//! Error type for the core crate.

use crate::ids::{MarkerId, RegionId, TakeId, TrackId};

/// Result alias used throughout `oldaw-core`.
pub type Result<T> = std::result::Result<T, CoreError>;

/// Errors produced by the core domain model and its persistence helpers.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("unsupported sample rate: {0} Hz")]
    UnsupportedSampleRate(u32),

    #[error("unknown track {0}")]
    UnknownTrack(TrackId),

    #[error("unknown take {0}")]
    UnknownTake(TakeId),

    #[error("unknown marker {0}")]
    UnknownMarker(MarkerId),

    #[error("unknown region {0}")]
    UnknownRegion(RegionId),

    #[error("duplicate id in event: {0}")]
    DuplicateId(String),

    #[error("invalid event: {0}")]
    InvalidEvent(String),

    #[error("invalid color string: {0:?}")]
    InvalidColor(String),

    #[error("unsupported session format version {found} (this build supports up to {supported})")]
    UnsupportedFormatVersion { found: u32, supported: u32 },

    #[error("I/O error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("malformed session data in {path}: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

impl CoreError {
    /// Wrap an I/O error with the path it occurred on.
    pub fn io(path: impl AsRef<std::path::Path>, source: std::io::Error) -> Self {
        CoreError::Io {
            path: path.as_ref().display().to_string(),
            source,
        }
    }

    /// Wrap a JSON error with the path it occurred on.
    pub fn json(path: impl AsRef<std::path::Path>, source: serde_json::Error) -> Self {
        CoreError::Json {
            path: path.as_ref().display().to_string(),
            source,
        }
    }
}
