//! The writer thread: drains the capture ring, keeps the pre-record buffer while
//! idle and writes the files of the take while recording.
//!
//! It owns every [`BwfWriter`] of the take. Nothing here ever waits for `fsync`
//! except when a take is closed: periodic syncing is the sync thread's job, so a
//! slow drive cannot stop this thread from emptying the ring.

use crate::capture::{CaptureConsumer, CaptureShared, Gap};
use crate::engine::Durability;
use crate::prerecord::PreRecord;
use crate::sync::{self, SyncJob};
use chrono::{DateTime, Utc};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use oldaw_bwf::ixml::{IxmlInfo, IxmlTrack};
use oldaw_bwf::{BextInfo, BwfError, BwfWriter, SyncMode, WavSpec, WriterOptions};
use oldaw_core::peaks::{DEFAULT_FRAMES_PER_PEAK, PeakWriter};
use oldaw_core::{SampleRate, TakeId, TrackId};
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Largest piece of audio moved out of the ring at once, in frames.
pub(crate) const CHUNK_FRAMES: usize = 16_384;
/// Frames moved per loop iteration before commands are looked at again.
const PULL_BUDGET_FRAMES: usize = 8 * CHUNK_FRAMES;
/// A track's buffer is written when it holds this much...
const FLUSH_BYTES: usize = 64 * 1024;
/// ...or when its oldest byte has waited this long.
const FLUSH_INTERVAL: Duration = Duration::from_millis(500);
/// How often the loop runs when the ring is not busy.
const LOOP_INTERVAL: Duration = Duration::from_millis(20);
/// Files finalized between two visits to the ring when a take is closed.
const FINALIZE_BATCH: usize = 16;
/// Idle dropouts remembered for the take that may start over them.
const MAX_IDLE_GAPS: usize = 64;

const ORIGINATOR: &str = "OpenLiveDAW";

/// Silence for the peak files when dropped blocks are replaced.
static SILENT_FRAMES: [f32; CHUNK_FRAMES] = [0.0; CHUNK_FRAMES];

/// One file of a take to be recorded.
#[derive(Clone, Debug)]
pub(crate) struct TrackSpec {
    pub track: TrackId,
    pub name: String,
    /// One-based display position of the track.
    pub number: u32,
    /// Zero-based device input channel.
    pub channel: usize,
    /// Absolute path of the file to create.
    pub path: PathBuf,
    /// Absolute path of the waveform peak file written next to it, if any. Peak
    /// files are a cache: failing to write one never affects the audio file.
    pub peak_path: Option<PathBuf>,
}

/// Everything the writer needs to start a take.
#[derive(Clone, Debug)]
pub(crate) struct TakeSpec {
    pub take: TakeId,
    pub number: u32,
    pub family_uid: Uuid,
    pub project: String,
    pub sample_rate: SampleRate,
    pub format: oldaw_bwf::SampleFormat,
    pub timecode_rate: (u32, u32),
    pub drop_frame: bool,
    pub tracks: Vec<TrackSpec>,
}

pub(crate) enum WriterCmd {
    Start(Box<TakeSpec>),
    /// Close the take. Audio is taken up to this stream position; what follows stays
    /// for the pre-record buffer.
    Stop {
        at_stream_frame: u64,
    },
    SetPreRecordSecs(u32),
    /// Close the take if any and exit.
    Shutdown,
    /// Test hook: stop serving the ring, as a blocked disk write would, until the
    /// audio thread has dropped `dropped_total` frames in all (or `limit` has
    /// passed, so that a device that stopped delivering cannot hang the writer).
    /// Ending on the loss itself, not on a clock, makes the overflow certain
    /// however fast the device runs.
    PauseUntilDropped {
        dropped_total: u64,
        limit: Duration,
    },
    /// Test hook: exit without finalizing anything, as a crash would.
    Abort,
}

/// Why a take ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinishCause {
    Requested,
    DiskFull,
    AllTracksFailed,
}

#[derive(Debug)]
pub(crate) enum WriterEvent {
    Started {
        take: TakeId,
        started_utc: DateTime<Utc>,
        utc_offset_secs: i32,
        time_of_day_frames: u64,
        /// Frames taken from the pre-record buffer.
        preroll_frames: u64,
        /// Stream position of the take's first sample.
        first_stream_frame: u64,
        /// Tracks whose file could not be created.
        failed: Vec<(TrackId, String)>,
    },
    StartFailed {
        take: TakeId,
        reason: String,
        disk_full: bool,
    },
    /// Audio up to `frames` is on stable storage.
    Durable {
        take: TakeId,
        frames: u64,
    },
    /// `frames` frames at take offset `at` (or stream position `at` when idle) were
    /// lost to a ring overflow and replaced by silence.
    Dropout {
        take: Option<TakeId>,
        at: u64,
        frames: u64,
    },
    /// One file stopped at `frames` frames; the other tracks carry on.
    TrackFailed {
        take: TakeId,
        track: TrackId,
        frames: u64,
        reason: String,
    },
    SyncFailed {
        take: TakeId,
        reason: String,
    },
    Finished {
        take: TakeId,
        frames: u64,
        per_track_frames: Vec<(TrackId, u64)>,
        dropouts: u64,
        cause: FinishCause,
    },
    /// Answer to `Stop` when no take is being written.
    NotRecording,
    Exited,
}

pub(crate) struct WriterConfig {
    pub pre_record_secs: u32,
    pub checkpoint_secs: u32,
    pub durability: Durability,
}

pub(crate) struct WriterHandle {
    pub tx: Sender<WriterCmd>,
    pub events: Receiver<WriterEvent>,
    pub join: JoinHandle<()>,
}

/// Start the writer thread (and its sync thread) for one capture half.
pub(crate) fn spawn(
    consumer: CaptureConsumer,
    config: WriterConfig,
) -> std::io::Result<WriterHandle> {
    let (tx, cmd_rx) = crossbeam_channel::unbounded();
    let (evt_tx, events) = crossbeam_channel::unbounded();
    let mode = match config.durability {
        Durability::Fast => SyncMode::None,
        Durability::Balanced => SyncMode::Barrier,
        Durability::Paranoid => SyncMode::Full,
    };
    let (sync_tx, sync_join) = sync::spawn(mode, evt_tx.clone())?;
    let shared = consumer.shared.clone();
    let channels = shared.channels;
    let sample_rate = shared.sample_rate;
    let writer = Writer {
        cmd_rx,
        sync_tx,
        sync_join: Some(sync_join),
        open_sync_handles: config.durability != Durability::Fast,
        checkpoint_secs: config.checkpoint_secs.max(1),
        source: Source::new(consumer),
        sink: Sink {
            channels,
            prerecord: PreRecord::new(channels, sample_rate, config.pre_record_secs),
            take: None,
            scratch: Vec::with_capacity(CHUNK_FRAMES),
            events: evt_tx,
            idle_gaps: VecDeque::with_capacity(MAX_IDLE_GAPS),
        },
        shared,
        pre_record_secs: config.pre_record_secs,
        busy: false,
    };
    let join = std::thread::Builder::new()
        .name("oldaw-writer".into())
        .spawn(move || writer.run())?;
    Ok(WriterHandle { tx, events, join })
}

// ---------------------------------------------------------------------------
// Source: the ring and its gaps, in stream order
// ---------------------------------------------------------------------------

/// A piece of the input stream, in order.
pub(crate) enum Piece<'a> {
    /// Whole frames of interleaved audio.
    Audio(&'a [f32]),
    /// This many frames were dropped by the audio thread.
    Silence(u64),
}

/// Reads the capture ring and weaves the gap records into it, so that the consumer
/// sees every frame of the stream exactly once, as audio or as silence.
pub(crate) struct Source {
    capture: CaptureConsumer,
    channels: usize,
    queued: VecDeque<Gap>,
    /// Frames taken out of the ring.
    consumed_pushed: u64,
    /// Frames of silence handed out for gaps.
    gap_frames: u64,
    carry: Vec<f32>,
}

impl Source {
    pub fn new(capture: CaptureConsumer) -> Self {
        let channels = capture.shared.channels;
        Source {
            capture,
            channels,
            queued: VecDeque::with_capacity(crate::capture::GAP_RING_CAPACITY * 2),
            consumed_pushed: 0,
            gap_frames: 0,
            carry: Vec::new(),
        }
    }

    /// Stream position of the next frame: equals the audio thread's `stream_frames`
    /// numbering, because dropped frames are counted through their gaps.
    pub fn position(&self) -> u64 {
        self.consumed_pushed + self.gap_frames
    }

    pub fn shared(&self) -> &CaptureShared {
        &self.capture.shared
    }

    /// Hand out what is available, in order, up to stream position `limit` and at
    /// most `budget` frames of audio. Returns the frames of audio handed out.
    pub fn pull(
        &mut self,
        limit: u64,
        budget: usize,
        mut sink: impl FnMut(u64, Piece<'_>),
    ) -> usize {
        let ch = self.channels;
        // Order matters: look at the audio first, then at the gap records. The audio
        // thread reports a gap before it pushes any audio that follows it, so every
        // gap inside the audio counted here is visible below.
        let mut avail = self.capture.ring.slots() / ch;
        while let Ok(gap) = self.capture.gaps.pop() {
            match self.queued.back_mut() {
                Some(last) if last.at_pushed_frame == gap.at_pushed_frame => {
                    last.frames += gap.frames
                }
                _ => self.queued.push_back(gap),
            }
        }
        let mut done = 0usize;
        loop {
            let pos = self.position();
            if pos >= limit {
                break;
            }
            if let Some(gap) = self.queued.front_mut()
                && gap.at_pushed_frame <= self.consumed_pushed
            {
                let n = gap.frames.min(limit - pos);
                gap.frames -= n;
                if gap.frames == 0 {
                    self.queued.pop_front();
                }
                self.gap_frames += n;
                sink(pos, Piece::Silence(n));
                continue;
            }
            if avail == 0 || done >= budget {
                break;
            }
            let mut n = (avail.min(CHUNK_FRAMES).min(budget - done) as u64).min(limit - pos);
            if let Some(gap) = self.queued.front() {
                n = n.min(gap.at_pushed_frame - self.consumed_pushed);
            }
            let n = n as usize;
            let Ok(chunk) = self.capture.ring.read_chunk(n * ch) else {
                break;
            };
            let (a, b) = chunk.as_slices();
            if a.len().is_multiple_of(ch) {
                if !a.is_empty() {
                    sink(pos, Piece::Audio(a));
                }
                if !b.is_empty() {
                    sink(pos + (a.len() / ch) as u64, Piece::Audio(b));
                }
            } else {
                // The ring wrapped in the middle of a frame (cannot happen while its
                // capacity is a whole number of frames; handled all the same).
                self.carry.clear();
                self.carry.extend_from_slice(a);
                self.carry.extend_from_slice(b);
                sink(pos, Piece::Audio(&self.carry));
            }
            chunk.commit_all();
            self.consumed_pushed += n as u64;
            self.capture
                .shared
                .consumed_pushed_frames
                .store(self.consumed_pushed, Ordering::Release);
            avail -= n;
            done += n;
        }
        done
    }
}

// ---------------------------------------------------------------------------
// The take being written
// ---------------------------------------------------------------------------

/// Append one channel of an interleaved block to `out` in the file's encoding.
pub(crate) fn encode_channel(
    format: oldaw_bwf::SampleFormat,
    interleaved: &[f32],
    channels: usize,
    channel: usize,
    scratch: &mut Vec<f32>,
    out: &mut Vec<u8>,
) {
    scratch.clear();
    if channel < channels {
        scratch.extend(interleaved.iter().skip(channel).step_by(channels));
    } else {
        // A track pointing past the device's channels records silence.
        scratch.resize(interleaved.len() / channels.max(1), 0.0);
    }
    oldaw_bwf::encode_from_f32(format, scratch, out);
}

/// Feed the peak file of a track with the samples just encoded into `encoded`.
///
/// The peaks are computed from the samples as the file stores them (quantized and
/// clipped by the encoding), not from the device's floats: that way a peak file
/// rebuilt from the audio later is identical to the one written while recording.
/// `samples` holds the device's floats on entry and is used as scratch.
fn feed_peaks(
    peaks: &mut PeakWriter,
    format: oldaw_bwf::SampleFormat,
    encoded: &[u8],
    samples: &mut [f32],
) {
    if format != oldaw_bwf::SampleFormat::Float32 {
        oldaw_bwf::decode_to_f32(format, encoded, samples);
    }
    peaks.write(samples);
}

/// Create the peak file of one track. `Err` carries the text for the log.
fn create_peak_writer(path: &std::path::Path, sample_rate: u32) -> Result<PeakWriter, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    PeakWriter::create(path, sample_rate, DEFAULT_FRAMES_PER_PEAK)
        .map_err(|e| format!("{}: {e}", path.display()))
}

struct TrackFile {
    track: TrackId,
    channel: usize,
    writer: Option<BwfWriter>,
    /// The waveform cache of this file; `None` when it could not be written.
    peaks: Option<PeakWriter>,
    peak_path: Option<PathBuf>,
    pending: Vec<u8>,
    pending_since: Option<Instant>,
    /// Set once the file is closed.
    final_frames: Option<u64>,
}

struct ActiveTake {
    id: TakeId,
    format: oldaw_bwf::SampleFormat,
    sample_rate: u32,
    /// Frames accepted into the take (audio and silence).
    frames: u64,
    tracks: Vec<TrackFile>,
    checkpoint_frames: u64,
    checkpoint_at: Instant,
    checkpoint_every: u64,
    dropouts: u64,
    /// A dropout still open for merging: `(at, end)` in take frames.
    open_dropout: Option<(u64, u64)>,
    disk_full: bool,
    /// A peak file problem was already logged for this take.
    peak_error_logged: bool,
}

impl ActiveTake {
    /// Give up on the peak file of a track: it is a cache and is rebuilt from the
    /// audio later. Logged once per take, never reported as a recording problem.
    fn drop_peaks(&mut self, index: usize, error: &dyn std::fmt::Display) {
        let t = &mut self.tracks[index];
        if t.peaks.take().is_none() {
            return;
        }
        if let Some(path) = &t.peak_path {
            // A partial file would be mistaken for a short take: remove it.
            let _ = std::fs::remove_file(path);
        }
        if !self.peak_error_logged {
            self.peak_error_logged = true;
            log::warn!(
                "waveform peaks are not being written for take {:?} ({error}); the audio is \
                 not affected and the peaks are rebuilt later",
                self.id
            );
        }
    }

    fn live_tracks(&self) -> usize {
        self.tracks.iter().filter(|t| t.writer.is_some()).count()
    }

    /// Whether the take cannot go on (disk full, or no file left to write).
    fn ended(&self) -> bool {
        self.disk_full || self.live_tracks() == 0
    }

    /// Close a file after an error and report it. Returns nothing: the take learns
    /// about a full disk through `disk_full`.
    fn fail_track(&mut self, index: usize, error: &BwfError, events: &Sender<WriterEvent>) {
        let quiet = self.disk_full;
        let t = &mut self.tracks[index];
        t.pending.clear();
        t.pending_since = None;
        // The peaks already cover audio that never reached the file: discard them,
        // they are rebuilt from the file after the take.
        if t.peaks.take().is_some()
            && let Some(path) = &t.peak_path
        {
            let _ = std::fs::remove_file(path);
        }
        let mut frames = 0;
        if let Some(w) = t.writer.take() {
            let checkpointed = w.checkpointed_frames();
            frames = w.finalize(SyncMode::Full).unwrap_or(checkpointed);
        }
        t.final_frames = Some(frames);
        if error.is_disk_full() {
            // Reported once for the whole take, not once per track.
            self.disk_full = true;
        } else if !quiet {
            let _ = events.send(WriterEvent::TrackFailed {
                take: self.id,
                track: t.track,
                frames,
                reason: error.to_string(),
            });
        }
    }

    fn flush_track(&mut self, index: usize, events: &Sender<WriterEvent>) {
        let t = &mut self.tracks[index];
        let Some(w) = t.writer.as_mut() else {
            return;
        };
        if t.pending.is_empty() {
            return;
        }
        match w.write_bytes(&t.pending) {
            Ok(()) => {
                t.pending.clear();
                t.pending_since = None;
                // Let the waveform grow with the file (no sync: it is a cache).
                if let Some(Err(e)) = t.peaks.as_mut().map(PeakWriter::flush) {
                    self.drop_peaks(index, &e);
                }
            }
            Err(e) => self.fail_track(index, &e, events),
        }
    }

    fn flush_all(&mut self, events: &Sender<WriterEvent>) {
        for i in 0..self.tracks.len() {
            self.flush_track(i, events);
        }
    }

    /// Write the buffers whose oldest byte has waited long enough.
    fn flush_stale(&mut self, now: Instant, events: &Sender<WriterEvent>) {
        for i in 0..self.tracks.len() {
            if self.tracks[i]
                .pending_since
                .is_some_and(|t| now.duration_since(t) >= FLUSH_INTERVAL)
            {
                self.flush_track(i, events);
            }
        }
    }

    /// De-interleave a block into the per-track buffers and write the full ones.
    fn feed(
        &mut self,
        interleaved: &[f32],
        channels: usize,
        scratch: &mut Vec<f32>,
        events: &Sender<WriterEvent>,
    ) {
        let now = Instant::now();
        for i in 0..self.tracks.len() {
            let t = &mut self.tracks[i];
            if t.writer.is_none() {
                continue;
            }
            let before = t.pending.len();
            encode_channel(
                self.format,
                interleaved,
                channels,
                t.channel,
                scratch,
                &mut t.pending,
            );
            if let Some(peaks) = t.peaks.as_mut() {
                feed_peaks(peaks, self.format, &t.pending[before..], scratch);
            }
            t.pending_since.get_or_insert(now);
            if t.pending.len() >= FLUSH_BYTES {
                self.flush_track(i, events);
            }
        }
        self.frames += (interleaved.len() / channels) as u64;
    }

    /// Append `frames` frames of silence to every file.
    fn feed_silence(&mut self, frames: u64, events: &Sender<WriterEvent>) {
        let bytes_per_frame = self.format.bytes();
        let now = Instant::now();
        let mut left = frames;
        while left > 0 {
            let n = left.min(CHUNK_FRAMES as u64) as usize;
            for i in 0..self.tracks.len() {
                let t = &mut self.tracks[i];
                if t.writer.is_none() {
                    continue;
                }
                // All-zero bytes are silence in every supported encoding.
                let len = t.pending.len() + n * bytes_per_frame;
                t.pending.resize(len, 0);
                if let Some(peaks) = t.peaks.as_mut() {
                    peaks.write(&SILENT_FRAMES[..n]);
                }
                t.pending_since.get_or_insert(now);
                if t.pending.len() >= FLUSH_BYTES {
                    self.flush_track(i, events);
                }
            }
            left -= n as u64;
        }
        self.frames += frames;
    }

    /// Record a dropout of `frames` frames at take offset `at`. Dropouts closer
    /// together than half a second are reported as one affected span, which keeps a
    /// struggling disk from flooding the session journal.
    fn note_gap(&mut self, at: u64, frames: u64, events: &Sender<WriterEvent>) {
        let window = self.sample_rate as u64 / 2;
        match &mut self.open_dropout {
            Some((_, end)) if at <= *end + window => *end = (*end).max(at + frames),
            _ => {
                self.close_dropout(events);
                self.open_dropout = Some((at, at + frames));
            }
        }
    }

    fn close_dropout(&mut self, events: &Sender<WriterEvent>) {
        if let Some((at, end)) = self.open_dropout.take() {
            self.dropouts += 1;
            let _ = events.send(WriterEvent::Dropout {
                take: Some(self.id),
                at,
                frames: end - at,
            });
        }
    }

    fn close_settled_dropout(&mut self, events: &Sender<WriterEvent>) {
        let window = self.sample_rate as u64 / 2;
        if self
            .open_dropout
            .is_some_and(|(_, end)| self.frames > end + window)
        {
            self.close_dropout(events);
        }
    }

    fn checkpoint_due(&self, now: Instant, checkpoint_secs: u32) -> bool {
        let new = self.frames - self.checkpoint_frames;
        new >= self.checkpoint_every
            || (new > 0
                && now.duration_since(self.checkpoint_at)
                    >= Duration::from_secs(checkpoint_secs as u64))
    }

    /// Write everything buffered and make every header cover it. Returns the frames
    /// covered.
    fn checkpoint(&mut self, events: &Sender<WriterEvent>) -> u64 {
        self.flush_all(events);
        for i in 0..self.tracks.len() {
            let result = match self.tracks[i].writer.as_mut() {
                Some(w) => w.checkpoint(SyncMode::None),
                None => continue,
            };
            if let Err(e) = result {
                self.fail_track(i, &e, events);
            }
        }
        self.checkpoint_frames = self.frames;
        self.checkpoint_at = Instant::now();
        self.frames
    }

    /// Leave the files as a crash would: no header update, nothing flushed.
    fn abandon(mut self) {
        for t in &mut self.tracks {
            if let Some(w) = t.writer.take() {
                w.abandon();
            }
            // Dropped without `finish`: what was flushed stays, as after a crash.
            t.peaks = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Sink: where the stream goes
// ---------------------------------------------------------------------------

struct Sink {
    channels: usize,
    prerecord: PreRecord,
    take: Option<ActiveTake>,
    scratch: Vec<f32>,
    events: Sender<WriterEvent>,
    /// Dropouts that happened while idle: `(stream position, frames)`.
    idle_gaps: VecDeque<(u64, u64)>,
}

impl Sink {
    fn accept(&mut self, pos: u64, piece: Piece<'_>) {
        match (&mut self.take, piece) {
            (Some(take), Piece::Audio(data)) if !take.ended() => {
                take.feed(data, self.channels, &mut self.scratch, &self.events)
            }
            (Some(take), Piece::Silence(frames)) if !take.ended() => {
                take.note_gap(take.frames, frames, &self.events);
                take.feed_silence(frames, &self.events);
            }
            (_, Piece::Audio(data)) => self.prerecord.push(data),
            (_, Piece::Silence(frames)) => {
                self.prerecord.push_silence(frames);
                if self.idle_gaps.len() == MAX_IDLE_GAPS {
                    self.idle_gaps.pop_front();
                }
                self.idle_gaps.push_back((pos, frames));
                let _ = self.events.send(WriterEvent::Dropout {
                    take: None,
                    at: pos,
                    frames,
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The thread
// ---------------------------------------------------------------------------

struct Writer {
    cmd_rx: Receiver<WriterCmd>,
    sync_tx: Sender<SyncJob>,
    sync_join: Option<JoinHandle<()>>,
    open_sync_handles: bool,
    checkpoint_secs: u32,
    source: Source,
    sink: Sink,
    shared: Arc<CaptureShared>,
    pre_record_secs: u32,
    /// The last pass used its whole budget: look again without waiting.
    busy: bool,
}

impl Writer {
    fn run(mut self) {
        loop {
            let cmd = if self.busy {
                match self.cmd_rx.try_recv() {
                    Ok(cmd) => Some(cmd),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(WriterCmd::Shutdown),
                }
            } else {
                match self.cmd_rx.recv_timeout(LOOP_INTERVAL) {
                    Ok(cmd) => Some(cmd),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(WriterCmd::Shutdown),
                }
            };
            match cmd {
                Some(WriterCmd::Start(spec)) => self.start_take(*spec),
                Some(WriterCmd::Stop { at_stream_frame }) => self.stop_take(Some(at_stream_frame)),
                Some(WriterCmd::SetPreRecordSecs(secs)) => {
                    self.pre_record_secs = secs;
                    self.apply_pre_record_size();
                }
                Some(WriterCmd::PauseUntilDropped {
                    dropped_total,
                    limit,
                }) => {
                    let deadline = Instant::now() + limit;
                    while self.shared.dropped_frames.load(Ordering::Relaxed) < dropped_total
                        && Instant::now() < deadline
                    {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                Some(WriterCmd::Shutdown) => {
                    if self.sink.take.is_some() {
                        // Everything the device has delivered so far belongs to the take.
                        let at = self.shared.stream_frames.load(Ordering::Acquire);
                        self.stop_take(Some(at));
                    }
                    break;
                }
                Some(WriterCmd::Abort) => {
                    if let Some(take) = self.sink.take.take() {
                        take.abandon();
                    }
                    break;
                }
                None => {}
            }
            self.service();
        }
        let _ = self.sync_tx.send(SyncJob::Exit);
        if let Some(join) = self.sync_join.take() {
            let _ = join.join();
        }
        let _ = self.sink.events.send(WriterEvent::Exited);
    }

    fn pump(&mut self, limit: u64, budget: usize) -> usize {
        let Writer { source, sink, .. } = self;
        source.pull(limit, budget, |pos, piece| sink.accept(pos, piece))
    }

    /// One pass: move audio, then do what is due.
    fn service(&mut self) {
        let pulled = self.pump(u64::MAX, PULL_BUDGET_FRAMES);
        self.busy = pulled >= PULL_BUDGET_FRAMES;

        let events = &self.sink.events;
        let mut ended = None;
        if let Some(take) = self.sink.take.as_mut() {
            let now = Instant::now();
            take.flush_stale(now, events);
            take.close_settled_dropout(events);
            if !take.ended() && take.checkpoint_due(now, self.checkpoint_secs) {
                let frames = take.checkpoint(events);
                if !take.ended() {
                    let _ = self.sync_tx.send(SyncJob::Sync {
                        take: take.id,
                        frames,
                    });
                }
            }
            self.shared
                .take_frames
                .store(take.frames, Ordering::Release);
            if take.ended() {
                ended = Some(if take.disk_full {
                    FinishCause::DiskFull
                } else {
                    FinishCause::AllTracksFailed
                });
            }
        }
        if let Some(cause) = ended
            && let Some(take) = self.sink.take.take()
        {
            self.finish(take, cause);
        }
        self.publish_prerecord();
    }

    fn publish_prerecord(&self) {
        self.shared
            .prerecord_frames
            .store(self.sink.prerecord.len_frames() as u64, Ordering::Release);
    }

    fn apply_pre_record_size(&mut self) {
        let frames = PreRecord::frames_for(
            self.sink.channels,
            self.shared.sample_rate,
            self.pre_record_secs,
        );
        self.sink.prerecord.resize(frames);
        self.publish_prerecord();
    }

    fn start_take(&mut self, spec: TakeSpec) {
        let events = self.sink.events.clone();
        if self.sink.take.is_some() {
            let _ = events.send(WriterEvent::StartFailed {
                take: spec.take,
                reason: "another take is still being recorded".into(),
                disk_full: false,
            });
            return;
        }
        // One audio file, one sync handle and one peak file per track, and room for
        // everything else.
        let _ = oldaw_bwf::sys::raise_open_file_limit(spec.tracks.len() as u64 * 3 + 128);

        // The take begins with the oldest frame of the pre-record buffer. Work out
        // when that frame was captured: the device has delivered `lead` frames since.
        let rate = self.shared.sample_rate;
        let preroll = self.sink.prerecord.len_frames() as u64;
        let first_stream_frame = self.source.position() - preroll;
        let now = chrono::Local::now();
        let delivered = self.shared.stream_frames.load(Ordering::Acquire);
        let lead = delivered.saturating_sub(first_stream_frame);
        let lead_ns = (lead as u128 * 1_000_000_000 / rate.max(1) as u128).min(i64::MAX as u128);
        let first_local = now
            .checked_sub_signed(chrono::Duration::nanoseconds(lead_ns as i64))
            .unwrap_or(now);
        let time_of_day_frames =
            oldaw_core::time::samples_since_midnight(&first_local, spec.sample_rate);
        let date = first_local.format("%Y-%m-%d").to_string();
        let time = first_local.format("%H:%M:%S").to_string();

        let wav = WavSpec::mono(rate, spec.format);
        let total_files = spec.tracks.len() as u32;
        let mut tracks = Vec::with_capacity(spec.tracks.len());
        let mut failed = Vec::new();
        let mut disk_full = false;
        let mut sync_files = Vec::new();
        let mut peak_error_logged = false;
        for (i, t) in spec.tracks.iter().enumerate() {
            let bext = BextInfo {
                description: t.name.clone(),
                originator: ORIGINATOR.into(),
                originator_reference: Uuid::new_v4().simple().to_string(),
                origination_date: date.clone(),
                origination_time: time.clone(),
                time_reference: time_of_day_frames,
                coding_history: BextInfo::coding_history_for(&wav, ORIGINATOR),
            };
            let ixml = oldaw_bwf::ixml::build(&IxmlInfo {
                project: spec.project.clone(),
                scene: String::new(),
                take: spec.number.to_string(),
                tape: date.clone(),
                note: String::new(),
                file_uid: Uuid::new_v4().simple().to_string(),
                family_uid: spec.family_uid.simple().to_string(),
                family_name: format!("T{:03}", spec.number),
                total_files,
                file_index: i as u32 + 1,
                sample_rate: rate,
                bit_depth: spec.format.bits(),
                timestamp_samples: time_of_day_frames,
                timecode_rate: spec.timecode_rate,
                timecode_drop_frame: spec.drop_frame,
                tracks: vec![IxmlTrack {
                    channel_index: t.number,
                    interleave_index: 1,
                    name: t.name.clone(),
                    function: String::new(),
                }],
            });
            let options = WriterOptions {
                bext: Some(bext),
                ixml: Some(ixml),
                ..WriterOptions::default()
            };
            match BwfWriter::create(&t.path, wav, options) {
                Ok(writer) => {
                    if self.open_sync_handles {
                        match OpenOptions::new().read(true).write(true).open(&t.path) {
                            Ok(f) => sync_files.push(f),
                            Err(e) => log::warn!(
                                "no sync handle for {}: {e} (the file is still recorded)",
                                t.path.display()
                            ),
                        }
                    }
                    // The audio file exists; its waveform cache is optional.
                    let peaks = match t.peak_path.as_deref().map(|p| create_peak_writer(p, rate)) {
                        Some(Ok(peaks)) => Some(peaks),
                        Some(Err(e)) => {
                            if !peak_error_logged {
                                peak_error_logged = true;
                                log::warn!(
                                    "waveform peaks are not being written for take {:?} ({e}); \
                                     the audio is not affected and the peaks are rebuilt later",
                                    spec.take
                                );
                            }
                            None
                        }
                        None => None,
                    };
                    tracks.push(TrackFile {
                        track: t.track,
                        channel: t.channel,
                        writer: Some(writer),
                        peaks,
                        peak_path: t.peak_path.clone(),
                        pending: Vec::with_capacity(
                            FLUSH_BYTES + CHUNK_FRAMES * spec.format.bytes(),
                        ),
                        pending_since: None,
                        final_frames: None,
                    });
                }
                Err(e) => {
                    disk_full |= e.is_disk_full();
                    failed.push((t.track, e.to_string()));
                }
            }
        }
        if tracks.is_empty() {
            let reason = failed
                .first()
                .map(|(_, reason)| reason.clone())
                .unwrap_or_else(|| "the take has no tracks".into());
            let _ = events.send(WriterEvent::StartFailed {
                take: spec.take,
                reason,
                disk_full,
            });
            return;
        }
        let _ = self.sync_tx.send(SyncJob::Begin {
            take: spec.take,
            files: sync_files,
        });

        let mut take = ActiveTake {
            id: spec.take,
            format: spec.format,
            sample_rate: rate,
            frames: 0,
            tracks,
            checkpoint_frames: 0,
            checkpoint_at: Instant::now(),
            checkpoint_every: self.checkpoint_secs as u64 * rate as u64,
            dropouts: 0,
            open_dropout: None,
            disk_full: false,
            peak_error_logged,
        };
        // Reply before the pre-roll is written: creating the files is what can fail,
        // and the control thread should not wait for a large buffer to be encoded.
        let _ = events.send(WriterEvent::Started {
            take: spec.take,
            started_utc: first_local.with_timezone(&Utc),
            utc_offset_secs: first_local.offset().local_minus_utc(),
            time_of_day_frames,
            preroll_frames: preroll,
            first_stream_frame,
            failed,
        });

        // Pre-roll first, then live audio continues seamlessly from the ring.
        {
            let Sink {
                prerecord,
                scratch,
                channels,
                idle_gaps,
                ..
            } = &mut self.sink;
            prerecord.drain(CHUNK_FRAMES, |chunk| {
                if !take.ended() {
                    take.feed(chunk, *channels, scratch, &events);
                }
            });
            // Dropouts that happened while idle and are now inside the take.
            for (pos, frames) in idle_gaps.drain(..) {
                if pos >= first_stream_frame {
                    take.note_gap(pos - first_stream_frame, frames, &events);
                }
            }
        }
        self.shared
            .take_frames
            .store(take.frames, Ordering::Release);
        self.sink.take = Some(take);
        self.publish_prerecord();
    }

    /// Close the current take. With a stop position, audio up to it is included
    /// first; the audio thread has already made all of it available.
    fn stop_take(&mut self, at: Option<u64>) {
        if self.sink.take.is_none() {
            let _ = self.sink.events.send(WriterEvent::NotRecording);
            return;
        }
        if let Some(limit) = at {
            let mut stuck = 0;
            while self.source.position() < limit && stuck < 50 {
                let before = self.source.position();
                self.pump(limit, usize::MAX);
                if self.source.position() == before {
                    // Only a gap record the audio thread could not deliver yet can
                    // hold this up; give it a moment, then go on without it.
                    stuck += 1;
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    stuck = 0;
                }
            }
        }
        if let Some(take) = self.sink.take.take() {
            let cause = if take.disk_full {
                FinishCause::DiskFull
            } else {
                FinishCause::Requested
            };
            self.finish(take, cause);
        }
    }

    /// Write what is buffered, close every file durably and report the result.
    fn finish(&mut self, mut take: ActiveTake, cause: FinishCause) {
        let events = self.sink.events.clone();
        if !take.disk_full {
            take.flush_all(&events);
        }
        take.close_dropout(&events);
        let mut per_track_frames = Vec::with_capacity(take.tracks.len());
        for i in 0..take.tracks.len() {
            if let Some(w) = take.tracks[i].writer.take() {
                let checkpointed = w.checkpointed_frames();
                match w.finalize(SyncMode::Full) {
                    Ok(frames) => {
                        take.tracks[i].final_frames = Some(frames);
                        // The audio is safe; now complete its waveform cache.
                        if let Some(Err(e)) = take.tracks[i].peaks.take().map(PeakWriter::finish) {
                            log::warn!("waveform peaks of take {:?} are incomplete ({e})", take.id);
                            if let Some(path) = &take.tracks[i].peak_path {
                                let _ = std::fs::remove_file(path);
                            }
                        }
                    }
                    Err(e) => {
                        if take.tracks[i].peaks.take().is_some()
                            && let Some(path) = &take.tracks[i].peak_path
                        {
                            let _ = std::fs::remove_file(path);
                        }
                        take.tracks[i].final_frames = Some(checkpointed);
                        if !take.disk_full {
                            let _ = events.send(WriterEvent::TrackFailed {
                                take: take.id,
                                track: take.tracks[i].track,
                                frames: checkpointed,
                                reason: e.to_string(),
                            });
                        }
                    }
                }
            }
            per_track_frames.push((
                take.tracks[i].track,
                take.tracks[i].final_frames.unwrap_or(0),
            ));
            if i % FINALIZE_BATCH == FINALIZE_BATCH - 1 {
                // Syncing many files takes a while: keep the ring from filling up.
                // The take is closed, so this audio goes to the pre-record buffer.
                self.pump(u64::MAX, PULL_BUDGET_FRAMES);
            }
        }
        let frames = per_track_frames.iter().map(|(_, n)| *n).max().unwrap_or(0);
        let _ = self.sync_tx.send(SyncJob::End { take: take.id });
        self.shared.take_frames.store(0, Ordering::Release);
        self.apply_pre_record_size();
        let _ = events.send(WriterEvent::Finished {
            take: take.id,
            frames,
            per_track_frames,
            dropouts: take.dropouts,
            cause,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::capture_pair;
    use oldaw_core::meter::MeterBank;

    fn block(first: u64, frames: usize, ch: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| (0..ch).map(move |c| (first + i as u64) as f32 + c as f32 * 0.5))
            .collect()
    }

    /// Collect a pull as `(position, frames, is_silence)` and the audio itself.
    fn pull_all(src: &mut Source, limit: u64, ch: usize) -> (Vec<(u64, u64, bool)>, Vec<f32>) {
        let mut pieces = Vec::new();
        let mut audio = Vec::new();
        src.pull(limit, usize::MAX, |pos, piece| match piece {
            Piece::Audio(a) => {
                pieces.push((pos, (a.len() / ch) as u64, false));
                audio.extend_from_slice(a);
            }
            Piece::Silence(n) => {
                pieces.push((pos, n, true));
                audio.extend(std::iter::repeat_n(0.0, n as usize * ch));
            }
        });
        (pieces, audio)
    }

    #[test]
    fn gaps_become_silence_at_the_right_stream_position() {
        let ch = 2;
        let (mut tx, rx) = capture_pair(ch, 48_000, 1.0, Arc::new(MeterBank::new(ch)));
        let mut src = Source::new(rx);
        // Fill the ring exactly (48 000 frames), then lose 3 blocks of 100 frames.
        let mut next = 0u64;
        for _ in 0..480 {
            tx.process(&block(next, 100, ch));
            next += 100;
        }
        for _ in 0..3 {
            tx.process(&block(next, 100, ch));
            next += 100;
        }
        let (pieces, audio) = pull_all(&mut src, u64::MAX, ch);
        // All audio, then one merged gap of 300 frames at stream position 48 000.
        assert_eq!(pieces.last(), Some(&(48_000, 300, true)));
        assert_eq!(pieces.iter().filter(|p| p.2).count(), 1);
        assert_eq!(src.position(), 48_300);
        assert_eq!(audio.len(), 48_300 * ch);
        assert_eq!(&audio[..48_000 * ch], &block(0, 48_000, ch)[..]);
        assert!(audio[48_000 * ch..].iter().all(|&s| s == 0.0));

        // Audio after the gap lands at the stream position it was captured at.
        tx.process(&block(next, 100, ch));
        let (pieces, audio) = pull_all(&mut src, u64::MAX, ch);
        assert_eq!(pieces, vec![(48_300, 100, false)]);
        assert_eq!(audio, block(48_300, 100, ch));
        assert_eq!(src.position(), 48_400);
        assert_eq!(src.position(), tx_stream_frames(&src));
    }

    fn tx_stream_frames(src: &Source) -> u64 {
        src.capture.shared.stream_frames.load(Ordering::Relaxed)
    }

    #[test]
    fn a_gap_in_the_middle_splits_the_audio_exactly() {
        let ch = 1;
        let (mut tx, rx) = capture_pair(ch, 48_000, 1.0, Arc::new(MeterBank::new(ch)));
        let mut src = Source::new(rx);
        // 47 950 frames in; a 100-frame block does not fit and is dropped; a
        // 50-frame block then fits again.
        tx.process(&block(0, 47_950, ch));
        tx.process(&block(47_950, 100, ch));
        tx.process(&block(48_050, 50, ch));
        let (pieces, audio) = pull_all(&mut src, u64::MAX, ch);
        let silent: Vec<_> = pieces.iter().filter(|p| p.2).collect();
        assert_eq!(silent, vec![&(47_950, 100, true)]);
        let mut want = block(0, 47_950, ch);
        want.extend(std::iter::repeat_n(0.0, 100));
        want.extend(block(48_050, 50, ch));
        assert_eq!(audio, want);
        assert_eq!(src.position(), 48_100);
    }

    #[test]
    fn pull_respects_the_stop_position_even_inside_a_gap() {
        let ch = 1;
        let (mut tx, rx) = capture_pair(ch, 48_000, 1.0, Arc::new(MeterBank::new(ch)));
        let mut src = Source::new(rx);
        tx.process(&block(0, 48_000, ch));
        tx.process(&block(48_000, 500, ch)); // dropped
        let (_, audio) = pull_all(&mut src, 20_000, ch);
        assert_eq!(audio, block(0, 20_000, ch));
        assert_eq!(src.position(), 20_000);
        // Stop 200 frames into the gap: the rest of the gap stays for later.
        let (pieces, _) = pull_all(&mut src, 48_200, ch);
        assert_eq!(pieces.last(), Some(&(48_000, 200, true)));
        assert_eq!(src.position(), 48_200);
        let (pieces, _) = pull_all(&mut src, u64::MAX, ch);
        assert_eq!(pieces, vec![(48_200, 300, true)]);
        assert_eq!(src.position(), 48_500);
    }

    #[test]
    fn pull_honours_the_budget() {
        let ch = 2;
        let (mut tx, rx) = capture_pair(ch, 48_000, 1.0, Arc::new(MeterBank::new(ch)));
        let mut src = Source::new(rx);
        tx.process(&block(0, 40_000, ch));
        let mut got = 0;
        let n = src.pull(u64::MAX, 20_000, |_, p| {
            if let Piece::Audio(a) = p {
                assert!(a.len() / ch <= CHUNK_FRAMES);
                got += a.len() / ch;
            }
        });
        assert_eq!(n, 20_000);
        assert_eq!(got, 20_000);
        assert_eq!(
            src.capture
                .shared
                .consumed_pushed_frames
                .load(Ordering::Relaxed),
            20_000
        );
    }

    #[test]
    fn encode_channel_deinterleaves_into_each_format() {
        use oldaw_bwf::SampleFormat as F;
        // Three channels, four frames; channel c holds (frame + 1) * 2^-10 * (c + 1).
        let data: Vec<f32> = (0..4)
            .flat_map(|i| (0..3).map(move |c| (i + 1) as f32 / 1024.0 * (c + 1) as f32))
            .collect();
        let mut scratch = Vec::new();

        let mut out = Vec::new();
        encode_channel(F::Pcm24, &data, 3, 1, &mut scratch, &mut out);
        assert_eq!(out.len(), 4 * 3);
        let decoded: Vec<i32> = out
            .chunks_exact(3)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], 0]))
            .collect();
        assert_eq!(decoded, vec![16_384, 32_768, 49_152, 65_536]);

        // Appends, does not overwrite.
        encode_channel(F::Pcm24, &data, 3, 0, &mut scratch, &mut out);
        assert_eq!(out.len(), 8 * 3);
        assert_eq!(&out[12..15], &8192i32.to_le_bytes()[..3]);

        let mut out = Vec::new();
        encode_channel(F::Pcm16, &data, 3, 2, &mut scratch, &mut out);
        let decoded: Vec<i16> = out
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(decoded, vec![96, 192, 288, 384]);

        let mut out = Vec::new();
        encode_channel(F::Float32, &data, 3, 2, &mut scratch, &mut out);
        let decoded: Vec<f32> = out
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(decoded, vec![data[2], data[5], data[8], data[11]]);

        // A channel the device does not have records silence of the right length.
        let mut out = Vec::new();
        encode_channel(F::Pcm24, &data, 3, 9, &mut scratch, &mut out);
        assert_eq!(out, vec![0u8; 12]);
    }

    fn spec(dir: &std::path::Path, take: u32, channels: &[usize]) -> TakeSpec {
        TakeSpec {
            take: TakeId(take),
            number: take,
            family_uid: Uuid::new_v4(),
            project: "Unit".into(),
            sample_rate: SampleRate::SR_48000,
            format: oldaw_bwf::SampleFormat::Pcm24,
            timecode_rate: (25, 1),
            drop_frame: false,
            tracks: channels
                .iter()
                .enumerate()
                .map(|(i, &channel)| TrackSpec {
                    track: TrackId(i as u32 + 1),
                    name: format!("Ch {}", channel + 1),
                    number: i as u32 + 1,
                    channel,
                    path: dir.join(format!("t{take}_{i}.wav")),
                    peak_path: Some(dir.join(format!("Peaks/t{take}_{i}.olpk"))),
                })
                .collect(),
        }
    }

    /// Receive events until `pick` accepts one; everything seen goes into `log`.
    fn wait_for<T>(
        rx: &Receiver<WriterEvent>,
        log: &mut Vec<String>,
        mut pick: impl FnMut(&WriterEvent) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let ev = rx
                .recv_deadline(deadline)
                .expect("writer event before the deadline");
            let picked = pick(&ev);
            log.push(format!("{ev:?}"));
            if let Some(v) = picked {
                return v;
            }
        }
    }

    fn read_pcm24(path: &std::path::Path) -> Vec<i32> {
        let mut r = oldaw_bwf::BwfReader::open(path).unwrap();
        let mut out = vec![0f32; r.frames() as usize];
        let n = r.read_f32(0, &mut out).unwrap();
        assert_eq!(n, out.len());
        out.iter().map(|&s| oldaw_bwf::f32_to_pcm24(s)).collect()
    }

    /// The thread end to end, fed by hand: pre-roll, live audio, an overflow turned
    /// into silence, a checkpoint, a stop position, and a file that cannot be created.
    #[test]
    fn writer_thread_records_preroll_live_audio_and_gaps() {
        use crate::backend::sim::{ramp_pcm24, ramp_sample};
        let dir = tempfile::tempdir().unwrap();
        let ch = 2;
        let (mut tx, rx) = capture_pair(ch, 48_000, 1.0, Arc::new(MeterBank::new(ch)));
        let shared = rx.shared.clone();
        let handle = spawn(
            rx,
            WriterConfig {
                pre_record_secs: 1,
                checkpoint_secs: 1,
                durability: Durability::Balanced,
            },
        )
        .unwrap();
        let wait_until = |cond: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cond() {
                assert!(Instant::now() < deadline, "timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        // Deliver one 1000-frame block of the ramp; remember it if it was dropped.
        let mut next = 0u64;
        let mut lost: Vec<(u64, u64)> = Vec::new();
        let mut deliver = |next: &mut u64, lost: &mut Vec<(u64, u64)>| {
            let base = *next;
            let block: Vec<f32> = (0..1000u64)
                .flat_map(|i| (0..ch).map(move |c| ramp_sample(base + i, c)))
                .collect();
            let before = shared.dropped_frames.load(Ordering::Relaxed);
            tx.process(&block);
            if shared.dropped_frames.load(Ordering::Relaxed) != before {
                match lost.last_mut() {
                    Some((_, end)) if *end == *next => *end += 1000,
                    _ => lost.push((*next, *next + 1000)),
                }
            }
            *next += 1000;
        };
        let mut log = Vec::new();

        // 60 000 frames while idle: the pre-record buffer keeps the last 48 000.
        for _ in 0..60 {
            deliver(&mut next, &mut lost);
            wait_until(&|| shared.fill() < 0.5);
        }
        wait_until(&|| shared.consumed_pushed_frames.load(Ordering::Relaxed) == 60_000);
        wait_until(&|| shared.prerecord_frames.load(Ordering::Relaxed) == 48_000);
        assert!(lost.is_empty());

        // Track 3 cannot be created (its file already exists): the others record.
        let mut take_spec = spec(dir.path(), 1, &[1, 0, 1]);
        std::fs::write(&take_spec.tracks[2].path, b"occupied").unwrap();
        take_spec.tracks[2].track = TrackId(9);
        let paths: Vec<_> = take_spec.tracks.iter().map(|t| t.path.clone()).collect();
        handle
            .tx
            .send(WriterCmd::Start(Box::new(take_spec)))
            .unwrap();
        let (first, preroll, failed) = wait_for(&handle.events, &mut log, |ev| match ev {
            WriterEvent::Started {
                first_stream_frame,
                preroll_frames,
                failed,
                ..
            } => Some((*first_stream_frame, *preroll_frames, failed.clone())),
            _ => None,
        });
        assert_eq!((first, preroll), (12_000, 48_000));
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, TrackId(9));

        // Live audio, then an overflow while the writer is held up.
        deliver(&mut next, &mut lost);
        wait_until(&|| shared.take_frames.load(Ordering::Relaxed) == 49_000);
        handle
            .tx
            .send(WriterCmd::PauseUntilDropped {
                dropped_total: 2_000,
                limit: Duration::from_secs(60),
            })
            .unwrap();
        while shared.dropped_frames.load(Ordering::Relaxed) < 2_000 {
            deliver(&mut next, &mut lost);
        }
        assert!(!lost.is_empty());
        wait_until(&|| shared.fill() < 0.5);
        // The pre-roll alone was a checkpoint's worth of audio.
        for _ in 0..60 {
            deliver(&mut next, &mut lost);
            wait_until(&|| shared.fill() < 0.5);
        }
        let durable = wait_for(&handle.events, &mut log, |ev| match ev {
            WriterEvent::Durable { frames, .. } => Some(*frames),
            _ => None,
        });
        assert!(durable >= 48_000);

        // Two more blocks, with the stop position between them. Whatever the writer
        // had already taken stays in the take; the rest goes to the pre-record buffer.
        wait_until(&|| {
            shared.consumed_pushed_frames.load(Ordering::Relaxed)
                == shared.pushed_frames.load(Ordering::Relaxed)
        });
        deliver(&mut next, &mut lost);
        let stop_at = next;
        deliver(&mut next, &mut lost);
        handle
            .tx
            .send(WriterCmd::Stop {
                at_stream_frame: stop_at,
            })
            .unwrap();
        let mut dropouts = Vec::new();
        let (frames, per_track, cause) = wait_for(&handle.events, &mut log, |ev| match ev {
            WriterEvent::Dropout { take, at, frames } => {
                dropouts.push((*take, *at, *frames));
                None
            }
            WriterEvent::Finished {
                frames,
                per_track_frames,
                cause,
                ..
            } => Some((*frames, per_track_frames.clone(), *cause)),
            _ => None,
        });
        assert_eq!(cause, FinishCause::Requested);
        assert!(
            frames == stop_at - first || frames == next - first,
            "frames {frames}, stop at {stop_at}, first {first}"
        );
        assert_eq!(per_track, vec![(TrackId(1), frames), (TrackId(2), frames)]);
        // Every lost block is inside a reported dropout, and every dropout begins and
        // ends on the edge of a lost block.
        assert!(!dropouts.is_empty(), "{log:#?}");
        for &(take, at, n) in &dropouts {
            assert_eq!(take, Some(TakeId(1)));
            assert!(
                lost.iter().any(|&(start, _)| start == first + at),
                "{log:#?}"
            );
            assert!(
                lost.iter().any(|&(_, end)| end == first + at + n),
                "{log:#?}"
            );
        }
        for &(start, end) in lost.iter().filter(|l| l.1 <= first + frames) {
            assert!(
                dropouts
                    .iter()
                    .any(|&(_, at, n)| first + at <= start && end <= first + at + n),
                "{log:#?}"
            );
        }

        for (path, channel) in [(&paths[0], 1usize), (&paths[1], 0)] {
            let samples = read_pcm24(path);
            assert_eq!(samples.len() as u64, frames);
            for (i, &v) in samples.iter().enumerate() {
                let abs = first + i as u64;
                let want = if lost.iter().any(|&(start, end)| abs >= start && abs < end) {
                    0
                } else {
                    ramp_pcm24(abs, channel)
                };
                assert_eq!(v, want, "frame {abs} of channel {channel}");
            }
            // The peak file describes exactly this audio: pre-roll, live audio and
            // the silence in place of the dropped blocks.
            let stored: Vec<f32> = samples
                .iter()
                .map(|&v| oldaw_bwf::pcm24_to_f32(v))
                .collect();
            let mut want = Vec::new();
            let mut acc = oldaw_core::peaks::PeakAccumulator::new(DEFAULT_FRAMES_PER_PEAK);
            acc.push(&stored, &mut want);
            acc.flush(&mut want);
            let peak_path = path
                .parent()
                .unwrap()
                .join("Peaks")
                .join(path.with_extension("olpk").file_name().unwrap());
            let mut reader = oldaw_core::peaks::PeakReader::open(&peak_path).unwrap();
            assert_eq!(reader.sample_rate(), 48_000);
            assert_eq!(reader.frames_per_peak(), DEFAULT_FRAMES_PER_PEAK);
            let mut got = Vec::new();
            reader.read_new(&mut got).unwrap();
            assert_eq!(got.len() as u64, frames.div_ceil(1024));
            assert_eq!(got, want, "peaks of channel {channel}");
        }
        assert_eq!(std::fs::read(&paths[2]).unwrap(), b"occupied");
        // A file that could not be created has no peaks either.
        let peaks_dir = paths[2].parent().unwrap().join("Peaks");
        assert_eq!(std::fs::read_dir(&peaks_dir).unwrap().count(), 2);

        // What came after the take is in the pre-record buffer, and a second Stop is
        // answered politely.
        let rest = next - (first + frames);
        wait_until(&|| shared.prerecord_frames.load(Ordering::Relaxed) == rest);
        handle
            .tx
            .send(WriterCmd::Stop { at_stream_frame: 0 })
            .unwrap();
        wait_for(&handle.events, &mut log, |ev| {
            matches!(ev, WriterEvent::NotRecording).then_some(())
        });
        handle.tx.send(WriterCmd::Shutdown).unwrap();
        wait_for(&handle.events, &mut log, |ev| {
            matches!(ev, WriterEvent::Exited).then_some(())
        });
        handle.join.join().unwrap();
    }

    #[test]
    fn abort_leaves_files_as_a_crash_would() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tx, rx) = capture_pair(1, 48_000, 1.0, Arc::new(MeterBank::new(1)));
        let shared = rx.shared.clone();
        // No checkpoint will happen: the header keeps saying "no audio".
        let handle = spawn(
            rx,
            WriterConfig {
                pre_record_secs: 0,
                checkpoint_secs: 3600,
                durability: Durability::Fast,
            },
        )
        .unwrap();
        let take_spec = spec(dir.path(), 1, &[0]);
        let path = take_spec.tracks[0].path.clone();
        handle
            .tx
            .send(WriterCmd::Start(Box::new(take_spec)))
            .unwrap();
        let mut log = Vec::new();
        wait_for(&handle.events, &mut log, |ev| {
            matches!(ev, WriterEvent::Started { .. }).then_some(())
        });
        // 30 000 frames of 24-bit audio: more than one 64 KiB buffer, so at least
        // 21 845 frames reach the file; the rest is still in memory.
        tx.process(&block(0, 30_000, 1));
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared.take_frames.load(Ordering::Relaxed) < 30_000 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        handle.tx.send(WriterCmd::Abort).unwrap();
        handle.join.join().unwrap();
        let report = oldaw_bwf::recover(&path).unwrap();
        assert!(!report.was_consistent);
        assert_eq!(report.frames_before, 0);
        assert!(report.frames_after >= 21_845 && report.frames_after <= 30_000);
    }
}
