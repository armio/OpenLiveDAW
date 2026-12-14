//! The contract between a front end (GUI, CLI, remote control) and the audio engine.
//!
//! The engine owns the audio device, the disk threads and the session (it is the
//! single writer of the [`Session`]). A front end:
//!
//! * sends [`EngineCommand`]s (never blocks, never touches audio or disk itself);
//! * drains [`EngineEvent`]s and applies the contained [`SessionEvent`]s to its own
//!   mirror of the session;
//! * polls the cheap [`EngineStatus`] snapshot and the lock-free
//!   [`MeterBank`](crate::meter::MeterBank)s once per UI frame.
//!
//! Everything here is plain serializable data, so the same contract can later cross a
//! process boundary (engine in its own process that keeps recording if the GUI dies)
//! or a network link (backup recorder following a main machine).

use crate::event::SessionEvent;
use crate::journal::OpenReport;
use crate::meter::MeterBank;
use crate::session::Session;
use crate::time::{Frames, SampleFormat, SampleRate};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// Identifies an audio device within a backend.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId {
    /// Backend name, e.g. `"coreaudio"`, `"asio"`, `"jack"`, `"alsa"`, `"sim"`.
    pub backend: String,
    /// Device name as reported by the backend.
    pub name: String,
}

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.name, self.backend)
    }
}

/// What a backend reports about a device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub max_inputs: u16,
    pub max_outputs: u16,
    /// Sample rates the device can run at (Hz), ascending.
    pub sample_rates: Vec<u32>,
    /// The rate the device is running at right now, if known. For AoIP devices this
    /// is dictated by the network clock and should be followed, not changed.
    pub current_sample_rate: Option<u32>,
    /// Supported buffer sizes in frames `(min, max)`, if the backend reports them.
    pub buffer_frames_range: Option<(u32, u32)>,
    pub is_default_input: bool,
    pub is_default_output: bool,
}

/// How to open a device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub device: DeviceId,
    pub sample_rate: SampleRate,
    /// Number of input channels to open (0 = playback only).
    pub inputs: u16,
    /// Number of output channels to open (0 = record only).
    pub outputs: u16,
    /// Requested buffer size in frames; `None` lets the backend decide.
    pub buffer_frames: Option<u32>,
}

/// Transport state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransportState {
    #[default]
    Stopped,
    Playing,
    Recording,
}

/// State of the audio device stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    /// No device is open.
    #[default]
    Closed,
    /// The stream is running.
    Running,
    /// The device disappeared or stalled; the engine is trying to reopen it.
    Reconnecting,
}

/// State of the link to the mixing console.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleState {
    /// No console configured.
    #[default]
    Disabled,
    Connecting,
    Connected,
    /// Connection lost; retrying.
    Lost,
}

/// Why a console search runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleSearchReason {
    /// The operator pressed "Find console".
    #[default]
    Requested,
    /// The front end looked on its own (Setup opened with no console set): show a
    /// result as an offer, say nothing when there is none.
    Quiet,
    /// The engine looks for the saved console because its address stopped answering.
    Reconnect,
}

/// A console that answered a search.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredConsole {
    /// IP address to put in the console settings.
    pub host: String,
    pub port: u16,
    /// As reported (`devinfo productname`), e.g. `"DM5C"`.
    pub product: String,
    /// For people, e.g. `"DM5 Compact"`.
    pub model: String,
    /// e.g. `"V2.00"`.
    pub firmware: Option<String>,
    /// The name set on the console, when it reports one.
    pub device_name: Option<String>,
    /// Network interface it was found on (e.g. `"en5"`), when known.
    pub interface: Option<String>,
    /// Same identity as the console saved in the session.
    pub matches_saved: bool,
}

/// State of a console search, sent whole whenever it changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ConsoleSearch {
    pub reason: ConsoleSearchReason,
    /// Still running.
    pub searching: bool,
    /// Local networks searched, one line each (`"en0 192.168.0.10/24"`).
    pub networks: Vec<String>,
    /// Consoles found so far, in the order they answered.
    pub found: Vec<DiscoveredConsole>,
    /// Ended by [`EngineCommand::CancelConsoleSearch`].
    pub cancelled: bool,
}

/// Formats a session can be exported to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// AAF with linked (external) Broadcast WAV media.
    Aaf,
    /// Reaper project.
    ReaperProject,
    /// Markers as CSV.
    MarkersCsv,
}

/// What to export.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportRequest {
    pub format: ExportFormat,
    /// Destination file. `None` picks a name inside the session's `Exports` folder.
    pub path: Option<PathBuf>,
    /// Limit the export to a timeline range.
    pub range: Option<(Frames, Frames)>,
}

/// Parameters for a new session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewSession {
    /// Folder to create (must not already contain a session).
    pub dir: PathBuf,
    pub name: String,
    pub sample_rate: SampleRate,
    pub sample_format: SampleFormat,
    /// Number of tracks to create, mapped 1:1 to device channels and armed.
    pub tracks: u16,
}

/// A request from a front end to the engine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum EngineCommand {
    // ---- devices ----
    /// Re-enumerate audio devices; answered with [`EngineEvent::Devices`].
    RefreshDevices,
    OpenDevice {
        config: DeviceConfig,
    },
    CloseDevice,

    // ---- session ----
    NewSession {
        session: NewSession,
    },
    OpenSession {
        file: PathBuf,
    },
    SaveSession,
    CloseSession,
    /// A user edit. The engine validates it, journals it and broadcasts it back as
    /// [`EngineEvent::Session`]; rejected edits produce an [`Alert`].
    Edit {
        event: SessionEvent,
    },

    // ---- transport ----
    /// Start recording all armed tracks (including the pre-record buffer).
    Record,
    /// Start playback from the current position.
    Play,
    /// Stop recording or playback.
    Stop,
    /// Move the playhead. Ignored while recording.
    Locate {
        position: Frames,
    },
    /// Loop playback between two positions, or clear the loop.
    SetLoop {
        range: Option<(Frames, Frames)>,
    },
    /// Drop a marker at the current record/play position (resolved by the engine at
    /// the moment the command is received, so UI latency does not shift it).
    AddMarker {
        name: Option<String>,
    },

    // ---- settings ----
    /// Seconds of audio kept in memory before Record is pressed.
    SetPreRecordSecs {
        secs: u32,
    },
    /// Clear clip latches on all meters.
    ClearClips,
    /// Run the pre-flight checks; answered with [`EngineEvent::Preflight`].
    RunPreflight,
    /// Look for Yamaha consoles on the local networks (a few seconds, off the control
    /// and audio threads); progress and results arrive as
    /// [`EngineEvent::ConsoleSearch`]. Restarts a search already running.
    FindConsoles {
        #[serde(default)]
        quiet: bool,
    },
    /// Stop the running console search.
    CancelConsoleSearch,

    // ---- export ----
    Export {
        request: ExportRequest,
    },

    /// Stop everything, finalize files, save the session and exit the engine threads.
    Shutdown,
}

/// How serious an alert is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Informational; may be shown as a transient toast.
    Info,
    /// Something needs attention soon; recording continues.
    Warning,
    /// Audio is being lost or is about to be; must stay visible until acknowledged.
    Critical,
}

/// What an alert is about. Front ends use this to group and de-duplicate alerts and
/// to decide whether to offer a recovery action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    DiskSpaceLow,
    DiskFull,
    DiskTooSlow,
    WriteError,
    Dropout,
    DeviceLost,
    DeviceRestored,
    SampleRateMismatch,
    ConsoleLost,
    ConsoleRestored,
    SessionRecovered,
    CommandRejected,
    ExportFinished,
    /// The export was written but leaves clips out (missing audio files, overlaps): the
    /// file is usable, yet not the whole session.
    ExportPartial,
    ExportFailed,
    Other,
}

/// Something the operator should know about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub severity: Severity,
    pub kind: AlertKind,
    /// States the cause and, where possible, what to do about it.
    pub message: String,
}

/// Outcome of one pre-flight check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

/// One pre-flight check result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreflightCheck {
    /// Short title, e.g. `"Disk write speed"`.
    pub name: String,
    pub status: CheckStatus,
    /// Measured value and advice, e.g. `"212 MB/s (need 18 MB/s)"`.
    pub detail: String,
}

/// Something that happened in the engine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "evt", rename_all = "snake_case")]
pub enum EngineEvent {
    Devices {
        devices: Vec<DeviceInfo>,
    },
    DeviceOpened {
        config: DeviceConfig,
        buffer_frames: u32,
    },
    DeviceClosed,

    /// A session was created or opened. Front ends replace their mirror with it.
    SessionOpened {
        session: Box<Session>,
        dir: PathBuf,
        report: OpenReport,
    },
    SessionClosed,
    /// A session event was committed. Front ends apply it to their mirror.
    Session {
        seq: u64,
        event: SessionEvent,
    },

    Transport {
        state: TransportState,
    },
    Alert {
        alert: Alert,
    },
    Preflight {
        checks: Vec<PreflightCheck>,
    },
    ConsoleChanged {
        state: ConsoleState,
        description: String,
    },
    /// Progress or result of a console search.
    ConsoleSearch {
        search: ConsoleSearch,
    },
    /// The engine has shut down; no further events follow.
    Stopped,
}

/// A cheap snapshot of engine state, polled once per UI frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct EngineStatus {
    pub transport: TransportState,
    pub device: DeviceState,
    pub console: ConsoleState,
    /// Timeline position of the record head while recording, otherwise the playhead.
    pub position: Frames,
    /// Length of the take being recorded (0 when not recording).
    pub take_frames: Frames,
    /// Active loop range, if any.
    pub loop_range: Option<(Frames, Frames)>,
    /// Sample rate of the running stream.
    pub sample_rate: Option<u32>,
    pub input_channels: u16,
    pub output_channels: u16,
    /// Free bytes on the recording volume.
    pub disk_free_bytes: Option<u64>,
    /// Estimated recording time left at the current track count, in seconds.
    pub disk_remaining_secs: Option<u64>,
    /// Fill level of the capture buffer between the audio thread and the disk writer
    /// (`0.0` empty .. `1.0` full). Sustained high values mean the disk is too slow.
    pub capture_fill: f32,
    /// Fill level of the playback read-ahead buffer (`1.0` = full, healthy).
    pub playback_fill: f32,
    /// Seconds of pre-record audio currently held in memory.
    pub pre_record_secs: f32,
    /// Dropouts since the stream was opened (buffer overflows, xruns, device losses).
    pub dropouts: u64,
    /// Fraction of the audio callback period spent in our callback (`0.0..=1.0`).
    pub callback_load: f32,
}

impl EngineStatus {
    /// Whether a record pass is running.
    pub fn is_recording(&self) -> bool {
        self.transport == TransportState::Recording
    }

    /// Whether playback is running.
    pub fn is_playing(&self) -> bool {
        self.transport == TransportState::Playing
    }
}

/// The handle a front end holds on an engine.
///
/// All methods are non-blocking and may be called from the UI thread.
pub trait EngineControl: Send + Sync {
    /// Queue a command for the engine.
    fn send(&self, command: EngineCommand);

    /// Move all pending events into `out` (oldest first).
    fn poll_events(&self, out: &mut Vec<EngineEvent>);

    /// Current status snapshot.
    fn status(&self) -> EngineStatus;

    /// Meters of the device inputs (one per input channel). The bank is replaced when
    /// a device is opened, so call this each frame rather than caching the `Arc`.
    fn input_meters(&self) -> Arc<MeterBank>;

    /// Meters of the device outputs (one per output channel).
    fn output_meters(&self) -> Arc<MeterBank>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::TrackId;

    #[test]
    fn commands_serialize_as_tagged_json() {
        let cmd = EngineCommand::Locate { position: 48_000 };
        assert_eq!(
            serde_json::to_string(&cmd).unwrap(),
            r#"{"cmd":"locate","position":48000}"#
        );
        let cmd = EngineCommand::Edit {
            event: SessionEvent::TrackArmChanged {
                id: TrackId(1),
                armed: false,
            },
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<EngineCommand>(&json).unwrap(), cmd);
        let unit = serde_json::to_string(&EngineCommand::Record).unwrap();
        assert_eq!(unit, r#"{"cmd":"record"}"#);
    }

    #[test]
    fn events_round_trip() {
        let ev = EngineEvent::Alert {
            alert: Alert {
                severity: Severity::Critical,
                kind: AlertKind::DiskFull,
                message: "Recording drive is full. Recording stopped; free space or switch drives."
                    .into(),
            },
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<EngineEvent>(&json).unwrap(), ev);
        assert!(Severity::Critical > Severity::Warning && Severity::Warning > Severity::Info);
    }

    #[test]
    fn status_defaults_are_idle() {
        let s = EngineStatus::default();
        assert!(!s.is_recording() && !s.is_playing());
        assert_eq!(s.device, DeviceState::Closed);
        assert_eq!(s.console, ConsoleState::Disabled);
    }
}
