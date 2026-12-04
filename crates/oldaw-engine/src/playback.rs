//! The playback half: a reader thread streams the session's files into a ring, the
//! device's output callback plays the ring.
//!
//! Like the capture half it shares nothing with the other half but atomics. The
//! reader thread is the only thread that touches files; the output callback copies
//! from the ring, applies the per-channel mute/solo gain and meters the result.
//!
//! # Continuity
//!
//! The ring carries audio without positions. Whenever the reader starts somewhere
//! new (start, seek, loop wrap, end of the session) it first pushes a [`Segment`]
//! saying "ring frame N is timeline frame T" into a small second ring; the
//! callback counts the frames it consumes and switches its base as it crosses a
//! segment. That is what [`PlaybackShared::playhead`] is computed from.
//!
//! # Flushing
//!
//! To seek or stop, the reader stops pushing, closes the gate and raises the flush
//! generation. The callback, on seeing a new generation, throws away everything in
//! both rings, plays silence and acknowledges. Only then does the reader push
//! audio from the new position, and it opens the gate again once enough audio is
//! buffered. No sample of the old position can be played after the flush.

use crate::backend::OutputCallback;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use oldaw_bwf::BwfReader;
use oldaw_core::meter::MeterBank;
use rtrb::{Consumer, Producer, RingBuffer};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Frames the reader mixes and pushes at a time.
const BLOCK_FRAMES: usize = 8192;
/// Continuity records that can be waiting. A loop of [`MIN_LOOP_DIVISOR`] produces
/// far fewer than this within the read-ahead.
const SEGMENT_CAPACITY: usize = 1024;
/// Read-ahead held in the ring.
const RING_SECS: f64 = 2.0;
/// Upper bound of the ring's memory: 64 MiB of samples.
const RING_MAX_SAMPLES: usize = (64 << 20) / 4;
/// A loop must be at least `sample_rate / MIN_LOOP_DIVISOR` frames long (10 ms).
pub(crate) const MIN_LOOP_DIVISOR: u32 = 100;
const WAIT_BUSY: Duration = Duration::from_millis(2);
const WAIT_IDLE: Duration = Duration::from_millis(50);

/// "Ring frame `ring_frame` is timeline frame `timeline`."
#[derive(Clone, Copy, Debug)]
struct Segment {
    ring_frame: u64,
    timeline: u64,
    /// Nothing follows: when the callback gets here, playback has ended.
    end: bool,
}

/// What the two sides of the playback half and the status readers share.
pub(crate) struct PlaybackShared {
    pub channels: usize,
    pub capacity_frames: usize,
    /// Timeline position of the next frame the device will play.
    pub playhead: AtomicU64,
    /// Blocks the callback had to pad with silence because the ring ran dry.
    pub underruns: AtomicU64,
    pub callbacks: AtomicU64,
    flush_request: AtomicU64,
    flush_ack: AtomicU64,
    /// Closed while the reader is refilling after a flush.
    gate_open: AtomicBool,
    /// The flush generation whose end marker the callback has reached.
    ended_generation: AtomicU64,
    fill_frames: AtomicUsize,
    /// Target gain per output channel, as `f32` bits.
    gains: Box<[AtomicU32]>,
}

impl PlaybackShared {
    /// Fill level of the read-ahead ring, `0.0..=1.0`.
    pub fn fill(&self) -> f32 {
        self.fill_frames.load(Ordering::Relaxed) as f32 / self.capacity_frames.max(1) as f32
    }

    /// Set the gain the callback ramps an output channel to.
    pub fn set_gain(&self, channel: usize, gain: f32) {
        if let Some(slot) = self.gains.get(channel) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
    }

    /// Whether the device has played everything up to the end of the session.
    pub fn ended(&self) -> bool {
        self.ended_generation.load(Ordering::Acquire) == self.flush_request.load(Ordering::Acquire)
    }
}

/// The reader thread's end of the rings.
pub(crate) struct Feeder {
    ring: Producer<f32>,
    segments: Producer<Segment>,
    shared: Arc<PlaybackShared>,
}

/// The callback's end of the rings.
struct Output {
    ring: Consumer<f32>,
    segments: Consumer<Segment>,
    shared: Arc<PlaybackShared>,
    meters: Arc<MeterBank>,
    seen_generation: u64,
    /// Frames consumed since the last flush.
    consumed: u64,
    /// `(ring frame, timeline frame)` of the segment being played.
    base: Option<(u64, u64)>,
    ended: bool,
    /// The gain each channel ended the previous block with.
    gains: Vec<f32>,
}

/// Create the two ends of a playback half for a device with `channels` outputs.
pub(crate) fn playback_pair(
    channels: usize,
    sample_rate: u32,
    meters: Arc<MeterBank>,
) -> (Feeder, OutputCallback, Arc<PlaybackShared>) {
    let channels = channels.max(1);
    let wanted = (sample_rate as f64 * RING_SECS) as usize;
    let capacity_frames = wanted
        .min(RING_MAX_SAMPLES / channels)
        .max(BLOCK_FRAMES * 2);
    let (ring_tx, ring_rx) = RingBuffer::<f32>::new(capacity_frames * channels);
    let (segment_tx, segment_rx) = RingBuffer::<Segment>::new(SEGMENT_CAPACITY);
    let shared = Arc::new(PlaybackShared {
        channels,
        capacity_frames,
        playhead: AtomicU64::new(0),
        underruns: AtomicU64::new(0),
        callbacks: AtomicU64::new(0),
        flush_request: AtomicU64::new(0),
        flush_ack: AtomicU64::new(0),
        gate_open: AtomicBool::new(false),
        ended_generation: AtomicU64::new(u64::MAX),
        fill_frames: AtomicUsize::new(0),
        gains: (0..channels)
            .map(|_| AtomicU32::new(1f32.to_bits()))
            .collect(),
    });
    let mut output = Output {
        ring: ring_rx,
        segments: segment_rx,
        shared: shared.clone(),
        meters,
        seen_generation: 0,
        consumed: 0,
        base: None,
        ended: false,
        gains: vec![1.0; channels],
    };
    let feeder = Feeder {
        ring: ring_tx,
        segments: segment_tx,
        shared: shared.clone(),
    };
    (
        feeder,
        Box::new(move |out: &mut [f32]| output.process(out)),
        shared,
    )
}

impl Output {
    /// The output callback. Real-time safe: bounded copies and atomics only.
    fn process(&mut self, out: &mut [f32]) {
        let channels = self.shared.channels;
        let frames = out.len() / channels;
        self.shared.callbacks.fetch_add(1, Ordering::Relaxed);

        let generation = self.shared.flush_request.load(Ordering::Acquire);
        if generation != self.seen_generation {
            // The reader has stopped pushing: drop what is queued and say so.
            let queued = self.ring.slots();
            if let Ok(chunk) = self.ring.read_chunk(queued) {
                chunk.commit_all();
            }
            while self.segments.pop().is_ok() {}
            self.consumed = 0;
            self.base = None;
            self.ended = false;
            self.seen_generation = generation;
            self.shared.fill_frames.store(0, Ordering::Relaxed);
            self.shared.flush_ack.store(generation, Ordering::Release);
            out.fill(0.0);
            self.finish(out, frames);
            return;
        }
        if !self.shared.gate_open.load(Ordering::Acquire) {
            out.fill(0.0);
            self.finish(out, frames);
            return;
        }

        let take = frames.min(self.ring.slots() / channels);
        let samples = take * channels;
        if take > 0
            && let Ok(chunk) = self.ring.read_chunk(samples)
        {
            let (a, b) = chunk.as_slices();
            out[..a.len()].copy_from_slice(a);
            out[a.len()..samples].copy_from_slice(b);
            chunk.commit_all();
        }
        out[samples..].fill(0.0);
        self.consumed += take as u64;

        while let Ok(segment) = self.segments.peek() {
            if segment.ring_frame > self.consumed {
                break;
            }
            self.base = Some((segment.ring_frame, segment.timeline));
            self.ended = segment.end;
            let _ = self.segments.pop();
        }
        if let Some((ring_frame, timeline)) = self.base {
            if self.ended {
                self.shared.playhead.store(timeline, Ordering::Release);
                self.shared
                    .ended_generation
                    .store(self.seen_generation, Ordering::Release);
            } else {
                self.shared
                    .playhead
                    .store(timeline + (self.consumed - ring_frame), Ordering::Release);
                if take < frames {
                    self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        self.shared
            .fill_frames
            .store(self.ring.slots() / channels, Ordering::Relaxed);
        self.finish(out, frames);
    }

    /// Apply the channel gains (ramped across the block when they change) and
    /// meter what goes to the device.
    fn finish(&mut self, out: &mut [f32], frames: usize) {
        let channels = self.shared.channels;
        for (channel, current) in self.gains.iter_mut().enumerate() {
            let target = f32::from_bits(self.shared.gains[channel].load(Ordering::Relaxed));
            let samples = out.iter_mut().skip(channel).step_by(channels);
            if *current != target {
                let step = (target - *current) / frames.max(1) as f32;
                let mut gain = *current;
                for s in samples {
                    gain += step;
                    *s *= gain;
                }
                *current = target;
            } else if target != 1.0 {
                for s in samples {
                    *s *= target;
                }
            }
            self.meters
                .report_interleaved(channel, out, channel, channels);
        }
        self.meters.end_block();
    }
}

// ----------------------------------------------------------------------
// Reader thread
// ----------------------------------------------------------------------

/// One file on the timeline, routed to one output channel.
#[derive(Clone, Debug)]
pub(crate) struct ClipSource {
    pub path: PathBuf,
    pub start: u64,
    pub frames: u64,
    pub channel: usize,
}

pub(crate) enum ReaderCmd {
    /// Flush, then play from `position`.
    Play {
        position: u64,
        clips: Vec<ClipSource>,
        loop_range: Option<(u64, u64)>,
        token: u64,
    },
    /// Flush, then continue from `position` (ignored when not playing).
    Seek {
        position: u64,
        token: u64,
    },
    /// Flush and go idle.
    Stop {
        token: u64,
    },
    SetLoop {
        range: Option<(u64, u64)>,
        token: u64,
    },
    /// The routing changed: use these clips from the read position on.
    SetClips(Vec<ClipSource>),
    Shutdown,
}

pub(crate) enum ReaderEvent {
    /// The command with this token has taken effect.
    Done { token: u64 },
    /// A file could not be played; its clip is silent from here on.
    ReadError { path: PathBuf, message: String },
}

pub(crate) struct ReaderHandle {
    pub tx: Sender<ReaderCmd>,
    pub events: Receiver<ReaderEvent>,
    pub join: JoinHandle<()>,
}

/// Start the reader thread of a playback half.
pub(crate) fn spawn_reader(feeder: Feeder) -> std::io::Result<ReaderHandle> {
    let (tx, rx) = unbounded();
    let (event_tx, events) = unbounded();
    let join = std::thread::Builder::new()
        .name("oldaw-reader".into())
        .spawn(move || Reader::new(feeder, rx, event_tx).run())?;
    Ok(ReaderHandle { tx, events, join })
}

struct Clip {
    source: ClipSource,
    reader: Option<BwfReader>,
    failed: bool,
}

enum AfterFlush {
    Start(u64),
    Stop,
}

struct Reader {
    feeder: Feeder,
    rx: Receiver<ReaderCmd>,
    events: Sender<ReaderEvent>,
    clips: Vec<Clip>,
    /// One past the last frame of the last clip.
    end: u64,
    loop_range: Option<(u64, u64)>,
    playing: bool,
    /// Next timeline frame to read.
    position: u64,
    /// Frames pushed since the last flush.
    pushed: u64,
    /// A continuity record that must go out before more audio does.
    pending_segment: Option<Segment>,
    at_end: bool,
    prefilling: bool,
    /// A flush the callback has not acknowledged yet.
    awaiting: Option<(u64, u64, AfterFlush)>,
    block: Vec<f32>,
    mono: Vec<f32>,
}

impl Reader {
    fn new(feeder: Feeder, rx: Receiver<ReaderCmd>, events: Sender<ReaderEvent>) -> Self {
        let channels = feeder.shared.channels;
        Reader {
            feeder,
            rx,
            events,
            clips: Vec::new(),
            end: 0,
            loop_range: None,
            playing: false,
            position: 0,
            pushed: 0,
            pending_segment: None,
            at_end: false,
            prefilling: false,
            awaiting: None,
            block: vec![0.0; BLOCK_FRAMES * channels],
            mono: vec![0.0; BLOCK_FRAMES],
        }
    }

    fn run(mut self) {
        loop {
            let command = if self.has_work() {
                self.rx.try_recv().ok()
            } else {
                let wait = if self.playing || self.awaiting.is_some() {
                    WAIT_BUSY
                } else {
                    WAIT_IDLE
                };
                match self.rx.recv_timeout(wait) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            match command {
                Some(ReaderCmd::Shutdown) => return,
                Some(command) => self.command(command),
                None => {}
            }
            if let Some((generation, _, _)) = &self.awaiting {
                if self.feeder.shared.flush_ack.load(Ordering::Acquire) != *generation {
                    continue;
                }
                self.flushed();
            }
            if self.playing {
                self.pump();
            }
        }
    }

    /// Whether a block can be pushed right now.
    fn has_work(&self) -> bool {
        let shared = &self.feeder.shared;
        self.playing
            && self.awaiting.is_none()
            && !self.at_end
            && self.feeder.ring.slots() / shared.channels >= self.min_write()
            && !self.feeder.segments.is_full()
    }

    /// Do not bother the ring for less than this many frames.
    fn min_write(&self) -> usize {
        BLOCK_FRAMES.min(self.feeder.shared.capacity_frames / 4)
    }

    fn done(&self, token: u64) {
        let _ = self.events.send(ReaderEvent::Done { token });
    }

    fn command(&mut self, command: ReaderCmd) {
        match command {
            ReaderCmd::Play {
                position,
                clips,
                loop_range,
                token,
            } => {
                self.set_clips(clips);
                self.loop_range = loop_range;
                self.flush(token, AfterFlush::Start(position));
            }
            ReaderCmd::Seek { position, token } => {
                if self.playing || matches!(self.awaiting, Some((_, _, AfterFlush::Start(_)))) {
                    self.flush(token, AfterFlush::Start(position));
                } else {
                    self.done(token);
                }
            }
            ReaderCmd::Stop { token } => self.flush(token, AfterFlush::Stop),
            ReaderCmd::SetLoop { range, token } => {
                let old = std::mem::replace(&mut self.loop_range, range);
                if !self.playing || old == range {
                    self.done(token);
                    return;
                }
                // Audio that is already buffered was read under the old setting.
                // It is still right when there was no loop before and the reader
                // has not passed the new loop's end; otherwise re-read from the
                // playhead.
                let playhead = self.feeder.shared.playhead.load(Ordering::Acquire);
                let inside = range.is_some_and(|(a, b)| playhead >= a && playhead < b);
                let passed = range.is_some_and(|(_, b)| self.position > b) || self.at_end;
                if old.is_some() || (inside && passed) {
                    self.flush(token, AfterFlush::Start(playhead));
                } else {
                    self.done(token);
                }
            }
            ReaderCmd::SetClips(clips) => self.set_clips(clips),
            ReaderCmd::Shutdown => {}
        }
    }

    fn set_clips(&mut self, clips: Vec<ClipSource>) {
        self.end = clips.iter().map(|c| c.start + c.frames).max().unwrap_or(0);
        self.clips = clips
            .into_iter()
            .map(|source| Clip {
                source,
                reader: None,
                failed: false,
            })
            .collect();
    }

    /// Stop pushing and ask the callback to drop what is queued.
    fn flush(&mut self, token: u64, after: AfterFlush) {
        if let Some((_, superseded, _)) = self.awaiting.take() {
            self.done(superseded);
        }
        let shared = &self.feeder.shared;
        shared.gate_open.store(false, Ordering::Release);
        let generation = shared.flush_request.load(Ordering::Acquire) + 1;
        shared.flush_request.store(generation, Ordering::Release);
        self.playing = false;
        self.awaiting = Some((generation, token, after));
    }

    /// The callback has acknowledged the flush: both rings are empty.
    fn flushed(&mut self) {
        let Some((_, token, after)) = self.awaiting.take() else {
            return;
        };
        self.pushed = 0;
        self.at_end = false;
        match after {
            AfterFlush::Start(position) => {
                self.position = position;
                self.pending_segment = Some(Segment {
                    ring_frame: 0,
                    timeline: position,
                    end: false,
                });
                self.feeder
                    .shared
                    .playhead
                    .store(position, Ordering::Release);
                self.prefilling = true;
                self.playing = true;
            }
            AfterFlush::Stop => {
                self.pending_segment = None;
                for clip in &mut self.clips {
                    clip.reader = None;
                }
            }
        }
        self.done(token);
    }

    fn open_gate(&mut self) {
        self.prefilling = false;
        self.feeder.shared.gate_open.store(true, Ordering::Release);
    }

    /// Mix and push at most one block.
    fn pump(&mut self) {
        if self.at_end {
            return;
        }
        if let Some(segment) = self.pending_segment {
            if self.feeder.segments.push(segment).is_err() {
                return;
            }
            self.pending_segment = None;
        }
        let channels = self.feeder.shared.channels;
        let capacity = self.feeder.shared.capacity_frames;
        let free = self.feeder.ring.slots() / channels;
        if self.prefilling && (capacity - free >= capacity / 2 || self.feeder.segments.is_full()) {
            self.open_gate();
        }
        if free < self.min_write() {
            return;
        }
        // How far the read position may run before something happens.
        let mut limit = None;
        if let Some((a, b)) = self.loop_range {
            if self.position == b {
                self.position = a;
                self.pending_segment = Some(Segment {
                    ring_frame: self.pushed,
                    timeline: a,
                    end: false,
                });
                return;
            }
            if self.position < b {
                limit = Some(b - self.position);
            }
        }
        let limit = match limit {
            Some(limit) => limit,
            None if self.position >= self.end => {
                let end = Segment {
                    ring_frame: self.pushed,
                    timeline: self.position,
                    end: true,
                };
                if self.feeder.segments.push(end).is_ok() {
                    self.at_end = true;
                    self.open_gate();
                }
                return;
            }
            None => self.end - self.position,
        };
        let frames = BLOCK_FRAMES
            .min(free)
            .min(limit.min(usize::MAX as u64) as usize);
        self.mix(frames);
        let samples = frames * channels;
        if let Ok(chunk) = self.feeder.ring.write_chunk_uninit(samples) {
            chunk.fill_from_iter(self.block[..samples].iter().copied());
        }
        self.pushed += frames as u64;
        self.position += frames as u64;
    }

    /// Fill `block[..frames]` with the mix of every clip under the read position.
    fn mix(&mut self, frames: usize) {
        let channels = self.feeder.shared.channels;
        let from = self.position;
        let to = from + frames as u64;
        let block = &mut self.block[..frames * channels];
        block.fill(0.0);
        for clip in &mut self.clips {
            let start = clip.source.start;
            let end = start + clip.source.frames;
            if start >= to || end <= from {
                // Left behind (or not reached yet): do not hold its file open.
                clip.reader = None;
                continue;
            }
            if clip.failed || clip.source.channel >= channels {
                continue;
            }
            let first = from.max(start);
            let count = (to.min(end) - first) as usize;
            let result = match &mut clip.reader {
                Some(reader) => Ok(reader),
                slot => BwfReader::open(&clip.source.path)
                    .map_err(|e| e.to_string())
                    .and_then(|reader| {
                        if reader.spec().channels == 1 {
                            Ok(slot.insert(reader))
                        } else {
                            Err("the file is not mono".to_string())
                        }
                    }),
            }
            .and_then(|reader| {
                reader
                    .read_f32(first - start, &mut self.mono[..count])
                    .map_err(|e| e.to_string())
            });
            match result {
                Ok(got) => {
                    let offset = (first - from) as usize;
                    let target = block
                        .iter_mut()
                        .skip(offset * channels + clip.source.channel)
                        .step_by(channels);
                    for (out, sample) in target.zip(&self.mono[..got]) {
                        *out += *sample;
                    }
                }
                Err(message) => {
                    clip.failed = true;
                    clip.reader = None;
                    let _ = self.events.send(ReaderEvent::ReadError {
                        path: clip.source.path.clone(),
                        message,
                    });
                }
            }
        }
    }
}

/// Test access to a playback half without a device or a reader thread.
pub(crate) mod rig {
    use super::*;

    /// Push `frames` frames of a constant into the ring, starting a segment at
    /// timeline 0 on the first call, and open the gate. Returns the frames pushed.
    pub(crate) fn feed(feeder: &mut Feeder, frames: usize, value: f32, first: bool) -> usize {
        let channels = feeder.shared.channels;
        if first {
            let _ = feeder.segments.push(Segment {
                ring_frame: 0,
                timeline: 0,
                end: false,
            });
        }
        let frames = frames.min(feeder.ring.slots() / channels);
        if let Ok(chunk) = feeder.ring.write_chunk_uninit(frames * channels) {
            chunk.fill_from_iter(std::iter::repeat_n(value, frames * channels));
        }
        feeder.shared.gate_open.store(true, Ordering::Release);
        frames
    }

    /// Request a flush the way the reader does.
    pub(crate) fn flush(feeder: &Feeder) {
        let shared = &feeder.shared;
        shared.gate_open.store(false, Ordering::Release);
        shared.flush_request.fetch_add(1, Ordering::AcqRel);
    }
}
