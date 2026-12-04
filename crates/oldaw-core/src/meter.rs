//! Lock-free level meters shared between the real-time audio thread and readers.
//!
//! The audio callback calls [`MeterBank::report`] once per channel per block. It is
//! wait-free: a handful of atomic operations, no locks, no allocation.
//!
//! Readers (the UI at 30-60 Hz, the health log, a remote) call
//! [`MeterBank::take`], which returns the largest peak seen since the previous call
//! and resets it, so a short transient between two UI frames is never missed.
//!
//! Peaks are stored as the bit pattern of a non-negative `f32`. For non-negative
//! IEEE-754 floats the unsigned integer order of the bit patterns equals the numeric
//! order, so "store the maximum" is a single `fetch_max` on a `u32`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Linear level at or above which a sample counts as clipped (0 dBFS).
pub const CLIP_THRESHOLD: f32 = 1.0;

/// Number of consecutive full-scale samples in one block that latch the clip flag
/// when the driver delivers integer audio converted to float (exactly 1.0 is legal
/// for a single sample; a run of them is a clip).
pub const CLIP_RUN: u32 = 3;

/// What a reader gets for one channel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeterReading {
    /// Largest absolute sample value since the previous read (linear, 1.0 = 0 dBFS).
    pub peak: f32,
    /// RMS of the most recent block (linear).
    pub rms: f32,
    /// Latched: the channel clipped at some point since the latch was last cleared.
    pub clipped: bool,
}

impl MeterReading {
    /// Peak in dBFS (`-inf` is clamped to `floor_db`).
    pub fn peak_db(&self, floor_db: f32) -> f32 {
        linear_to_db(self.peak, floor_db)
    }

    /// RMS in dBFS (`-inf` is clamped to `floor_db`).
    pub fn rms_db(&self, floor_db: f32) -> f32 {
        linear_to_db(self.rms, floor_db)
    }
}

/// Convert a linear amplitude to dBFS, clamped below at `floor_db`.
pub fn linear_to_db(linear: f32, floor_db: f32) -> f32 {
    if linear <= 0.0 {
        floor_db
    } else {
        (20.0 * linear.log10()).max(floor_db)
    }
}

/// Convert dBFS to a linear amplitude.
pub fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

struct Channel {
    peak_bits: AtomicU32,
    rms_bits: AtomicU32,
    clipped: AtomicBool,
}

/// A fixed bank of channel meters.
pub struct MeterBank {
    channels: Box<[Channel]>,
    /// Incremented by the writer once per block; lets readers detect a stalled stream.
    blocks: AtomicU64,
}

impl MeterBank {
    /// Create a bank with `channels` meters, all silent.
    pub fn new(channels: usize) -> Self {
        let channels = (0..channels)
            .map(|_| Channel {
                peak_bits: AtomicU32::new(0),
                rms_bits: AtomicU32::new(0),
                clipped: AtomicBool::new(false),
            })
            .collect();
        MeterBank {
            channels,
            blocks: AtomicU64::new(0),
        }
    }

    /// Number of channels.
    pub fn len(&self) -> usize {
        self.channels.len()
    }

    /// Whether the bank has no channels.
    pub fn is_empty(&self) -> bool {
        self.channels.is_empty()
    }

    /// Real-time side: publish the peak and mean-square of one block of one channel.
    ///
    /// `peak` must be non-negative and finite (NaN and negative values are treated
    /// as 0). Out-of-range `channel` is ignored.
    #[inline]
    pub fn report(&self, channel: usize, peak: f32, mean_square: f32, clipped: bool) {
        let Some(ch) = self.channels.get(channel) else {
            return;
        };
        let peak = if peak.is_finite() && peak > 0.0 {
            peak
        } else {
            0.0
        };
        ch.peak_bits.fetch_max(peak.to_bits(), Ordering::Relaxed);
        let rms = if mean_square.is_finite() && mean_square > 0.0 {
            mean_square.sqrt()
        } else {
            0.0
        };
        ch.rms_bits.store(rms.to_bits(), Ordering::Relaxed);
        if clipped {
            ch.clipped.store(true, Ordering::Relaxed);
        }
    }

    /// Real-time side: measure one channel of an interleaved block and publish it.
    ///
    /// `interleaved` holds `frames * stride` samples; the channel's samples are at
    /// `offset, offset + stride, ...`.
    #[inline]
    pub fn report_interleaved(
        &self,
        channel: usize,
        interleaved: &[f32],
        offset: usize,
        stride: usize,
    ) {
        if stride == 0 || offset >= stride {
            return;
        }
        let mut peak = 0f32;
        let mut sum = 0f32;
        let mut n = 0u32;
        let mut run = 0u32;
        let mut clipped = false;
        for &s in interleaved.iter().skip(offset).step_by(stride) {
            let a = s.abs();
            // `max` ignores NaN operands, so a NaN sample cannot poison the peak.
            peak = peak.max(a);
            sum += s * s;
            n += 1;
            if a >= CLIP_THRESHOLD {
                run += 1;
                if a > CLIP_THRESHOLD || run >= CLIP_RUN {
                    clipped = true;
                }
            } else {
                run = 0;
            }
        }
        let mean_square = if n > 0 { sum / n as f32 } else { 0.0 };
        self.report(channel, peak, mean_square, clipped);
    }

    /// Real-time side: mark the end of a block.
    #[inline]
    pub fn end_block(&self) {
        self.blocks.fetch_add(1, Ordering::Relaxed);
    }

    /// Number of blocks reported so far. A value that stops changing means the audio
    /// stream stalled.
    pub fn blocks(&self) -> u64 {
        self.blocks.load(Ordering::Relaxed)
    }

    /// Reader side: fetch a channel's reading and reset its peak accumulator.
    ///
    /// Only one reader should call `take` on a given bank; additional observers can
    /// use [`peek`](Self::peek).
    pub fn take(&self, channel: usize) -> MeterReading {
        match self.channels.get(channel) {
            Some(ch) => MeterReading {
                peak: f32::from_bits(ch.peak_bits.swap(0, Ordering::Relaxed)),
                rms: f32::from_bits(ch.rms_bits.load(Ordering::Relaxed)),
                clipped: ch.clipped.load(Ordering::Relaxed),
            },
            None => MeterReading::default(),
        }
    }

    /// Reader side: fetch a channel's reading without resetting the peak.
    pub fn peek(&self, channel: usize) -> MeterReading {
        match self.channels.get(channel) {
            Some(ch) => MeterReading {
                peak: f32::from_bits(ch.peak_bits.load(Ordering::Relaxed)),
                rms: f32::from_bits(ch.rms_bits.load(Ordering::Relaxed)),
                clipped: ch.clipped.load(Ordering::Relaxed),
            },
            None => MeterReading::default(),
        }
    }

    /// Clear the clip latch of one channel.
    pub fn clear_clip(&self, channel: usize) {
        if let Some(ch) = self.channels.get(channel) {
            ch.clipped.store(false, Ordering::Relaxed);
        }
    }

    /// Clear every clip latch.
    pub fn clear_all_clips(&self) {
        for ch in self.channels.iter() {
            ch.clipped.store(false, Ordering::Relaxed);
        }
    }

    /// Reset all levels to silence (used when a stream stops so meters fall to zero).
    pub fn silence(&self) {
        for ch in self.channels.iter() {
            ch.peak_bits.store(0, Ordering::Relaxed);
            ch.rms_bits.store(0, Ordering::Relaxed);
        }
    }
}

impl std::fmt::Debug for MeterBank {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeterBank")
            .field("channels", &self.channels.len())
            .finish()
    }
}

/// Reader-side ballistics for one displayed meter: instant attack, exponential
/// release, and a peak-hold indicator.
#[derive(Clone, Copy, Debug)]
pub struct MeterBallistics {
    /// Displayed level in dBFS.
    pub level_db: f32,
    /// Displayed RMS in dBFS.
    pub rms_db: f32,
    /// Peak-hold indicator in dBFS.
    pub hold_db: f32,
    hold_age_secs: f32,
}

impl MeterBallistics {
    /// Bottom of the meter scale.
    pub const FLOOR_DB: f32 = -60.0;
    /// Fall rate of the level bar.
    pub const RELEASE_DB_PER_SEC: f32 = 24.0;
    /// How long the peak-hold line stays before it starts to fall.
    pub const HOLD_SECS: f32 = 1.5;

    pub const fn new() -> Self {
        MeterBallistics {
            level_db: Self::FLOOR_DB,
            rms_db: Self::FLOOR_DB,
            hold_db: Self::FLOOR_DB,
            hold_age_secs: 0.0,
        }
    }

    /// Advance by `dt_secs` with a fresh reading.
    pub fn update(&mut self, reading: MeterReading, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 1.0);
        let fall = Self::RELEASE_DB_PER_SEC * dt;
        let peak_db = reading.peak_db(Self::FLOOR_DB);
        self.level_db = peak_db.max(self.level_db - fall).max(Self::FLOOR_DB);
        let rms_db = reading.rms_db(Self::FLOOR_DB);
        self.rms_db = rms_db.max(self.rms_db - fall).max(Self::FLOOR_DB);
        if peak_db >= self.hold_db {
            self.hold_db = peak_db;
            self.hold_age_secs = 0.0;
        } else {
            self.hold_age_secs += dt;
            if self.hold_age_secs > Self::HOLD_SECS {
                self.hold_db = (self.hold_db - fall).max(self.level_db);
            }
        }
    }

    /// Map a dBFS value to `0.0..=1.0` on the meter scale.
    pub fn normalized(db: f32) -> f32 {
        ((db - Self::FLOOR_DB) / -Self::FLOOR_DB).clamp(0.0, 1.0)
    }
}

impl Default for MeterBallistics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn non_negative_float_bits_are_ordered() {
        let values = [0.0f32, 1e-9, 0.001, 0.5, 0.999_999, 1.0, 1.5, 100.0];
        for w in values.windows(2) {
            assert!(w[0].to_bits() < w[1].to_bits());
        }
    }

    #[test]
    fn peak_is_max_since_last_take() {
        let bank = MeterBank::new(2);
        bank.report(0, 0.25, 0.01, false);
        bank.report(0, 0.75, 0.04, false);
        bank.report(0, 0.5, 0.09, false);
        let r = bank.take(0);
        assert_eq!(r.peak, 0.75);
        assert!((r.rms - 0.3).abs() < 1e-6);
        assert!(!r.clipped);
        // Reset after take; RMS keeps the last block value.
        let r = bank.take(0);
        assert_eq!(r.peak, 0.0);
        assert!((r.rms - 0.3).abs() < 1e-6);
        // The other channel was untouched.
        assert_eq!(bank.take(1), MeterReading::default());
    }

    #[test]
    fn bad_input_is_harmless() {
        let bank = MeterBank::new(1);
        bank.report(0, f32::NAN, f32::NAN, false);
        bank.report(0, -1.0, -1.0, false);
        bank.report(0, f32::INFINITY, f32::INFINITY, false);
        bank.report(5, 1.0, 1.0, true); // out of range
        assert_eq!(bank.take(0), MeterReading::default());
        assert_eq!(bank.take(5), MeterReading::default());
    }

    #[test]
    fn interleaved_measurement_and_clip_detection() {
        let bank = MeterBank::new(3);
        // 4 frames, 3 channels: ch0 quiet, ch1 one full-scale sample, ch2 over.
        let block = [
            0.1, 1.0, 0.2, //
            -0.2, 0.0, 1.2, //
            0.1, 0.0, 0.0, //
            0.0, 0.0, 0.0,
        ];
        for ch in 0..3 {
            bank.report_interleaved(ch, &block, ch, 3);
        }
        bank.end_block();
        assert_eq!(bank.blocks(), 1);
        let (a, b, c) = (bank.take(0), bank.take(1), bank.take(2));
        assert!((a.peak - 0.2).abs() < 1e-7 && !a.clipped);
        assert!(
            b.peak == 1.0 && !b.clipped,
            "a single 0 dBFS sample is not a clip"
        );
        assert!(c.peak > 1.0 && c.clipped);

        // A run of full-scale samples is a clip.
        let run = [1.0f32, -1.0, 1.0, 1.0];
        bank.report_interleaved(1, &run, 0, 1);
        assert!(bank.take(1).clipped);
        bank.clear_clip(1);
        assert!(!bank.peek(1).clipped);
        assert!(bank.peek(2).clipped);
        bank.clear_all_clips();
        assert!(!bank.peek(2).clipped);
    }

    #[test]
    fn nan_samples_do_not_poison_the_peak() {
        let bank = MeterBank::new(1);
        bank.report_interleaved(0, &[0.5, f32::NAN, 0.25], 0, 1);
        assert_eq!(bank.take(0).peak, 0.5);
    }

    #[test]
    fn concurrent_writer_and_reader() {
        let bank = Arc::new(MeterBank::new(1));
        let writer = {
            let bank = bank.clone();
            std::thread::spawn(move || {
                for i in 0..200_000u32 {
                    bank.report(0, (i % 1000) as f32 / 1000.0, 0.0, false);
                }
                bank.report(0, 2.0, 0.0, true);
            })
        };
        let mut max_seen = 0f32;
        while !writer.is_finished() {
            max_seen = max_seen.max(bank.take(0).peak);
        }
        writer.join().unwrap();
        max_seen = max_seen.max(bank.take(0).peak);
        assert_eq!(max_seen, 2.0, "the final peak must not be lost");
        assert!(bank.peek(0).clipped);
    }

    #[test]
    fn db_conversions() {
        assert!((linear_to_db(1.0, -60.0)).abs() < 1e-6);
        assert!((linear_to_db(0.5, -60.0) + 6.0206).abs() < 1e-3);
        assert_eq!(linear_to_db(0.0, -60.0), -60.0);
        assert!((db_to_linear(-20.0) - 0.1).abs() < 1e-6);
    }

    #[test]
    fn ballistics_attack_release_and_hold() {
        let mut m = MeterBallistics::new();
        let loud = MeterReading {
            peak: 1.0,
            rms: 0.5,
            clipped: false,
        };
        let quiet = MeterReading::default();
        m.update(loud, 1.0 / 60.0);
        assert!(m.level_db.abs() < 1e-4 && m.hold_db.abs() < 1e-4);
        // Half a second of silence: the bar falls 12 dB, the hold line stays.
        for _ in 0..30 {
            m.update(quiet, 1.0 / 60.0);
        }
        assert!((m.level_db + 12.0).abs() < 0.5, "{}", m.level_db);
        assert!(m.hold_db.abs() < 1e-4);
        // After the hold time the line falls too, but never below the bar.
        for _ in 0..600 {
            m.update(quiet, 1.0 / 60.0);
        }
        assert_eq!(m.level_db, MeterBallistics::FLOOR_DB);
        assert_eq!(m.hold_db, MeterBallistics::FLOOR_DB);
        assert_eq!(MeterBallistics::normalized(0.0), 1.0);
        assert_eq!(MeterBallistics::normalized(-30.0), 0.5);
        assert_eq!(MeterBallistics::normalized(-90.0), 0.0);
    }
}
