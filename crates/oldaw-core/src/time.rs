//! Time representation: sample positions, sample rates, frame rates and timecode.
//!
//! All timeline positions in OpenLiveDAW are expressed in **sample frames at the
//! session sample rate** ([`Frames`]). The engine never resamples, so a frame on the
//! timeline is exactly one frame from the audio device.

use crate::error::{CoreError, Result};
use chrono::{DateTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A position or length on the session timeline, in sample frames.
pub type Frames = u64;

/// A supported audio sample rate in Hz.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct SampleRate(u32);

impl SampleRate {
    pub const SR_44100: SampleRate = SampleRate(44_100);
    pub const SR_48000: SampleRate = SampleRate(48_000);
    pub const SR_88200: SampleRate = SampleRate(88_200);
    pub const SR_96000: SampleRate = SampleRate(96_000);
    pub const SR_176400: SampleRate = SampleRate(176_400);
    pub const SR_192000: SampleRate = SampleRate(192_000);

    /// Every sample rate the application accepts.
    pub const ALL: [SampleRate; 6] = [
        Self::SR_44100,
        Self::SR_48000,
        Self::SR_88200,
        Self::SR_96000,
        Self::SR_176400,
        Self::SR_192000,
    ];

    /// Validate and wrap a sample rate in Hz.
    pub fn new(hz: u32) -> Result<Self> {
        if Self::ALL.iter().any(|r| r.0 == hz) {
            Ok(SampleRate(hz))
        } else {
            Err(CoreError::UnsupportedSampleRate(hz))
        }
    }

    /// The rate in Hz.
    #[inline]
    pub const fn hz(self) -> u32 {
        self.0
    }

    /// Convert a frame count to seconds.
    #[inline]
    pub fn frames_to_secs(self, frames: Frames) -> f64 {
        frames as f64 / self.0 as f64
    }

    /// Convert seconds to a frame count (rounded to nearest; negative clamps to 0).
    #[inline]
    pub fn secs_to_frames(self, secs: f64) -> Frames {
        if secs <= 0.0 {
            0
        } else {
            (secs * self.0 as f64).round() as Frames
        }
    }
}

impl TryFrom<u32> for SampleRate {
    type Error = CoreError;
    fn try_from(hz: u32) -> Result<Self> {
        SampleRate::new(hz)
    }
}

impl From<SampleRate> for u32 {
    fn from(sr: SampleRate) -> u32 {
        sr.0
    }
}

impl fmt::Display for SampleRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&khz(self.0))
    }
}

/// A sample rate in Hz as people say it: `"48 kHz"`, `"44.1 kHz"`.
pub fn khz(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", hz as f64 / 1000.0)
    }
}

/// On-disk sample encoding of recorded audio files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleFormat {
    /// 16-bit signed integer PCM.
    Pcm16,
    /// 24-bit signed integer PCM (packed, 3 bytes per sample). The default: it is
    /// bit-transparent for 24-bit AoIP streams.
    Pcm24,
    /// 32-bit IEEE float. Stores exactly what the audio driver delivered.
    Float32,
}

impl SampleFormat {
    /// Bits per sample.
    pub const fn bits(self) -> u16 {
        match self {
            SampleFormat::Pcm16 => 16,
            SampleFormat::Pcm24 => 24,
            SampleFormat::Float32 => 32,
        }
    }

    /// Bytes per sample on disk.
    pub const fn bytes_per_sample(self) -> u32 {
        self.bits() as u32 / 8
    }

    /// Whether the encoding is floating point.
    pub const fn is_float(self) -> bool {
        matches!(self, SampleFormat::Float32)
    }

    /// Short label for UI.
    pub const fn label(self) -> &'static str {
        match self {
            SampleFormat::Pcm16 => "16-bit",
            SampleFormat::Pcm24 => "24-bit",
            SampleFormat::Float32 => "32-bit float",
        }
    }
}

/// Bytes written per second for `channels` mono files at the given rate and format.
pub fn bytes_per_second(sr: SampleRate, format: SampleFormat, channels: u32) -> u64 {
    sr.hz() as u64 * format.bytes_per_sample() as u64 * channels as u64
}

/// Timecode frame rate used for display, BWF/iXML stamps and AAF export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FrameRate {
    #[serde(rename = "23.976")]
    Fps23_976,
    #[serde(rename = "24")]
    Fps24,
    #[serde(rename = "25")]
    Fps25,
    #[serde(rename = "29.97df")]
    Fps29_97Df,
    #[serde(rename = "29.97")]
    Fps29_97,
    #[serde(rename = "30")]
    Fps30,
}

impl FrameRate {
    pub const ALL: [FrameRate; 6] = [
        FrameRate::Fps23_976,
        FrameRate::Fps24,
        FrameRate::Fps25,
        FrameRate::Fps29_97Df,
        FrameRate::Fps29_97,
        FrameRate::Fps30,
    ];

    /// Nominal (integer) frames per second used for the frame-number field.
    pub const fn nominal(self) -> u32 {
        match self {
            FrameRate::Fps23_976 | FrameRate::Fps24 => 24,
            FrameRate::Fps25 => 25,
            FrameRate::Fps29_97Df | FrameRate::Fps29_97 | FrameRate::Fps30 => 30,
        }
    }

    /// Exact frames per second as a rational `(numerator, denominator)`.
    pub const fn rational(self) -> (u32, u32) {
        match self {
            FrameRate::Fps23_976 => (24_000, 1001),
            FrameRate::Fps24 => (24, 1),
            FrameRate::Fps25 => (25, 1),
            FrameRate::Fps29_97Df | FrameRate::Fps29_97 => (30_000, 1001),
            FrameRate::Fps30 => (30, 1),
        }
    }

    /// Whether frame numbers are dropped to keep timecode aligned with wall time.
    pub const fn is_drop_frame(self) -> bool {
        matches!(self, FrameRate::Fps29_97Df)
    }

    /// Label for UI.
    pub const fn label(self) -> &'static str {
        match self {
            FrameRate::Fps23_976 => "23.976 fps",
            FrameRate::Fps24 => "24 fps",
            FrameRate::Fps25 => "25 fps",
            FrameRate::Fps29_97Df => "29.97 fps DF",
            FrameRate::Fps29_97 => "29.97 fps",
            FrameRate::Fps30 => "30 fps",
        }
    }
}

/// An SMPTE-style timecode value. `hours` is not wrapped at 24.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Timecode {
    pub hours: u32,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub drop_frame: bool,
}

impl Timecode {
    /// Timecode for a count of timecode frames at `rate`.
    pub fn from_frame_count(mut n: u64, rate: FrameRate) -> Timecode {
        let fps = rate.nominal() as u64;
        if rate.is_drop_frame() {
            // 29.97 drop-frame: frame numbers 0 and 1 are skipped at the start of every
            // minute that is not a multiple of ten.
            const DROP: u64 = 2;
            const PER_MIN: u64 = 30 * 60 - DROP; // 1798
            const PER_10_MIN: u64 = PER_MIN * 10 + DROP; // 17982
            let d = n / PER_10_MIN;
            let m = n % PER_10_MIN;
            n += DROP * 9 * d;
            if m > DROP {
                n += DROP * ((m - DROP) / PER_MIN);
            }
        }
        let frames = (n % fps) as u8;
        let total_secs = n / fps;
        Timecode {
            hours: (total_secs / 3600) as u32,
            minutes: ((total_secs / 60) % 60) as u8,
            seconds: (total_secs % 60) as u8,
            frames,
            drop_frame: rate.is_drop_frame(),
        }
    }

    /// The count of timecode frames this value represents at `rate`.
    pub fn to_frame_count(&self, rate: FrameRate) -> u64 {
        let fps = rate.nominal() as u64;
        let total_minutes = self.hours as u64 * 60 + self.minutes as u64;
        let n = (total_minutes * 60 + self.seconds as u64) * fps + self.frames as u64;
        if rate.is_drop_frame() {
            n - 2 * (total_minutes - total_minutes / 10)
        } else {
            n
        }
    }

    /// Timecode of a sample position (frame containing the sample).
    pub fn from_samples(samples: Frames, sr: SampleRate, rate: FrameRate) -> Timecode {
        Self::from_frame_count(samples_to_tc_frames(samples, sr, rate), rate)
    }

    /// Sample position of the start of this timecode frame.
    pub fn to_samples(&self, sr: SampleRate, rate: FrameRate) -> Frames {
        tc_frames_to_samples(self.to_frame_count(rate), sr, rate)
    }

    /// Wrap the hours field into `0..24` (time-of-day display).
    pub fn wrapped_24h(mut self) -> Timecode {
        self.hours %= 24;
        self
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sep = if self.drop_frame { ';' } else { ':' };
        write!(
            f,
            "{:02}:{:02}:{:02}{}{:02}",
            self.hours, self.minutes, self.seconds, sep, self.frames
        )
    }
}

/// Number of whole timecode frames elapsed at a sample position.
pub fn samples_to_tc_frames(samples: Frames, sr: SampleRate, rate: FrameRate) -> u64 {
    let (num, den) = rate.rational();
    ((samples as u128 * num as u128) / (den as u128 * sr.hz() as u128)) as u64
}

/// Sample position at which timecode frame `tc_frames` starts (rounded up so that
/// `samples_to_tc_frames(result) == tc_frames`).
pub fn tc_frames_to_samples(tc_frames: u64, sr: SampleRate, rate: FrameRate) -> Frames {
    let (num, den) = rate.rational();
    let numerator = tc_frames as u128 * den as u128 * sr.hz() as u128;
    numerator.div_ceil(num as u128) as Frames
}

/// Format a sample position as `H:MM:SS.mmm` (hours are omitted when zero unless
/// `always_hours` is set, in which case the form is `HH:MM:SS.mmm`).
pub fn format_clock(samples: Frames, sr: SampleRate, always_hours: bool) -> String {
    let total_ms = (samples as u128 * 1000 / sr.hz() as u128) as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    let (h, m, s) = (total_s / 3600, (total_s / 60) % 60, total_s % 60);
    if always_hours {
        format!("{h:02}:{m:02}:{s:02}.{ms:03}")
    } else if h > 0 {
        format!("{h}:{m:02}:{s:02}.{ms:03}")
    } else {
        format!("{m:02}:{s:02}.{ms:03}")
    }
}

/// Format a duration in seconds for status displays, e.g. `"5 h 12 min"`, `"48 min"`,
/// `"35 s"`.
pub fn format_duration_coarse(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{s} s")
    }
}

/// Samples elapsed since local midnight for a wall-clock instant.
///
/// This is the value stored in the BWF `bext` TimeReference field so that any DAW can
/// "spot to original timestamp".
pub fn samples_since_midnight<Tz: TimeZone>(instant: &DateTime<Tz>, sr: SampleRate) -> Frames {
    let secs = instant.num_seconds_from_midnight() as u64;
    // chrono represents a leap second as nanosecond >= 1_000_000_000; clamp it.
    let nanos = instant.nanosecond().min(999_999_999) as u64;
    secs * sr.hz() as u64 + nanos * sr.hz() as u64 / 1_000_000_000
}

/// How positions are shown in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TimeDisplay {
    /// `HH:MM:SS:FF` on the session timeline.
    Timecode,
    /// `MM:SS.mmm` on the session timeline.
    #[default]
    Clock,
    /// Raw sample position.
    Samples,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, Utc};

    #[test]
    fn sample_rate_validation() {
        assert!(SampleRate::new(48_000).is_ok());
        assert!(SampleRate::new(47_999).is_err());
        assert_eq!(SampleRate::SR_44100.to_string(), "44.1 kHz");
        assert_eq!(SampleRate::SR_96000.to_string(), "96 kHz");
        let sr: SampleRate = serde_json::from_str("96000").unwrap();
        assert_eq!(sr, SampleRate::SR_96000);
        assert!(serde_json::from_str::<SampleRate>("12345").is_err());
        assert_eq!(
            serde_json::to_string(&SampleRate::SR_48000).unwrap(),
            "48000"
        );
    }

    #[test]
    fn data_rate() {
        // 128 mono 24-bit tracks at 96 kHz.
        assert_eq!(
            bytes_per_second(SampleRate::SR_96000, SampleFormat::Pcm24, 128),
            36_864_000
        );
    }

    #[test]
    fn non_drop_timecode() {
        let tc = Timecode::from_frame_count(25 * 3600 + 25 * 61 + 7, FrameRate::Fps25);
        assert_eq!(tc.to_string(), "01:01:01:07");
        assert_eq!(tc.to_frame_count(FrameRate::Fps25), 25 * 3600 + 25 * 61 + 7);
    }

    #[test]
    fn drop_frame_known_values() {
        let df = FrameRate::Fps29_97Df;
        assert_eq!(Timecode::from_frame_count(0, df).to_string(), "00:00:00;00");
        assert_eq!(
            Timecode::from_frame_count(1799, df).to_string(),
            "00:00:59;29"
        );
        // First frame of minute 1 skips ;00 and ;01.
        assert_eq!(
            Timecode::from_frame_count(1800, df).to_string(),
            "00:01:00;02"
        );
        // Minute 10 does not drop.
        assert_eq!(
            Timecode::from_frame_count(17_982, df).to_string(),
            "00:10:00;00"
        );
        assert_eq!(
            Timecode::from_frame_count(107_892, df).to_string(),
            "01:00:00;00"
        );
    }

    #[test]
    fn drop_frame_round_trip() {
        let df = FrameRate::Fps29_97Df;
        for n in (0..400_000u64)
            .step_by(37)
            .chain([1798, 1799, 1800, 1801, 17_981, 17_982, 17_983])
        {
            let tc = Timecode::from_frame_count(n, df);
            assert_eq!(tc.to_frame_count(df), n, "frame {n} -> {tc}");
        }
    }

    #[test]
    fn samples_timecode_round_trip() {
        for rate in FrameRate::ALL {
            for sr in [
                SampleRate::SR_44100,
                SampleRate::SR_48000,
                SampleRate::SR_96000,
            ] {
                for n in [0u64, 1, 29, 30, 1799, 1800, 86_399, 2_500_000] {
                    let s = tc_frames_to_samples(n, sr, rate);
                    assert_eq!(
                        samples_to_tc_frames(s, sr, rate),
                        n,
                        "{rate:?} {sr} frame {n}"
                    );
                    if s > 0 {
                        assert_eq!(samples_to_tc_frames(s - 1, sr, rate), n - 1);
                    }
                }
            }
        }
        // One hour of 48 kHz audio at 25 fps is exactly 01:00:00:00.
        let tc = Timecode::from_samples(48_000 * 3600, SampleRate::SR_48000, FrameRate::Fps25);
        assert_eq!(tc.to_string(), "01:00:00:00");
    }

    #[test]
    fn clock_formatting() {
        let sr = SampleRate::SR_48000;
        assert_eq!(format_clock(0, sr, false), "00:00.000");
        assert_eq!(format_clock(48_000 * 61 + 24_000, sr, false), "01:01.500");
        assert_eq!(format_clock(48_000 * 3723, sr, false), "1:02:03.000");
        assert_eq!(format_clock(48_000 * 3723, sr, true), "01:02:03.000");
        assert_eq!(format_duration_coarse(5 * 3600 + 12 * 60), "5 h 12 min");
        assert_eq!(format_duration_coarse(48 * 60 + 3), "48 min");
        assert_eq!(format_duration_coarse(35), "35 s");
    }

    #[test]
    fn time_of_day_stamp() {
        let dt = NaiveDate::from_ymd_opt(2026, 11, 28)
            .unwrap()
            .and_hms_milli_opt(20, 30, 15, 500)
            .unwrap()
            .and_utc();
        let sr = SampleRate::SR_48000;
        let expected = (20 * 3600 + 30 * 60 + 15) * 48_000 + 24_000;
        assert_eq!(samples_since_midnight(&dt, sr), expected);
        let _ = Utc::now(); // clock feature is available
    }
}
