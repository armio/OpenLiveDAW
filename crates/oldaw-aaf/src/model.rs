//! The input model: what the caller describes and what gets validated.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::AafError;

/// A complete session to export: one timeline of mono tracks whose clips
/// play regions of external mono WAV files.
///
/// All positions and lengths are in samples at [`sample_rate`](Self::sample_rate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafComposition {
    /// Name of the composition (the session/sequence name importers show).
    pub name: String,
    /// Sample rate of the timeline; also the edit rate of every audio slot.
    /// Every source must have the same rate.
    pub sample_rate: u32,
    /// Nominal timecode frame rate (24, 25, 30, 50, 60 ...).
    pub timecode_fps: u16,
    /// Drop-frame timecode. Only valid with 30 or 60 fps and implies the
    /// NTSC pulled-down rate (30000/1001 or 60000/1001 frames per second).
    pub timecode_drop: bool,
    /// Timecode of timeline sample 0, as a frame count since 00:00:00:00.
    pub start_timecode_frames: u64,
    /// The tracks, top to bottom.
    pub tracks: Vec<AafTrack>,
    /// The media files clips refer to.
    pub sources: Vec<AafSource>,
    /// Timeline markers (any order; they are written sorted by position).
    pub markers: Vec<AafMarker>,
    /// Creation/modification time recorded in the file (UTC).
    pub created: AafTimestamp,
    /// The exporting application, recorded in the file's identification.
    pub application: AafApplication,
    /// Seed for mob ids and the generation id. `Some(seed)` makes the output
    /// byte-for-byte reproducible; `None` uses fresh random ids.
    pub id_seed: Option<u64>,
}

/// One mono audio track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafTrack {
    /// Track name (slot name in the AAF).
    pub name: String,
    /// Clips sorted by `timeline_start`, non-overlapping.
    pub clips: Vec<AafClip>,
}

/// A region of a source placed on a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafClip {
    /// Clip name. If empty or equal to the source's name the clip shows the
    /// source name; otherwise a master clip with this name is written.
    pub name: String,
    /// Position on the timeline, in samples from the composition start.
    pub timeline_start: u64,
    /// Length in samples (must be non-zero).
    pub length: u64,
    /// First sample of the source that is played.
    pub source_offset: u64,
    /// Index into [`AafComposition::sources`].
    pub source: usize,
}

/// An external mono WAV / BWF / RF64 file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafSource {
    /// Name of the media (usually the file stem).
    pub name: String,
    /// Absolute path of the file; written as a `file://` URL.
    pub path: PathBuf,
    /// Sample rate of the file; must equal the composition's.
    pub sample_rate: u32,
    /// Bits per sample: 8/16/24/32 for PCM, 32/64 for float.
    pub bits: u16,
    /// IEEE float samples instead of integer PCM.
    pub float: bool,
    /// Length of the file in samples.
    pub length: u64,
    /// BWF time reference (samples since midnight) of the file's first
    /// sample, if known. Written as the source timecode of the media via a
    /// tape-style source mob, the way Pro Tools does.
    pub time_reference: Option<u64>,
}

/// A timeline marker.
///
/// Markers are written on a marker track that counts in timecode frames
/// (the convention of Media Composer and Resolve), so the position is
/// rounded to the nearest frame in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafMarker {
    /// Position in samples from the composition start.
    pub position: u64,
    /// Marker name.
    pub name: String,
    /// Optional longer note.
    pub comment: String,
}

/// A calendar date and time in UTC (AAF `TimeStamp`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AafTimestamp {
    /// Year, e.g. 2026.
    pub year: i16,
    /// Month 1-12.
    pub month: u8,
    /// Day of month 1-31.
    pub day: u8,
    /// Hour 0-23.
    pub hour: u8,
    /// Minute 0-59.
    pub minute: u8,
    /// Second 0-59.
    pub second: u8,
    /// Hundredths of a second 0-99.
    pub hundredths: u8,
}

impl AafTimestamp {
    /// The current time (UTC).
    pub fn now() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let mut t = Self::from_unix_seconds(now.as_secs() as i64);
        t.hundredths = (now.subsec_millis() / 10) as u8;
        t
    }

    /// Convert seconds since 1970-01-01T00:00:00Z.
    pub fn from_unix_seconds(secs: i64) -> Self {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        // civil-from-days (Howard Hinnant's algorithm)
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        let year = yoe + era * 400 + i64::from(month <= 2);
        AafTimestamp {
            year: year.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16,
            month,
            day,
            hour: (rem / 3_600) as u8,
            minute: (rem % 3_600 / 60) as u8,
            second: (rem % 60) as u8,
            hundredths: 0,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), AafError> {
        let ok = (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60
            && self.hundredths < 100;
        if ok {
            Ok(())
        } else {
            Err(AafError::InvalidTimestamp)
        }
    }

    /// On-disk layout: `i16 year, u8 month, u8 day, u8 hour, u8 minute, u8 second, u8 fraction`.
    pub(crate) fn to_bytes(self) -> [u8; 8] {
        let y = self.year.to_le_bytes();
        [
            y[0],
            y[1],
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
            self.hundredths,
        ]
    }
}

/// The application recorded as the creator of the file
/// (AAF `Identification` object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AafApplication {
    /// Company / vendor name.
    pub company: String,
    /// Product name.
    pub product: String,
    /// Product version, free text.
    pub version: String,
    /// UUID identifying the product, in canonical big-endian byte order
    /// (as printed: `aabbccdd-eeff-...`).
    pub product_id: [u8; 16],
    /// Platform description, free text.
    pub platform: String,
}

impl Default for AafApplication {
    fn default() -> Self {
        AafApplication {
            company: "OpenLiveDAW".to_string(),
            product: "OpenLiveDAW".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            // 5f0c1f6e-0d1a-4c57-9b1e-4f4c44415721, fixed for this project
            product_id: [
                0x5f, 0x0c, 0x1f, 0x6e, 0x0d, 0x1a, 0x4c, 0x57, 0x9b, 0x1e, 0x4f, 0x4c, 0x44, 0x41,
                0x57, 0x21,
            ],
            platform: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        }
    }
}

/// Timecode edit rate as a rational (frames per second).
pub(crate) fn timecode_rate(fps: u16, drop: bool) -> (i32, i32) {
    if drop {
        (i32::from(fps) * 1000, 1001)
    } else {
        (i32::from(fps), 1)
    }
}

/// Facts derived during validation that the writer needs.
pub(crate) struct Validated {
    /// Length every audio slot is padded to, in samples.
    pub total_length: u64,
}

impl AafComposition {
    /// Check the composition without writing anything.
    ///
    /// [`write_aaf`](crate::write_aaf) and [`write_aaf_to`](crate::write_aaf_to)
    /// call this first.
    pub fn validate(&self) -> Result<(), AafError> {
        self.validated().map(|_| ())
    }

    pub(crate) fn validated(&self) -> Result<Validated, AafError> {
        const MAX: u64 = i64::MAX as u64;

        if self.sample_rate == 0 || self.sample_rate > i32::MAX as u32 {
            return Err(AafError::InvalidSampleRate(self.sample_rate));
        }
        if self.timecode_fps == 0
            || self.timecode_fps > 1000
            || (self.timecode_drop && !matches!(self.timecode_fps, 30 | 60))
        {
            return Err(AafError::InvalidTimecode {
                fps: self.timecode_fps,
                drop: self.timecode_drop,
            });
        }
        if self.start_timecode_frames > MAX {
            return Err(AafError::OutOfRange("start timecode"));
        }
        self.created.validate()?;
        if self.tracks.len() > 0x7FFF_0000 || self.sources.len() > 0x3FFF_0000 {
            return Err(AafError::OutOfRange("number of tracks or sources"));
        }

        for (i, s) in self.sources.iter().enumerate() {
            if s.sample_rate != self.sample_rate {
                return Err(AafError::SourceSampleRateMismatch {
                    source_index: i,
                    found: s.sample_rate,
                    expected: self.sample_rate,
                });
            }
            let format_ok = if s.float {
                matches!(s.bits, 32 | 64)
            } else {
                matches!(s.bits, 8 | 16 | 24 | 32)
            };
            if !format_ok {
                return Err(AafError::UnsupportedSampleFormat {
                    source_index: i,
                    bits: s.bits,
                    float: s.float,
                });
            }
            if !s.path.is_absolute() {
                return Err(AafError::SourcePathNotAbsolute {
                    source_index: i,
                    path: s.path.to_string_lossy().into_owned(),
                });
            }
            if s.length > MAX {
                return Err(AafError::OutOfRange("source length"));
            }
            if s.time_reference.is_some_and(|t| t > MAX) {
                return Err(AafError::OutOfRange("source time reference"));
            }
        }

        let mut total: u64 = 0;
        for (ti, track) in self.tracks.iter().enumerate() {
            let mut previous_end: u64 = 0;
            for (ci, clip) in track.clips.iter().enumerate() {
                let source = self
                    .sources
                    .get(clip.source)
                    .ok_or(AafError::BadSourceIndex {
                        track: ti,
                        clip: ci,
                        source_index: clip.source,
                        sources: self.sources.len(),
                    })?;
                if clip.length == 0 {
                    return Err(AafError::EmptyClip {
                        track: ti,
                        clip: ci,
                    });
                }
                let source_end = clip
                    .source_offset
                    .checked_add(clip.length)
                    .ok_or(AafError::OutOfRange("clip source range"))?;
                if source_end > source.length {
                    return Err(AafError::ClipOutsideSource {
                        track: ti,
                        clip: ci,
                        offset: clip.source_offset,
                        end: source_end,
                        source_length: source.length,
                    });
                }
                if clip.timeline_start < previous_end {
                    return Err(AafError::ClipsOverlapOrUnsorted {
                        track: ti,
                        clip: ci,
                        start: clip.timeline_start,
                        previous_end,
                    });
                }
                let end = clip
                    .timeline_start
                    .checked_add(clip.length)
                    .filter(|&e| e <= MAX)
                    .ok_or(AafError::OutOfRange("clip timeline position"))?;
                previous_end = end;
            }
            total = total.max(previous_end);
        }
        for m in &self.markers {
            if m.position >= MAX {
                return Err(AafError::OutOfRange("marker position"));
            }
            total = total.max(m.position + 1);
        }
        // the timecode track covers the same span, counted in frames
        let (num, den) = timecode_rate(self.timecode_fps, self.timecode_drop);
        let frames =
            (u128::from(total) * num as u128).div_ceil(u128::from(self.sample_rate) * den as u128);
        if frames > MAX as u128 {
            return Err(AafError::OutOfRange("composition length"));
        }
        Ok(Validated {
            total_length: total,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_time_conversion() {
        let t = AafTimestamp::from_unix_seconds(0);
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.minute, t.second),
            (1970, 1, 1, 0, 0, 0)
        );
        // 2026-11-28T12:34:56Z
        let t = AafTimestamp::from_unix_seconds(1_795_869_296);
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.minute, t.second),
            (2026, 11, 28, 12, 34, 56)
        );
        // leap day
        let t = AafTimestamp::from_unix_seconds(1_709_251_199);
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.minute, t.second),
            (2024, 2, 29, 23, 59, 59)
        );
        assert_eq!(t.to_bytes(), [0xe8, 0x07, 2, 29, 23, 59, 59, 0]);
        assert!(AafTimestamp::now().validate().is_ok());
    }
}
