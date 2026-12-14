//! The control thread.
//!
//! It owns the device stream, the [`SessionStore`] and every state machine, and it
//! is the only thread that commits [`SessionEvent`]s. Commands are handled one at a
//! time; while it waits for the writer thread (take start and stop) it keeps
//! processing the writer's other events, and nothing a front end polls depends on
//! it being responsive: status comes from atomics.

use crate::backend::{AudioBackend, AudioStream, StreamCallbacks, StreamError};
use crate::capture::{CaptureShared, capture_pair};
use crate::engine::{DeviceSlots, EngineConfig, Msg, Shared};
use crate::peaks::{PeakRebuilder, RebuildJob};
use crate::playback::{PlaybackShared, ReaderCmd, ReaderEvent, playback_pair, spawn_reader};
use crate::writer::{self, FinishCause, TakeSpec, TrackSpec, WriterCmd, WriterConfig, WriterEvent};
use crossbeam_channel::{Receiver, Sender, bounded, never, select};
use oldaw_core::engine_api::{
    Alert, AlertKind, DeviceConfig, DeviceState, EngineCommand, EngineEvent, NewSession, Severity,
    TransportState,
};
use oldaw_core::journal::{OpenReport, SessionStore};
use oldaw_core::meter::MeterBank;
use oldaw_core::peaks::peak_path_for;
use oldaw_core::session::{
    AUDIO_DIR, Dropout, DropoutKind, MarkerKind, Take, TakeFile, TakeStatus,
};
use oldaw_core::time::{bytes_per_second, format_duration_coarse};
use oldaw_core::{Session, SessionEvent, TakeId, TrackId};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How often timers are looked at when nothing else happens.
const TICK: Duration = Duration::from_millis(50);
/// A running stream that delivers nothing for this long has stalled.
const STALL_TIMEOUT: Duration = Duration::from_millis(1000);
/// A freshly opened stream gets this long to deliver its first block.
const FIRST_BLOCK_TIMEOUT: Duration = Duration::from_secs(5);
const WRITER_START_TIMEOUT: Duration = Duration::from_secs(30);
const WRITER_STOP_TIMEOUT: Duration = Duration::from_secs(120);
const DISK_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// Warn when less than this much recording time is left.
const DISK_LOW_SECS: u64 = 600;
/// Stop recording when less than this much time...
const DISK_RESERVE_SECS: u64 = 30;
/// ...or this much space is left, whichever is more.
const DISK_RESERVE_BYTES: u64 = 256 << 20;
const DROPOUT_ALERT_INTERVAL: Duration = Duration::from_secs(2);
const XRUN_COMMIT_INTERVAL: Duration = Duration::from_secs(1);
/// How often a lost device is tried again.
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

mod console;
mod export;
mod preflight;
mod transport;

/// The control thread's end of a playback half.
struct PlaybackLink {
    shared: Arc<PlaybackShared>,
    tx: Sender<ReaderCmd>,
    events: Receiver<ReaderEvent>,
    join: Option<JoinHandle<()>>,
}

/// A device that went away and is being looked for.
struct Reconnect {
    config: DeviceConfig,
    next_try: Instant,
    /// A take was cut short: record again as soon as the device is back.
    resume: bool,
}

/// The longest the writer test hook holds the writer up when the loss it waits
/// for never comes (the device stopped delivering).
const TEST_PAUSE_LIMIT: Duration = Duration::from_secs(60);

/// The control thread's end of a capture half.
struct CaptureLink {
    shared: Arc<CaptureShared>,
    tx: Sender<WriterCmd>,
    events: Receiver<WriterEvent>,
    join: Option<JoinHandle<()>>,
}

struct OpenDevice {
    config: DeviceConfig,
    sample_rate: u32,
    /// `None` after the device was lost.
    stream: Option<Box<dyn AudioStream>>,
    capture: Option<CaptureLink>,
    playback: Option<PlaybackLink>,
    errors: Receiver<StreamError>,
    /// Keeps the error channel connected while the stream is gone.
    _errors_tx: Sender<StreamError>,
    lost: bool,
    stalled: bool,
    /// Watchdog: last seen stream position and when it last moved.
    watch_frames: u64,
    watch_since: Instant,
}

/// A take the writer has been asked to start.
struct PendingTake {
    id: TakeId,
    number: u32,
    family_uid: Uuid,
    files: Vec<(TrackId, String)>,
}

/// The take being recorded.
struct Recording {
    id: TakeId,
    number: u32,
    timeline_start: u64,
    first_stream_frame: u64,
    files: usize,
    durable_frames: u64,
}

/// What recovery found for one interrupted take.
struct TakeRecovery {
    event: SessionEvent,
    number: u32,
    files_total: usize,
    files_ok: usize,
    frames: u64,
}

struct StoppedGuard(Arc<Shared>);

impl Drop for StoppedGuard {
    fn drop(&mut self) {
        self.0.mark_stopped();
    }
}

pub(crate) fn run(
    config: EngineConfig,
    backends: Vec<Arc<dyn AudioBackend>>,
    rx: Receiver<Msg>,
    events: Sender<EngineEvent>,
    shared: Arc<Shared>,
) {
    // Whatever happens on this thread, `wait_stopped` must not hang.
    let _guard = StoppedGuard(shared.clone());
    let mut service = Service {
        pre_record_secs: config.pre_record_secs,
        config,
        backends,
        rx,
        events,
        shared,
        store: None,
        device: None,
        starting: None,
        rec: None,
        disk_checked: None,
        disk_low_warned: false,
        dropouts_pending: 0,
        dropout_frames_pending: 0,
        dropout_alert_at: None,
        xrun_commit_at: None,
        playing: false,
        loop_range: None,
        reader_token: 0,
        reconnect: None,
        reconnect_interval: Some(RECONNECT_INTERVAL),
        quiet: false,
        rebuilder: match PeakRebuilder::spawn() {
            Ok(rebuilder) => Some(rebuilder),
            Err(e) => {
                log::warn!("no thread to rebuild waveform peaks ({e}); recording is not affected");
                None
            }
        },
        exports: Vec::new(),
        console: None,
        console_search: None,
    };
    service.main_loop();
}

struct Service {
    config: EngineConfig,
    backends: Vec<Arc<dyn AudioBackend>>,
    rx: Receiver<Msg>,
    events: Sender<EngineEvent>,
    shared: Arc<Shared>,
    store: Option<SessionStore>,
    device: Option<OpenDevice>,
    starting: Option<PendingTake>,
    rec: Option<Recording>,
    pre_record_secs: u32,
    disk_checked: Option<Instant>,
    disk_low_warned: bool,
    dropouts_pending: u64,
    dropout_frames_pending: u64,
    dropout_alert_at: Option<Instant>,
    xrun_commit_at: Option<Instant>,
    /// Playback is running (transport `Playing`).
    playing: bool,
    loop_range: Option<(u64, u64)>,
    /// Numbers the commands sent to the reader thread.
    reader_token: u64,
    /// Set while a lost device is being looked for.
    reconnect: Option<Reconnect>,
    /// `None` disables automatic reconnection (tests).
    reconnect_interval: Option<Duration>,
    /// Alerts are only logged (during automatic reconnection attempts).
    quiet: bool,
    /// Background thread that regenerates waveform peak files; `None` when it
    /// could not be started (peaks are a cache, the engine works without).
    rebuilder: Option<PeakRebuilder>,
    /// Export worker threads that may still be running.
    exports: Vec<JoinHandle<()>>,
    /// Link to the mixing console while the open session has one configured.
    console: Option<console::ActiveConsole>,
    /// A console search running in the background.
    console_search: Option<console::Search>,
}

impl Service {
    // ------------------------------------------------------------------
    // Main loop
    // ------------------------------------------------------------------

    fn main_loop(&mut self) {
        loop {
            let (writer_rx, error_rx) = match &self.device {
                Some(dev) => (
                    dev.capture
                        .as_ref()
                        .map(|c| c.events.clone())
                        .unwrap_or_else(never),
                    dev.errors.clone(),
                ),
                None => (never(), never()),
            };
            select! {
                recv(self.rx) -> msg => match msg {
                    Ok(Msg::Command(EngineCommand::Shutdown)) | Ok(Msg::HandlesGone) | Err(_) => {
                        self.shutdown();
                        return;
                    }
                    Ok(Msg::Abort) => {
                        self.abort();
                        return;
                    }
                    Ok(Msg::PauseWriterUntilDropped(frames)) => {
                        if let Some(link) = self.capture() {
                            let dropped = link.shared.dropped_frames.load(Ordering::Relaxed);
                            let _ = link.tx.send(WriterCmd::PauseUntilDropped {
                                dropped_total: dropped + frames,
                                limit: TEST_PAUSE_LIMIT,
                            });
                        }
                    }
                    Ok(Msg::ReconnectInterval(interval)) => self.reconnect_interval = interval,
                    Ok(Msg::Command(command)) => self.command(command),
                },
                recv(writer_rx) -> event => match event {
                    Ok(event) => self.on_writer_event(event),
                    Err(_) => self.on_writer_gone(),
                },
                recv(error_rx) -> error => {
                    if let Ok(error) = error {
                        self.on_stream_error(error);
                    }
                }
                default(TICK) => {}
            }
            // Peaks are rebuilt only while nothing is being recorded.
            if let Some(rebuilder) = &self.rebuilder {
                rebuilder.set_paused(self.rec.is_some() || self.starting.is_some());
            }
            self.tick();
        }
    }

    fn command(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::RefreshDevices => self.refresh_devices(),
            EngineCommand::OpenDevice { config } => {
                // The operator takes over from the automatic reconnection.
                self.reconnect = None;
                self.open_device(config);
            }
            EngineCommand::CloseDevice => {
                if self.reconnect.take().is_some() && self.device.is_none() {
                    self.shared.set_device(DeviceState::Closed);
                    self.emit(EngineEvent::DeviceClosed);
                }
                self.close_device();
            }
            EngineCommand::NewSession { session } => self.new_session(session),
            EngineCommand::OpenSession { file } => self.open_session(file),
            EngineCommand::SaveSession => self.save_session(),
            EngineCommand::CloseSession => {
                if self.store.is_some() {
                    self.close_session();
                }
            }
            EngineCommand::Edit { event } => self.edit(event),
            EngineCommand::Record => self.record(),
            EngineCommand::Stop => self.stop(),
            EngineCommand::AddMarker { name } => self.add_marker(name),
            EngineCommand::SetPreRecordSecs { secs } => {
                self.pre_record_secs = secs;
                if let Some(link) = self.capture() {
                    let _ = link.tx.send(WriterCmd::SetPreRecordSecs(secs));
                }
            }
            EngineCommand::ClearClips => {
                let (inputs, outputs) = self.shared.meters();
                inputs.clear_all_clips();
                outputs.clear_all_clips();
            }
            EngineCommand::Play => self.play(),
            EngineCommand::Locate { position } => self.locate(position),
            EngineCommand::SetLoop { range } => self.set_loop(range),
            EngineCommand::RunPreflight => self.run_preflight(),
            EngineCommand::FindConsoles { quiet } => self.find_consoles(quiet),
            EngineCommand::CancelConsoleSearch => self.cancel_console_search(),
            EngineCommand::Export { request } => self.export(request),
            // Handled by the main loop.
            EngineCommand::Shutdown => {}
        }
    }

    fn tick(&mut self) {
        self.console_tick();
        self.watchdog();
        self.playback_tick();
        self.flush_dropout_alert();
        if self
            .disk_checked
            .is_none_or(|t| t.elapsed() >= DISK_CHECK_INTERVAL)
        {
            self.check_disk();
        }
    }

    // ------------------------------------------------------------------
    // Small helpers
    // ------------------------------------------------------------------

    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn alert(&self, severity: Severity, kind: AlertKind, message: impl Into<String>) {
        let message = message.into();
        if self.quiet {
            log::debug!("(reconnecting) {kind:?}: {message}");
            return;
        }
        match severity {
            Severity::Info => log::info!("{kind:?}: {message}"),
            Severity::Warning => log::warn!("{kind:?}: {message}"),
            Severity::Critical => log::error!("{kind:?}: {message}"),
        }
        self.emit(EngineEvent::Alert {
            alert: Alert {
                severity,
                kind,
                message,
            },
        });
    }

    fn reject(&self, message: impl Into<String>) {
        self.alert(Severity::Warning, AlertKind::CommandRejected, message);
    }

    fn capture(&self) -> Option<&CaptureLink> {
        self.device.as_ref().and_then(|d| d.capture.as_ref())
    }

    /// Journal and apply an event, then broadcast it.
    fn commit(&mut self, event: SessionEvent) -> Result<u64, String> {
        let store = self
            .store
            .as_mut()
            .ok_or_else(|| "no session is open".to_string())?;
        let seq = store.commit(event.clone()).map_err(|e| e.to_string())?;
        self.after_commit(&event);
        self.emit(EngineEvent::Session { seq, event });
        Ok(seq)
    }

    /// Commit an event the engine itself produced. A failure here means the session
    /// journal cannot be written, which the operator must know about.
    fn commit_own(&mut self, event: SessionEvent, what: &str) -> bool {
        match self.commit(event) {
            Ok(_) => true,
            Err(e) => {
                self.alert(
                    Severity::Critical,
                    AlertKind::WriteError,
                    format!(
                        "The session journal could not record the {what}: {e}. Audio already \
                         written is safe; check the session drive before recording further."
                    ),
                );
                false
            }
        }
    }

    fn duration_text(&self, frames: u64) -> String {
        let rate = self
            .store
            .as_ref()
            .map(|s| s.session().sample_rate.hz())
            .or(self.device.as_ref().map(|d| d.sample_rate))
            .unwrap_or(48_000)
            .max(1);
        format_duration_coarse(frames / rate as u64)
    }

    /// Timeline position of the record head while recording, otherwise the playhead.
    fn current_position(&self) -> u64 {
        match (&self.rec, self.capture()) {
            (Some(rec), Some(link)) => {
                let delivered = link.shared.stream_frames.load(Ordering::Acquire);
                rec.timeline_start + delivered.saturating_sub(rec.first_stream_frame)
            }
            _ => self.shared.playhead.load(Ordering::Relaxed),
        }
    }

    // ------------------------------------------------------------------
    // Devices
    // ------------------------------------------------------------------

    fn refresh_devices(&mut self) {
        let mut devices = Vec::new();
        for backend in &self.backends {
            match backend.devices() {
                Ok(mut list) => devices.append(&mut list),
                Err(e) => self.alert(
                    Severity::Warning,
                    AlertKind::Other,
                    format!(
                        "Could not list the {} audio devices: {e}. Check the audio system and \
                         refresh the device list.",
                        backend.name()
                    ),
                ),
            }
        }
        self.emit(EngineEvent::Devices { devices });
    }

    fn open_device(&mut self, config: DeviceConfig) {
        if self.device.is_some() {
            self.close_device();
        }
        let name = config.device.to_string();
        let rate = config.sample_rate.hz();
        let Some(backend) = self
            .backends
            .iter()
            .find(|b| b.name() == config.device.backend)
            .cloned()
        else {
            self.reject(format!(
                "Cannot open {name}: this build has no \"{}\" audio backend. Refresh the device \
                 list and pick a listed device.",
                config.device.backend
            ));
            return;
        };
        if config.inputs == 0 && config.outputs == 0 {
            self.reject(format!(
                "Cannot open {name} with no inputs and no outputs. Choose how many channels to use."
            ));
            return;
        }
        if let Some(store) = &self.store {
            let session_rate = store.session().sample_rate.hz();
            if session_rate != rate {
                self.alert(
                    Severity::Warning,
                    AlertKind::SampleRateMismatch,
                    format!(
                        "The session is {session} but {name} was asked to run at {asked}. Open \
                         the device at {session}, or create a session at {asked}.",
                        session = oldaw_core::khz(session_rate),
                        asked = oldaw_core::khz(rate),
                    ),
                );
                return;
            }
        }
        let info = match backend.devices() {
            Ok(list) => list.into_iter().find(|d| d.id == config.device),
            Err(e) => {
                self.reject(format!(
                    "Cannot open {name}: the device list could not be read ({e}). Check the audio \
                     system and try again."
                ));
                return;
            }
        };
        let Some(info) = info else {
            self.reject(format!(
                "Cannot open {name}: the device is not present. Check that it is connected (for \
                 Dante: that Dante Virtual Soundcard is started) and refresh the device list."
            ));
            return;
        };
        if let Some(current) = info.current_sample_rate
            && current != rate
        {
            // The rate of an audio-over-IP device belongs to the network clock.
            // Changing it from here would disturb the console; ask the operator.
            self.alert(
                Severity::Warning,
                AlertKind::SampleRateMismatch,
                format!(
                    "{name} is running at {current} but {asked} was requested. OpenLiveDAW \
                     does not change a device's sample rate: use a {current} session, or set \
                     the console / network clock to {asked}.",
                    current = oldaw_core::khz(current),
                    asked = oldaw_core::khz(rate),
                ),
            );
            return;
        }
        if !info.sample_rates.is_empty() && !info.sample_rates.contains(&rate) {
            self.alert(
                Severity::Warning,
                AlertKind::SampleRateMismatch,
                format!(
                    "{name} does not support {}. Choose one of the rates the device \
                     offers, or use another device.",
                    oldaw_core::khz(rate)
                ),
            );
            return;
        }
        if config.inputs > info.max_inputs || config.outputs > info.max_outputs {
            self.reject(format!(
                "Cannot open {name} with {} inputs and {} outputs: it has {} inputs and {} \
                 outputs. Reduce the channel count.",
                config.inputs, config.outputs, info.max_inputs, info.max_outputs
            ));
            return;
        }

        let input_meters = Arc::new(MeterBank::new(config.inputs as usize));
        let output_meters = Arc::new(MeterBank::new(config.outputs as usize));
        let (error_tx, errors) = bounded::<StreamError>(64);

        // Capture half: ring, writer thread, input callback.
        let mut capture = None;
        let mut input = None;
        if config.inputs > 0 {
            let (producer, consumer) = capture_pair(
                config.inputs as usize,
                rate,
                self.config.ring_secs,
                input_meters.clone(),
            );
            let shared = consumer.shared.clone();
            let writer_config = WriterConfig {
                pre_record_secs: self.pre_record_secs,
                checkpoint_secs: self.config.checkpoint_secs,
                durability: self.config.durability,
            };
            match writer::spawn(consumer, writer_config) {
                Ok(handle) => {
                    capture = Some(CaptureLink {
                        shared,
                        tx: handle.tx,
                        events: handle.events,
                        join: Some(handle.join),
                    });
                    input = Some(producer.into_callback());
                }
                Err(e) => {
                    self.reject(format!(
                        "Cannot open {name}: the disk writer thread could not be started ({e}). \
                         Close other applications and try again."
                    ));
                    return;
                }
            }
        }
        // Playback half: ring, reader thread, output callback.
        let mut playback = None;
        let mut output = None;
        if config.outputs > 0 {
            let (feeder, callback, shared) =
                playback_pair(config.outputs as usize, rate, output_meters.clone());
            match spawn_reader(feeder) {
                Ok(handle) => {
                    playback = Some(PlaybackLink {
                        shared,
                        tx: handle.tx,
                        events: handle.events,
                        join: Some(handle.join),
                    });
                    output = Some(callback);
                }
                Err(e) => {
                    if let Some(link) = capture {
                        Self::stop_writer(link);
                    }
                    self.reject(format!(
                        "Cannot open {name}: the playback reader thread could not be started \
                         ({e}). Close other applications and try again."
                    ));
                    return;
                }
            }
        }
        let callback_tx = error_tx.clone();
        let callbacks = StreamCallbacks {
            input,
            output,
            // Never blocks and never allocates: a full queue drops the report.
            error: Box::new(move |e| {
                let _ = callback_tx.try_send(e);
            }),
        };

        let stream = match backend.open(&config, callbacks) {
            Ok(stream) if stream.sample_rate() == rate => stream,
            Ok(stream) => {
                let actual = stream.sample_rate();
                drop(stream);
                if let Some(link) = capture {
                    Self::stop_writer(link);
                }
                if let Some(link) = playback {
                    Self::stop_reader(link);
                }
                self.alert(
                    Severity::Warning,
                    AlertKind::SampleRateMismatch,
                    format!(
                        "{name} opened at {actual} instead of the requested {asked}, so it \
                         was closed again. Match the session to the device's rate or change the \
                         console / network clock.",
                        actual = oldaw_core::khz(actual),
                        asked = oldaw_core::khz(rate),
                    ),
                );
                return;
            }
            Err(e) => {
                if let Some(link) = capture {
                    Self::stop_writer(link);
                }
                if let Some(link) = playback {
                    Self::stop_reader(link);
                }
                self.reject(format!(
                    "Cannot open {name}: {e}. Check that the device is connected and not in \
                     exclusive use by another application."
                ));
                return;
            }
        };
        let buffer_frames = stream.buffer_frames();

        self.shared.set_slots(DeviceSlots {
            input_meters,
            output_meters,
            capture: capture.as_ref().map(|c| c.shared.clone()),
            playback: playback.as_ref().map(|p| p.shared.clone()),
        });
        self.shared.sample_rate.store(rate, Ordering::Relaxed);
        self.shared
            .input_channels
            .store(config.inputs as u32, Ordering::Relaxed);
        self.shared
            .output_channels
            .store(config.outputs as u32, Ordering::Relaxed);
        self.shared.device_losses.store(0, Ordering::Relaxed);
        self.shared.set_device(DeviceState::Running);
        self.device = Some(OpenDevice {
            config: config.clone(),
            sample_rate: rate,
            stream: Some(stream),
            capture,
            playback,
            errors,
            _errors_tx: error_tx,
            lost: false,
            stalled: false,
            watch_frames: 0,
            watch_since: Instant::now(),
        });
        self.update_gains();
        self.emit(EngineEvent::DeviceOpened {
            config,
            buffer_frames,
        });
    }

    /// Ask a writer thread to finish and wait for it.
    fn stop_writer(mut link: CaptureLink) {
        let _ = link.tx.send(WriterCmd::Shutdown);
        let deadline = Instant::now() + WRITER_STOP_TIMEOUT;
        let exited = loop {
            match link.events.recv_deadline(deadline) {
                Ok(WriterEvent::Exited) => break true,
                Ok(_) => {}
                // Disconnected: the thread is gone. Timed out: it hangs in the disk.
                Err(e) => break e.is_disconnected(),
            }
        };
        match link.join.take() {
            Some(join) if exited => {
                let _ = join.join();
            }
            _ => log::error!("the disk writer did not exit in time and was left behind"),
        }
    }

    fn close_device(&mut self) {
        if self.device.is_none() {
            return;
        }
        self.stop_playback();
        self.stop_take();
        if let Some(mut dev) = self.device.take() {
            // Stop the callbacks first, then let the writer drain and exit.
            dev.stream = None;
            if let Some(link) = dev.capture.take() {
                Self::stop_writer(link);
            }
            if let Some(link) = dev.playback.take() {
                Self::stop_reader(link);
            }
        }
        self.shared.set_device(DeviceState::Closed);
        self.shared.clear_slots();
        self.shared.sample_rate.store(0, Ordering::Relaxed);
        self.shared.input_channels.store(0, Ordering::Relaxed);
        self.shared.output_channels.store(0, Ordering::Relaxed);
        self.emit(EngineEvent::DeviceClosed);
    }

    fn on_stream_error(&mut self, error: StreamError) {
        match error {
            StreamError::DeviceLost(reason) => self.device_lost(&reason),
            StreamError::Xrun => {
                let Some(link) = self.capture() else {
                    return;
                };
                link.shared.xruns.fetch_add(1, Ordering::Relaxed);
                let at = self
                    .rec
                    .as_ref()
                    .map(|rec| (rec.id, self.current_position() - rec.timeline_start));
                // The driver lost audio we never saw; the files stay aligned with
                // what was delivered. Note where, at most once a second.
                if let Some((id, at)) = at
                    && self
                        .xrun_commit_at
                        .is_none_or(|t| t.elapsed() >= XRUN_COMMIT_INTERVAL)
                {
                    self.xrun_commit_at = Some(Instant::now());
                    self.commit_own(
                        SessionEvent::TakeDropout {
                            id,
                            dropout: Dropout {
                                at,
                                frames: 0,
                                kind: DropoutKind::DeviceXrun,
                            },
                        },
                        "driver overload",
                    );
                }
                self.dropouts_pending += 1;
                self.flush_dropout_alert();
            }
            StreamError::Other(message) => self.alert(
                Severity::Warning,
                AlertKind::Other,
                format!(
                    "The audio device reported a problem: {message}. Recording continues; watch \
                     the meters and the dropout counter."
                ),
            ),
        }
    }

    /// The stream ended for good (unplugged, driver stopped).
    fn device_lost(&mut self, reason: &str) {
        let Some(dev) = self.device.as_mut() else {
            return;
        };
        if dev.lost {
            return;
        }
        dev.lost = true;
        // No callback runs after this, so the stream position is final.
        dev.stream = None;
        let name = dev.config.device.to_string();
        self.shared.device_losses.fetch_add(1, Ordering::Relaxed);
        self.shared.set_device(DeviceState::Reconnecting);
        self.abandon_playback();
        let closed = self.close_take_after_device_failure("Device lost");
        let advice = self.begin_reconnect(!closed.is_empty());
        self.alert(
            Severity::Critical,
            AlertKind::DeviceLost,
            format!(
                "The audio device {name} was lost ({reason}). {closed}Check the cable, the \
                 network and Dante Virtual Soundcard. {advice}"
            ),
        );
    }

    /// The stream is still open but delivers nothing.
    fn device_stalled(&mut self) {
        let Some(dev) = self.device.as_mut() else {
            return;
        };
        dev.stalled = true;
        let name = dev.config.device.to_string();
        self.shared.device_losses.fetch_add(1, Ordering::Relaxed);
        self.shared.set_device(DeviceState::Reconnecting);
        self.abandon_playback();
        let closed = self.close_take_after_device_failure("Device stalled");
        let advice = self.begin_reconnect(!closed.is_empty());
        self.alert(
            Severity::Critical,
            AlertKind::DeviceLost,
            format!(
                "The audio device {name} stopped delivering audio. {closed}Check the network \
                 and the console. {advice}"
            ),
        );
    }

    /// Close the running take (if any) because the device stopped. Returns a
    /// sentence for the alert.
    fn close_take_after_device_failure(&mut self, marker: &str) -> &'static str {
        if self.rec.is_none() {
            return "";
        }
        let position = self.current_position();
        if let Some(store) = &self.store {
            let event = store.session().marker_added_event(
                position,
                Some(marker.to_string()),
                MarkerKind::Dropout,
            );
            self.commit_own(event, "device failure marker");
        }
        self.stop_take();
        "The take was closed safely with everything recorded so far. "
    }

    fn watchdog(&mut self) {
        self.try_reconnect();
        let Some(dev) = self.device.as_mut() else {
            return;
        };
        if dev.lost {
            return;
        }
        let Some(link) = dev.capture.as_ref() else {
            return;
        };
        let frames = link.shared.stream_frames.load(Ordering::Acquire);
        let now = Instant::now();
        if frames != dev.watch_frames {
            dev.watch_frames = frames;
            dev.watch_since = now;
            if dev.stalled {
                dev.stalled = false;
                let name = dev.config.device.to_string();
                self.shared.set_device(DeviceState::Running);
                let resume = self.reconnect.take().is_some_and(|r| r.resume);
                self.device_restored(&name, resume);
            }
            return;
        }
        let limit = if frames == 0 {
            FIRST_BLOCK_TIMEOUT
        } else {
            STALL_TIMEOUT
        };
        if !dev.stalled && now.duration_since(dev.watch_since) >= limit {
            self.device_stalled();
        }
    }

    // ------------------------------------------------------------------
    // Session lifecycle
    // ------------------------------------------------------------------

    fn new_session(&mut self, new: NewSession) {
        if self.rec.is_some() {
            self.reject("Cannot create a session while recording. Stop the take first.");
            return;
        }
        if self.store.is_some() {
            self.close_session();
        }
        let mut session = Session::new(new.name.clone(), new.sample_rate, new.sample_format);
        if new.tracks > 0 {
            let event = session.tracks_added_event(new.tracks, 0, "Ch");
            if let Err(e) = session.apply(&event) {
                self.reject(format!("Could not create the session's tracks: {e}."));
                return;
            }
        }
        match SessionStore::create(&new.dir, session) {
            Ok(store) => self.install_session(store, OpenReport::default()),
            Err(e) => self.reject(format!(
                "Could not create the session in {}: {e}. Choose an empty folder on a writable \
                 drive.",
                new.dir.display()
            )),
        }
    }

    fn open_session(&mut self, file: PathBuf) {
        if self.rec.is_some() {
            self.reject("Cannot open a session while recording. Stop the take first.");
            return;
        }
        if self.store.is_some() {
            self.close_session();
        }
        let (mut store, report) = match SessionStore::open(&file) {
            Ok(opened) => opened,
            Err(e) => {
                self.reject(format!(
                    "Could not open the session {}: {e}. Check that the drive is connected and \
                     the file is a session of this application.",
                    file.display()
                ));
                return;
            }
        };

        // Takes that were being recorded when the previous run ended: repair the
        // headers of their files and close them with what is really on disk.
        let mut lines = Vec::new();
        let mut incomplete = false;
        for &id in &report.interrupted_takes {
            let Some(recovery) = recover_take(&store, id) else {
                continue;
            };
            let rate = store.session().sample_rate.hz().max(1) as u64;
            lines.push(format!(
                "take {} was interrupted: {} of {} files recovered, {} of audio",
                recovery.number,
                recovery.files_ok,
                recovery.files_total,
                format_duration_coarse(recovery.frames / rate)
            ));
            incomplete |= recovery.files_ok < recovery.files_total;
            if let Err(e) = store.commit(recovery.event) {
                incomplete = true;
                lines.push(format!("the repair could not be journaled ({e})"));
            }
        }
        if report.used_backup {
            lines.push("the session file was unreadable and the backup copy was used".into());
        }
        if let Some(line) = report.corrupt_line {
            incomplete = true;
            lines.push(format!(
                "the journal was damaged at line {line}; later changes were lost"
            ));
        }
        if report.skipped > 0 {
            lines.push(format!(
                "{} journal records no longer applied and were skipped",
                report.skipped
            ));
        }
        if report.torn_tail && lines.is_empty() {
            lines.push("the last journal record was incomplete and was ignored".into());
        }
        if report.needs_attention()
            && let Err(e) = store.save()
        {
            incomplete = true;
            lines.push(format!("the repaired session could not be saved ({e})"));
        }

        let attention = report.needs_attention();
        self.install_session(store, report);
        if attention {
            let advice = if incomplete {
                "Some material could not be recovered: check the affected takes and the drive \
                 before the show."
            } else {
                "Nothing needs to be done; listen to the end of the recovered take to confirm."
            };
            self.alert(
                if incomplete {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                AlertKind::SessionRecovered,
                format!(
                    "The session was not closed properly last time (crash or power loss): {}. \
                     {advice}",
                    lines.join("; ")
                ),
            );
        }
    }

    fn install_session(&mut self, store: SessionStore, report: OpenReport) {
        self.emit(EngineEvent::SessionOpened {
            session: Box::new(store.session().clone()),
            dir: store.dir().to_path_buf(),
            report,
        });
        self.shared
            .playhead
            .store(store.session().end_frame(), Ordering::Relaxed);
        let session_rate = store.session().sample_rate.hz();
        self.store = Some(store);
        self.update_gains();
        self.restore_loop();
        self.sync_console_link();
        // Waveform caches that are missing, damaged or older than a repaired file.
        self.queue_peak_rebuild(None);
        self.disk_low_warned = false;
        self.check_disk();
        if let Some(dev) = &self.device
            && dev.sample_rate != session_rate
        {
            self.alert(
                Severity::Warning,
                AlertKind::SampleRateMismatch,
                format!(
                    "The session is {session} but the open audio device runs at {device}. \
                     Recording is refused until they match: reopen the device at {session} or \
                     use a {device} session.",
                    session = oldaw_core::khz(session_rate),
                    device = oldaw_core::khz(dev.sample_rate),
                ),
            );
        }
    }

    fn save_session(&mut self) {
        let Some(store) = self.store.as_mut() else {
            self.reject("Nothing to save: no session is open.");
            return;
        };
        if let Err(e) = store.save() {
            self.alert(
                Severity::Critical,
                AlertKind::WriteError,
                format!(
                    "The session could not be saved: {e}. Your changes are still in the journal; \
                     check the session drive."
                ),
            );
        }
    }

    /// Have the peak files of one closed take (or of every closed take) checked
    /// and regenerated in the background where needed.
    fn queue_peak_rebuild(&self, only: Option<TakeId>) {
        let (Some(rebuilder), Some(store)) = (&self.rebuilder, &self.store) else {
            return;
        };
        let jobs = store
            .session()
            .takes
            .iter()
            // Never the take being recorded: the writer thread owns its peak files.
            .filter(|take| take.status != TakeStatus::Recording)
            .filter(|take| self.rec.as_ref().is_none_or(|rec| rec.id != take.id))
            .filter(|take| only.is_none_or(|id| id == take.id))
            .flat_map(|take| take.files.iter())
            .map(|file| RebuildJob {
                audio: store.resolve(&file.path),
                peaks: store.resolve(&peak_path_for(&file.path)),
                frames: file.frames,
            })
            .collect();
        rebuilder.submit(jobs);
    }

    /// Stop rebuilding peak files: the session they belong to is going away.
    fn cancel_peak_rebuild(&self) {
        if let Some(rebuilder) = &self.rebuilder {
            rebuilder.cancel();
        }
    }

    fn close_session(&mut self) {
        self.stop_playback();
        self.stop_take();
        self.cancel_peak_rebuild();
        if self.store.is_some() {
            self.save_session();
        }
        self.store = None;
        self.stop_console_link();
        self.shared.set_disk(None, None);
        self.shared.playhead.store(0, Ordering::Relaxed);
        self.loop_range = None;
        self.shared.set_loop(None);
        if let Some(reconnect) = self.reconnect.as_mut() {
            reconnect.resume = false;
        }
        self.emit(EngineEvent::SessionClosed);
    }

    fn edit(&mut self, event: SessionEvent) {
        if self.store.is_none() {
            self.reject("The edit was not applied: no session is open.");
            return;
        }
        if matches!(
            event,
            SessionEvent::TakeStarted { .. }
                | SessionEvent::TakeProgress { .. }
                | SessionEvent::TakeDropout { .. }
                | SessionEvent::TakeFinished { .. }
        ) {
            self.reject(
                "The edit was not applied: takes are started and closed by the engine itself. \
                 Use Record and Stop.",
            );
            return;
        }
        if let SessionEvent::TakesMoved { starts } = event {
            self.move_takes(starts);
            return;
        }
        match self.commit(event.clone()) {
            Ok(_) => self.console_after_edit(&event),
            Err(e) => self.reject(format!("The edit was not applied: {e}.")),
        }
    }

    fn add_marker(&mut self, name: Option<String>) {
        let Some(store) = &self.store else {
            self.reject("The marker was not added: no session is open.");
            return;
        };
        let position = self.current_position();
        let event = store
            .session()
            .marker_added_event(position, name, MarkerKind::User);
        if let Err(e) = self.commit(event) {
            self.reject(format!("The marker was not added: {e}."));
        }
    }

    // ------------------------------------------------------------------
    // Recording
    // ------------------------------------------------------------------

    fn record(&mut self) {
        if self.rec.is_some() || self.starting.is_some() {
            self.reject("Already recording. Press Stop before starting another take.");
            return;
        }
        // Recording has priority: playback gives way.
        self.stop_playback();
        let Some(store) = &self.store else {
            self.reject("Cannot record: no session is open. Create or open a session first.");
            return;
        };
        let Some(dev) = &self.device else {
            self.reject(
                "Cannot record: no audio device is open. Open the console's audio device first.",
            );
            return;
        };
        let name = dev.config.device.to_string();
        if dev.lost || dev.stalled || dev.stream.is_none() {
            self.reject(format!(
                "Cannot record: the audio device {name} is not delivering audio. Check the \
                 connection and reopen the device."
            ));
            return;
        }
        let Some(link) = &dev.capture else {
            self.reject(format!(
                "Cannot record: {name} was opened without inputs. Reopen it with input channels."
            ));
            return;
        };
        let session = store.session();
        if session.sample_rate.hz() != dev.sample_rate {
            self.alert(
                Severity::Warning,
                AlertKind::SampleRateMismatch,
                format!(
                    "Cannot record: the session is {} but {name} runs at {}. Reopen the \
                     device at the session's rate or use a session at the device's rate.",
                    session.sample_rate,
                    oldaw_core::khz(dev.sample_rate)
                ),
            );
            return;
        }
        let inputs = dev.config.inputs;
        let armed = session.armed_tracks().count();
        let recordable: Vec<_> = session
            .armed_tracks()
            .filter(|t| t.input.is_some_and(|i| i < inputs))
            .collect();
        if recordable.is_empty() {
            if armed == 0 {
                self.reject(
                    "Cannot record: no track is armed with an input. Arm at least one track.",
                );
            } else {
                self.reject(format!(
                    "Cannot record: the armed tracks use inputs beyond the {inputs} channels of \
                     {name}. Assign them to inputs 1-{inputs} or open the device with more \
                     channels."
                ));
            }
            return;
        }
        let bps = bytes_per_second(
            session.sample_rate,
            session.sample_format,
            recordable.len() as u32,
        );
        if let Some(free) = crate::disk::free_bytes(store.dir())
            && free < disk_reserve(bps)
        {
            self.alert(
                Severity::Critical,
                AlertKind::DiskFull,
                format!(
                    "Cannot record: the recording drive has only {} MB free. Free space or move \
                     the session to another drive.",
                    free >> 20
                ),
            );
            return;
        }

        let id = session.next_take_id();
        let number = session.next_take_number();
        let family_uid = Uuid::new_v4();
        let mut taken = HashSet::new();
        let mut files = Vec::with_capacity(recordable.len());
        let mut tracks = Vec::with_capacity(recordable.len());
        for track in &recordable {
            let display = session.track_index(track.id).unwrap_or(0) + 1;
            let file_name = oldaw_core::naming::take_file_name(display, &track.name, number);
            let relative = unique_audio_path(store, &file_name, &taken);
            taken.insert(relative.clone());
            tracks.push(TrackSpec {
                track: track.id,
                name: track.name.clone(),
                number: display as u32,
                channel: track.input.unwrap_or(0) as usize,
                path: store.resolve(&relative),
                peak_path: Some(store.resolve(&peak_path_for(&relative))),
            });
            files.push((track.id, relative));
        }
        let skipped: Vec<usize> = session
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.armed && t.input.is_none_or(|i| i >= inputs))
            .map(|(index, _)| index + 1)
            .collect();
        debug_assert_eq!(skipped.len(), armed - recordable.len());
        let spec = TakeSpec {
            take: id,
            number,
            family_uid,
            project: session.name.clone(),
            sample_rate: session.sample_rate,
            format: match session.sample_format {
                oldaw_core::SampleFormat::Pcm16 => oldaw_bwf::SampleFormat::Pcm16,
                oldaw_core::SampleFormat::Pcm24 => oldaw_bwf::SampleFormat::Pcm24,
                oldaw_core::SampleFormat::Float32 => oldaw_bwf::SampleFormat::Float32,
            },
            timecode_rate: session.frame_rate.rational(),
            drop_frame: session.frame_rate.is_drop_frame(),
            tracks,
        };
        if link.tx.send(WriterCmd::Start(Box::new(spec))).is_err() {
            self.on_writer_gone();
            return;
        }
        self.starting = Some(PendingTake {
            id,
            number,
            family_uid,
            files,
        });
        self.pump_writer(WRITER_START_TIMEOUT, |s| s.starting.is_none());
        if self.starting.take().is_some() {
            self.alert(
                Severity::Critical,
                AlertKind::DiskTooSlow,
                "Recording did not start: the recording drive did not create the take's files in \
                 time. Check the drive and press Record again.",
            );
            return;
        }
        if self.rec.is_some() && !skipped.is_empty() {
            let count = skipped.len();
            self.alert(
                Severity::Warning,
                AlertKind::Other,
                format!(
                    "{count} armed track{} not being recorded (track{} {}): {} input{} beyond \
                     the {inputs} channels of {name}. Reassign the inputs or reopen the device \
                     with more channels.",
                    if count == 1 { " is" } else { "s are" },
                    if count == 1 { "" } else { "s" },
                    number_ranges(&skipped),
                    if count == 1 { "its" } else { "their" },
                    if count == 1 { " is" } else { "s are" },
                ),
            );
        }
    }

    /// Process writer events until `done` holds. Returns whether it does.
    fn pump_writer(&mut self, timeout: Duration, done: impl Fn(&Service) -> bool) -> bool {
        let Some(events) = self.capture().map(|c| c.events.clone()) else {
            return done(self);
        };
        let deadline = Instant::now() + timeout;
        while !done(self) {
            match events.recv_deadline(deadline) {
                Ok(event) => self.on_writer_event(event),
                Err(_) => return done(self),
            }
        }
        true
    }

    fn stop(&mut self) {
        // Stop also withdraws the intent to record again after a device loss.
        if let Some(reconnect) = self.reconnect.as_mut() {
            reconnect.resume = false;
        }
        self.stop_playback();
        self.stop_take();
    }

    /// Close the running take and wait until its files are final.
    fn stop_take(&mut self) {
        if self.rec.is_none() {
            return;
        }
        let Some(link) = self.capture() else {
            self.force_close_take(true, "the disk writer is no longer running");
            return;
        };
        // Everything the device has delivered up to now belongs to the take.
        let at_stream_frame = link.shared.stream_frames.load(Ordering::Acquire);
        if link.tx.send(WriterCmd::Stop { at_stream_frame }).is_err() {
            self.on_writer_gone();
            return;
        }
        if !self.pump_writer(WRITER_STOP_TIMEOUT, |s| s.rec.is_none()) {
            let hung = self.capture().is_some();
            // A writer that hangs in the disk still holds the files: do not touch
            // them, close the take at its last checkpoint.
            self.force_close_take(
                !hung,
                "the recording drive did not finish closing the take's files",
            );
        }
    }

    /// Close the take in the session without the writer's help.
    fn force_close_take(&mut self, inspect_files: bool, why: &str) {
        let Some(rec) = self.rec.take() else {
            return;
        };
        let recovered = if inspect_files {
            self.store.as_ref().and_then(|s| recover_take(s, rec.id))
        } else {
            None
        };
        let (event, frames) = match recovered {
            Some(r) => (r.event, r.frames),
            None => (
                SessionEvent::TakeFinished {
                    id: rec.id,
                    frames: rec.durable_frames,
                    status: TakeStatus::Recovered,
                    file_frames: Vec::new(),
                },
                rec.durable_frames,
            ),
        };
        self.commit_own(event, "end of the take");
        self.after_take(&rec, frames);
        if inspect_files {
            // The writer no longer holds the files (otherwise they are left alone).
            self.queue_peak_rebuild(Some(rec.id));
        }
        self.alert(
            Severity::Critical,
            AlertKind::WriteError,
            format!(
                "Take {} was closed abnormally because {why}. {} of audio is referenced by the \
                 session; anything written after that is still in the files. Check the recording \
                 drive, then reopen the session to verify the take.",
                rec.number,
                self.duration_text(frames)
            ),
        );
    }

    /// Bookkeeping common to every way a take ends.
    fn after_take(&mut self, rec: &Recording, frames: u64) {
        if let Some(store) = self.store.as_mut()
            && let Err(e) = store.save()
        {
            self.alert(
                Severity::Critical,
                AlertKind::WriteError,
                format!(
                    "The session could not be saved after the take: {e}. The take is still in \
                     the journal; check the session drive."
                ),
            );
        }
        self.shared
            .playhead
            .store(rec.timeline_start + frames, Ordering::Relaxed);
        self.shared.set_transport(TransportState::Stopped);
        self.emit(EngineEvent::Transport {
            state: TransportState::Stopped,
        });
        self.check_disk();
    }

    fn on_writer_gone(&mut self) {
        if self.device.is_none() {
            return;
        }
        // Drop the link first: its channel is disconnected and must not be polled.
        if let Some(dev) = self.device.as_mut()
            && let Some(mut link) = dev.capture.take()
            && let Some(join) = link.join.take()
        {
            let _ = join.join();
        }
        self.starting = None;
        if self.rec.is_some() {
            self.force_close_take(true, "the disk writer stopped unexpectedly");
        } else {
            self.alert(
                Severity::Critical,
                AlertKind::Other,
                "The disk writer stopped unexpectedly. The audio device was closed; reopen it \
                 before recording.",
            );
        }
        self.close_device();
    }

    fn on_writer_event(&mut self, event: WriterEvent) {
        match event {
            WriterEvent::Started {
                take,
                started_utc,
                utc_offset_secs,
                time_of_day_frames,
                preroll_frames,
                first_stream_frame,
                failed,
            } => {
                log::info!("take {take} started with {preroll_frames} frames of pre-roll");
                let Some(pending) = self.starting.take_if(|p| p.id == take) else {
                    return;
                };
                let Some(store) = &self.store else {
                    return;
                };
                let session = store.session();
                let timeline_start = session.next_take_start(time_of_day_frames);
                let files: Vec<TakeFile> = pending
                    .files
                    .iter()
                    .filter(|(track, _)| !failed.iter().any(|(f, _)| f == track))
                    .map(|(track, path)| TakeFile {
                        track: *track,
                        path: path.clone(),
                        frames: 0,
                    })
                    .collect();
                let failed_names: Vec<(String, String)> = failed
                    .iter()
                    .map(|(track, reason)| {
                        let name = session
                            .track(*track)
                            .map(|t| t.name.clone())
                            .unwrap_or_else(|| track.to_string());
                        (name, reason.clone())
                    })
                    .collect();
                let file_count = files.len();
                let take_event = SessionEvent::TakeStarted {
                    take: Take {
                        id: pending.id,
                        number: pending.number,
                        name: String::new(),
                        timeline_start,
                        frames: 0,
                        started_utc,
                        utc_offset_secs,
                        time_of_day_frames,
                        status: TakeStatus::Recording,
                        files,
                        dropouts: Vec::new(),
                        family_uid: pending.family_uid,
                    },
                };
                if !self.commit_own(take_event, "start of the take") {
                    // A take the session does not know about must not keep running.
                    if let Some(link) = self.capture() {
                        let at_stream_frame = link.shared.stream_frames.load(Ordering::Acquire);
                        let _ = link.tx.send(WriterCmd::Stop { at_stream_frame });
                    }
                    return;
                }
                if let Some(store) = &self.store {
                    let marker = store.session().marker_added_event(
                        timeline_start,
                        Some(format!("Take {}", pending.number)),
                        MarkerKind::TakeStart { take: pending.id },
                    );
                    self.commit_own(marker, "take marker");
                }
                self.shared
                    .rec_timeline_start
                    .store(timeline_start, Ordering::Release);
                self.shared
                    .rec_first_stream_frame
                    .store(first_stream_frame, Ordering::Release);
                self.shared.set_transport(TransportState::Recording);
                self.rec = Some(Recording {
                    id: pending.id,
                    number: pending.number,
                    timeline_start,
                    first_stream_frame,
                    files: file_count,
                    durable_frames: 0,
                });
                self.emit(EngineEvent::Transport {
                    state: TransportState::Recording,
                });
                for (name, reason) in failed_names {
                    self.alert(
                        Severity::Critical,
                        AlertKind::WriteError,
                        format!(
                            "Track \"{name}\" is NOT being recorded: its file could not be \
                             created ({reason}). The other tracks are recording. Check the \
                             recording drive."
                        ),
                    );
                }
            }
            WriterEvent::StartFailed {
                take,
                reason,
                disk_full,
            } => {
                if self.starting.take_if(|p| p.id == take).is_some() {
                    self.alert(
                        Severity::Critical,
                        if disk_full {
                            AlertKind::DiskFull
                        } else {
                            AlertKind::WriteError
                        },
                        format!(
                            "Recording did not start: the take's files could not be created \
                             ({reason}). Check that the recording drive is connected, writable \
                             and has free space, then press Record again."
                        ),
                    );
                }
            }
            WriterEvent::Durable { take, frames } => {
                if let Some(rec) = self.rec.as_mut().filter(|r| r.id == take) {
                    rec.durable_frames = rec.durable_frames.max(frames);
                    self.commit_own(
                        SessionEvent::TakeProgress { id: take, frames },
                        "progress of the take",
                    );
                }
            }
            WriterEvent::Dropout { take, at, frames } => {
                let rec = self
                    .rec
                    .as_ref()
                    .filter(|r| Some(r.id) == take)
                    .map(|r| (r.id, r.timeline_start));
                if let Some((id, timeline_start)) = rec {
                    self.commit_own(
                        SessionEvent::TakeDropout {
                            id,
                            dropout: Dropout {
                                at,
                                frames,
                                kind: DropoutKind::BufferOverflow,
                            },
                        },
                        "dropout",
                    );
                    if let Some(store) = &self.store {
                        let marker = store.session().marker_added_event(
                            timeline_start + at,
                            Some("Dropout".to_string()),
                            MarkerKind::Dropout,
                        );
                        self.commit_own(marker, "dropout marker");
                    }
                }
                self.dropouts_pending += 1;
                self.dropout_frames_pending += frames;
                self.flush_dropout_alert();
            }
            WriterEvent::TrackFailed {
                take,
                track,
                frames,
                reason,
            } => {
                let name = self
                    .store
                    .as_ref()
                    .and_then(|s| s.session().track(track))
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| track.to_string());
                let position = self
                    .rec
                    .as_ref()
                    .filter(|r| r.id == take)
                    .map(|r| r.timeline_start + frames);
                if let (Some(position), Some(store)) = (position, &self.store) {
                    let marker = store.session().marker_added_event(
                        position,
                        Some(format!("Write error: {name}")),
                        MarkerKind::Dropout,
                    );
                    self.commit_own(marker, "write error marker");
                }
                self.alert(
                    Severity::Critical,
                    AlertKind::WriteError,
                    format!(
                        "Track \"{name}\" stopped recording after {}: writing its file failed \
                         ({reason}). The file was closed and is intact up to that point; the \
                         other tracks keep recording. Check the recording drive.",
                        self.duration_text(frames)
                    ),
                );
            }
            WriterEvent::SyncFailed { take, reason } => self.alert(
                Severity::Critical,
                AlertKind::WriteError,
                format!(
                    "The recording drive reported an error while securing take {take} \
                     ({reason}). Recording continues, but the drive may be failing: stop when \
                     you can and switch to another drive."
                ),
            ),
            WriterEvent::Finished {
                take,
                frames,
                per_track_frames,
                dropouts,
                cause,
            } => {
                let Some(rec) = self.rec.take_if(|r| r.id == take) else {
                    return;
                };
                log::info!("take {take} finished: {frames} frames, {dropouts} dropout(s)");
                let file_frames: Vec<(TrackId, u64)> = per_track_frames
                    .into_iter()
                    .filter(|(_, n)| *n != frames)
                    .collect();
                self.commit_own(
                    SessionEvent::TakeFinished {
                        id: take,
                        frames,
                        status: TakeStatus::Complete,
                        file_frames,
                    },
                    "end of the take",
                );
                self.after_take(&rec, frames);
                // A track that failed or a full disk leaves a peak file to redo.
                self.queue_peak_rebuild(Some(rec.id));
                match cause {
                    FinishCause::Requested => {}
                    FinishCause::DiskFull => self.alert(
                        Severity::Critical,
                        AlertKind::DiskFull,
                        format!(
                            "The recording drive is full. Recording stopped and take {} was \
                             closed safely with {} of audio. Free space or switch to another \
                             drive, then press Record again.",
                            rec.number,
                            self.duration_text(frames)
                        ),
                    ),
                    FinishCause::AllTracksFailed => self.alert(
                        Severity::Critical,
                        AlertKind::WriteError,
                        format!(
                            "Recording stopped: none of the files of take {} could be written \
                             any more. {} of audio was closed safely. Check that the recording \
                             drive is still connected, then press Record again.",
                            rec.number,
                            self.duration_text(frames)
                        ),
                    ),
                }
            }
            WriterEvent::NotRecording | WriterEvent::Exited => {}
        }
    }

    /// Raise at most one dropout alert every two seconds, with a count.
    fn flush_dropout_alert(&mut self) {
        if self.dropouts_pending == 0
            || self
                .dropout_alert_at
                .is_some_and(|t| t.elapsed() < DROPOUT_ALERT_INTERVAL)
        {
            return;
        }
        let count = std::mem::take(&mut self.dropouts_pending);
        let frames = std::mem::take(&mut self.dropout_frames_pending);
        self.dropout_alert_at = Some(Instant::now());
        let rate = self
            .device
            .as_ref()
            .map(|d| d.sample_rate)
            .unwrap_or(48_000);
        let message = if frames > 0 {
            format!(
                "{count} dropout(s): {} ms of input were lost and replaced by silence because \
                 the disk could not keep up. Check the recording drive (speed, other \
                 activity) or record fewer tracks.",
                frames * 1000 / rate.max(1) as u64
            )
        } else {
            format!(
                "{count} audio driver overload(s): the device lost audio before it reached \
                 OpenLiveDAW. Increase the device buffer size and close other audio applications."
            )
        };
        self.alert(Severity::Warning, AlertKind::Dropout, message);
    }

    // ------------------------------------------------------------------
    // Disk monitor
    // ------------------------------------------------------------------

    fn check_disk(&mut self) {
        self.disk_checked = Some(Instant::now());
        let Some(store) = &self.store else {
            self.shared.set_disk(None, None);
            return;
        };
        let session = store.session();
        let tracks = match &self.rec {
            Some(rec) => rec.files,
            None => session.armed_tracks().count(),
        };
        let bps = bytes_per_second(session.sample_rate, session.sample_format, tracks as u32);
        let free = crate::disk::free_bytes(store.dir());
        let remaining = free.and_then(|f| (bps > 0).then(|| f / bps));
        self.shared.set_disk(free, remaining);

        if let Some(secs) = remaining {
            if secs < DISK_LOW_SECS {
                if !self.disk_low_warned {
                    self.disk_low_warned = true;
                    self.alert(
                        Severity::Warning,
                        AlertKind::DiskSpaceLow,
                        format!(
                            "About {} of recording time is left on the recording drive at \
                             {tracks} tracks. Free space, disarm unused tracks or plan to switch \
                             drives.",
                            format_duration_coarse(secs)
                        ),
                    );
                }
            } else if secs > DISK_LOW_SECS + DISK_LOW_SECS / 5 {
                self.disk_low_warned = false;
            }
        }
        if self.rec.is_some()
            && let Some(free) = free
            && free < disk_reserve(bps)
        {
            // Stop while there is still room to close every file properly.
            let number = self.rec.as_ref().map(|r| r.number).unwrap_or(0);
            self.stop_take();
            self.alert(
                Severity::Critical,
                AlertKind::DiskFull,
                format!(
                    "The recording drive is almost full ({} MB left). Recording stopped and \
                     take {number} was closed safely. Free space or switch to another drive, \
                     then press Record again.",
                    free >> 20
                ),
            );
        }
    }

    // ------------------------------------------------------------------
    // Ending
    // ------------------------------------------------------------------

    fn shutdown(&mut self) {
        self.reconnect = None;
        self.stop_playback();
        self.stop_take();
        self.cancel_peak_rebuild();
        if self.store.is_some() {
            self.save_session();
        }
        self.close_device();
        self.reap_exports(true);
        self.store = None;
        self.console = None;
        self.console_search = None;
        self.emit(EngineEvent::Stopped);
    }

    /// Test hook: end like a crash. No file is finalized, no take is closed, the
    /// session is not saved.
    fn abort(&mut self) {
        if let Some(mut dev) = self.device.take() {
            if let Some(mut link) = dev.capture.take() {
                let _ = link.tx.send(WriterCmd::Abort);
                if let Some(join) = link.join.take() {
                    let _ = join.join();
                }
            }
            dev.stream = None;
        }
        self.cancel_peak_rebuild();
        self.store = None;
        self.rec = None;
        self.emit(EngineEvent::Stopped);
    }
}

/// Space kept free on the recording drive: 30 s of audio or 256 MiB, whichever is
/// more.
fn disk_reserve(bytes_per_second: u64) -> u64 {
    (DISK_RESERVE_SECS * bytes_per_second).max(DISK_RESERVE_BYTES)
}

/// A session-relative path for a new audio file that collides neither with a file
/// on disk nor with another file of the same take.
fn unique_audio_path(store: &SessionStore, file_name: &str, taken: &HashSet<String>) -> String {
    let free = |relative: &String| !taken.contains(relative) && !store.resolve(relative).exists();
    let relative = format!("{AUDIO_DIR}/{file_name}");
    if free(&relative) {
        return relative;
    }
    let (stem, extension) = file_name.rsplit_once('.').unwrap_or((file_name, "wav"));
    (2u32..)
        .map(|n| format!("{AUDIO_DIR}/{stem}_{n}.{extension}"))
        .find(free)
        .unwrap_or(relative)
}

/// Repair the files of a take that was never closed and build the event that closes
/// it with what is really on disk: the take's length is the shortest recovered file,
/// longer or missing files are listed individually.
/// One-based track numbers as ranges for a message: "3, 5–7, 33–48" (at most four ranges,
/// then "+ n more").
fn number_ranges(numbers: &[usize]) -> String {
    let mut parts: Vec<(usize, usize)> = Vec::new();
    for &n in numbers {
        match parts.last_mut() {
            Some((_, end)) if *end + 1 == n => *end = n,
            _ => parts.push((n, n)),
        }
    }
    let shown = parts.len().min(4);
    let mut text = parts[..shown]
        .iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}–{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let rest: usize = parts[shown..].iter().map(|(a, b)| b - a + 1).sum();
    if rest > 0 {
        text.push_str(&format!(" + {rest} more"));
    }
    text
}

fn recover_take(store: &SessionStore, id: TakeId) -> Option<TakeRecovery> {
    let take = store.session().take(id)?;
    let lengths: Vec<(TrackId, Option<u64>)> = take
        .files
        .iter()
        .map(|file| {
            let path = store.resolve(&file.path);
            let frames = if path.exists() {
                match oldaw_bwf::recover(&path) {
                    Ok(report) => Some(report.frames_after),
                    Err(e) => {
                        log::warn!("cannot recover {}: {e}", path.display());
                        None
                    }
                }
            } else {
                log::warn!("missing audio file {}", path.display());
                None
            };
            (file.track, frames)
        })
        .collect();
    let files_ok = lengths.iter().filter(|(_, n)| n.is_some()).count();
    let frames = lengths.iter().filter_map(|(_, n)| *n).min().unwrap_or(0);
    let file_frames = lengths
        .iter()
        .map(|(track, n)| (*track, n.unwrap_or(0)))
        .filter(|(_, n)| *n != frames)
        .collect();
    Some(TakeRecovery {
        event: SessionEvent::TakeFinished {
            id,
            frames,
            // A take none of whose files survived cannot be called recovered.
            status: if files_ok > 0 {
                TakeStatus::Recovered
            } else {
                TakeStatus::Failed
            },
            file_frames,
        },
        number: take.number,
        files_total: lengths.len(),
        files_ok,
        frames,
    })
}
