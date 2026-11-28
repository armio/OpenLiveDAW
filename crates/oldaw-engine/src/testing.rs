//! Hooks for this crate's own integration tests. Not part of the public API.

use crate::capture::{CaptureConsumer, capture_pair};
use crate::writer::{Piece, Source};
use oldaw_core::meter::MeterBank;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The engine's real input callback with the writer end in the caller's hands, so a
/// test can run the callback on its own thread (for example under a counting
/// allocator) and decide when the ring is drained.
pub struct CaptureRig {
    /// Exactly the closure the engine hands to a backend.
    pub callback: crate::backend::InputCallback,
    pub meters: Arc<MeterBank>,
    source: Source,
}

/// Counters of a [`CaptureRig`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureStats {
    pub stream_frames: u64,
    pub pushed_frames: u64,
    pub dropped_frames: u64,
    pub overflow_events: u64,
    pub callbacks: u64,
}

impl CaptureRig {
    pub fn new(channels: usize, sample_rate: u32, ring_secs: f32) -> Self {
        let meters = Arc::new(MeterBank::new(channels));
        let (producer, consumer): (_, CaptureConsumer) =
            capture_pair(channels, sample_rate, ring_secs, meters.clone());
        CaptureRig {
            callback: producer.into_callback(),
            meters,
            source: Source::new(consumer),
        }
    }

    /// Ring capacity in frames.
    pub fn capacity_frames(&self) -> u64 {
        self.source_shared().ring_capacity_frames
    }

    fn source_shared(&self) -> &crate::capture::CaptureShared {
        self.source.shared()
    }

    pub fn stats(&self) -> CaptureStats {
        let s = self.source_shared();
        CaptureStats {
            stream_frames: s.stream_frames.load(Ordering::Relaxed),
            pushed_frames: s.pushed_frames.load(Ordering::Relaxed),
            dropped_frames: s.dropped_frames.load(Ordering::Relaxed),
            overflow_events: s.overflow_events.load(Ordering::Relaxed),
            callbacks: s.callbacks.load(Ordering::Relaxed),
        }
    }

    /// Empty the ring as the writer thread would. Returns `(audio frames, silent
    /// frames)` taken out.
    pub fn drain(&mut self) -> (u64, u64) {
        let mut audio = 0u64;
        let mut silent = 0u64;
        let channels = self.source_shared().channels;
        loop {
            let before = self.source.position();
            self.source
                .pull(u64::MAX, usize::MAX, |_, piece| match piece {
                    Piece::Audio(a) => audio += (a.len() / channels) as u64,
                    Piece::Silence(n) => silent += n,
                });
            if self.source.position() == before {
                return (audio, silent);
            }
        }
    }
}

/// The engine's real output callback with the reader end in the caller's hands
/// (see [`CaptureRig`]).
pub struct PlaybackRig {
    /// Exactly the closure the engine hands to a backend.
    pub callback: crate::backend::OutputCallback,
    pub meters: Arc<MeterBank>,
    feeder: crate::playback::Feeder,
    shared: Arc<crate::playback::PlaybackShared>,
    started: bool,
}

impl PlaybackRig {
    pub fn new(channels: usize, sample_rate: u32) -> Self {
        let meters = Arc::new(MeterBank::new(channels));
        let (feeder, callback, shared) =
            crate::playback::playback_pair(channels, sample_rate, meters.clone());
        PlaybackRig {
            callback,
            meters,
            feeder,
            shared,
            started: false,
        }
    }

    /// Queue up to `frames` frames of a constant, as the reader thread would queue
    /// audio. Returns the number of frames that fitted.
    pub fn feed(&mut self, frames: usize, value: f32) -> usize {
        let first = !std::mem::replace(&mut self.started, true);
        crate::playback::rig::feed(&mut self.feeder, frames, value, first)
    }

    /// Request a flush, as a seek or a stop does.
    pub fn flush(&mut self) {
        crate::playback::rig::flush(&self.feeder);
        self.started = false;
    }

    pub fn set_gain(&self, channel: usize, gain: f32) {
        self.shared.set_gain(channel, gain);
    }

    /// Timeline position of the next frame to be played.
    pub fn playhead(&self) -> u64 {
        self.shared.playhead.load(Ordering::Acquire)
    }

    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    pub fn capacity_frames(&self) -> usize {
        self.shared.capacity_frames
    }
}
