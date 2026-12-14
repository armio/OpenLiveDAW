//! An in-memory engine for exercising the whole UI without audio hardware.
//!
//! [`DemoCore`] is the deterministic state machine (commands in, events out, time advanced
//! explicitly) and is what the unit tests drive. [`DemoEngine`] wraps it in a background
//! thread and implements [`EngineControl`], the only interface the UI knows. The real engine
//! replaces it behind the same trait.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Local, Timelike, Utc};
use oldaw_core::color::{DEFAULT_TRACK_PALETTE, NEUTRAL_TRACK_COLOR};
use oldaw_core::engine_api::{
    Alert, AlertKind, CheckStatus, ConsoleSearch, ConsoleSearchReason, ConsoleState, DeviceConfig,
    DeviceId, DeviceInfo, DeviceState, DiscoveredConsole, EngineCommand, EngineControl,
    EngineEvent, EngineStatus, ExportFormat, NewSession, PreflightCheck, Severity, TransportState,
};
use oldaw_core::meter::{MeterBank, db_to_linear};
use oldaw_core::naming::take_file_name;
use oldaw_core::session::ConsoleConfig;
use oldaw_core::time::bytes_per_second;
use oldaw_core::{
    ConsoleChannelKind, ConsoleSource, Dropout, DropoutKind, Frames, MarkerKind, Rgb, SampleFormat,
    SampleRate, Session, SessionEvent, Take, TakeFile, TakeId, TakeStatus, Track, TrackId,
};
use uuid::Uuid;

/// How often the background thread advances the simulation.
const TICK: Duration = Duration::from_millis(10);
/// Recording checkpoints (`TakeProgress`) are emitted this often.
const PROGRESS_INTERVAL_SECS: f64 = 1.0;
/// Free space reported at start: about 5 h 12 min of 48 tracks at 48 kHz / 24 bit.
const DISK_FREE_AT_START: u64 = 129_400_000_000;

/// What a channel sounds like, for plausible meter movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Voice {
    /// Short loud hits on a beat pattern (`every` sixteenths, at `offset`).
    Hit { every: u32, offset: u32 },
    /// Sustained notes that change every beat or two.
    Sustain,
    /// Phrases with pauses, like a singer.
    Phrase,
    /// Steady programme material (playback tracks, pads).
    Steady,
    /// Low-level ambience.
    Ambient,
    /// Nothing plugged in.
    Silent,
}

/// One line of the demo stage plot.
struct PlotLine {
    name: &'static str,
    /// Index into [`DEFAULT_TRACK_PALETTE`]; `8` means the neutral colour.
    color: usize,
    voice: Voice,
    /// Typical peak level in dBFS.
    level_db: f32,
}

const fn line(name: &'static str, color: usize, voice: Voice, level_db: f32) -> PlotLine {
    PlotLine {
        name,
        color,
        voice,
        level_db,
    }
}

/// A 48-channel festival stage plot. The colour index groups the channels (the drum kit
/// alone uses four colours, so the first screen of any view shows that colours differ).
const STAGE_PLOT: [PlotLine; 48] = [
    line(
        "Kick In",
        0,
        Voice::Hit {
            every: 4,
            offset: 0,
        },
        -6.0,
    ),
    line(
        "Kick Out",
        0,
        Voice::Hit {
            every: 4,
            offset: 0,
        },
        -9.0,
    ),
    line(
        "Snare Top",
        5,
        Voice::Hit {
            every: 8,
            offset: 4,
        },
        -4.0,
    ),
    line(
        "Snare Bot",
        5,
        Voice::Hit {
            every: 8,
            offset: 4,
        },
        -12.0,
    ),
    line(
        "Hi-Hat",
        3,
        Voice::Hit {
            every: 2,
            offset: 0,
        },
        -18.0,
    ),
    line(
        "Rack Tom 1",
        2,
        Voice::Hit {
            every: 32,
            offset: 26,
        },
        -10.0,
    ),
    line(
        "Rack Tom 2",
        2,
        Voice::Hit {
            every: 32,
            offset: 28,
        },
        -10.0,
    ),
    line(
        "Floor Tom",
        2,
        Voice::Hit {
            every: 32,
            offset: 30,
        },
        -9.0,
    ),
    line(
        "Ride",
        3,
        Voice::Hit {
            every: 4,
            offset: 2,
        },
        -22.0,
    ),
    line(
        "OH L",
        1,
        Voice::Hit {
            every: 2,
            offset: 0,
        },
        -14.0,
    ),
    line(
        "OH R",
        1,
        Voice::Hit {
            every: 2,
            offset: 0,
        },
        -15.0,
    ),
    line(
        "Congas",
        1,
        Voice::Hit {
            every: 3,
            offset: 1,
        },
        -16.0,
    ),
    line("Bass DI", 7, Voice::Sustain, -10.0),
    line("Bass Mic", 7, Voice::Sustain, -13.0),
    line("Gtr 1", 4, Voice::Sustain, -12.0),
    line("Gtr 2", 4, Voice::Sustain, -14.0),
    line("Ac Gtr", 4, Voice::Phrase, -16.0),
    line("Keys L", 3, Voice::Sustain, -15.0),
    line("Keys R", 3, Voice::Sustain, -15.0),
    line("Piano L", 3, Voice::Phrase, -14.0),
    line("Piano R", 3, Voice::Phrase, -14.0),
    line("Organ Lo", 3, Voice::Steady, -20.0),
    line("Organ Hi", 3, Voice::Steady, -18.0),
    line("Synth L", 3, Voice::Steady, -17.0),
    line("Synth R", 3, Voice::Steady, -17.0),
    line("Tracks L", 8, Voice::Steady, -13.0),
    line("Tracks R", 8, Voice::Steady, -13.0),
    line(
        "Click",
        8,
        Voice::Hit {
            every: 4,
            offset: 0,
        },
        -20.0,
    ),
    line("Sax", 2, Voice::Phrase, -12.0),
    line("Trumpet", 2, Voice::Phrase, -10.0),
    line("Trombone", 2, Voice::Phrase, -13.0),
    line("Vox Lead", 5, Voice::Phrase, -8.0),
    line("Vox BV 1", 6, Voice::Phrase, -14.0),
    line("Vox BV 2", 6, Voice::Phrase, -15.0),
    line("Vox BV 3", 6, Voice::Phrase, -16.0),
    line("Vox Gtr", 6, Voice::Phrase, -15.0),
    line("Vox Keys", 6, Voice::Phrase, -17.0),
    line("Vox Drums", 6, Voice::Phrase, -18.0),
    line("Guest Vox", 5, Voice::Silent, -60.0),
    line("Guest Inst", 4, Voice::Silent, -60.0),
    line("Talkback", 8, Voice::Silent, -60.0),
    line("Audience L", 1, Voice::Ambient, -28.0),
    line("Audience R", 1, Voice::Ambient, -29.0),
    line("Room L", 1, Voice::Ambient, -32.0),
    line("Room R", 1, Voice::Ambient, -32.0),
    line("FX Ret L", 7, Voice::Steady, -26.0),
    line("FX Ret R", 7, Voice::Steady, -26.0),
    line("Spare 48", 8, Voice::Silent, -60.0),
];

/// Channel whose demo level occasionally reaches full scale (Snare Top).
const HOT_CHANNEL: usize = 2;

fn plot_color(index: usize) -> Rgb {
    DEFAULT_TRACK_PALETTE
        .get(index)
        .copied()
        .unwrap_or(NEUTRAL_TRACK_COLOR)
}

/// Something the demo does by itself at a given time, to exercise alerts.
#[derive(Clone, Debug, PartialEq)]
pub enum DemoAction {
    /// Emit this alert.
    Alert(Alert),
    /// Simulate a dropout: counter, critical alert and (while recording) a take dropout.
    Dropout,
}

/// Start-up parameters of the demo engine.
#[derive(Clone, Debug)]
pub struct DemoConfig {
    /// Number of tracks (and device input channels).
    pub tracks: u16,
    /// Start with two finished takes and a few markers, as after a soundcheck.
    pub prepopulate: bool,
    /// `(seconds after start, action)` pairs, ascending.
    pub script: Vec<(f64, DemoAction)>,
    /// Start with the demo session open (off shows the "No session open" state).
    pub open_session: bool,
    /// Start with the audio device open (off shows the "Choose an audio device" state).
    pub open_device: bool,
}

impl Default for DemoConfig {
    fn default() -> Self {
        DemoConfig {
            tracks: 48,
            prepopulate: true,
            script: Vec::new(),
            open_session: true,
            open_device: true,
        }
    }
}

impl DemoConfig {
    /// A script that shows one toast, one warning banner and one critical banner.
    pub fn sample_alert_script() -> Vec<(f64, DemoAction)> {
        vec![
            (
                1.5,
                DemoAction::Alert(Alert {
                    severity: Severity::Info,
                    kind: AlertKind::ConsoleRestored,
                    message: "Console link restored. Names and colors are in sync.".into(),
                }),
            ),
            (
                2.0,
                DemoAction::Alert(Alert {
                    severity: Severity::Warning,
                    kind: AlertKind::DiskSpaceLow,
                    message: "Recording drive has under 30 minutes left. Free space or switch \
                              drives before the next set."
                        .into(),
                }),
            ),
            (2.5, DemoAction::Dropout),
        ]
    }
}

/// The deterministic part of the demo engine.
pub struct DemoCore {
    session: Option<Session>,
    session_dir: PathBuf,
    devices: Vec<DeviceInfo>,
    device: Option<DeviceConfig>,
    status: EngineStatus,
    input_meters: Arc<MeterBank>,
    output_meters: Arc<MeterBank>,
    events: Vec<EngineEvent>,
    seq: u64,
    recording: Option<TakeId>,
    /// Sub-frame remainder of the transport clock.
    frame_fraction: f64,
    since_progress: f64,
    disk_free: u64,
    pre_record_target: f32,
    /// Seconds since start.
    clock: f64,
    script: VecDeque<(f64, DemoAction)>,
    rng: u64,
    stopped: bool,
}

impl DemoCore {
    /// Create the engine and queue its start-up events (devices, device opened, session
    /// opened, console state).
    pub fn new(config: DemoConfig) -> Self {
        let tracks = config.tracks.max(1);
        let big = tracks > 64;
        let main_device = DeviceInfo {
            id: DeviceId {
                backend: "demo".into(),
                name: if big {
                    "Dante PCIe-R".into()
                } else {
                    "Dante Virtual Soundcard".into()
                },
            },
            max_inputs: tracks.max(64),
            max_outputs: tracks.max(64),
            sample_rates: vec![44_100, 48_000, 88_200, 96_000],
            current_sample_rate: Some(48_000),
            buffer_frames_range: Some((64, 2048)),
            is_default_input: false,
            is_default_output: false,
        };
        let builtin = DeviceInfo {
            id: DeviceId {
                backend: "demo".into(),
                name: "Built-in Audio".into(),
            },
            max_inputs: 2,
            max_outputs: 2,
            sample_rates: vec![44_100, 48_000],
            current_sample_rate: Some(48_000),
            buffer_frames_range: Some((32, 4096)),
            is_default_input: true,
            is_default_output: true,
        };
        // Two devices whose names differ only in the last character and which run at
        // different rates: what the Setup view has to keep apart.
        let loopback = |name: &str, channels: u16, running: u32| DeviceInfo {
            id: DeviceId {
                backend: "demo".into(),
                name: name.into(),
            },
            max_inputs: channels,
            max_outputs: channels,
            sample_rates: vec![44_100, 48_000, 88_200, 96_000],
            current_sample_rate: Some(running),
            buffer_frames_range: Some((64, 2048)),
            is_default_input: false,
            is_default_output: false,
        };
        let loopback_a = loopback("Loopback Audio", 64, 48_000);
        let loopback_b = loopback("Loopback Audio 2", 32, 96_000);
        let device = DeviceConfig {
            device: main_device.id.clone(),
            sample_rate: SampleRate::SR_48000,
            inputs: tracks,
            outputs: tracks.min(main_device.max_outputs),
            buffer_frames: Some(256),
        };

        let mut core = DemoCore {
            session: None,
            session_dir: PathBuf::from("/Volumes/Recordings/Demo Show"),
            devices: vec![main_device, loopback_a, loopback_b, builtin],
            device: None,
            status: EngineStatus::default(),
            input_meters: Arc::new(MeterBank::new(0)),
            output_meters: Arc::new(MeterBank::new(0)),
            events: Vec::new(),
            seq: 0,
            recording: None,
            frame_fraction: 0.0,
            since_progress: 0.0,
            disk_free: DISK_FREE_AT_START,
            pre_record_target: 10.0,
            clock: 0.0,
            script: config.script.into_iter().collect(),
            rng: 0x2545_F491_4F6C_DD1D,
            stopped: false,
        };
        core.events.push(EngineEvent::Devices {
            devices: core.devices.clone(),
        });
        if config.open_device {
            core.open_device(device);
        }
        if config.open_session {
            let session = demo_session(tracks, config.prepopulate);
            core.events.push(EngineEvent::SessionOpened {
                session: Box::new(session.clone()),
                dir: core.session_dir.clone(),
                report: Default::default(),
            });
            core.session = Some(session);
        }
        core.status.console = ConsoleState::Connected;
        core.events.push(EngineEvent::ConsoleChanged {
            state: ConsoleState::Connected,
            description: "Yamaha DM5 Compact (demo)".into(),
        });
        core.events.push(EngineEvent::Transport {
            state: TransportState::Stopped,
        });
        core.refresh_status();
        core
    }

    /// The engine's own copy of the session.
    #[cfg(test)]
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// Current status snapshot.
    pub fn status(&self) -> &EngineStatus {
        &self.status
    }

    /// Input meter bank (replaced when a device is opened).
    pub fn input_meters(&self) -> Arc<MeterBank> {
        self.input_meters.clone()
    }

    /// Output meter bank.
    pub fn output_meters(&self) -> Arc<MeterBank> {
        self.output_meters.clone()
    }

    /// Whether `Shutdown` has been processed.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Move all pending events into `out`.
    pub fn drain_events(&mut self, out: &mut Vec<EngineEvent>) {
        out.append(&mut self.events);
    }

    fn sample_rate(&self) -> SampleRate {
        self.session
            .as_ref()
            .map(|s| s.sample_rate)
            .unwrap_or(SampleRate::SR_48000)
    }

    fn alert(&mut self, severity: Severity, kind: AlertKind, message: impl Into<String>) {
        self.events.push(EngineEvent::Alert {
            alert: Alert {
                severity,
                kind,
                message: message.into(),
            },
        });
    }

    fn reject(&mut self, message: impl Into<String>) {
        self.alert(Severity::Warning, AlertKind::CommandRejected, message);
    }

    /// Apply an event to the engine's session and broadcast it. Returns whether it applied.
    fn commit(&mut self, event: SessionEvent) -> bool {
        let Some(session) = self.session.as_mut() else {
            self.reject("No session is open.");
            return false;
        };
        match session.apply(&event) {
            Ok(()) => {
                self.seq += 1;
                self.events.push(EngineEvent::Session {
                    seq: self.seq,
                    event,
                });
                true
            }
            Err(err) => {
                self.reject(format!("Edit refused: {err}."));
                false
            }
        }
    }

    fn set_transport(&mut self, state: TransportState) {
        if self.status.transport != state {
            self.status.transport = state;
            self.events.push(EngineEvent::Transport { state });
        }
    }

    fn open_device(&mut self, config: DeviceConfig) {
        self.input_meters = Arc::new(MeterBank::new(config.inputs as usize));
        self.output_meters = Arc::new(MeterBank::new(config.outputs as usize));
        self.status.device = DeviceState::Running;
        self.status.sample_rate = Some(config.sample_rate.hz());
        self.status.input_channels = config.inputs;
        self.status.output_channels = config.outputs;
        let buffer_frames = config.buffer_frames.unwrap_or(256);
        self.device = Some(config.clone());
        self.events.push(EngineEvent::DeviceOpened {
            config,
            buffer_frames,
        });
    }

    /// Handle one command.
    pub fn handle(&mut self, command: EngineCommand) {
        if self.stopped {
            return;
        }
        match command {
            EngineCommand::RefreshDevices => {
                self.events.push(EngineEvent::Devices {
                    devices: self.devices.clone(),
                });
            }
            EngineCommand::OpenDevice { config } => {
                if self.recording.is_some() {
                    self.reject("Stop recording before changing the audio device.");
                } else if let Some(info) = self.devices.iter().find(|d| d.id == config.device) {
                    // Like the real engine: the session's rate and the rate the device is
                    // running at both have to be the requested one.
                    let khz = crate::format::sample_rate_short;
                    let (name, rate) = (info.id.name.clone(), config.sample_rate.hz());
                    let session_rate = self.session.as_ref().map(|s| s.sample_rate.hz());
                    if let Some(session_rate) = session_rate.filter(|r| *r != rate) {
                        self.reject(format!(
                            "The session is {} but {name} was asked to run at {}. Open the \
                             device at {}, or create a session at {}.",
                            khz(session_rate),
                            khz(rate),
                            khz(session_rate),
                            khz(rate)
                        ));
                    } else if let Some(current) = info.current_sample_rate.filter(|r| *r != rate) {
                        self.alert(
                            Severity::Warning,
                            AlertKind::SampleRateMismatch,
                            format!(
                                "{name} is running at {} but {} was requested. OpenLiveDAW does \
                                 not change a device's sample rate: choose {} in Setup, or set \
                                 the device to {}.",
                                khz(current),
                                khz(rate),
                                khz(current),
                                khz(rate)
                            ),
                        );
                    } else {
                        self.open_device(config);
                    }
                } else {
                    self.reject(format!("Audio device {} was not found.", config.device));
                }
            }
            EngineCommand::CloseDevice => {
                if self.recording.is_some() {
                    self.reject("Stop recording before closing the audio device.");
                } else {
                    self.set_transport(TransportState::Stopped);
                    self.device = None;
                    self.status.device = DeviceState::Closed;
                    self.status.sample_rate = None;
                    self.status.input_channels = 0;
                    self.status.output_channels = 0;
                    self.input_meters.silence();
                    self.output_meters.silence();
                    self.events.push(EngineEvent::DeviceClosed);
                }
            }
            EngineCommand::NewSession { session } => self.new_session(session),
            EngineCommand::OpenSession { file } => {
                self.alert(
                    Severity::Info,
                    AlertKind::Other,
                    format!(
                        "Demo engine: cannot open {} (no disk access).",
                        file.display()
                    ),
                );
            }
            EngineCommand::SaveSession => {
                if self.session.is_some() {
                    self.alert(Severity::Info, AlertKind::Other, "Session saved.");
                } else {
                    self.reject("No session is open.");
                }
            }
            EngineCommand::CloseSession => {
                if self.recording.is_some() {
                    self.reject("Stop recording before closing the session.");
                } else if self.session.take().is_some() {
                    self.set_transport(TransportState::Stopped);
                    self.status.position = 0;
                    self.status.loop_range = None;
                    self.events.push(EngineEvent::SessionClosed);
                }
            }
            EngineCommand::Edit { event } => self.edit(event),
            EngineCommand::Record => self.record(),
            EngineCommand::Play => self.play(),
            EngineCommand::Stop => self.stop(),
            EngineCommand::Locate { position } => {
                if self.recording.is_none() {
                    let end = self.session.as_ref().map(Session::end_frame).unwrap_or(0);
                    self.status.position = position.min(end);
                    self.frame_fraction = 0.0;
                }
            }
            EngineCommand::SetLoop { range } => match range {
                Some((start, end)) if end <= start => {
                    self.reject("Loop end must be after loop start.");
                }
                range => self.status.loop_range = range,
            },
            EngineCommand::AddMarker { name } => {
                if let Some(session) = self.session.as_ref() {
                    let event =
                        session.marker_added_event(self.status.position, name, MarkerKind::User);
                    self.commit(event);
                } else {
                    self.reject("No session is open.");
                }
            }
            EngineCommand::SetPreRecordSecs { secs } => {
                self.pre_record_target = secs.min(120) as f32;
                self.status.pre_record_secs =
                    self.status.pre_record_secs.min(self.pre_record_target);
            }
            EngineCommand::ClearClips => {
                self.input_meters.clear_all_clips();
                self.output_meters.clear_all_clips();
            }
            EngineCommand::RunPreflight => {
                self.events.push(EngineEvent::Preflight {
                    checks: self.preflight(),
                });
            }
            EngineCommand::FindConsoles { quiet } => {
                // The demo "network" holds one console, found at once.
                let reason = if quiet {
                    ConsoleSearchReason::Quiet
                } else {
                    ConsoleSearchReason::Requested
                };
                let mut search = ConsoleSearch {
                    reason,
                    searching: true,
                    networks: vec!["en0 192.168.0.10/24 (demo)".into()],
                    ..ConsoleSearch::default()
                };
                self.events.push(EngineEvent::ConsoleSearch {
                    search: search.clone(),
                });
                search.searching = false;
                search.found = vec![DiscoveredConsole {
                    host: "192.168.0.128".into(),
                    port: 49280,
                    product: "DM5C".into(),
                    model: "DM5 Compact".into(),
                    firmware: Some("V2.00".into()),
                    device_name: None,
                    interface: Some("en0".into()),
                    matches_saved: false,
                }];
                self.events.push(EngineEvent::ConsoleSearch { search });
            }
            EngineCommand::CancelConsoleSearch => {}
            EngineCommand::Export { request } => {
                let what = match request.format {
                    ExportFormat::Aaf => "AAF",
                    ExportFormat::ReaperProject => "Reaper project",
                    ExportFormat::MarkersCsv => "Markers CSV",
                };
                if self.session.is_some() {
                    self.alert(
                        Severity::Info,
                        AlertKind::ExportFinished,
                        format!("{what} exported to the session's Exports folder (demo)."),
                    );
                } else {
                    self.alert(
                        Severity::Warning,
                        AlertKind::ExportFailed,
                        "No session is open.",
                    );
                }
            }
            EngineCommand::Shutdown => {
                if self.recording.is_some() {
                    self.stop();
                }
                self.set_transport(TransportState::Stopped);
                self.stopped = true;
                self.events.push(EngineEvent::Stopped);
            }
        }
        self.refresh_status();
    }

    fn new_session(&mut self, new: NewSession) {
        if self.recording.is_some() {
            self.reject("Stop recording before creating a new session.");
            return;
        }
        let mut session = Session::new(new.name, new.sample_rate, new.sample_format);
        let tracks = session.tracks_added_event(new.tracks, 0, "Ch");
        if let Err(err) = session.apply(&tracks) {
            self.reject(format!("Could not create the session: {err}."));
            return;
        }
        self.set_transport(TransportState::Stopped);
        self.status.position = 0;
        self.status.loop_range = None;
        self.session_dir = new.dir.clone();
        self.events.push(EngineEvent::SessionOpened {
            session: Box::new(session.clone()),
            dir: new.dir,
            report: Default::default(),
        });
        self.session = Some(session);
    }

    fn edit(&mut self, event: SessionEvent) {
        // Take lifecycle events are produced by the engine only.
        if matches!(
            event,
            SessionEvent::TakeStarted { .. }
                | SessionEvent::TakeProgress { .. }
                | SessionEvent::TakeDropout { .. }
                | SessionEvent::TakeFinished { .. }
        ) {
            self.reject("Edit refused: takes are created by recording.");
            return;
        }
        // Like the real engine: the playhead and the loop go with the take they are in.
        if let (SessionEvent::TakesMoved { starts }, Some(session)) = (&event, &self.session)
            && session.validate(&event).is_ok()
        {
            self.status.position = session.position_after_move(starts, self.status.position);
            self.status.loop_range = self
                .status
                .loop_range
                .map(|(start, end)| session.range_after_move(starts, start, end));
        }
        let console = match &event {
            SessionEvent::ConsoleConfigChanged { console } => Some(console.clone()),
            _ => None,
        };
        if self.commit(event)
            && let Some(console) = console
        {
            // The demo console link follows the configuration at once.
            let (state, description) = match console {
                Some(config) if !config.host.trim().is_empty() => (
                    ConsoleState::Connected,
                    format!(
                        "Yamaha DM5 Compact at {}:{} (demo)",
                        config.host.trim(),
                        config.port
                    ),
                ),
                Some(_) => (ConsoleState::Connecting, "No console host set".to_string()),
                None => (ConsoleState::Disabled, "Console link off".to_string()),
            };
            self.status.console = state;
            self.events
                .push(EngineEvent::ConsoleChanged { state, description });
        }
    }

    fn record(&mut self) {
        if self.recording.is_some() {
            return;
        }
        if self.status.device != DeviceState::Running {
            self.reject("No audio device is open. Choose a device in Setup, then press RECORD.");
            return;
        }
        let Some(session) = self.session.as_ref() else {
            self.reject("No session is open. Create a session, then press RECORD.");
            return;
        };
        // Like the real engine: an armed track records only when its input is one of the
        // device's input channels; the others are named in a warning once the take runs.
        let inputs = self.status.input_channels;
        let armed_count = session.tracks.iter().filter(|t| t.armed).count();
        let skipped: Vec<usize> = session
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.armed && t.input.is_none_or(|i| i >= inputs))
            .map(|(index, _)| index + 1)
            .collect();
        let armed: Vec<(usize, &Track)> = session
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.armed && t.input.is_some_and(|i| i < inputs))
            .collect();
        if armed.is_empty() {
            if armed_count == 0 {
                self.reject("No tracks are armed. Arm at least one track, then press RECORD.");
            } else {
                self.reject(format!(
                    "Cannot record: the armed tracks use inputs beyond the {inputs} channels of \
                     the device. Assign them to inputs 1-{inputs} or open the device with more \
                     channels."
                ));
            }
            return;
        }
        let now = Local::now();
        let sr = session.sample_rate;
        let time_of_day_frames = now.num_seconds_from_midnight() as Frames * sr.hz() as Frames;
        let number = session.next_take_number();
        let take = Take {
            id: session.next_take_id(),
            number,
            name: format!("Take {number}"),
            timeline_start: session.next_take_start(time_of_day_frames),
            frames: 0,
            started_utc: Utc::now(),
            utc_offset_secs: now.offset().local_minus_utc(),
            time_of_day_frames,
            status: TakeStatus::Recording,
            files: armed
                .iter()
                .map(|(index, track)| TakeFile {
                    track: track.id,
                    path: format!("Audio/{}", take_file_name(index + 1, &track.name, number)),
                    frames: 0,
                })
                .collect(),
            dropouts: Vec::new(),
            family_uid: Uuid::new_v4(),
        };
        let (id, start, name) = (take.id, take.timeline_start, take.name.clone());
        if !self.commit(SessionEvent::TakeStarted { take }) {
            return;
        }
        if let Some(session) = self.session.as_ref() {
            let marker =
                session.marker_added_event(start, Some(name), MarkerKind::TakeStart { take: id });
            self.commit(marker);
        }
        self.recording = Some(id);
        self.status.position = start;
        self.status.take_frames = 0;
        self.frame_fraction = 0.0;
        self.since_progress = 0.0;
        self.set_transport(TransportState::Recording);
        if !skipped.is_empty() {
            self.alert(
                Severity::Warning,
                AlertKind::Other,
                crate::format::tracks_not_recorded(&skipped, inputs),
            );
        }
    }

    fn play(&mut self) {
        if self.recording.is_some() {
            self.reject("Recording is running. Stop recording before starting playback.");
            return;
        }
        if self.status.transport == TransportState::Playing {
            return;
        }
        let end = self.session.as_ref().map(Session::end_frame).unwrap_or(0);
        if end == 0 {
            self.reject("Nothing has been recorded yet, so there is nothing to play.");
            return;
        }
        if self.status.position >= end {
            self.status.position = self.status.loop_range.map(|(start, _)| start).unwrap_or(0);
        }
        self.frame_fraction = 0.0;
        self.set_transport(TransportState::Playing);
    }

    fn stop(&mut self) {
        if let Some(id) = self.recording.take() {
            let frames = self.status.take_frames;
            self.commit(SessionEvent::TakeFinished {
                id,
                frames,
                status: TakeStatus::Complete,
                file_frames: Vec::new(),
            });
            self.status.take_frames = 0;
        }
        self.set_transport(TransportState::Stopped);
    }

    fn preflight(&self) -> Vec<PreflightCheck> {
        let check = |name: &str, status, detail: String| PreflightCheck {
            name: name.to_string(),
            status,
            detail,
        };
        let inputs = self.status.input_channels;
        vec![
            check(
                "Audio device",
                if self.status.device == DeviceState::Running {
                    CheckStatus::Pass
                } else {
                    CheckStatus::Fail
                },
                match &self.device {
                    Some(d) => format!("{} running, {} inputs", d.device.name, inputs),
                    None => "No device open. Choose one in Setup.".to_string(),
                },
            ),
            check(
                "Sample rate",
                CheckStatus::Pass,
                "48 kHz, matches the session".into(),
            ),
            check(
                "Disk write speed",
                CheckStatus::Pass,
                "212 MB/s (need 7 MB/s)".into(),
            ),
            check(
                "Disk space",
                if self.status.disk_remaining_secs.unwrap_or(0) < 3600 {
                    CheckStatus::Warn
                } else {
                    CheckStatus::Pass
                },
                format!(
                    "{} left at {} tracks",
                    oldaw_core::time::format_duration_coarse(
                        self.status.disk_remaining_secs.unwrap_or(0)
                    ),
                    self.armed_count()
                ),
            ),
            check(
                "Computer sleep",
                CheckStatus::Warn,
                "Sleep is not blocked in the demo engine.".into(),
            ),
            check(
                "Console link",
                CheckStatus::Pass,
                "Yamaha DM5 Compact (demo) connected".into(),
            ),
        ]
    }

    fn armed_count(&self) -> usize {
        self.session
            .as_ref()
            .map(|s| s.armed_tracks().count())
            .unwrap_or(0)
    }

    fn refresh_status(&mut self) {
        let (sr, format) = match self.session.as_ref() {
            Some(s) => (s.sample_rate, s.sample_format),
            None => (SampleRate::SR_48000, SampleFormat::Pcm24),
        };
        let channels = self.armed_count().max(1) as u32;
        let rate = bytes_per_second(sr, format, channels).max(1);
        self.status.disk_free_bytes = Some(self.disk_free);
        self.status.disk_remaining_secs = Some(self.disk_free / rate);
    }

    fn next_random(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 24) as f32
    }

    fn run_script(&mut self) {
        while self.script.front().is_some_and(|(at, _)| *at <= self.clock) {
            let Some((_, action)) = self.script.pop_front() else {
                break;
            };
            match action {
                DemoAction::Alert(alert) => self.events.push(EngineEvent::Alert { alert }),
                DemoAction::Dropout => self.simulate_dropout(),
            }
        }
    }

    /// Count a dropout, raise the critical alert and mark the running take.
    fn simulate_dropout(&mut self) {
        self.status.dropouts += 1;
        let lost: Frames = 96;
        if let Some(id) = self.recording {
            let at = self.status.take_frames;
            self.commit(SessionEvent::TakeDropout {
                id,
                dropout: Dropout {
                    at,
                    frames: lost,
                    kind: DropoutKind::DeviceXrun,
                },
            });
        }
        self.alert(
            Severity::Critical,
            AlertKind::Dropout,
            "Audio dropout: the device skipped 2 ms. Check the Dante clock and network load, \
             then acknowledge.",
        );
    }

    /// Advance the simulation by `dt_secs` of wall-clock time.
    pub fn advance(&mut self, dt_secs: f64) {
        if self.stopped {
            return;
        }
        let dt = dt_secs.clamp(0.0, 1.0);
        self.clock += dt;
        self.run_script();

        let sr = self.sample_rate().hz() as f64;
        let exact = dt * sr + self.frame_fraction;
        let frames = exact.floor() as Frames;
        self.frame_fraction = exact - frames as f64;

        match self.status.transport {
            TransportState::Recording => {
                self.status.take_frames += frames;
                self.status.position += frames;
                let (format, channels) = match self.session.as_ref() {
                    Some(s) => (
                        s.sample_format,
                        s.recording_take().map_or(0, |t| t.files.len()),
                    ),
                    None => (SampleFormat::Pcm24, 0),
                };
                let written = frames * format.bytes_per_sample() as u64 * channels as u64;
                self.disk_free = self.disk_free.saturating_sub(written);
                self.since_progress += dt;
                if self.since_progress >= PROGRESS_INTERVAL_SECS {
                    self.since_progress = 0.0;
                    if let Some(id) = self.recording {
                        let frames = self.status.take_frames;
                        self.commit(SessionEvent::TakeProgress { id, frames });
                    }
                }
                self.status.capture_fill = 0.03 + 0.03 * self.next_random();
                self.status.playback_fill = 0.0;
            }
            TransportState::Playing => {
                let end = self.session.as_ref().map(Session::end_frame).unwrap_or(0);
                let mut position = self.status.position + frames;
                match self.status.loop_range {
                    Some((start, loop_end)) if loop_end > start && position >= loop_end => {
                        position = start + (position - loop_end) % (loop_end - start);
                    }
                    _ => {}
                }
                if position >= end {
                    self.status.position = end;
                    self.set_transport(TransportState::Stopped);
                } else {
                    self.status.position = position;
                }
                self.status.capture_fill = 0.0;
                self.status.playback_fill = 1.0;
            }
            TransportState::Stopped => {
                self.status.capture_fill = 0.0;
                self.status.playback_fill = 0.0;
            }
        }

        if self.status.device == DeviceState::Running {
            self.status.pre_record_secs =
                (self.status.pre_record_secs + dt as f32).min(self.pre_record_target);
            self.status.callback_load = 0.08 + 0.05 * self.next_random();
            self.animate_meters(dt);
        } else {
            self.status.pre_record_secs = 0.0;
            self.status.callback_load = 0.0;
        }
        self.refresh_status();
    }

    /// Publish plausible programme levels: a band playing at 120 bpm.
    fn animate_meters(&mut self, dt: f64) {
        let channels = self.input_meters.len();
        // Sixteenth notes at 120 bpm are 125 ms long.
        let sixteenths = self.clock / 0.125;
        let step = sixteenths.floor() as u32;
        let into_step = (sixteenths.fract() * 0.125) as f32;
        let bar = (self.clock / 2.0).floor() as u32;
        // The hot channel hits full scale shortly after start and then about every 20 s.
        let clip_now = {
            let phase = (self.clock - 2.5).rem_euclid(21.0);
            self.clock >= 2.5 && phase < dt.max(0.011)
        };

        for ch in 0..channels {
            let (voice, level_db) = match STAGE_PLOT.get(ch) {
                Some(line) => (line.voice, line.level_db),
                None => match ch % 5 {
                    0 => (
                        Voice::Hit {
                            every: 4,
                            offset: (ch % 4) as u32,
                        },
                        -12.0,
                    ),
                    1 | 2 => (Voice::Sustain, -16.0),
                    3 => (Voice::Phrase, -14.0),
                    _ => (Voice::Steady, -22.0),
                },
            };
            let noise = self.next_random();
            let jitter = 0.75 + 0.25 * noise;
            let top = db_to_linear(level_db);
            let envelope = match voice {
                Voice::Hit { every, offset } => {
                    let since = (step + every - offset % every) % every;
                    let t = since as f32 * 0.125 + into_step;
                    (-t / 0.09).exp()
                }
                Voice::Sustain => {
                    let note = (step / 4 + ch as u32 * 3) % 5;
                    let t = (step % 4) as f32 * 0.125 + into_step;
                    (0.55 + 0.09 * note as f32) * (-t / 1.2).exp().max(0.35)
                }
                Voice::Phrase => {
                    // Sing for three bars out of four, offset per channel.
                    let singing = (bar + ch as u32) % 4 != 3;
                    let syllable = (self.clock as f32 * (2.1 + (ch % 3) as f32 * 0.4))
                        .sin()
                        .abs();
                    if singing {
                        0.25 + 0.75 * syllable
                    } else {
                        0.004
                    }
                }
                Voice::Steady => 0.6 + 0.2 * (self.clock as f32 * 0.7 + ch as f32).sin(),
                Voice::Ambient => 0.5 + 0.5 * (self.clock as f32 * 0.31 + ch as f32).sin().abs(),
                Voice::Silent => 0.0,
            };
            let mut peak = (top * envelope * jitter).clamp(0.0, 0.98);
            let mut clipped = false;
            if ch == HOT_CHANNEL && clip_now {
                peak = 1.0;
                clipped = true;
            }
            // Programme material has a crest factor of roughly 10 to 14 dB.
            let rms = peak * 0.28;
            self.input_meters.report(ch, peak, rms * rms, clipped);
        }
        self.input_meters.end_block();

        let outputs = self.output_meters.len();
        if self.status.transport == TransportState::Playing {
            for ch in 0..outputs {
                let reading = self.input_meters.peek(ch % channels.max(1));
                self.output_meters
                    .report(ch, reading.peak, reading.rms * reading.rms, false);
            }
        } else {
            self.output_meters.silence();
        }
        self.output_meters.end_block();
    }
}

/// Build the demo session: stage-plot tracks and, optionally, two finished takes with
/// markers.
fn demo_session(tracks: u16, prepopulate: bool) -> Session {
    let sr = SampleRate::SR_48000;
    let name = format!("Demo Show {}", Local::now().format("%Y-%m-%d"));
    let mut session = Session::new(name, sr, SampleFormat::Pcm24);
    let base = session.next_track_id().0;
    let list: Vec<Track> = (0..tracks as usize)
        .map(|i| {
            let (name, color) = match STAGE_PLOT.get(i) {
                Some(line) => (line.name.to_string(), plot_color(line.color)),
                None => (
                    format!("Ch {}", i + 1),
                    plot_color(i % DEFAULT_TRACK_PALETTE.len()),
                ),
            };
            Track {
                id: TrackId(base + i as u32),
                name,
                color,
                input: Some(i as u16),
                output: Some(i as u16),
                armed: true,
                muted: false,
                soloed: false,
                source: Some(ConsoleSource {
                    kind: ConsoleChannelKind::Input,
                    index: i as u16,
                }),
                name_locked: false,
                color_locked: false,
                note: String::new(),
            }
        })
        .collect();
    apply(&mut session, SessionEvent::TracksAdded { tracks: list });
    apply(
        &mut session,
        SessionEvent::ConsoleConfigChanged {
            console: Some(ConsoleConfig {
                protocol: "yamaha-rcp".into(),
                host: "192.168.0.128".into(),
                port: 49280,
                sync_names: true,
                sync_colors: true,
                scene_markers: true,
                first_channel: 0,
                identity: None,
            }),
        },
    );
    if prepopulate {
        let secs = |s: u64| s * sr.hz() as Frames;
        let first = add_finished_take(
            &mut session,
            "Soundcheck",
            secs(3 * 60 + 20),
            secs(17 * 3600 + 30 * 60),
        );
        add_marker(&mut session, first + secs(45), "Line check done");
        let second = add_finished_take(&mut session, "Set 1", secs(12 * 60 + 5), secs(20 * 3600));
        add_marker(&mut session, second + secs(8), "Opener");
        add_marker(&mut session, second + secs(4 * 60 + 12), "Ballad");
        add_marker(&mut session, second + secs(8 * 60 + 40), "Closer");
    }
    session
}

fn apply(session: &mut Session, event: SessionEvent) {
    session
        .apply(&event)
        .expect("demo session events are valid");
}

/// Append a completed take of `frames` on all armed tracks, recorded at `time_of_day_frames`
/// since midnight; returns its timeline start.
fn add_finished_take(
    session: &mut Session,
    name: &str,
    frames: Frames,
    time_of_day_frames: Frames,
) -> Frames {
    let number = session.next_take_number();
    let id = session.next_take_id();
    let start = session.next_take_start(0);
    let files = session
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.armed)
        .map(|(i, t)| TakeFile {
            track: t.id,
            path: format!("Audio/{}", take_file_name(i + 1, &t.name, number)),
            frames: 0,
        })
        .collect();
    let take = Take {
        id,
        number,
        name: name.to_string(),
        timeline_start: start,
        frames: 0,
        started_utc: Utc::now(),
        utc_offset_secs: 0,
        time_of_day_frames,
        status: TakeStatus::Recording,
        files,
        dropouts: Vec::new(),
        family_uid: Uuid::new_v4(),
    };
    apply(session, SessionEvent::TakeStarted { take });
    let marker = session.marker_added_event(
        start,
        Some(name.to_string()),
        MarkerKind::TakeStart { take: id },
    );
    apply(session, marker);
    apply(
        session,
        SessionEvent::TakeFinished {
            id,
            frames,
            status: TakeStatus::Complete,
            file_frames: Vec::new(),
        },
    );
    start
}

fn add_marker(session: &mut Session, position: Frames, name: &str) {
    let event = session.marker_added_event(position, Some(name.to_string()), MarkerKind::User);
    apply(session, event);
}

struct Shared {
    core: Mutex<DemoCore>,
    commands: Mutex<Vec<EngineCommand>>,
    events: Mutex<Vec<EngineEvent>>,
    status: Mutex<EngineStatus>,
    input_meters: Mutex<Arc<MeterBank>>,
    output_meters: Mutex<Arc<MeterBank>>,
    quit: AtomicBool,
}

/// The demo engine running on a background thread.
pub struct DemoEngine {
    shared: Arc<Shared>,
}

impl DemoEngine {
    /// Start the demo engine. The thread ends after `Shutdown` or when the handle is dropped.
    pub fn start(config: DemoConfig) -> Arc<Self> {
        let mut core = DemoCore::new(config);
        let mut first_events = Vec::new();
        core.drain_events(&mut first_events);
        let shared = Arc::new(Shared {
            status: Mutex::new(core.status().clone()),
            input_meters: Mutex::new(core.input_meters()),
            output_meters: Mutex::new(core.output_meters()),
            events: Mutex::new(first_events),
            commands: Mutex::new(Vec::new()),
            core: Mutex::new(core),
            quit: AtomicBool::new(false),
        });
        let thread_shared = shared.clone();
        thread::Builder::new()
            .name("oldaw-demo-engine".into())
            .spawn(move || run(thread_shared))
            .expect("spawn demo engine thread");
        Arc::new(DemoEngine { shared })
    }
}

impl Drop for DemoEngine {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn run(shared: Arc<Shared>) {
    let mut last = Instant::now();
    let mut batch = Vec::new();
    let mut events = Vec::new();
    loop {
        thread::sleep(TICK);
        if shared.quit.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f64();
        last = now;
        batch.append(&mut lock(&shared.commands));
        let stopped = {
            let mut core = lock(&shared.core);
            for command in batch.drain(..) {
                core.handle(command);
            }
            core.advance(dt);
            core.drain_events(&mut events);
            *lock(&shared.status) = core.status().clone();
            *lock(&shared.input_meters) = core.input_meters();
            *lock(&shared.output_meters) = core.output_meters();
            core.is_stopped()
        };
        if !events.is_empty() {
            lock(&shared.events).append(&mut events);
        }
        if stopped {
            break;
        }
    }
}

impl EngineControl for DemoEngine {
    fn send(&self, command: EngineCommand) {
        lock(&self.shared.commands).push(command);
    }

    fn poll_events(&self, out: &mut Vec<EngineEvent>) {
        out.append(&mut lock(&self.shared.events));
    }

    fn status(&self) -> EngineStatus {
        lock(&self.shared.status).clone()
    }

    fn input_meters(&self) -> Arc<MeterBank> {
        lock(&self.shared.input_meters).clone()
    }

    fn output_meters(&self) -> Arc<MeterBank> {
        lock(&self.shared.output_meters).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(tracks: u16) -> (DemoCore, Vec<EngineEvent>) {
        let mut core = DemoCore::new(DemoConfig {
            tracks,
            prepopulate: false,
            ..DemoConfig::default()
        });
        let mut events = Vec::new();
        core.drain_events(&mut events);
        (core, events)
    }

    fn drain(core: &mut DemoCore) -> Vec<EngineEvent> {
        let mut events = Vec::new();
        core.drain_events(&mut events);
        events
    }

    fn session_events(events: &[EngineEvent]) -> Vec<&SessionEvent> {
        events
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Session { event, .. } => Some(event),
                _ => None,
            })
            .collect()
    }

    /// A UI-side mirror: replaced on `SessionOpened`, updated by every session event.
    fn mirror(events: &[EngineEvent], mirror: &mut Option<Session>) {
        for event in events {
            match event {
                EngineEvent::SessionOpened { session, .. } => *mirror = Some((**session).clone()),
                EngineEvent::SessionClosed => *mirror = None,
                EngineEvent::Session { event, .. } => {
                    mirror
                        .as_mut()
                        .expect("session open")
                        .apply(event)
                        .expect("event applies");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn boot_reports_devices_and_a_48_track_stage_plot() {
        let (core, events) = core(48);
        let devices = events
            .iter()
            .find_map(|e| match e {
                EngineEvent::Devices { devices } => Some(devices),
                _ => None,
            })
            .expect("devices event");
        assert_eq!(devices.len(), 4);
        assert!(devices[0].max_inputs >= 48);
        // Two near-namesakes that run at different rates (the Setup view tells them apart).
        let running = |name: &str| {
            devices
                .iter()
                .find(|d| d.id.name == name)
                .and_then(|d| d.current_sample_rate)
        };
        assert_eq!(running("Loopback Audio"), Some(48_000));
        assert_eq!(running("Loopback Audio 2"), Some(96_000));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EngineEvent::DeviceOpened { .. }))
        );
        let session = events
            .iter()
            .find_map(|e| match e {
                EngineEvent::SessionOpened { session, .. } => Some(session),
                _ => None,
            })
            .expect("session opened");
        assert_eq!(session.tracks.len(), 48);
        assert_eq!(session.sample_rate, SampleRate::SR_48000);
        assert_eq!(session.tracks[0].name, "Kick In");
        assert_eq!(session.tracks[2].name, "Snare Top");
        assert!(session.tracks.iter().any(|t| t.name == "Vox Lead"));
        assert!(session.tracks.iter().all(|t| t.armed));
        let colors: std::collections::HashSet<u32> =
            session.tracks.iter().map(|t| t.color.to_u32()).collect();
        assert!(
            colors.len() >= 6,
            "colours should vary, got {}",
            colors.len()
        );

        let status = core.status();
        assert_eq!(status.transport, TransportState::Stopped);
        assert_eq!(status.device, DeviceState::Running);
        assert_eq!(status.console, ConsoleState::Connected);
        assert_eq!(status.sample_rate, Some(48_000));
        assert_eq!(status.input_channels, 48);
        assert_eq!(core.input_meters().len(), 48);
        // About 5 h 12 min for 48 tracks.
        let remaining = status.disk_remaining_secs.expect("disk time");
        assert!((18_600..=18_800).contains(&remaining), "{remaining}");
    }

    #[test]
    fn other_track_counts_are_supported() {
        let (core, _) = core(128);
        let session = core.session().expect("session");
        assert_eq!(session.tracks.len(), 128);
        assert_eq!(session.tracks[47].name, "Spare 48");
        assert_eq!(session.tracks[48].name, "Ch 49");
        assert_eq!(core.status().input_channels, 128);
        assert_eq!(core.input_meters().len(), 128);
        let (small, _) = super::tests::core(8);
        assert_eq!(small.session().expect("session").tracks.len(), 8);
    }

    #[test]
    fn prepopulated_session_has_takes_and_markers() {
        let core = DemoCore::new(DemoConfig::default());
        let session = core.session().expect("session");
        assert_eq!(session.takes.len(), 2);
        assert!(
            session
                .takes
                .iter()
                .all(|t| t.status == TakeStatus::Complete)
        );
        assert!(session.markers.len() >= 5);
        assert!(session.end_frame() > 0);
        assert!(session.recording_take().is_none());
    }

    #[test]
    fn record_creates_a_growing_take_and_stop_finishes_it() {
        let (mut core, boot) = core(48);
        let mut ui = None;
        mirror(&boot, &mut ui);

        core.handle(EngineCommand::Record);
        let events = drain(&mut core);
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::Transport {
                state: TransportState::Recording
            }
        )));
        let started = session_events(&events)
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::TakeStarted { take } => Some(take.clone()),
                _ => None,
            })
            .expect("take started");
        assert_eq!(started.number, 1);
        assert_eq!(started.files.len(), 48);
        assert_eq!(started.status, TakeStatus::Recording);
        mirror(&events, &mut ui);

        // 2.5 s of recording in 10 ms steps.
        for _ in 0..250 {
            core.advance(0.01);
        }
        let status = core.status().clone();
        assert!(status.is_recording());
        assert!(
            (119_000..=121_000).contains(&status.take_frames),
            "{}",
            status.take_frames
        );
        assert_eq!(status.position, started.timeline_start + status.take_frames);
        assert!(status.capture_fill > 0.0 && status.capture_fill < 0.2);
        assert!(status.disk_free_bytes.expect("disk") < DISK_FREE_AT_START);
        let events = drain(&mut core);
        let progress: Vec<Frames> = session_events(&events)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::TakeProgress { frames, .. } => Some(*frames),
                _ => None,
            })
            .collect();
        assert_eq!(progress.len(), 2, "one checkpoint per second");
        assert!(progress[0] < progress[1]);
        mirror(&events, &mut ui);
        assert_eq!(
            ui.as_ref().unwrap().recording_take().unwrap().frames,
            progress[1]
        );

        // A second Record is ignored while recording; Play and Locate are refused or ignored.
        core.handle(EngineCommand::Record);
        core.handle(EngineCommand::Locate { position: 0 });
        assert!(core.status().is_recording());
        assert_eq!(core.status().position, status.position);
        core.handle(EngineCommand::Play);
        let events = drain(&mut core);
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::Alert { alert } if alert.kind == AlertKind::CommandRejected
        )));
        assert!(core.status().is_recording());

        core.handle(EngineCommand::Stop);
        let events = drain(&mut core);
        let finished = session_events(&events)
            .into_iter()
            .find_map(|e| match e {
                SessionEvent::TakeFinished { frames, status, .. } => Some((*frames, *status)),
                _ => None,
            })
            .expect("take finished");
        assert_eq!(finished, (status.take_frames, TakeStatus::Complete));
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::Transport {
                state: TransportState::Stopped
            }
        )));
        mirror(&events, &mut ui);
        assert_eq!(core.status().take_frames, 0);
        // The mirror and the engine's session agree.
        let ui = ui.expect("mirror");
        assert_eq!(ui.takes, core.session().unwrap().takes);
        assert_eq!(ui.markers, core.session().unwrap().markers);
        assert_eq!(ui.takes[0].frames, status.take_frames);
    }

    #[test]
    fn record_needs_an_armed_track() {
        let (mut core, _) = core(4);
        core.handle(EngineCommand::Edit {
            event: SessionEvent::AllTracksArmChanged { armed: false },
        });
        drain(&mut core);
        core.handle(EngineCommand::Record);
        let events = drain(&mut core);
        assert!(!core.status().is_recording());
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::Alert { alert }
                if alert.kind == AlertKind::CommandRejected && alert.message.contains("armed")
        )));
    }

    #[test]
    fn play_advances_loops_and_stops_at_the_end() {
        let mut core = DemoCore::new(DemoConfig::default());
        drain(&mut core);
        let end = core.session().unwrap().end_frame();
        core.handle(EngineCommand::Play);
        assert!(core.status().is_playing());
        core.advance(0.5);
        assert_eq!(core.status().position, 24_000);
        assert_eq!(core.status().playback_fill, 1.0);

        core.handle(EngineCommand::SetLoop {
            range: Some((48_000, 96_000)),
        });
        assert_eq!(core.status().loop_range, Some((48_000, 96_000)));
        core.handle(EngineCommand::Locate { position: 90_000 });
        core.advance(0.25);
        assert_eq!(
            core.status().position,
            48_000 + 6_000,
            "wrapped to the loop start"
        );
        core.handle(EngineCommand::SetLoop {
            range: Some((10, 10)),
        });
        assert_eq!(
            core.status().loop_range,
            Some((48_000, 96_000)),
            "empty loop refused"
        );
        core.handle(EngineCommand::SetLoop { range: None });
        assert_eq!(core.status().loop_range, None);

        core.handle(EngineCommand::Locate {
            position: end + 1_000_000,
        });
        assert_eq!(core.status().position, end, "locate clamps to the end");
        core.handle(EngineCommand::Locate {
            position: end - 4_800,
        });
        drain(&mut core);
        core.advance(0.5);
        assert_eq!(core.status().position, end);
        assert_eq!(core.status().transport, TransportState::Stopped);
        let events = drain(&mut core);
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::Transport {
                state: TransportState::Stopped
            }
        )));
        // Play at the end restarts from the top.
        core.handle(EngineCommand::Play);
        assert_eq!(core.status().position, 0);
        core.handle(EngineCommand::Stop);
        assert_eq!(core.status().transport, TransportState::Stopped);
    }

    #[test]
    fn play_without_material_is_refused() {
        let (mut core, _) = core(8);
        core.handle(EngineCommand::Play);
        assert_eq!(core.status().transport, TransportState::Stopped);
        assert!(
            drain(&mut core)
                .iter()
                .any(|e| matches!(e, EngineEvent::Alert { .. }))
        );
    }

    #[test]
    fn markers_land_at_the_current_position() {
        let mut core = DemoCore::new(DemoConfig::default());
        drain(&mut core);
        core.handle(EngineCommand::Locate { position: 96_000 });
        core.handle(EngineCommand::AddMarker { name: None });
        core.handle(EngineCommand::AddMarker {
            name: Some("Solo".into()),
        });
        let events = drain(&mut core);
        let added: Vec<_> = session_events(&events)
            .into_iter()
            .filter_map(|e| match e {
                SessionEvent::MarkerAdded { marker } => Some(marker.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(added.len(), 2);
        assert!(
            added
                .iter()
                .all(|m| m.position == 96_000 && m.kind == MarkerKind::User)
        );
        assert!(added[0].name.starts_with("Marker "));
        assert_eq!(added[1].name, "Solo");
        assert_ne!(added[0].id, added[1].id);
    }

    #[test]
    fn edits_are_validated_and_echoed() {
        let (mut core, _) = core(8);
        let id = core.session().unwrap().tracks[3].id;
        core.handle(EngineCommand::Edit {
            event: SessionEvent::TrackArmChanged { id, armed: false },
        });
        let events = drain(&mut core);
        assert_eq!(
            session_events(&events),
            vec![&SessionEvent::TrackArmChanged { id, armed: false }]
        );
        assert!(!core.session().unwrap().track(id).unwrap().armed);
        let seqs: Vec<u64> = events
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Session { seq, .. } => Some(*seq),
                _ => None,
            })
            .collect();
        assert_eq!(seqs.len(), 1);

        // Unknown track: rejected with an alert, nothing echoed.
        core.handle(EngineCommand::Edit {
            event: SessionEvent::TrackArmChanged {
                id: TrackId(9_999),
                armed: true,
            },
        });
        let events = drain(&mut core);
        assert!(session_events(&events).is_empty());
        assert!(events.iter().any(|e| matches!(
            e,
            EngineEvent::Alert { alert } if alert.kind == AlertKind::CommandRejected
        )));

        // The UI cannot forge take events.
        core.handle(EngineCommand::Edit {
            event: SessionEvent::TakeProgress {
                id: TakeId(1),
                frames: 10,
            },
        });
        assert!(session_events(&drain(&mut core)).is_empty());
    }

    #[test]
    fn meters_move_and_the_hot_channel_clips() {
        let (mut core, _) = core(48);
        let bank = core.input_meters();
        let mut max_peak = [0.0f32; 48];
        let mut clipped = false;
        for _ in 0..400 {
            core.advance(0.01);
            for (ch, max) in max_peak.iter_mut().enumerate() {
                let reading = bank.take(ch);
                *max = max.max(reading.peak);
                assert!(reading.peak <= 1.0 && reading.rms <= reading.peak + 1e-6);
                clipped |= reading.clipped;
            }
        }
        assert!(max_peak[0] > 0.2, "kick should be loud: {}", max_peak[0]);
        assert!(
            max_peak[31] > 0.05,
            "lead vocal should move: {}",
            max_peak[31]
        );
        assert_eq!(max_peak[47], 0.0, "spare channel is silent");
        assert!(clipped, "the hot channel clips within the first seconds");
        assert!(bank.peek(HOT_CHANNEL).clipped);
        core.handle(EngineCommand::ClearClips);
        assert!(!bank.peek(HOT_CHANNEL).clipped);
        assert!(core.status().callback_load > 0.0);
        assert!(core.status().pre_record_secs > 3.0);
    }

    #[test]
    fn scripted_alerts_and_dropouts() {
        let mut core = DemoCore::new(DemoConfig {
            tracks: 8,
            prepopulate: false,
            script: DemoConfig::sample_alert_script(),
            ..DemoConfig::default()
        });
        drain(&mut core);
        core.handle(EngineCommand::Record);
        for _ in 0..300 {
            core.advance(0.01);
        }
        let events = drain(&mut core);
        let severities: Vec<Severity> = events
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Alert { alert } => Some(alert.severity),
                _ => None,
            })
            .collect();
        assert_eq!(
            severities,
            vec![Severity::Info, Severity::Warning, Severity::Critical]
        );
        assert_eq!(core.status().dropouts, 1);
        assert!(
            session_events(&events)
                .iter()
                .any(|e| matches!(e, SessionEvent::TakeDropout { .. }))
        );
        assert_eq!(
            core.session()
                .unwrap()
                .recording_take()
                .unwrap()
                .dropouts
                .len(),
            1
        );
    }

    #[test]
    fn devices_sessions_and_shutdown() {
        let (mut core, _) = core(8);
        core.handle(EngineCommand::CloseDevice);
        assert_eq!(core.status().device, DeviceState::Closed);
        core.handle(EngineCommand::Record);
        assert!(!core.status().is_recording(), "no device, no recording");
        let builtin = DeviceId {
            backend: "demo".into(),
            name: "Built-in Audio".into(),
        };
        core.handle(EngineCommand::OpenDevice {
            config: DeviceConfig {
                device: builtin,
                sample_rate: SampleRate::SR_48000,
                inputs: 2,
                outputs: 2,
                buffer_frames: None,
            },
        });
        assert_eq!(core.status().device, DeviceState::Running);
        assert_eq!(core.input_meters().len(), 2);
        drain(&mut core);

        core.handle(EngineCommand::NewSession {
            session: NewSession {
                dir: PathBuf::from("/tmp/x"),
                name: "Fresh".into(),
                sample_rate: SampleRate::SR_48000,
                sample_format: SampleFormat::Pcm24,
                tracks: 16,
            },
        });
        assert_eq!(core.session().unwrap().tracks.len(), 16);
        core.handle(EngineCommand::RunPreflight);
        let events = drain(&mut core);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EngineEvent::SessionOpened { .. }))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EngineEvent::Preflight { checks } if checks.len() >= 4))
        );

        core.handle(EngineCommand::Record);
        core.advance(0.1);
        core.handle(EngineCommand::CloseSession);
        assert!(core.session().is_some(), "cannot close while recording");
        drain(&mut core);
        core.handle(EngineCommand::Shutdown);
        let events = drain(&mut core);
        assert!(
            session_events(&events)
                .iter()
                .any(|e| matches!(e, SessionEvent::TakeFinished { .. })),
            "shutdown finalizes the take"
        );
        assert!(matches!(events.last(), Some(EngineEvent::Stopped)));
        assert!(core.is_stopped());
        core.handle(EngineCommand::Record);
        assert!(drain(&mut core).is_empty(), "no events after Stopped");
    }

    #[test]
    fn threaded_engine_answers_through_the_trait() {
        let engine: Arc<dyn EngineControl> = DemoEngine::start(DemoConfig {
            tracks: 16,
            prepopulate: false,
            ..DemoConfig::default()
        });
        let mut events = Vec::new();
        engine.poll_events(&mut events);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, EngineEvent::SessionOpened { .. }))
        );
        assert_eq!(engine.input_meters().len(), 16);
        engine.send(EngineCommand::Record);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !engine.status().is_recording() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(engine.status().is_recording());
        thread::sleep(Duration::from_millis(60));
        assert!(engine.status().take_frames > 0);
        engine.send(EngineCommand::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(5);
        events.clear();
        while !events.iter().any(|e| matches!(e, EngineEvent::Stopped)) && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
            engine.poll_events(&mut events);
        }
        assert!(events.iter().any(|e| matches!(e, EngineEvent::Stopped)));
    }
}
