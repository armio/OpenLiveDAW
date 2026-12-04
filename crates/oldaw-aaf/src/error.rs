//! Error type of the AAF writer.

use std::io;

/// Everything that can go wrong while writing an AAF file.
///
/// Input problems are reported before a single byte is written.
#[derive(Debug, thiserror::Error)]
pub enum AafError {
    /// The destination could not be written.
    #[error("I/O error while writing AAF: {0}")]
    Io(#[from] io::Error),

    /// The composition sample rate is zero or does not fit an AAF rational.
    #[error("invalid composition sample rate {0}")]
    InvalidSampleRate(u32),

    /// The timecode settings are not representable.
    #[error(
        "invalid timecode: {fps} fps, drop-frame {drop} (drop-frame needs 30 or 60 fps; fps must be non-zero)"
    )]
    InvalidTimecode {
        /// Nominal frames per second.
        fps: u16,
        /// Drop-frame flag.
        drop: bool,
    },

    /// A date/time field is out of range.
    #[error("invalid creation timestamp")]
    InvalidTimestamp,

    /// A source's sample rate differs from the composition's. Mixed rates
    /// cannot be placed sample-accurately and are rejected.
    #[error("source {source_index} has sample rate {found}, composition has {expected}")]
    SourceSampleRateMismatch {
        /// Index into [`AafComposition::sources`](crate::AafComposition::sources).
        source_index: usize,
        /// The source's rate.
        found: u32,
        /// The composition's rate.
        expected: u32,
    },

    /// Unsupported sample format (PCM: 8/16/24/32 bit, float: 32/64 bit).
    #[error("source {source_index} has unsupported sample format ({bits} bit, float {float})")]
    UnsupportedSampleFormat {
        /// Index into `sources`.
        source_index: usize,
        /// Bits per sample.
        bits: u16,
        /// IEEE float flag.
        float: bool,
    },

    /// The media path is not absolute, so no `file://` URL can be formed.
    #[error("source {source_index} path is not absolute: {path}")]
    SourcePathNotAbsolute {
        /// Index into `sources`.
        source_index: usize,
        /// The offending path (lossy).
        path: String,
    },

    /// A clip refers to a source that does not exist.
    #[error(
        "track {track} clip {clip} refers to source {source_index}, but there are only {sources} sources"
    )]
    BadSourceIndex {
        /// Track index.
        track: usize,
        /// Clip index within the track.
        clip: usize,
        /// The bad index.
        source_index: usize,
        /// Number of sources in the composition.
        sources: usize,
    },

    /// A clip has zero length.
    #[error("track {track} clip {clip} has zero length")]
    EmptyClip {
        /// Track index.
        track: usize,
        /// Clip index within the track.
        clip: usize,
    },

    /// A clip reads beyond the end of its source file.
    #[error(
        "track {track} clip {clip} reads samples {offset}..{end} of a source that is {source_length} samples long"
    )]
    ClipOutsideSource {
        /// Track index.
        track: usize,
        /// Clip index within the track.
        clip: usize,
        /// First source sample used.
        offset: u64,
        /// One past the last source sample used.
        end: u64,
        /// Length of the source.
        source_length: u64,
    },

    /// Clips of a track must be sorted by start and must not overlap.
    #[error(
        "track {track} clip {clip} starts at {start}, before the previous clip ends at {previous_end} (clips must be sorted and non-overlapping)"
    )]
    ClipsOverlapOrUnsorted {
        /// Track index.
        track: usize,
        /// Clip index within the track.
        clip: usize,
        /// Start of the offending clip.
        start: u64,
        /// End of the clip before it.
        previous_end: u64,
    },

    /// A position or length does not fit the signed 64-bit (or, for counts,
    /// 32-bit) fields of the format.
    #[error("{0} is out of range for an AAF file")]
    OutOfRange(&'static str),

    /// A string or byte value exceeds the 65535-byte limit of one property.
    #[error(
        "value of property 0x{pid:04x} is too long (limit 65535 bytes; strings 32766 UTF-16 units)"
    )]
    ValueTooLong {
        /// Local property id.
        pid: u16,
    },

    /// The embedded definition table is damaged (a build problem, not an input problem).
    #[error("internal error: {0}")]
    Internal(String),
}
