//! The public engine handle and the state it shares with the control thread.

use crate::backend::AudioBackend;
use crate::capture::CaptureShared;
use crate::playback::PlaybackShared;
use crossbeam_channel::{Receiver, Sender};
use oldaw_core::engine_api::{
    ConsoleState, DeviceState, EngineCommand, EngineControl, EngineEvent, EngineStatus,
    TransportState,
};
use oldaw_core::meter::MeterBank;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How hard recorded audio is pushed to stable storage at each checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Durability {
    /// No explicit sync: rely on the operating system's write-back. A crash of the
    /// application loses nothing; a power cut can lose the last seconds.
    Fast,
    /// `F_BARRIERFSYNC` on macOS, `fdatasync` elsewhere, off the writer thread.
    #[default]
    Balanced,
    /// `F_FULLFSYNC` on macOS: survives a power cut up to the last checkpoint, at
    /// the price of heavier I/O.
    Paranoid,
}

/// How the engine looks for consoles ("Find console" and finding the saved console
/// again at a new address).
#[derive(Clone, Debug, PartialEq)]
pub struct ConsoleSearchConfig {
    /// Networks, timeouts and extra addresses of every search.
    pub discovery: oldaw_console::DiscoverOptions,
    /// The saved console has not answered for this long: search for it elsewhere.
    pub reconnect_after: std::time::Duration,
    /// Pause between two such searches while it stays unreachable.
    pub research_every: std::time::Duration,
}

impl Default for ConsoleSearchConfig {
    fn default() -> Self {
        ConsoleSearchConfig {
            discovery: oldaw_console::DiscoverOptions::default(),
            reconnect_after: std::time::Duration::from_secs(8),
            research_every: std::time::Duration::from_secs(30),
        }
    }
}

/// Engine settings fixed at start-up.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineConfig {
    /// Seconds of audio kept in memory before Record is pressed (can be changed
    /// later with [`EngineCommand::SetPreRecordSecs`]).
    pub pre_record_secs: u32,
    /// Seconds of audio between two checkpoints of the files being recorded.
    pub checkpoint_secs: u32,
    pub durability: Durability,
    /// Length of the capture ring between the audio thread and the writer, in
    /// seconds (at least 1 s, at most 256 MiB).
    pub ring_secs: f32,
    /// Console searches.
    pub console_search: ConsoleSearchConfig,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            pre_record_secs: 10,
            checkpoint_secs: 5,
            durability: Durability::Balanced,
            ring_secs: 3.0,
            console_search: ConsoleSearchConfig::default(),
        }
    }
}

/// What travels from the handles to the control thread.
pub(crate) enum Msg {
    Command(EngineCommand),
    /// The last handle was dropped: same as `EngineCommand::Shutdown`.
    HandlesGone,
    /// Test hook, see [`Engine::pause_writer_until_dropped_for_test`].
    PauseWriterUntilDropped(u64),
    /// Test hook, see [`Engine::abort_for_test`].
    Abort,
    /// Test hook, see [`Engine::set_reconnect_interval_for_test`].
    ReconnectInterval(Option<Duration>),
}

const UNKNOWN: u64 = u64::MAX;

/// The per-device objects status readers need. Replaced when a device opens.
pub(crate) struct DeviceSlots {
    pub input_meters: Arc<MeterBank>,
    pub output_meters: Arc<MeterBank>,
    pub capture: Option<Arc<CaptureShared>>,
    pub playback: Option<Arc<PlaybackShared>>,
}

/// State published by the control thread for [`Engine::status`]. Everything is an
/// atomic except the device slots, whose lock is only ever held for the time it
/// takes to clone or replace an `Arc`.
pub(crate) struct Shared {
    transport: AtomicU8,
    device: AtomicU8,
    console: AtomicU8,
    /// Timeline position while not recording.
    pub playhead: AtomicU64,
    /// Timeline position of the first frame of the take being recorded.
    pub rec_timeline_start: AtomicU64,
    /// Stream position of the first frame of the take being recorded.
    pub rec_first_stream_frame: AtomicU64,
    pub sample_rate: AtomicU32,
    pub input_channels: AtomicU32,
    pub output_channels: AtomicU32,
    disk_free: AtomicU64,
    disk_remaining: AtomicU64,
    /// Device losses and stalls since the stream was opened.
    pub device_losses: AtomicU64,
    slots: RwLock<DeviceSlots>,
    /// The loop range; held only to copy two numbers.
    loop_range: Mutex<Option<(u64, u64)>>,
    stopped: Mutex<bool>,
    stopped_cv: Condvar,
}

impl Shared {
    fn new() -> Self {
        Shared {
            transport: AtomicU8::new(0),
            device: AtomicU8::new(0),
            console: AtomicU8::new(0),
            playhead: AtomicU64::new(0),
            rec_timeline_start: AtomicU64::new(0),
            rec_first_stream_frame: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
            input_channels: AtomicU32::new(0),
            output_channels: AtomicU32::new(0),
            disk_free: AtomicU64::new(UNKNOWN),
            disk_remaining: AtomicU64::new(UNKNOWN),
            device_losses: AtomicU64::new(0),
            slots: RwLock::new(DeviceSlots {
                input_meters: Arc::new(MeterBank::new(0)),
                output_meters: Arc::new(MeterBank::new(0)),
                capture: None,
                playback: None,
            }),
            loop_range: Mutex::new(None),
            stopped: Mutex::new(false),
            stopped_cv: Condvar::new(),
        }
    }

    pub fn set_transport(&self, state: TransportState) {
        let v = match state {
            TransportState::Stopped => 0,
            TransportState::Playing => 1,
            TransportState::Recording => 2,
        };
        self.transport.store(v, Ordering::Release);
    }

    pub fn transport(&self) -> TransportState {
        match self.transport.load(Ordering::Acquire) {
            1 => TransportState::Playing,
            2 => TransportState::Recording,
            _ => TransportState::Stopped,
        }
    }

    pub fn set_console(&self, state: ConsoleState) {
        let v = match state {
            ConsoleState::Disabled => 0,
            ConsoleState::Connecting => 1,
            ConsoleState::Connected => 2,
            ConsoleState::Lost => 3,
        };
        self.console.store(v, Ordering::Release);
    }

    pub fn console(&self) -> ConsoleState {
        match self.console.load(Ordering::Acquire) {
            1 => ConsoleState::Connecting,
            2 => ConsoleState::Connected,
            3 => ConsoleState::Lost,
            _ => ConsoleState::Disabled,
        }
    }

    pub fn set_device(&self, state: DeviceState) {
        let v = match state {
            DeviceState::Closed => 0,
            DeviceState::Running => 1,
            DeviceState::Reconnecting => 2,
        };
        self.device.store(v, Ordering::Release);
    }

    pub fn device(&self) -> DeviceState {
        match self.device.load(Ordering::Acquire) {
            1 => DeviceState::Running,
            2 => DeviceState::Reconnecting,
            _ => DeviceState::Closed,
        }
    }

    pub fn set_disk(&self, free: Option<u64>, remaining_secs: Option<u64>) {
        self.disk_free
            .store(free.unwrap_or(UNKNOWN), Ordering::Relaxed);
        self.disk_remaining
            .store(remaining_secs.unwrap_or(UNKNOWN), Ordering::Relaxed);
    }

    pub fn set_slots(&self, slots: DeviceSlots) {
        *self.slots.write().unwrap_or_else(|e| e.into_inner()) = slots;
    }

    pub fn clear_slots(&self) {
        self.set_slots(DeviceSlots {
            input_meters: Arc::new(MeterBank::new(0)),
            output_meters: Arc::new(MeterBank::new(0)),
            capture: None,
            playback: None,
        });
    }

    pub fn set_loop(&self, range: Option<(u64, u64)>) {
        *self.loop_range.lock().unwrap_or_else(|e| e.into_inner()) = range;
    }

    pub fn loop_range(&self) -> Option<(u64, u64)> {
        *self.loop_range.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Playback underruns of the open device (test and status use).
    pub fn playback_underruns(&self) -> u64 {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        slots
            .playback
            .as_ref()
            .map_or(0, |p| p.underruns.load(Ordering::Relaxed))
    }

    pub fn meters(&self) -> (Arc<MeterBank>, Arc<MeterBank>) {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        (slots.input_meters.clone(), slots.output_meters.clone())
    }

    pub fn mark_stopped(&self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.stopped_cv.notify_all();
    }

    fn status(&self) -> EngineStatus {
        let transport = self.transport();
        let rate = self.sample_rate.load(Ordering::Relaxed);
        let known = |v: u64| (v != UNKNOWN).then_some(v);
        let mut status = EngineStatus {
            transport,
            device: self.device(),
            console: self.console(),
            position: self.playhead.load(Ordering::Relaxed),
            take_frames: 0,
            loop_range: self.loop_range(),
            sample_rate: (rate != 0).then_some(rate),
            input_channels: self.input_channels.load(Ordering::Relaxed) as u16,
            output_channels: self.output_channels.load(Ordering::Relaxed) as u16,
            disk_free_bytes: known(self.disk_free.load(Ordering::Relaxed)),
            disk_remaining_secs: known(self.disk_remaining.load(Ordering::Relaxed)),
            capture_fill: 0.0,
            playback_fill: 0.0,
            pre_record_secs: 0.0,
            dropouts: self.device_losses.load(Ordering::Relaxed),
            callback_load: 0.0,
        };
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        if let Some(capture) = &slots.capture {
            if transport == TransportState::Recording {
                // The record head: where the next frame the device delivers will land.
                let delivered = capture.stream_frames.load(Ordering::Acquire);
                let first = self.rec_first_stream_frame.load(Ordering::Acquire);
                status.position = self.rec_timeline_start.load(Ordering::Acquire)
                    + delivered.saturating_sub(first);
                status.take_frames = capture.take_frames.load(Ordering::Acquire);
            }
            status.capture_fill = capture.fill();
            status.pre_record_secs = capture.prerecord_frames.load(Ordering::Relaxed) as f32
                / capture.sample_rate.max(1) as f32;
            status.dropouts += capture.overflow_events.load(Ordering::Relaxed)
                + capture.xruns.load(Ordering::Relaxed);
            status.callback_load = capture.load();
        }
        if let Some(playback) = &slots.playback {
            if transport == TransportState::Playing {
                status.position = playback.playhead.load(Ordering::Acquire);
            }
            status.playback_fill = playback.fill();
            status.dropouts += playback.underruns.load(Ordering::Relaxed);
        }
        status
    }
}

struct Inner {
    tx: Sender<Msg>,
    events: Receiver<EngineEvent>,
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The last handle is gone: stop the take, finalize the files, save the
        // session, and wait until that is done so a process that exits right after
        // dropping the engine cannot cut a recording short.
        let _ = self.tx.send(Msg::HandlesGone);
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

/// A handle on a running engine. Cheap to clone; all clones talk to the same engine.
///
/// Dropping the last handle shuts the engine down as [`EngineCommand::Shutdown`]
/// does and waits for it.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    /// Start an engine with the given backends. No device is opened and no session
    /// is loaded until the corresponding commands arrive.
    pub fn spawn(config: EngineConfig, backends: Vec<Arc<dyn AudioBackend>>) -> Engine {
        let (tx, rx) = crossbeam_channel::unbounded();
        let (event_tx, events) = crossbeam_channel::unbounded();
        let shared = Arc::new(Shared::new());
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("oldaw-control".into())
                .spawn(move || crate::service::run(config, backends, rx, event_tx, shared))
        };
        let thread = match thread {
            Ok(t) => Some(t),
            Err(e) => {
                // Without a control thread the engine is born stopped; say so
                // through the normal channel instead of panicking.
                log::error!("could not start the engine control thread: {e}");
                shared.mark_stopped();
                None
            }
        };
        Engine {
            inner: Arc::new(Inner {
                tx,
                events,
                shared,
                thread: Mutex::new(thread),
            }),
        }
    }

    /// Wait until the engine has shut down (after [`EngineCommand::Shutdown`]).
    /// Returns `false` if it is still running after `timeout`.
    pub fn wait_stopped(&self, timeout: Duration) -> bool {
        let shared = &self.inner.shared;
        let deadline = Instant::now() + timeout;
        let mut stopped = shared.stopped.lock().unwrap_or_else(|e| e.into_inner());
        while !*stopped {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            stopped = shared
                .stopped_cv
                .wait_timeout(stopped, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// Test hook: make the writer thread stop serving the capture ring, as a
    /// blocked disk write would, until the ring has overflowed and the device has
    /// had to drop at least `frames` more frames.
    ///
    /// The pause ends on the loss, not after a fixed time: how long a ring takes
    /// to fill depends on how fast the device delivers, which for the simulated
    /// device is a matter of the machine's timer granularity and load.
    #[doc(hidden)]
    pub fn pause_writer_until_dropped_for_test(&self, frames: u64) {
        let _ = self.inner.tx.send(Msg::PauseWriterUntilDropped(frames));
    }

    /// Test hook: how often a lost device is retried (`None`: never, so a test
    /// can exercise the manual way back).
    #[doc(hidden)]
    pub fn set_reconnect_interval_for_test(&self, interval: Option<Duration>) {
        let _ = self.inner.tx.send(Msg::ReconnectInterval(interval));
    }

    /// Test hook: blocks the output callback had to pad because the read-ahead
    /// ring ran dry.
    #[doc(hidden)]
    pub fn playback_underruns_for_test(&self) -> u64 {
        self.inner.shared.playback_underruns()
    }

    /// Test hook: end the engine threads the way a crash would. Files are not
    /// finalized, the take is not closed and the session is not saved.
    #[doc(hidden)]
    pub fn abort_for_test(&self) {
        let _ = self.inner.tx.send(Msg::Abort);
    }
}

impl EngineControl for Engine {
    fn send(&self, command: EngineCommand) {
        // After shutdown the control thread is gone and commands are dropped.
        let _ = self.inner.tx.send(Msg::Command(command));
    }

    fn poll_events(&self, out: &mut Vec<EngineEvent>) {
        out.extend(self.inner.events.try_iter());
    }

    fn status(&self) -> EngineStatus {
        self.inner.shared.status()
    }

    fn input_meters(&self) -> Arc<MeterBank> {
        self.inner.shared.meters().0
    }

    fn output_meters(&self) -> Arc<MeterBank> {
        self.inner.shared.meters().1
    }
}
