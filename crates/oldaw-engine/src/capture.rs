//! The capture half: what runs inside the device's input callback, and the lock-free
//! link to the writer thread.
//!
//! ```text
//! input callback --(SPSC ring of interleaved f32)--> writer thread
//!                --(SPSC ring of Gap records)------>
//! ```
//!
//! The callback never blocks and never writes part of a block. When the ring has no
//! room for a whole block (the disk cannot keep up) the block is dropped and a
//! [`Gap`] record tells the writer how many frames are missing and where, so that it
//! can insert silence of exactly that length and every file stays time-aligned.

use oldaw_core::meter::MeterBank;
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// Upper bound for the capture ring.
pub(crate) const MAX_RING_BYTES: usize = 256 << 20;

/// Capacity of the gap ring. Consecutive dropped blocks are merged when it is full,
/// so this never limits how much loss can be described.
pub(crate) const GAP_RING_CAPACITY: usize = 256;

/// A run of frames the audio thread had to drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Gap {
    /// Number of frames pushed into the ring before the gap: the writer inserts the
    /// silence when it has consumed exactly this many frames.
    pub at_pushed_frame: u64,
    pub frames: u64,
}

/// Counters shared between the audio thread, the writer thread and status readers.
#[derive(Debug)]
pub(crate) struct CaptureShared {
    pub channels: usize,
    pub sample_rate: u32,
    pub ring_capacity_frames: u64,

    // ---- written by the audio thread ----
    /// Frames the device has delivered since the stream opened, dropped ones included.
    pub stream_frames: AtomicU64,
    /// Frames successfully pushed into the ring.
    pub pushed_frames: AtomicU64,
    pub dropped_frames: AtomicU64,
    /// Number of times the ring went from accepting to dropping.
    pub overflow_events: AtomicU64,
    pub callbacks: AtomicU64,
    /// Smoothed fraction of the block period spent in the callback (`f32` bits).
    pub load_bits: AtomicU32,

    // ---- written by the control thread ----
    /// Overloads reported by the driver.
    pub xruns: AtomicU64,

    // ---- written by the writer thread ----
    /// Frames the writer has taken out of the ring.
    pub consumed_pushed_frames: AtomicU64,
    /// Frames currently held in the pre-record buffer.
    pub prerecord_frames: AtomicU64,
    /// Length of the take being written, in frames (0 when idle).
    pub take_frames: AtomicU64,
}

impl CaptureShared {
    /// Fill level of the ring, `0.0..=1.0`. Computed from both ends, so it stays
    /// truthful while the writer is stuck in a slow disk write.
    pub fn fill(&self) -> f32 {
        let pushed = self.pushed_frames.load(Ordering::Relaxed);
        let consumed = self.consumed_pushed_frames.load(Ordering::Relaxed);
        if self.ring_capacity_frames == 0 {
            return 0.0;
        }
        (pushed.saturating_sub(consumed) as f32 / self.ring_capacity_frames as f32).clamp(0.0, 1.0)
    }

    pub fn load(&self) -> f32 {
        f32::from_bits(self.load_bits.load(Ordering::Relaxed))
    }
}

/// Ring capacity in samples: `ring_secs` of audio (at least one second), capped at
/// [`MAX_RING_BYTES`], and a whole number of frames.
pub(crate) fn ring_capacity_samples(channels: usize, sample_rate: u32, ring_secs: f32) -> usize {
    let channels = channels.max(1);
    let per_sec = sample_rate as usize * channels;
    let secs = if ring_secs.is_finite() {
        ring_secs.max(1.0)
    } else {
        1.0
    };
    let want = (secs as f64 * per_sec as f64) as usize;
    let cap = MAX_RING_BYTES / std::mem::size_of::<f32>();
    let n = want.min(cap).max(channels);
    n - n % channels
}

/// The audio-thread end of the capture half. [`process`](Self::process) is the body
/// of the input callback.
pub(crate) struct CaptureProducer {
    shared: Arc<CaptureShared>,
    meters: Arc<MeterBank>,
    ring: Producer<f32>,
    gaps: Producer<Gap>,
    channels: usize,
    /// Block period per frame, in seconds (for the load figure).
    secs_per_frame: f32,
    pushed: u64,
    /// A gap the writer has not been told about yet (`frames == 0` means none).
    pending: Gap,
    dropping: bool,
}

/// The writer-thread end of the capture half.
pub(crate) struct CaptureConsumer {
    pub shared: Arc<CaptureShared>,
    pub ring: Consumer<f32>,
    pub gaps: Consumer<Gap>,
}

/// Build the two ends of a capture half for `channels` interleaved channels.
pub(crate) fn capture_pair(
    channels: usize,
    sample_rate: u32,
    ring_secs: f32,
    meters: Arc<MeterBank>,
) -> (CaptureProducer, CaptureConsumer) {
    let channels = channels.max(1);
    let capacity = ring_capacity_samples(channels, sample_rate, ring_secs);
    let (ring_tx, ring_rx) = RingBuffer::<f32>::new(capacity);
    let (gap_tx, gap_rx) = RingBuffer::<Gap>::new(GAP_RING_CAPACITY);
    let shared = Arc::new(CaptureShared {
        channels,
        sample_rate,
        ring_capacity_frames: (capacity / channels) as u64,
        stream_frames: AtomicU64::new(0),
        pushed_frames: AtomicU64::new(0),
        dropped_frames: AtomicU64::new(0),
        overflow_events: AtomicU64::new(0),
        callbacks: AtomicU64::new(0),
        load_bits: AtomicU32::new(0),
        xruns: AtomicU64::new(0),
        consumed_pushed_frames: AtomicU64::new(0),
        prerecord_frames: AtomicU64::new(0),
        take_frames: AtomicU64::new(0),
    });
    (
        CaptureProducer {
            shared: shared.clone(),
            meters,
            ring: ring_tx,
            gaps: gap_tx,
            channels,
            secs_per_frame: 1.0 / sample_rate.max(1) as f32,
            pushed: 0,
            pending: Gap {
                at_pushed_frame: 0,
                frames: 0,
            },
            dropping: false,
        },
        CaptureConsumer {
            shared,
            ring: ring_rx,
            gaps: gap_rx,
        },
    )
}

impl CaptureProducer {
    /// The input callback: meter the block, then hand it to the writer or drop it
    /// whole.
    ///
    /// Real-time safe: no allocation, no locks, no system calls, no panics. Only
    /// bounded copies into preallocated rings and atomic stores.
    #[inline]
    pub fn process(&mut self, block: &[f32]) {
        let started = Instant::now();
        let channels = self.channels;
        let frames = block.len() / channels;
        let block = &block[..frames * channels];

        // (1) Meters.
        for ch in 0..channels {
            self.meters.report_interleaved(ch, block, ch, channels);
        }
        self.meters.end_block();

        // (2) Ring. A gap that could not be reported yet must reach the writer
        // before any audio that follows it.
        if self.pending.frames != 0 && self.gaps.push(self.pending).is_ok() {
            self.pending.frames = 0;
        }
        if self.pending.frames == 0 && self.ring.push_entire_slice(block).is_ok() {
            self.pushed += frames as u64;
            self.shared
                .pushed_frames
                .store(self.pushed, Ordering::Release);
            self.dropping = false;
        } else if frames != 0 {
            if self.pending.frames == 0 {
                self.pending.at_pushed_frame = self.pushed;
            }
            self.pending.frames += frames as u64;
            self.shared
                .dropped_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            if !self.dropping {
                self.dropping = true;
                self.shared.overflow_events.fetch_add(1, Ordering::Relaxed);
            }
            // Tell the writer right away when there is room, so the loss is known
            // even if no audio follows.
            if self.gaps.push(self.pending).is_ok() {
                self.pending.frames = 0;
            }
        }

        // (3) Position. Stored last: every frame below `stream_frames` is either in
        // the ring or described by a gap (reported or still pending).
        self.shared
            .stream_frames
            .fetch_add(frames as u64, Ordering::Release);
        self.shared.callbacks.fetch_add(1, Ordering::Relaxed);

        if frames != 0 {
            let period = frames as f32 * self.secs_per_frame;
            let load = (started.elapsed().as_secs_f32() / period).clamp(0.0, 1.0);
            let old = f32::from_bits(self.shared.load_bits.load(Ordering::Relaxed));
            let smoothed = old + (load - old) * 0.1;
            self.shared
                .load_bits
                .store(smoothed.to_bits(), Ordering::Relaxed);
        }
    }

    /// Wrap the producer into the boxed closure a backend expects.
    pub fn into_callback(mut self) -> crate::backend::InputCallback {
        Box::new(move |block: &[f32]| self.process(block))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_capacity_follows_the_rules() {
        // Three seconds of 8 channels at 48 kHz.
        assert_eq!(ring_capacity_samples(8, 48_000, 3.0), 3 * 48_000 * 8);
        // Never less than one second.
        assert_eq!(ring_capacity_samples(8, 48_000, 0.01), 48_000 * 8);
        assert_eq!(ring_capacity_samples(8, 48_000, f32::NAN), 48_000 * 8);
        // Capped at 256 MiB and a whole number of frames.
        let n = ring_capacity_samples(128, 192_000, 3.0);
        assert!(n * 4 <= MAX_RING_BYTES);
        assert_eq!(n % 128, 0);
        assert!(n >= 128 * 192_000);
    }

    #[test]
    fn whole_blocks_are_pushed_or_dropped_and_gaps_are_reported() {
        let meters = Arc::new(MeterBank::new(2));
        let (mut tx, mut rx) = capture_pair(2, 48_000, 1.0, meters.clone());
        let cap_frames = rx.shared.ring_capacity_frames as usize;
        assert_eq!(cap_frames, 48_000);
        let block = vec![0.5f32; 2 * 1000];
        for _ in 0..48 {
            tx.process(&block);
        }
        assert_eq!(rx.shared.pushed_frames.load(Ordering::Relaxed), 48_000);
        assert_eq!(rx.shared.fill(), 1.0);
        // The ring is full: these blocks are dropped whole.
        tx.process(&block);
        tx.process(&block[..2 * 10]);
        let s = &rx.shared;
        assert_eq!(s.pushed_frames.load(Ordering::Relaxed), 48_000);
        assert_eq!(s.dropped_frames.load(Ordering::Relaxed), 1010);
        assert_eq!(s.overflow_events.load(Ordering::Relaxed), 1);
        assert_eq!(s.stream_frames.load(Ordering::Relaxed), 49_010);
        assert_eq!(s.callbacks.load(Ordering::Relaxed), 50);
        assert_eq!(
            rx.gaps.pop().unwrap(),
            Gap {
                at_pushed_frame: 48_000,
                frames: 1000
            }
        );
        assert_eq!(
            rx.gaps.pop().unwrap(),
            Gap {
                at_pushed_frame: 48_000,
                frames: 10
            }
        );
        // Room again: audio flows and a new overflow counts as a new event.
        let chunk = rx.ring.read_chunk(2 * 2000).unwrap();
        chunk.commit_all();
        tx.process(&block);
        assert_eq!(rx.shared.pushed_frames.load(Ordering::Relaxed), 49_000);
        assert!(rx.gaps.pop().is_err());
        assert_eq!(meters.blocks(), 51);
        assert!((meters.peek(1).peak - 0.5).abs() < 1e-6);
    }

    #[test]
    fn gaps_merge_when_the_gap_ring_is_full() {
        let meters = Arc::new(MeterBank::new(1));
        let (mut tx, mut rx) = capture_pair(1, 48_000, 1.0, meters);
        let block = vec![0.0f32; 480];
        for _ in 0..100 {
            tx.process(&block);
        }
        // 400 more blocks do not fit: 256 gap records, the rest merged and pending.
        for _ in 0..400 {
            tx.process(&block);
        }
        let mut reported = 0u64;
        while let Ok(g) = rx.gaps.pop() {
            assert_eq!(g.at_pushed_frame, 48_000);
            reported += g.frames;
        }
        assert_eq!(reported, 256 * 480);
        // Free the ring: the pending gap is delivered before the next audio block.
        let n = rx.ring.slots();
        rx.ring.read_chunk(n).unwrap().commit_all();
        tx.process(&block);
        let g = rx.gaps.pop().unwrap();
        assert_eq!(g.at_pushed_frame, 48_000);
        assert_eq!(g.frames, 144 * 480);
        assert_eq!(rx.shared.pushed_frames.load(Ordering::Relaxed), 48_480);
        assert_eq!(rx.shared.dropped_frames.load(Ordering::Relaxed), 400 * 480);
        assert_eq!(
            rx.shared.stream_frames.load(Ordering::Relaxed),
            501 * 480
        );
    }
}
