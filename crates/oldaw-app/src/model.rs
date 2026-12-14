//! UI-side state: the mirror of the engine's session plus everything the chrome shows.
//!
//! The model talks to the engine only through [`EngineControl`]. It never mutates the mirror
//! session itself: edits are sent as [`EngineCommand::Edit`] and come back as events.
//! Nothing here needs a window, so the behaviour (record lock, stop confirmation, alerts,
//! undo toasts) is unit-tested directly.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Local, Timelike};
use oldaw_core::engine_api::{
    Alert, AlertKind, ConsoleSearch, ConsoleSearchReason, ConsoleState, DeviceConfig, DeviceInfo,
    DeviceState, EngineCommand, EngineControl, EngineEvent, EngineStatus, PreflightCheck, Severity,
    TransportState,
};
use oldaw_core::meter::MeterBallistics;
use oldaw_core::session::ConsoleConfig;
use oldaw_core::{
    FrameRate, Frames, MarkerId, MarkerKind, SampleRate, Session, SessionEvent, TimelineMode,
    Track, TrackId,
};

use crate::format;
use crate::theme::timing;

pub mod actions;

use crate::prefs::Prefs;

/// The four destinations of the navigation rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewId {
    Meters,
    /// The arrange view: track headers and lanes with waveforms on one time scale.
    Tracks,
    Session,
    Setup,
}

impl ViewId {
    pub const ALL: [ViewId; 4] = [
        ViewId::Meters,
        ViewId::Tracks,
        ViewId::Session,
        ViewId::Setup,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ViewId::Meters => "Meters",
            ViewId::Tracks => "Tracks",
            ViewId::Session => "Session",
            ViewId::Setup => "Setup",
        }
    }

    /// Parse a command-line name (case-insensitive).
    pub fn parse(name: &str) -> Option<ViewId> {
        // "timeline" and "arrange" are the Tracks view: the two were merged.
        if ["timeline", "arrange"]
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(name))
        {
            return Some(ViewId::Tracks);
        }
        ViewId::ALL
            .into_iter()
            .find(|v| v.label().eq_ignore_ascii_case(name))
    }
}

/// How a toast looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastTone {
    Info,
    Success,
    Warning,
}

/// A transient message above the transport bar.
#[derive(Clone, Debug)]
pub struct Toast {
    pub id: u64,
    pub tone: ToastTone,
    pub text: String,
    /// Command that reverses the action this toast reports.
    pub undo: Option<EngineCommand>,
    /// Further commands the same Undo sends (an action that changed several tracks).
    pub undo_more: Vec<EngineCommand>,
    /// Marker this toast reports; the toast then offers Rename.
    pub rename_marker: Option<MarkerId>,
    /// Take this toast reports; the toast then offers Files (its list in the Session view).
    pub show_take: Option<oldaw_core::TakeId>,
    pub expires: Instant,
}

/// A persistent alert under the top bar; stays until acknowledged.
#[derive(Clone, Debug, PartialEq)]
pub struct Banner {
    pub id: u64,
    pub alert: Alert,
    /// How many times the same alert has been raised since it was first shown.
    pub count: u32,
}

/// The dialog that is open, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    /// "Stop recording?" Keep recording is the safe default.
    ConfirmStop,
    /// The window was asked to close while recording.
    ConfirmQuitWhileRecording,
    /// Text entry: new name of a track.
    RenameTrack { id: TrackId },
    /// Text entry: new name of a marker, with a Delete button.
    EditMarker { id: MarkerId },
    /// Text entry: new name of the session.
    RenameSession,
    /// Text entry: host name or address of the console.
    ConsoleHost,
    /// Text entry (session name) plus track count, frame rate, sample rate and parent
    /// folder.
    NewSession {
        tracks: u16,
        sample_rate: SampleRate,
        frame_rate: FrameRate,
        folder: PathBuf,
    },
    /// The timecode frame rate of the open session: one of six choices.
    FrameRate,
    /// The colour of one track (its chip in the Tracks view) or of every selected track
    /// (the Colour button of select mode): a grid of named swatches.
    TrackColor { ids: Vec<TrackId> },
    /// The timeline mode `mode` was tapped and the session has takes that are not where
    /// that mode would put them: move them, or place only new takes that way?
    MoveTakes { mode: TimelineMode },
}

/// What to say when the engine has echoed a timeline change (Setup view).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineToast {
    /// The mode changed; `kept` existing takes stay where they are.
    Mode { kept: usize },
    /// `moved` takes went to their place under `mode`; `collisions` of them could not
    /// sit at their own clock time.
    Moved {
        mode: TimelineMode,
        moved: usize,
        collisions: usize,
    },
}

/// The frame rate chosen in the New session dialog, waiting for that session to open.
/// `NewSession` carries no frame rate, so it follows as an edit (see `SessionOpened`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFrameRate {
    pub dir: PathBuf,
    pub name: String,
    pub frame_rate: FrameRate,
}

impl Dialog {
    /// Whether the dialog contains the text field (and therefore owns the keyboard).
    pub fn has_text_field(&self) -> bool {
        !matches!(
            self,
            Dialog::ConfirmStop
                | Dialog::ConfirmQuitWhileRecording
                | Dialog::FrameRate
                | Dialog::TrackColor { .. }
                | Dialog::MoveTakes { .. }
        )
    }

    /// A dialog of choices about the open session: it closes when that session goes away.
    pub fn is_session_choice(&self) -> bool {
        matches!(
            self,
            Dialog::FrameRate | Dialog::TrackColor { .. } | Dialog::MoveTakes { .. }
        )
    }
}

/// What the time display in the top bar shows. Compared between ticks so the display is
/// re-rendered only when a visible character changes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ClockFace {
    pub primary: String,
    pub caption: String,
    pub secondary: String,
}

/// Why a tick asks for a redraw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TickOutcome {
    /// Session, transport, status text, alerts, toasts or dialog changed.
    pub chrome_changed: bool,
    /// The time display changed.
    pub clock_changed: bool,
}

/// The text of the status cluster, compared between ticks.
#[derive(Clone, Debug, PartialEq, Default)]
struct StatusFace {
    transport: TransportState,
    disk: String,
    buffer: String,
    load: String,
    dropouts: u64,
    device: String,
    console: ConsoleState,
    loop_range: Option<(Frames, Frames)>,
    /// Playhead while the transport is stopped, so that a locate redraws the views at once.
    /// `None` while playing or recording: views that follow the moving playhead ask for
    /// animation frames themselves, and the chrome must not redraw every frame.
    parked_position: Option<Frames>,
}

/// What RECORD would record right now: shown beside the button before it is tapped, so a
/// device with fewer inputs than armed tracks is visible before the take, not after.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RecordReadiness {
    /// Armed tracks.
    pub armed: usize,
    /// Armed tracks whose input is one of the open device's input channels.
    pub ready: usize,
    /// One-based numbers of armed tracks without such an input (not recorded).
    pub missing: Vec<usize>,
}

/// What a pre-flight result was measured against. When any of it changes the result no
/// longer describes the setup, and the Setup view says so ("Check again") with the reason.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PreflightContext {
    /// Session id and name.
    pub session: Option<(String, String)>,
    /// Where takes are written: the session folder.
    pub destination: Option<PathBuf>,
    /// Device name, its sample rate and its input channels.
    pub device: Option<String>,
    pub sample_rate: Option<u32>,
    pub inputs: Option<u16>,
    /// Armed tracks, in session order.
    pub armed: Vec<TrackId>,
}

impl PreflightContext {
    /// Why a result taken in `self` does not describe `now`, one short phrase per change
    /// (empty when nothing that matters changed).
    pub fn changes_to(&self, now: &PreflightContext) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.session.as_ref().map(|s| &s.0) != now.session.as_ref().map(|s| &s.0) {
            reasons.push(match &now.session {
                Some((_, name)) => format!("another session is open (\"{name}\")"),
                None => "the session was closed".to_string(),
            });
        } else if self.destination != now.destination {
            reasons.push("the recording folder changed".to_string());
        }
        if self.device != now.device {
            reasons.push(match &now.device {
                Some(name) => format!("the audio device changed ({name})"),
                None => "the audio device was closed".to_string(),
            });
        } else {
            if self.sample_rate != now.sample_rate {
                reasons.push(match (self.sample_rate, now.sample_rate) {
                    (Some(a), Some(b)) => format!(
                        "the sample rate changed ({} to {})",
                        format::sample_rate_short(a),
                        format::sample_rate_short(b)
                    ),
                    _ => "the sample rate changed".to_string(),
                });
            }
            if self.inputs != now.inputs {
                reasons.push(match (self.inputs, now.inputs) {
                    (Some(a), Some(b)) => format!("the device inputs changed ({a} to {b})"),
                    _ => "the device inputs changed".to_string(),
                });
            }
        }
        if self.armed != now.armed {
            reasons.push(format!(
                "the armed tracks changed ({} to {} armed)",
                self.armed.len(),
                now.armed.len()
            ));
        }
        reasons
    }
}

/// How the last export ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    Complete,
    /// Written, but clips are missing from it.
    Partial,
    Failed,
}

/// The result of the last export, kept in the Session view until the next one (a toast
/// leaves after a few seconds; this does not).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportRecord {
    pub outcome: ExportOutcome,
    pub message: String,
    /// Wall-clock time the result arrived ("21:14").
    pub at: String,
}

/// Where a track clipped: on the way in (recording) or on the way out (playback).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TrackClip {
    pub input: bool,
    pub output: bool,
}

impl TrackClip {
    pub fn any(self) -> bool {
        self.input || self.output
    }

    /// The warning word with its origin: "IN CLIP", "OUT CLIP" or "IN+OUT CLIP".
    pub fn label(self) -> Option<&'static str> {
        match (self.input, self.output) {
            (true, true) => Some("IN+OUT CLIP"),
            (true, false) => Some("IN CLIP"),
            (false, true) => Some("OUT CLIP"),
            (false, false) => None,
        }
    }

    /// The short form for a narrow meter: "IN", "OUT" or "I+O".
    pub fn short_label(self) -> Option<&'static str> {
        match (self.input, self.output) {
            (true, true) => Some("I+O"),
            (true, false) => Some("IN"),
            (false, true) => Some("OUT"),
            (false, false) => None,
        }
    }
}

/// Which latch a Clear clip button clears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipOrigin {
    Input,
    Output,
}

/// The armed tracks a take left out, remembered from its start until its end.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TakeRun {
    id: oldaw_core::TakeId,
    /// One-based numbers of armed tracks that were not recorded.
    missing: Vec<usize>,
}

/// Files of a recovered (or failed) take that hold no audio after the repair: the file was
/// missing or could not be read. Empty for a take that ended normally.
pub fn lost_files(take: &oldaw_core::Take) -> Vec<&oldaw_core::session::TakeFile> {
    match take.status {
        oldaw_core::TakeStatus::Recovered | oldaw_core::TakeStatus::Failed => {
            take.files.iter().filter(|f| f.frames == 0).collect()
        }
        _ => Vec::new(),
    }
}

/// All UI state that does not belong to a single view.
pub struct AppModel {
    engine: Arc<dyn EngineControl>,
    /// Mirror of the engine's session.
    pub session: Option<Session>,
    pub session_dir: Option<PathBuf>,
    pub status: EngineStatus,
    pub devices: Vec<DeviceInfo>,
    pub device_config: Option<DeviceConfig>,
    pub console_description: String,
    pub preflight: Vec<PreflightCheck>,
    /// What `preflight` was measured against.
    pub preflight_context: Option<PreflightContext>,
    /// One ballistics state per input channel.
    pub meters: Vec<MeterBallistics>,
    /// Clip latch per input channel.
    pub clips: Vec<bool>,
    /// One ballistics state per device output channel (what playback sends out).
    pub output_meters: Vec<MeterBallistics>,
    /// Clip latch per output channel.
    pub output_clips: Vec<bool>,
    pub banners: Vec<Banner>,
    pub toasts: VecDeque<Toast>,
    pub dialog: Option<Dialog>,
    pub record_lock: bool,
    pub view: ViewId,
    pub selected_track: Option<TrackId>,
    pub clock: ClockFace,
    /// Set when the engine reported `Stopped`.
    pub engine_stopped: bool,
    status_face: StatusFace,
    last_tick: Option<Instant>,
    last_trace: Option<Instant>,
    events: Vec<EngineEvent>,
    next_id: u64,
    /// `AddMarker` commands sent and not yet echoed; their markers get an Undo toast.
    pending_marker_toasts: u32,
    /// The engine is the in-memory demo: platform file dialogs are stubbed.
    pub demo_mode: bool,
    /// Requested pre-record length in seconds (the status only reports what is held).
    pub pre_record_target: u32,
    /// Console settings as edited in Setup. Mirrors the session's configuration while one
    /// is set and keeps the host and options while the console link is off.
    pub console_draft: ConsoleConfig,
    /// A loop start that was set before any loop end exists.
    pub loop_start_pending: Option<Frames>,
    /// How many commands the engine has refused so far. A view that sends a stream of
    /// commands (scrubbing) watches it and stops when it moves.
    pub rejected_commands: u64,
    /// Layout preferences of this computer (meter size, row height).
    pub prefs: Prefs,
    /// Where the preferences are saved; `None` = not saved (tests, plain demo runs).
    pub prefs_path: Option<PathBuf>,
    /// Folder the New session dialog starts in when the command line or the environment
    /// names one (`--session-dir`, `OLDAW_SESSION_DIR`); it wins over the usual default.
    pub session_parent_override: Option<PathBuf>,
    /// Set by Create in the New session dialog, used up by the next `SessionOpened`.
    pub pending_frame_rate: Option<PendingFrameRate>,
    /// A frame rate was chosen in the Session view: confirm it when the engine echoes it.
    frame_rate_toast_pending: bool,
    /// A timeline mode was chosen in the Setup view: confirm it when the engine echoes it.
    timeline_toast_pending: Option<TimelineToast>,
    /// [Refresh devices] was tapped: confirm when the engine answers with the list.
    devices_refresh_pending: bool,
    /// The console search shown in Setup > Console (running, or its results until a
    /// console is chosen or the list is closed).
    pub console_search: Option<ConsoleSearch>,
    /// Setup has looked for a console on its own once (first open, none configured).
    quiet_console_search_done: bool,
    /// The take being recorded and the armed tracks it leaves out.
    take_run: Option<TakeRun>,
    /// The take the Session view shows the files of.
    pub selected_take: Option<oldaw_core::TakeId>,
    /// The result of the last export of the open session.
    pub last_export: Option<ExportRecord>,
    /// Armed tracks (one-based numbers) each take of this run left out for want of an input.
    pub not_recorded: std::collections::HashMap<oldaw_core::TakeId, Vec<usize>>,
}

impl AppModel {
    pub fn new(engine: Arc<dyn EngineControl>) -> Self {
        AppModel {
            engine,
            session: None,
            session_dir: None,
            status: EngineStatus::default(),
            devices: Vec::new(),
            device_config: None,
            console_description: String::new(),
            preflight: Vec::new(),
            preflight_context: None,
            meters: Vec::new(),
            output_meters: Vec::new(),
            output_clips: Vec::new(),
            clips: Vec::new(),
            banners: Vec::new(),
            toasts: VecDeque::new(),
            dialog: None,
            record_lock: false,
            view: ViewId::Meters,
            selected_track: None,
            clock: ClockFace::default(),
            engine_stopped: false,
            status_face: StatusFace::default(),
            last_tick: None,
            last_trace: None,
            events: Vec::new(),
            next_id: 1,
            pending_marker_toasts: 0,
            demo_mode: false,
            pre_record_target: actions::PRE_RECORD_DEFAULT_SECS,
            console_draft: actions::default_console_config(),
            loop_start_pending: None,
            rejected_commands: 0,
            prefs: Prefs::default(),
            prefs_path: None,
            session_parent_override: None,
            pending_frame_rate: None,
            frame_rate_toast_pending: false,
            timeline_toast_pending: None,
            devices_refresh_pending: false,
            console_search: None,
            quiet_console_search_done: false,
            take_run: None,
            selected_take: None,
            not_recorded: std::collections::HashMap::new(),
            last_export: None,
        }
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Sample rate used for time formatting.
    pub fn sample_rate(&self) -> SampleRate {
        self.session
            .as_ref()
            .map(|s| s.sample_rate)
            .unwrap_or(SampleRate::SR_48000)
    }

    pub fn is_recording(&self) -> bool {
        self.status.is_recording()
    }

    pub fn is_playing(&self) -> bool {
        self.status.is_playing()
    }

    /// Name of the open audio device.
    pub fn device_name(&self) -> Option<&str> {
        self.device_config.as_ref().map(|c| c.device.name.as_str())
    }

    /// Tracks of the mirror session (empty without a session).
    pub fn tracks(&self) -> &[Track] {
        self.session
            .as_ref()
            .map(|s| s.tracks.as_slice())
            .unwrap_or(&[])
    }

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.session.as_ref().and_then(|s| s.track(id))
    }

    /// Index of the selected track in session order.
    pub fn selected_index(&self) -> Option<usize> {
        let id = self.selected_track?;
        self.session.as_ref()?.track_index(id)
    }

    /// Ballistics shown for a track: while playing, the output channel the track plays to
    /// (so mute and solo are visible); otherwise the input channel it records from.
    pub fn track_meter(&self, track: &Track) -> Option<&MeterBallistics> {
        if self.status.is_playing() {
            self.output_meters.get(track.output? as usize)
        } else {
            self.meters.get(track.input? as usize)
        }
    }

    /// Clip latches of a track, by origin: the input channel it records from and the
    /// output channel it plays to. A meter shows the output while playing and the input
    /// otherwise, so a latch always says which of the two clipped ("IN CLIP", "OUT CLIP").
    pub fn track_clip(&self, track: &Track) -> TrackClip {
        TrackClip {
            input: track
                .input
                .and_then(|ch| self.clips.get(ch as usize).copied())
                .unwrap_or(false),
            // Only from output data: a track without an output, or a device without
            // output meters, never shows OUT CLIP.
            output: track
                .output
                .and_then(|ch| self.output_clips.get(ch as usize).copied())
                .unwrap_or(false),
        }
    }

    /// Whether any latch of the track is set.
    pub fn track_clipped(&self, track: &Track) -> bool {
        self.track_clip(track).any()
    }

    pub fn any_clip(&self) -> bool {
        self.clips.iter().chain(&self.output_clips).any(|c| *c)
    }

    /// Select the next track after the selected one (wrapping) that holds a clip warning;
    /// the Meters view follows the selection to its page and names it in the detail strip.
    /// Returns whether there was one.
    pub fn select_next_clip(&mut self) -> bool {
        let count = self.tracks().len();
        let start = self.selected_index().map_or(0, |i| i + 1);
        let next = (0..count)
            .map(|k| (start + k) % count)
            .find(|&i| self.track_clipped(&self.tracks()[i]));
        if let Some(index) = next {
            self.selected_track = Some(self.tracks()[index].id);
        }
        next.is_some()
    }

    /// How many tracks hold a clip warning (the counter of "Clear clips").
    pub fn clipped_tracks(&self) -> usize {
        self.tracks()
            .iter()
            .filter(|t| self.track_clipped(t))
            .count()
    }

    // ------------------------------------------------------------------ tick

    /// One UI tick: drain engine events, read status, read meters, expire toasts.
    pub fn tick(&mut self, now: Instant) -> TickOutcome {
        let dt = self
            .last_tick
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.0);
        self.last_tick = Some(now);
        let mut chrome_changed = false;

        let mut events = std::mem::take(&mut self.events);
        self.engine.poll_events(&mut events);
        for event in events.drain(..) {
            chrome_changed |= self.apply_event(event, now);
        }
        self.events = events;

        self.status = self.engine.status();
        let face = self.status_face();
        if face != self.status_face {
            self.status_face = face;
            chrome_changed = true;
        }

        let bank = self.engine.input_meters();
        if self.meters.len() != bank.len() {
            self.meters = vec![MeterBallistics::new(); bank.len()];
            self.clips = vec![false; bank.len()];
            chrome_changed = true;
        }
        for (ch, (ballistics, clip)) in self
            .meters
            .iter_mut()
            .zip(self.clips.iter_mut())
            .enumerate()
        {
            let reading = bank.take(ch);
            ballistics.update(reading, dt);
            if *clip != reading.clipped {
                *clip = reading.clipped;
                chrome_changed = true;
            }
        }

        let bank = self.engine.output_meters();
        if self.output_meters.len() != bank.len() {
            self.output_meters = vec![MeterBallistics::new(); bank.len()];
            self.output_clips = vec![false; bank.len()];
            chrome_changed = true;
        }
        for (ch, (ballistics, clip)) in self
            .output_meters
            .iter_mut()
            .zip(self.output_clips.iter_mut())
            .enumerate()
        {
            let reading = bank.take(ch);
            ballistics.update(reading, dt);
            if *clip != reading.clipped {
                *clip = reading.clipped;
                chrome_changed = true;
            }
        }
        self.trace_status(now);

        let before = self.toasts.len();
        self.toasts.retain(|t| t.expires > now);
        chrome_changed |= self.toasts.len() != before;

        let clock = self.clock_face();
        let clock_changed = clock != self.clock;
        if clock_changed {
            self.clock = clock;
        }
        TickOutcome {
            chrome_changed,
            clock_changed,
        }
    }

    /// With `OLDAW_LOG=debug`: four lines a second with the transport, the position, the
    /// loop and which meters move. This is how a headless run is checked against the engine.
    fn trace_status(&mut self, now: Instant) {
        if !log::log_enabled!(target: "oldaw_status", log::Level::Debug) {
            return;
        }
        if self
            .last_trace
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(250))
        {
            return;
        }
        self.last_trace = Some(now);
        let moving = |meters: &[MeterBallistics]| -> String {
            let live: Vec<usize> = meters
                .iter()
                .enumerate()
                .filter(|(_, m)| m.level_db > -60.0)
                .map(|(ch, _)| ch + 1)
                .collect();
            match live.as_slice() {
                [] => "none".into(),
                [first, .., last] if live.len() == last - first + 1 => {
                    format!("{first}-{last} ({})", live.len())
                }
                _ if live.len() <= 12 => format!("{live:?}"),
                _ => format!("{:?}.. ({})", &live[..12], live.len()),
            }
        };
        let s = &self.status;
        log::debug!(
            target: "oldaw_status",
            "transport={:?} position={} take_frames={} loop={:?} play_fill={:.2} dropouts={} in={} out={}",
            s.transport,
            s.position,
            s.take_frames,
            s.loop_range,
            s.playback_fill,
            s.dropouts,
            moving(&self.meters),
            moving(&self.output_meters),
        );
    }

    fn status_face(&self) -> StatusFace {
        let s = &self.status;
        StatusFace {
            transport: s.transport,
            disk: format::disk_remaining(s.disk_remaining_secs),
            buffer: format::percent(s.capture_fill),
            load: format::percent(s.callback_load),
            dropouts: s.dropouts,
            device: format::device_label(s.device, self.device_name(), s.sample_rate),
            console: s.console,
            loop_range: s.loop_range,
            parked_position: (s.transport == TransportState::Stopped).then_some(s.position),
        }
    }

    fn clock_face(&self) -> ClockFace {
        let sr = self.sample_rate();
        let Some(session) = self.session.as_ref() else {
            return ClockFace {
                primary: "--:--:--".into(),
                caption: "NO SESSION".into(),
                secondary: format!("Clock {}", wall_clock()),
            };
        };
        if self.status.is_recording() {
            let take = session
                .recording_take()
                .map(|t| format!("TAKE {} ELAPSED", t.number))
                .unwrap_or_else(|| "TAKE ELAPSED".into());
            ClockFace {
                primary: format::clock_hms(self.status.take_frames, sr),
                caption: take,
                secondary: format!("Clock {}", wall_clock()),
            }
        } else {
            ClockFace {
                primary: format::clock_hms(self.status.position, sr),
                caption: "PLAYHEAD".into(),
                secondary: format!(
                    "TC {}",
                    format::timecode(self.status.position, sr, session.frame_rate)
                ),
            }
        }
    }

    /// Apply one engine event. Returns whether the chrome needs a redraw.
    fn apply_event(&mut self, event: EngineEvent, now: Instant) -> bool {
        match event {
            EngineEvent::Devices { devices } => {
                if std::mem::take(&mut self.devices_refresh_pending) {
                    let count = devices.len();
                    let text = match count {
                        0 => "Device list refreshed: no audio devices found".to_string(),
                        1 => "Device list refreshed: 1 device".to_string(),
                        _ => format!("Device list refreshed: {count} devices"),
                    };
                    self.push_toast(ToastTone::Info, text, None, now);
                }
                self.devices = devices;
            }
            EngineEvent::DeviceOpened { config, .. } => self.device_config = Some(config),
            EngineEvent::DeviceClosed => self.device_config = None,
            EngineEvent::SessionOpened {
                session,
                dir,
                report,
            } => {
                if let Some(console) = session.console.clone() {
                    self.console_draft = console;
                }
                // The frame rate of the New session dialog: only for the session that
                // dialog asked for (same folder and name, new and empty), and only once,
                // because whatever opens next uses the request up.
                let follow_up = self
                    .pending_frame_rate
                    .take()
                    .filter(|pending| {
                        pending.dir == dir
                            && pending.name == session.name
                            && session.takes.is_empty()
                            && report.replayed == 0
                            && report.interrupted_takes.is_empty()
                    })
                    .map(|pending| pending.frame_rate)
                    .filter(|rate| *rate != session.frame_rate);
                self.frame_rate_toast_pending = false;
                self.timeline_toast_pending = None;
                self.session = Some(*session);
                self.session_dir = Some(dir);
                self.selected_take = None;
                self.not_recorded.clear();
                self.take_run = None;
                self.last_export = None;
                self.selected_track = None;
                self.loop_start_pending = None;
                if self
                    .dialog
                    .as_ref()
                    .is_some_and(|d| d.has_text_field() || d.is_session_choice())
                {
                    self.dialog = None;
                }
                if let Some(frame_rate) = follow_up {
                    self.engine.send(EngineCommand::Edit {
                        event: SessionEvent::FrameRateChanged { frame_rate },
                    });
                }
                if report.replayed > 0 || !report.interrupted_takes.is_empty() {
                    // Point at the take to check: the last one interrupted, with how many
                    // files it kept, and open it in Session ("Files") with its missing
                    // files listed first.
                    let take = report.interrupted_takes.iter().rev().find_map(|id| {
                        self.session
                            .as_ref()
                            .and_then(|s| s.takes.iter().find(|t| t.id == *id))
                    });
                    let (tone, text, show) = match take {
                        Some(take) => {
                            let lost = lost_files(take).len();
                            let total = take.files.len();
                            let text = if lost > 0 {
                                format!(
                                    "Session restored after OpenLiveDAW did not close properly. \
                                     Take {}: recovered {}/{} files; Files lists the missing ones.",
                                    take.number,
                                    total - lost,
                                    total
                                )
                            } else {
                                format!(
                                    "Session restored after OpenLiveDAW did not close properly. \
                                     Take {}: all {total} files recovered; listen to its end.",
                                    take.number
                                )
                            };
                            let tone = if lost > 0 {
                                ToastTone::Warning
                            } else {
                                ToastTone::Info
                            };
                            (tone, text, Some(take.id))
                        }
                        None => (
                            ToastTone::Info,
                            "Session restored after OpenLiveDAW did not close properly. Check the last take."
                                .into(),
                            None,
                        ),
                    };
                    self.selected_take = show;
                    self.push_toast(tone, text, None, now);
                    if let Some(toast) = self.toasts.back_mut() {
                        toast.show_take = show;
                    }
                }
            }
            EngineEvent::SessionClosed => {
                self.session = None;
                self.selected_take = None;
                self.not_recorded.clear();
                self.take_run = None;
                self.last_export = None;
                self.session_dir = None;
                self.selected_track = None;
                self.loop_start_pending = None;
                self.frame_rate_toast_pending = false;
                self.timeline_toast_pending = None;
                if self.dialog.as_ref().is_some_and(|d| {
                    (d.has_text_field() && !matches!(d, Dialog::NewSession { .. }))
                        || d.is_session_choice()
                }) {
                    self.dialog = None;
                }
            }
            EngineEvent::Session { event, .. } => return self.apply_session_event(event, now),
            EngineEvent::Transport { state } => {
                self.status.transport = state;
                if state != TransportState::Recording
                    && matches!(self.dialog, Some(Dialog::ConfirmStop))
                {
                    self.dialog = None;
                }
            }
            EngineEvent::Alert { alert } => self.show_alert(alert, now),
            EngineEvent::Preflight { checks } => {
                self.preflight = checks;
                self.preflight_context = Some(self.current_preflight_context());
            }
            EngineEvent::ConsoleChanged { state, description } => {
                self.status.console = state;
                self.console_description = description;
            }
            EngineEvent::ConsoleSearch { search } => self.on_console_search(search),
            EngineEvent::Stopped => self.engine_stopped = true,
        }
        true
    }

    fn apply_session_event(&mut self, event: SessionEvent, now: Instant) -> bool {
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        if let Err(err) = session.apply(&event) {
            log::error!("mirror session rejected an engine event: {err}");
            return false;
        }
        match &event {
            // Progress checkpoints change nothing the chrome shows.
            SessionEvent::TakeProgress { .. } => false,
            SessionEvent::TakeStarted { take } => {
                let id = take.id;
                let recorded: Vec<TrackId> = take.files.iter().map(|f| f.track).collect();
                let missing: Vec<usize> = self
                    .tracks()
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.armed && !recorded.contains(&t.id))
                    .map(|(index, _)| index + 1)
                    .collect();
                self.not_recorded.insert(id, missing.clone());
                self.take_run = Some(TakeRun { id, missing });
                true
            }
            SessionEvent::TakeFinished { id, .. } => {
                let id = *id;
                let missing = self
                    .take_run
                    .take()
                    .filter(|run| run.id == id)
                    .map(|run| run.missing)
                    .unwrap_or_default();
                let summary = self
                    .session
                    .as_ref()
                    .and_then(|s| s.take(id))
                    .map(|take| format::take_files_summary(take, &missing));
                if let Some(text) = summary {
                    self.selected_take = Some(id);
                    let tone = if missing.is_empty() {
                        ToastTone::Success
                    } else {
                        ToastTone::Warning
                    };
                    self.push_toast(tone, text, None, now);
                    if let Some(toast) = self.toasts.back_mut() {
                        toast.show_take = Some(id);
                    }
                }
                true
            }
            SessionEvent::MarkerAdded { marker } => {
                if marker.kind == MarkerKind::User && self.pending_marker_toasts > 0 {
                    self.pending_marker_toasts -= 1;
                    let text = format!(
                        "{} added at {}",
                        marker.name,
                        format::clock_short(marker.position, self.sample_rate())
                    );
                    let undo = EngineCommand::Edit {
                        event: SessionEvent::MarkerRemoved { id: marker.id },
                    };
                    let id = marker.id;
                    self.push_toast(ToastTone::Success, text, Some(undo), now);
                    if let Some(toast) = self.toasts.back_mut() {
                        toast.rename_marker = Some(id);
                    }
                }
                true
            }
            SessionEvent::FrameRateChanged { frame_rate } => {
                if std::mem::take(&mut self.frame_rate_toast_pending) {
                    let text = format!("Frame rate: {}", format::frame_rate_long(*frame_rate));
                    self.push_toast(ToastTone::Success, text, None, now);
                }
                true
            }
            SessionEvent::TimelineModeChanged { timeline_mode } => {
                if let Some(TimelineToast::Mode { kept }) = self.timeline_toast_pending {
                    self.timeline_toast_pending = None;
                    let text = format::timeline_mode_changed(*timeline_mode, kept);
                    self.push_toast(ToastTone::Success, text, None, now);
                }
                true
            }
            SessionEvent::TakesMoved { .. } => {
                if let Some(TimelineToast::Moved {
                    mode,
                    moved,
                    collisions,
                }) = self.timeline_toast_pending
                {
                    self.timeline_toast_pending = None;
                    let text = format::takes_moved(mode, moved, collisions);
                    self.push_toast(ToastTone::Success, text, None, now);
                }
                true
            }
            SessionEvent::MarkerRemoved { id } => {
                if self.dialog == Some(Dialog::EditMarker { id: *id }) {
                    self.dialog = None;
                }
                self.toasts
                    .iter_mut()
                    .filter(|t| t.rename_marker == Some(*id))
                    .for_each(|t| {
                        t.rename_marker = None;
                    });
                true
            }
            SessionEvent::ConsoleConfigChanged {
                console: Some(console),
            } => {
                self.console_draft = console.clone();
                true
            }
            SessionEvent::TrackRemoved { id } => {
                if self.selected_track == Some(*id) {
                    self.selected_track = None;
                }
                if self.dialog == Some(Dialog::RenameTrack { id: *id }) {
                    self.dialog = None;
                }
                true
            }
            _ => true,
        }
    }

    fn show_alert(&mut self, alert: Alert, now: Instant) {
        let outcome = match alert.kind {
            AlertKind::ExportFinished => Some(ExportOutcome::Complete),
            AlertKind::ExportPartial => Some(ExportOutcome::Partial),
            AlertKind::ExportFailed => Some(ExportOutcome::Failed),
            _ => None,
        };
        if let Some(outcome) = outcome {
            self.last_export = Some(ExportRecord {
                outcome,
                message: alert.message.clone(),
                at: Local::now().format("%H:%M").to_string(),
            });
        }
        if alert.kind == AlertKind::CommandRejected {
            self.rejected_commands += 1;
            // Whatever was refused, nothing may follow it up later on its own.
            self.pending_frame_rate = None;
            self.frame_rate_toast_pending = false;
            self.timeline_toast_pending = None;
        }
        let persistent = match alert.severity {
            Severity::Critical => true,
            // A refused command is feedback for a tap, not a standing condition.
            Severity::Warning => alert.kind != AlertKind::CommandRejected,
            Severity::Info => false,
        };
        if persistent {
            if let Some(existing) = self.banners.iter_mut().find(|b| b.alert == alert) {
                existing.count += 1;
            } else {
                let id = self.next_id();
                self.banners.push(Banner {
                    id,
                    alert,
                    count: 1,
                });
                // Most severe first, then oldest first.
                self.banners.sort_by(|a, b| {
                    b.alert
                        .severity
                        .cmp(&a.alert.severity)
                        .then(a.id.cmp(&b.id))
                });
            }
        } else {
            let tone = match alert.severity {
                Severity::Info => ToastTone::Info,
                _ => ToastTone::Warning,
            };
            self.push_toast(tone, alert.message, None, now);
        }
    }

    fn push_toast(
        &mut self,
        tone: ToastTone,
        text: String,
        undo: Option<EngineCommand>,
        now: Instant,
    ) {
        // A repeated message replaces the old toast instead of stacking.
        self.toasts.retain(|t| t.text != text);
        let lifetime = if tone == ToastTone::Warning {
            timing::TOAST_LONG
        } else {
            timing::TOAST
        };
        let id = self.next_id();
        self.toasts.push_back(Toast {
            id,
            tone,
            text,
            undo,
            undo_more: Vec::new(),
            rename_marker: None,
            show_take: None,
            expires: now + lifetime,
        });
        while self.toasts.len() > timing::TOAST_MAX_VISIBLE {
            self.toasts.pop_front();
        }
    }

    // -------------------------------------------------------------- transport

    /// RECORD was tapped. When something the operator has to do first is missing, say what and
    /// where instead of sending a command the engine would refuse; anything else the engine
    /// refuses comes back as an alert.
    pub fn press_record(&mut self, now: Instant) {
        if self.is_recording() {
            self.push_toast(ToastTone::Info, "Already recording.".into(), None, now);
        } else if let Some(reason) = self.record_blocker() {
            self.push_toast(ToastTone::Warning, reason.into(), None, now);
        } else {
            self.engine.send(EngineCommand::Record);
        }
    }

    /// Why RECORD cannot start a take right now, with the step that fixes it. `None` when
    /// nothing the UI can see stands in the way.
    pub fn record_blocker(&self) -> Option<&'static str> {
        let Some(session) = self.session.as_ref() else {
            return Some(
                "Cannot record: no session is open. Go to SESSION and tap New session (or \
                 Open session).",
            );
        };
        match self.status.device {
            DeviceState::Closed => {
                return Some(
                    "Cannot record: no audio device is open. Go to SETUP, pick the console's \
                     audio device and tap Open device.",
                );
            }
            DeviceState::Reconnecting => {
                return Some(
                    "Cannot record: the audio device is not delivering audio. Check its \
                     connection, then go to SETUP and open it again.",
                );
            }
            DeviceState::Running => {}
        }
        if !session.tracks.iter().any(|t| t.armed && t.input.is_some()) {
            return Some(
                "Cannot record: no track is armed. Go to TRACKS and arm the tracks to record \
                 (Arm all).",
            );
        }
        None
    }

    /// How many armed tracks RECORD would record with the open device, and which it would
    /// leave out. `None` without a session. Without an open device every armed track with
    /// an input counts as ready: RECORD is refused then anyway, with its own reason.
    pub fn record_readiness(&self) -> Option<RecordReadiness> {
        let session = self.session.as_ref()?;
        let inputs = match self.status.device {
            DeviceState::Closed => None,
            _ => self.device_config.as_ref().map(|c| c.inputs),
        };
        let mut readiness = RecordReadiness::default();
        for (index, track) in session.tracks.iter().enumerate() {
            if !track.armed {
                continue;
            }
            readiness.armed += 1;
            let has_input = match (track.input, inputs) {
                (None, _) => false,
                (Some(_), None) => true,
                (Some(input), Some(count)) => input < count,
            };
            if has_input {
                readiness.ready += 1;
            } else {
                readiness.missing.push(index + 1);
            }
        }
        Some(readiness)
    }

    /// Files the running take is writing (one per recorded track).
    pub fn recording_files(&self) -> Option<usize> {
        if !self.is_recording() {
            return None;
        }
        self.session
            .as_ref()
            .and_then(|s| s.recording_take())
            .map(|t| t.files.len())
    }

    /// The setup a pre-flight run would be measured against right now.
    pub fn current_preflight_context(&self) -> PreflightContext {
        let device_open = self.status.device != DeviceState::Closed;
        let config = self.device_config.as_ref().filter(|_| device_open);
        PreflightContext {
            session: self
                .session
                .as_ref()
                .map(|s| (s.id.to_string(), s.name.clone())),
            destination: self.session_dir.clone(),
            device: config.map(|c| c.device.name.clone()),
            sample_rate: config.map(|c| c.sample_rate.hz()),
            inputs: config.map(|c| c.inputs),
            armed: self
                .tracks()
                .iter()
                .filter(|t| t.armed)
                .map(|t| t.id)
                .collect(),
        }
    }

    /// Why the pre-flight result shown no longer holds; empty while it does (or when
    /// there is none).
    pub fn preflight_outdated(&self) -> Vec<String> {
        match &self.preflight_context {
            Some(then) if !self.preflight.is_empty() => {
                then.changes_to(&self.current_preflight_context())
            }
            _ => Vec::new(),
        }
    }

    /// One-based numbers of the armed tracks the running take leaves out.
    pub fn recording_missing(&self) -> &[usize] {
        match &self.take_run {
            Some(run) if self.is_recording() => &run.missing,
            _ => &[],
        }
    }

    /// PLAY was tapped.
    pub fn press_play(&mut self, now: Instant) {
        if self.is_recording() {
            self.push_toast(
                ToastTone::Warning,
                "Recording is running. Stop recording before playing back.".into(),
                None,
                now,
            );
        } else if !self.is_playing() {
            self.start_playback();
        }
    }

    /// Start playback the one way PLAY and the space bar share. After a take, and after
    /// opening a session, the playhead rests at the end of the session, where playback
    /// would stop at once: start where there is something to hear instead, the loop if one
    /// is set, otherwise the last take.
    fn start_playback(&mut self) {
        if let Some(position) = self.play_start_from_the_end() {
            self.engine.send(EngineCommand::Locate { position });
        }
        self.engine.send(EngineCommand::Play);
    }

    /// Where PLAY starts when the playhead rests at (or after) the end of the session.
    fn play_start_from_the_end(&self) -> Option<Frames> {
        let session = self.session.as_ref()?;
        let end = session.end_frame();
        if end == 0 || self.status.position < end {
            return None;
        }
        if let Some((start, _)) = self.status.loop_range {
            return Some(start);
        }
        session.takes.iter().map(|t| t.timeline_start).max()
    }

    /// STOP was tapped. Never stops a recording directly: it asks first, and does nothing
    /// but explain while the record lock is on.
    pub fn press_stop(&mut self, now: Instant) {
        if self.is_recording() {
            if self.record_lock {
                self.push_toast(
                    ToastTone::Warning,
                    "Record lock is on. Turn LOCK off to stop the recording.".into(),
                    None,
                    now,
                );
            } else {
                self.dialog = Some(Dialog::ConfirmStop);
            }
        } else if self.is_playing() {
            self.engine.send(EngineCommand::Stop);
        }
    }

    /// The space bar: play / stop, but never while recording.
    pub fn press_play_stop_key(&mut self, now: Instant) {
        if self.dialog.is_some() {
            return;
        }
        if self.is_recording() {
            self.push_toast(
                ToastTone::Info,
                "Recording: the space bar does not stop a take. Use STOP.".into(),
                None,
                now,
            );
        } else if self.is_playing() {
            self.engine.send(EngineCommand::Stop);
        } else {
            self.start_playback();
        }
    }

    /// The destructive button of the stop dialog.
    pub fn confirm_stop_recording(&mut self) {
        if matches!(self.dialog, Some(Dialog::ConfirmStop)) {
            self.dialog = None;
            if !self.record_lock {
                self.engine.send(EngineCommand::Stop);
            }
        }
    }

    /// The safe choice of whatever dialog is open (also Escape and a tap on the scrim).
    pub fn dismiss_dialog(&mut self) -> bool {
        self.dialog.take().is_some()
    }

    /// LOCK was tapped.
    pub fn toggle_record_lock(&mut self, now: Instant) {
        self.record_lock = !self.record_lock;
        if self.record_lock {
            // A pending stop question is withdrawn: the lock wins.
            if matches!(self.dialog, Some(Dialog::ConfirmStop)) {
                self.dialog = None;
            }
            self.push_toast(
                ToastTone::Info,
                "Record lock on: STOP is disabled until you unlock.".into(),
                None,
                now,
            );
        } else {
            self.push_toast(ToastTone::Info, "Record lock off.".into(), None, now);
        }
    }

    /// + MARKER was tapped (or `m`). Applies at once; the toast offers Undo.
    pub fn add_marker(&mut self, now: Instant) {
        if self.session.is_none() {
            self.push_toast(
                ToastTone::Warning,
                "No session open: no marker added.".into(),
                None,
                now,
            );
            return;
        }
        self.pending_marker_toasts += 1;
        self.engine.send(EngineCommand::AddMarker { name: None });
    }

    /// Previous-marker button. While recording the playhead cannot move.
    pub fn locate_prev_marker(&mut self, now: Instant) {
        self.locate_marker(false, now);
    }

    /// Next-marker button.
    pub fn locate_next_marker(&mut self, now: Instant) {
        self.locate_marker(true, now);
    }

    fn locate_marker(&mut self, forward: bool, now: Instant) {
        if self.is_recording() {
            self.push_toast(
                ToastTone::Info,
                "The playhead cannot move while recording.".into(),
                None,
                now,
            );
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let position = self.status.position;
        let target = if forward {
            session.next_marker(position).map(|m| m.position)
        } else {
            // While playing, "previous" within the first second of a marker goes one further
            // back, otherwise the playhead would stick to the marker it just passed.
            let grace = if self.is_playing() {
                session.sample_rate.hz() as Frames
            } else {
                0
            };
            session
                .prev_marker(position.saturating_sub(grace))
                .map(|m| m.position)
                .or((position > 0).then_some(0))
        };
        match target {
            Some(position) => self.engine.send(EngineCommand::Locate { position }),
            None => {
                let text = if forward {
                    "No marker after the playhead."
                } else {
                    "Already at the start."
                };
                self.push_toast(ToastTone::Info, text.into(), None, now);
            }
        }
    }

    // ------------------------------------------------------------ everything else

    /// Switch the view. Entering Setup re-reads the device list, because a device's sample
    /// rate can be changed outside the app (Audio MIDI Setup, the console) at any time. Not
    /// while recording: nothing may get in the way of the audio then, and the device cannot
    /// be changed anyway.
    pub fn set_view(&mut self, view: ViewId) {
        if view == ViewId::Setup && self.view != ViewId::Setup && !self.is_recording() {
            self.engine.send(EngineCommand::RefreshDevices);
            self.maybe_quiet_console_search();
        }
        self.view = view;
    }

    /// The first time Setup opens with no console set, look for one without being
    /// asked and offer what answers (nothing is shown when none does).
    fn maybe_quiet_console_search(&mut self) {
        if self.quiet_console_search_done
            || !self.console_draft.host.trim().is_empty()
            || self.console_search.is_some()
        {
            return;
        }
        self.quiet_console_search_done = true;
        self.console_search = Some(ConsoleSearch {
            reason: ConsoleSearchReason::Quiet,
            searching: true,
            ..ConsoleSearch::default()
        });
        self.engine
            .send(EngineCommand::FindConsoles { quiet: true });
    }

    fn on_console_search(&mut self, search: ConsoleSearch) {
        match search.reason {
            // A quiet look that found nothing, or was cancelled, leaves no trace.
            ConsoleSearchReason::Quiet if !search.searching && search.found.is_empty() => {
                self.console_search = None;
            }
            ConsoleSearchReason::Quiet | ConsoleSearchReason::Requested => {
                // Only the search Setup is showing (a closed list stays closed).
                if self
                    .console_search
                    .as_ref()
                    .is_some_and(|s| s.reason == search.reason)
                {
                    self.console_search = (!search.cancelled).then_some(search);
                }
            }
            // The engine asks which of several consoles to follow.
            ConsoleSearchReason::Reconnect => self.console_search = Some(search),
        }
    }

    pub fn acknowledge_banner(&mut self, id: u64) {
        self.banners.retain(|b| b.id != id);
    }

    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    /// The Undo button of a toast.
    pub fn undo_toast(&mut self, id: u64) {
        if let Some(index) = self.toasts.iter().position(|t| t.id == id)
            && let Some(toast) = self.toasts.remove(index)
            && let Some(command) = toast.undo
        {
            self.engine.send(command);
            for command in toast.undo_more {
                self.engine.send(command);
            }
        }
    }

    pub fn select_track(&mut self, id: Option<TrackId>) {
        self.selected_track = id;
    }

    /// Move the selection by `delta` tracks (button alternative to tapping a narrow strip).
    pub fn select_neighbour(&mut self, delta: isize) {
        let count = self.tracks().len();
        if count == 0 {
            return;
        }
        let index = match self.selected_index() {
            Some(i) => (i as isize + delta).clamp(0, count as isize - 1) as usize,
            None => 0,
        };
        self.selected_track = Some(self.tracks()[index].id);
    }

    /// Arm or disarm a track. Applies at once; the toast offers Undo.
    pub fn toggle_arm(&mut self, id: TrackId, now: Instant) {
        let Some((armed, name)) = self.track(id).map(|t| (!t.armed, t.name.clone())) else {
            return;
        };
        if self.is_recording() {
            self.push_toast(
                ToastTone::Warning,
                "Arming cannot change while recording.".into(),
                None,
                now,
            );
            return;
        }
        let text = format!("{name} {}", if armed { "armed" } else { "disarmed" });
        self.engine.send(EngineCommand::Edit {
            event: SessionEvent::TrackArmChanged { id, armed },
        });
        let undo = EngineCommand::Edit {
            event: SessionEvent::TrackArmChanged { id, armed: !armed },
        };
        self.push_toast(ToastTone::Success, text, Some(undo), now);
    }

    /// Clear one latch of one track: the input or the output, never both at once, so that
    /// acknowledging an input overload does not hide a playback overload (or the reverse).
    pub fn clear_track_clip(&mut self, id: TrackId, origin: ClipOrigin) {
        let Some(track) = self.track(id) else {
            return;
        };
        match origin {
            ClipOrigin::Input => {
                if let Some(channel) = track.input {
                    self.engine.input_meters().clear_clip(channel as usize);
                    if let Some(clip) = self.clips.get_mut(channel as usize) {
                        *clip = false;
                    }
                }
            }
            ClipOrigin::Output => {
                if let Some(channel) = track.output {
                    self.engine.output_meters().clear_clip(channel as usize);
                    if let Some(clip) = self.output_clips.get_mut(channel as usize) {
                        *clip = false;
                    }
                }
            }
        }
    }

    /// Clear every clip latch, input and output.
    pub fn clear_all_clips(&mut self) {
        self.engine.send(EngineCommand::ClearClips);
        self.clips.iter_mut().for_each(|c| *c = false);
        self.output_clips.iter_mut().for_each(|c| *c = false);
    }

    /// The window was asked to close. Returns whether it may close now.
    pub fn request_quit(&mut self, now: Instant) -> bool {
        if self.is_recording() {
            if self.record_lock {
                self.push_toast(
                    ToastTone::Warning,
                    "Record lock is on. Unlock and stop the recording before quitting.".into(),
                    None,
                    now,
                );
            } else {
                self.dialog = Some(Dialog::ConfirmQuitWhileRecording);
            }
            false
        } else {
            self.engine.send(EngineCommand::Shutdown);
            true
        }
    }

    /// "Stop and quit" in the quit dialog: the engine finalizes the take on shutdown.
    pub fn confirm_quit(&mut self) -> bool {
        if matches!(self.dialog, Some(Dialog::ConfirmQuitWhileRecording)) && !self.record_lock {
            self.dialog = None;
            self.engine.send(EngineCommand::Shutdown);
            true
        } else {
            false
        }
    }

    /// Body text of the stop dialog.
    pub fn stop_dialog_body(&self) -> String {
        let sr = self.sample_rate();
        let take = self.session.as_ref().and_then(|s| s.recording_take());
        match take {
            Some(take) => format!(
                "{} has been recording for {} on {} tracks. Stopping ends the take and \
                 finalizes its files.",
                format::take_title(take.number, &take.name),
                format::clock_hms(self.status.take_frames, sr),
                take.files.len()
            ),
            None => "Stopping ends the take and finalizes its files.".to_string(),
        }
    }
}

fn wall_clock() -> String {
    format::time_of_day(Local::now().num_seconds_from_midnight())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo_engine::{DemoConfig, DemoCore};
    use oldaw_core::Rgb;
    use oldaw_core::engine_api::ExportFormat;
    use oldaw_core::meter::MeterBank;
    use std::sync::Mutex;

    /// A synchronous engine for tests: commands are handled at once and time moves only
    /// when the test says so.
    struct TestEngine {
        core: Mutex<DemoCore>,
        sent: Mutex<Vec<EngineCommand>>,
    }

    impl TestEngine {
        fn new(config: DemoConfig) -> Arc<Self> {
            Arc::new(TestEngine {
                core: Mutex::new(DemoCore::new(config)),
                sent: Mutex::new(Vec::new()),
            })
        }

        fn advance(&self, secs: f64) {
            let mut core = self.core.lock().unwrap();
            for _ in 0..(secs / 0.01).round() as usize {
                core.advance(0.01);
            }
        }

        fn sent(&self) -> Vec<EngineCommand> {
            std::mem::take(&mut self.sent.lock().unwrap())
        }
    }

    impl EngineControl for TestEngine {
        fn send(&self, command: EngineCommand) {
            self.sent.lock().unwrap().push(command.clone());
            self.core.lock().unwrap().handle(command);
        }
        fn poll_events(&self, out: &mut Vec<EngineEvent>) {
            self.core.lock().unwrap().drain_events(out);
        }
        fn status(&self) -> EngineStatus {
            self.core.lock().unwrap().status().clone()
        }
        fn input_meters(&self) -> Arc<MeterBank> {
            self.core.lock().unwrap().input_meters()
        }
        fn output_meters(&self) -> Arc<MeterBank> {
            self.core.lock().unwrap().output_meters()
        }
    }

    fn setup(config: DemoConfig) -> (Arc<TestEngine>, AppModel, Instant) {
        let engine = TestEngine::new(config);
        let mut model = AppModel::new(engine.clone());
        let now = Instant::now();
        model.tick(now);
        engine.sent();
        (engine, model, now)
    }

    fn plain() -> DemoConfig {
        DemoConfig {
            tracks: 48,
            prepopulate: false,
            ..DemoConfig::default()
        }
    }

    #[test]
    fn first_tick_mirrors_the_session_and_devices() {
        let (_, model, _) = setup(DemoConfig::default());
        let session = model.session.as_ref().expect("mirror");
        assert_eq!(session.tracks.len(), 48);
        assert_eq!(model.devices.len(), 4);
        assert_eq!(model.device_name(), Some("Dante Virtual Soundcard"));
        assert_eq!(model.meters.len(), 48);
        assert_eq!(model.clips.len(), 48);
        assert_eq!(model.clock.caption, "PLAYHEAD");
        assert_eq!(model.clock.primary, "00:00:00");
        assert!(model.clock.secondary.starts_with("TC 00:00:00:00"));
        assert_eq!(model.status.console, ConsoleState::Connected);
        assert!(model.console_description.contains("DM5"));
    }

    #[test]
    fn recording_needs_confirmation_to_stop() {
        let (engine, mut model, now) = setup(plain());
        model.press_record(now);
        engine.advance(2.0);
        let outcome = model.tick(now + Duration::from_secs(2));
        assert!(outcome.chrome_changed && outcome.clock_changed);
        assert!(model.is_recording());
        assert_eq!(model.clock.primary, "00:00:02");
        assert_eq!(model.clock.caption, "TAKE 1 ELAPSED");
        assert!(model.clock.secondary.starts_with("Clock "));
        engine.sent();

        // STOP only asks.
        model.press_stop(now);
        assert_eq!(model.dialog, Some(Dialog::ConfirmStop));
        assert!(engine.sent().is_empty(), "nothing sent before confirmation");
        assert!(model.stop_dialog_body().contains("48 tracks"));

        // Escape / scrim / Keep recording: still recording.
        assert!(model.dismiss_dialog());
        engine.advance(0.1);
        model.tick(now + Duration::from_secs(3));
        assert!(model.is_recording());
        assert!(engine.sent().is_empty());

        // The space bar never stops a take.
        model.press_play_stop_key(now);
        assert!(engine.sent().is_empty());
        assert!(model.is_recording());

        // Confirming stops.
        model.press_stop(now);
        model.confirm_stop_recording();
        assert_eq!(engine.sent(), vec![EngineCommand::Stop]);
        model.tick(now + Duration::from_secs(4));
        assert!(!model.is_recording());
        assert_eq!(model.dialog, None);
        let take = &model.session.as_ref().unwrap().takes[0];
        assert_eq!(take.status, oldaw_core::TakeStatus::Complete);
        assert!(take.frames > 0);
    }

    /// Open the demo's device again with `inputs` input channels.
    fn reopen_device(engine: &TestEngine, model: &mut AppModel, inputs: u16, now: Instant) {
        let device = model.device_config.clone().expect("device open").device;
        engine.send(EngineCommand::OpenDevice {
            config: DeviceConfig {
                device,
                sample_rate: SampleRate::SR_48000,
                inputs,
                outputs: 2,
                buffer_frames: None,
            },
        });
        model.tick(now);
        engine.sent();
    }

    #[test]
    fn record_shows_the_tracks_without_an_input_before_during_and_after_the_take() {
        let (engine, mut model, now) = setup(plain());
        model.arm_all(true, now);
        model.tick(now);
        let ready = model.record_readiness().unwrap();
        assert_eq!((ready.ready, ready.armed), (48, 48));
        assert!(ready.missing.is_empty());

        // The device now has 32 inputs: before RECORD is tapped, 33–48 are named.
        reopen_device(&engine, &mut model, 32, now);
        let ready = model.record_readiness().unwrap();
        assert_eq!((ready.ready, ready.armed), (32, 48));
        assert_eq!(ready.missing, (33..=48).collect::<Vec<_>>());
        assert_eq!(format::number_ranges(&ready.missing, 2), "33–48");

        // RECORD still starts at once (no question), and the bar counts real files.
        model.press_record(now);
        assert_eq!(engine.sent(), vec![EngineCommand::Record]);
        engine.advance(1.0);
        model.tick(now + Duration::from_secs(1));
        assert!(model.is_recording());
        assert_eq!(model.recording_files(), Some(32));
        assert_eq!(model.recording_missing().len(), 16);
        assert!(
            model
                .banners
                .iter()
                .any(|b| b.alert.message.contains("tracks 33–48")),
            "the engine names the tracks it leaves out"
        );

        // After the take: a toast with the real count and a file list in Session.
        model.press_stop(now);
        model.confirm_stop_recording();
        model.tick(now + Duration::from_secs(2));
        let toast = model.toasts.back().expect("take toast");
        assert!(toast.text.contains("32 files written"), "{}", toast.text);
        assert!(toast.text.contains("33–48"), "{}", toast.text);
        let take = model.session.as_ref().unwrap().takes[0].id;
        assert_eq!(toast.show_take, Some(take));
        let toast_id = toast.id;
        model.show_take_from_toast(toast_id);
        assert_eq!(model.view, ViewId::Session);
        assert_eq!(model.selected_take, Some(take));
        assert_eq!(model.session.as_ref().unwrap().takes[0].files.len(), 32);
        assert_eq!(model.not_recorded[&take], (33..=48).collect::<Vec<_>>());
        assert_eq!(model.recording_files(), None);
    }

    #[test]
    fn a_preflight_result_goes_out_of_date_when_its_setup_changes() {
        let (engine, mut model, now) = setup(plain());
        model.arm_all(true, now);
        model.tick(now);
        assert!(
            model.preflight_outdated().is_empty(),
            "no result, nothing to call old"
        );
        model.run_preflight();
        model.tick(now);
        assert!(!model.preflight.is_empty());
        assert!(model.preflight_outdated().is_empty(), "fresh result");

        // Fewer inputs on the device.
        reopen_device(&engine, &mut model, 32, now);
        let reasons = model.preflight_outdated();
        assert_eq!(
            reasons,
            vec!["the device inputs changed (48 to 32)".to_string()]
        );
        model.run_preflight();
        model.tick(now);
        assert!(model.preflight_outdated().is_empty(), "checked again");

        // Another destination (a new session in another folder), then disarm everything.
        engine.send(EngineCommand::NewSession {
            session: oldaw_core::engine_api::NewSession {
                dir: PathBuf::from("/tmp/elsewhere"),
                name: "Matinee".into(),
                sample_rate: SampleRate::SR_48000,
                sample_format: oldaw_core::SampleFormat::Pcm24,
                tracks: 48,
            },
        });
        model.tick(now);
        model.arm_all(false, now);
        model.tick(now);
        let reasons = model.preflight_outdated();
        assert!(
            reasons
                .iter()
                .any(|r| r.contains("another session is open (\"Matinee\")")),
            "{reasons:?}"
        );
        assert!(
            reasons.iter().any(|r| r.contains("to 0 armed")),
            "{reasons:?}"
        );
        // The result itself is kept (it is history), only marked.
        assert!(!model.preflight.is_empty());
    }

    #[test]
    fn disarm_all_of_a_partly_armed_session_can_be_undone_exactly() {
        let (engine, mut model, now) = setup(plain());
        model.arm_all(true, now);
        model.tick(now);
        // 35 of 48 armed: tracks 36–48 are off.
        let off: Vec<TrackId> = model.tracks()[35..].iter().map(|t| t.id).collect();
        model.arm_tracks(&off, false, now);
        model.tick(now);
        let armed_before: Vec<TrackId> = model
            .tracks()
            .iter()
            .filter(|t| t.armed)
            .map(|t| t.id)
            .collect();
        assert_eq!(armed_before.len(), 35);
        engine.sent();

        model.arm_all(false, now);
        model.tick(now);
        assert!(model.tracks().iter().all(|t| !t.armed));
        let toast = model.toasts.back().expect("toast");
        assert_eq!(toast.text, "35 tracks disarmed");
        assert!(toast.undo.is_some(), "Undo is offered");
        let toast = toast.id;
        engine.sent();
        model.undo_toast(toast);
        model.tick(now);
        let armed_after: Vec<TrackId> = model
            .tracks()
            .iter()
            .filter(|t| t.armed)
            .map(|t| t.id)
            .collect();
        assert_eq!(armed_after, armed_before, "the same 35 tracks, not all 48");

        // A partial selection: 3 of them disarmed, then undone.
        let picked: Vec<TrackId> = armed_before[10..13].to_vec();
        model.arm_tracks(&picked, false, now);
        model.tick(now);
        assert_eq!(model.tracks().iter().filter(|t| t.armed).count(), 32);
        let toast = model.toasts.back().expect("toast").id;
        model.undo_toast(toast);
        model.tick(now);
        assert_eq!(model.tracks().iter().filter(|t| t.armed).count(), 35);
    }

    #[test]
    fn record_lock_disables_every_way_to_stop() {
        let (engine, mut model, now) = setup(plain());
        model.press_record(now);
        model.tick(now);
        model.toggle_record_lock(now);
        assert!(model.record_lock);
        engine.sent();

        model.press_stop(now);
        assert_eq!(model.dialog, None, "no dialog while locked");
        model.press_play_stop_key(now);
        model.confirm_stop_recording();
        assert!(!model.request_quit(now));
        assert!(!model.confirm_quit());
        assert!(
            engine.sent().is_empty(),
            "locked: nothing reaches the engine"
        );
        assert!(model.toasts.iter().any(|t| t.text.contains("Record lock")));
        model.tick(now + Duration::from_millis(100));
        assert!(model.is_recording());

        // Turning the lock on withdraws a pending stop question.
        model.toggle_record_lock(now);
        model.press_stop(now);
        assert_eq!(model.dialog, Some(Dialog::ConfirmStop));
        model.toggle_record_lock(now);
        assert_eq!(model.dialog, None);
        model.confirm_stop_recording();
        assert!(engine.sent().is_empty());
    }

    #[test]
    fn play_stop_and_space() {
        let (engine, mut model, now) = setup(DemoConfig::default());
        model.press_play(now);
        assert_eq!(engine.sent(), vec![EngineCommand::Play]);
        engine.advance(1.0);
        model.tick(now + Duration::from_secs(1));
        assert!(model.is_playing());
        assert_eq!(model.clock.primary, "00:00:01");
        model.press_stop(now);
        assert_eq!(
            model.dialog, None,
            "stopping playback needs no confirmation"
        );
        assert_eq!(engine.sent(), vec![EngineCommand::Stop]);
        model.tick(now + Duration::from_secs(2));
        model.press_play_stop_key(now);
        assert_eq!(engine.sent(), vec![EngineCommand::Play]);
        model.tick(now + Duration::from_secs(3));
        model.press_play_stop_key(now);
        assert_eq!(engine.sent(), vec![EngineCommand::Stop]);
    }

    #[test]
    fn play_and_space_start_from_the_same_place_and_space_never_stops_a_take() {
        let (engine, mut model, now) = setup(DemoConfig::default());
        let session = model.session.as_ref().unwrap();
        let end = session.end_frame();
        let last_take = session
            .takes
            .iter()
            .map(|t| t.timeline_start)
            .max()
            .unwrap();
        // Resting at the end of the session (as after a take): both start at the last take.
        for space in [false, true] {
            model.locate(end, now);
            model.tick(now);
            engine.sent();
            if space {
                model.press_play_stop_key(now);
            } else {
                model.press_play(now);
            }
            assert_eq!(
                engine.sent(),
                vec![
                    EngineCommand::Locate {
                        position: last_take
                    },
                    EngineCommand::Play
                ],
                "space: {space}"
            );
            model.tick(now);
            model.press_stop(now);
            model.tick(now);
        }
        // With a loop set, both start at the loop.
        engine.send(EngineCommand::SetLoop {
            range: Some((48_000, 48_000 * 2)),
        });
        model.locate(end, now);
        model.tick(now);
        engine.sent();
        model.press_play_stop_key(now);
        assert_eq!(engine.sent()[0], EngineCommand::Locate { position: 48_000 });
        model.tick(now);
        model.press_stop(now);
        model.tick(now);
        // While recording, the space bar explains and leaves the take running.
        model.press_record(now);
        model.tick(now);
        assert!(model.is_recording());
        engine.sent();
        model.press_play_stop_key(now);
        assert!(engine.sent().is_empty(), "space never stops a recording");
        assert!(model.is_recording());
        assert!(
            model
                .toasts
                .back()
                .is_some_and(|t| t.text.contains("does not stop a take"))
        );
    }

    #[test]
    fn markers_apply_at_once_and_can_be_undone() {
        let (engine, mut model, now) = setup(DemoConfig::default());
        let before = model.session.as_ref().unwrap().markers.len();
        model.add_marker(now);
        model.tick(now);
        let session = model.session.as_ref().unwrap();
        assert_eq!(session.markers.len(), before + 1);
        let toast = model.toasts.back().expect("undo toast").clone();
        assert!(toast.text.contains("added at 00:00"));
        assert!(toast.undo.is_some());
        engine.sent();
        model.undo_toast(toast.id);
        assert!(matches!(
            engine.sent().as_slice(),
            [EngineCommand::Edit {
                event: SessionEvent::MarkerRemoved { .. }
            }]
        ));
        model.tick(now);
        assert_eq!(model.session.as_ref().unwrap().markers.len(), before);
        assert!(model.toasts.is_empty());
    }

    #[test]
    fn marker_navigation() {
        let (engine, mut model, now) = setup(DemoConfig::default());
        let markers: Vec<Frames> = model
            .session
            .as_ref()
            .unwrap()
            .markers
            .iter()
            .map(|m| m.position)
            .collect();
        assert_eq!(markers[0], 0);
        model.locate_next_marker(now);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Locate {
                position: markers[1]
            }]
        );
        model.tick(now);
        assert_eq!(model.status.position, markers[1]);
        model.locate_prev_marker(now);
        assert_eq!(engine.sent(), vec![EngineCommand::Locate { position: 0 }]);
        model.tick(now);
        model.locate_prev_marker(now);
        assert!(engine.sent().is_empty());
        assert!(model.toasts.iter().any(|t| t.text.contains("start")));
    }

    #[test]
    fn alerts_become_banners_or_toasts() {
        let (engine, mut model, now) = setup(DemoConfig {
            tracks: 8,
            prepopulate: false,
            script: DemoConfig::sample_alert_script(),
            ..DemoConfig::default()
        });
        engine.advance(3.0);
        model.tick(now + Duration::from_secs(3));
        assert_eq!(model.banners.len(), 2);
        assert_eq!(
            model.banners[0].alert.severity,
            Severity::Critical,
            "most severe first"
        );
        assert_eq!(model.banners[1].alert.kind, AlertKind::DiskSpaceLow);
        assert_eq!(model.toasts.len(), 1);
        assert_eq!(model.status.dropouts, 1);

        // Banners stay until acknowledged; toasts expire on their own.
        model.tick(now + Duration::from_secs(60));
        assert_eq!(model.banners.len(), 2);
        assert!(model.toasts.is_empty());
        let id = model.banners[0].id;
        model.acknowledge_banner(id);
        assert_eq!(model.banners.len(), 1);

        // A refused command is a toast, not a banner.
        engine.send(EngineCommand::Edit {
            event: SessionEvent::AllTracksArmChanged { armed: false },
        });
        model.press_record(now);
        model.tick(now + Duration::from_secs(61));
        assert_eq!(model.banners.len(), 1);
        assert!(
            model
                .toasts
                .iter()
                .any(|t| t.tone == ToastTone::Warning && t.text.contains("armed"))
        );
    }

    #[test]
    fn arming_and_selection() {
        let (engine, mut model, now) = setup(plain());
        let id = model.tracks()[2].id;
        model.select_track(Some(id));
        assert_eq!(model.selected_index(), Some(2));
        model.select_neighbour(1);
        assert_eq!(model.selected_index(), Some(3));
        model.select_neighbour(-10);
        assert_eq!(model.selected_index(), Some(0));
        model.select_neighbour(1000);
        assert_eq!(model.selected_index(), Some(47));

        model.toggle_arm(id, now);
        model.tick(now);
        assert!(
            !model.track(id).unwrap().armed,
            "the engine echoed the edit"
        );
        let toast = model.toasts.back().unwrap().clone();
        assert_eq!(toast.text, "Snare Top disarmed");
        engine.sent();
        model.undo_toast(toast.id);
        model.tick(now);
        assert!(model.track(id).unwrap().armed);
    }

    #[test]
    fn meters_follow_the_bank_and_clips_latch() {
        let (engine, mut model, now) = setup(plain());
        let mut t = now;
        for _ in 0..40 {
            engine.advance(0.1);
            t += Duration::from_millis(100);
            model.tick(t);
        }
        let kick = &model.meters[0];
        assert!(kick.hold_db > -30.0, "kick hold {}", kick.hold_db);
        assert!(model.meters[47].level_db <= MeterBallistics::FLOOR_DB + 0.01);
        let snare = model.tracks()[2].clone();
        assert!(model.track_clipped(&snare));
        assert_eq!(model.track_clip(&snare).label(), Some("IN CLIP"));
        assert!(model.any_clip());
        model.clear_track_clip(snare.id, ClipOrigin::Input);
        assert!(!model.any_clip());
        model.tick(t + Duration::from_millis(10));
        assert!(
            !model.track_clipped(&snare),
            "the bank's latch was cleared too"
        );
    }

    #[test]
    fn next_clip_walks_every_warning_of_128_tracks_and_wraps() {
        let (engine, mut model, now) = setup(DemoConfig {
            tracks: 128,
            ..plain()
        });
        model.clear_all_clips();
        model.tick(now);
        assert!(!model.select_next_clip(), "nothing to go to");
        // Warnings on tracks 7, 64 and 120 (one of them on playback).
        for index in [6usize, 119] {
            let input = model.tracks()[index].input.unwrap() as usize;
            engine.input_meters().report(input, 1.2, 1.0, true);
        }
        let output = model.tracks()[63].output.unwrap() as usize;
        engine.output_meters().report(output, 1.2, 1.0, true);
        model.tick(now);
        let mut visited = Vec::new();
        for _ in 0..4 {
            assert!(model.select_next_clip());
            visited.push(model.selected_index().unwrap());
        }
        assert_eq!(visited, [6, 63, 119, 6]);
        // Going to a warning only selects it: every warning stays until cleared.
        assert_eq!(model.clipped_tracks(), 3);
    }

    #[test]
    fn a_clip_says_where_it_came_from_and_each_origin_clears_on_its_own() {
        let (engine, mut model, now) = setup(plain());
        let kick = model.tracks()[0].clone();
        let (input, output) = (kick.input.unwrap() as usize, kick.output.unwrap() as usize);
        // An overloaded input, while playback sends nothing out.
        engine.input_meters().report(input, 1.2, 1.0, true);
        model.tick(now);
        assert_eq!(model.track_clip(&kick).label(), Some("IN CLIP"));
        // And the reverse: a clipping output with a quiet input.
        model.clear_all_clips();
        model.tick(now);
        assert!(!model.any_clip());
        engine.output_meters().report(output, 1.5, 1.0, true);
        model.tick(now);
        assert_eq!(model.track_clip(&kick).label(), Some("OUT CLIP"));
        assert!(
            !model.track_clip(&kick).input,
            "OUT CLIP only from output data"
        );

        // Both, then cleared one origin at a time.
        engine.input_meters().report(input, 1.2, 1.0, true);
        model.tick(now);
        assert_eq!(model.track_clip(&kick).label(), Some("IN+OUT CLIP"));
        model.clear_track_clip(kick.id, ClipOrigin::Input);
        model.tick(now);
        assert_eq!(model.track_clip(&kick).label(), Some("OUT CLIP"));
        model.clear_track_clip(kick.id, ClipOrigin::Output);
        model.tick(now);
        assert_eq!(model.track_clip(&kick).label(), None);
    }

    #[test]
    fn selecting_meters_never_clears_their_clip_warnings() {
        let (engine, mut model, now) = setup(plain());
        let (a, b) = (model.tracks()[5].clone(), model.tracks()[9].clone());
        engine
            .input_meters()
            .report(a.input.unwrap() as usize, 1.2, 1.0, true);
        engine
            .input_meters()
            .report(b.input.unwrap() as usize, 1.2, 1.0, true);
        model.tick(now);
        let before = model.clipped_tracks();
        assert!(before >= 2);
        // Tapping each meter (the view only selects) and stepping with the arrows.
        model.select_track(Some(a.id));
        model.select_track(Some(b.id));
        for _ in 0..12 {
            model.select_neighbour(-1);
            model.tick(now);
        }
        for _ in 0..12 {
            model.select_neighbour(1);
            model.tick(now);
        }
        assert!(model.track_clipped(&a) && model.track_clipped(&b));
        assert_eq!(model.clipped_tracks(), before, "the counter of Clear clips");
        // Until they are cleared on purpose.
        model.clear_track_clip(a.id, ClipOrigin::Input);
        model.tick(now);
        assert!(!model.track_clipped(&a) && model.track_clipped(&b));
        model.clear_all_clips();
        model.tick(now);
        assert_eq!(model.clipped_tracks(), 0);
    }

    #[test]
    fn a_partial_export_is_reported_until_the_next_export() {
        use crate::demo_engine::DemoAction;
        let partial = Alert {
            severity: Severity::Warning,
            kind: AlertKind::ExportPartial,
            message: "Partial AAF: exported to /x/Exports/Show-2.aaf, but not the whole \
                      session. 1 clip was skipped because the audio file is missing."
                .into(),
        };
        let (engine, mut model, now) = setup(DemoConfig {
            script: vec![(1.0, DemoAction::Alert(partial.clone()))],
            ..DemoConfig::default()
        });
        engine.advance(1.1);
        model.tick(now + Duration::from_millis(1100));
        // A persistent banner, and the record in the Session view.
        assert!(model.banners.iter().any(|b| b.alert == partial));
        let record = model.last_export.clone().expect("export record");
        assert_eq!(record.outcome, ExportOutcome::Partial);
        assert!(record.message.contains("Show-2.aaf"));
        // Still there after 30 s, when every toast is long gone.
        engine.advance(30.0);
        model.tick(now + Duration::from_secs(32));
        assert!(model.toasts.is_empty());
        assert_eq!(model.last_export, Some(record));
        // The next export replaces it.
        model.export(ExportFormat::Aaf, now);
        model.tick(now + Duration::from_secs(33));
        assert_eq!(
            model.last_export.as_ref().map(|r| r.outcome),
            Some(ExportOutcome::Complete)
        );
    }

    #[test]
    fn quitting_while_recording_asks_first() {
        let (engine, mut model, now) = setup(plain());
        model.press_record(now);
        model.tick(now);
        engine.sent();
        assert!(!model.request_quit(now));
        assert_eq!(model.dialog, Some(Dialog::ConfirmQuitWhileRecording));
        assert!(engine.sent().is_empty());
        assert!(model.confirm_quit());
        assert_eq!(engine.sent(), vec![EngineCommand::Shutdown]);
        model.tick(now + Duration::from_millis(50));
        assert!(model.engine_stopped);

        let (engine, mut model, now) = setup(plain());
        assert!(model.request_quit(now), "idle: quit at once");
        assert_eq!(engine.sent(), vec![EngineCommand::Shutdown]);
    }

    #[test]
    fn view_names_parse() {
        assert_eq!(ViewId::parse("timeline"), Some(ViewId::Tracks));
        assert_eq!(ViewId::parse("SETUP"), Some(ViewId::Setup));
        assert_eq!(ViewId::parse("mixer"), None);
        assert_eq!(ViewId::ALL.len(), 4);
    }

    // ------------------------------------------------ views: tracks, timeline, session, setup

    #[test]
    fn rename_track_locks_the_name_and_undo_restores_it() {
        let (engine, mut model, now) = setup(plain());
        let id = model.tracks()[0].id;
        let old = model.tracks()[0].name.clone();
        model.open_dialog(Dialog::RenameTrack { id });
        assert_eq!(model.dialog_initial_text(), old);
        assert_eq!(model.dialog_hint(), "Track 1 · Input 1");

        // An empty name keeps the dialog open and explains.
        model.submit_text("   ", now);
        assert_eq!(model.dialog, Some(Dialog::RenameTrack { id }));
        assert!(engine.sent().is_empty());

        model.submit_text("  BD  in ", now);
        assert_eq!(model.dialog, None);
        model.tick(now);
        assert_eq!(model.tracks()[0].name, "BD in");
        assert!(model.tracks()[0].name_locked);
        let toast = model.toasts.back().expect("undo toast").id;
        model.undo_toast(toast);
        model.tick(now);
        assert_eq!(model.tracks()[0].name, old);
    }

    #[test]
    fn track_colour_is_locked_and_undo_restores_colour_and_lock() {
        use crate::model::actions::track_color_name;
        let (engine, mut model, now) = setup(plain());
        let (id, old) = (model.tracks()[0].id, model.tracks()[0].color);
        assert!(!model.tracks()[0].color_locked);
        assert_eq!(track_color_name(old), Some("Blue"));
        let green = oldaw_core::color::DEFAULT_TRACK_PALETTE[2];

        // The chip opens the dialog; it knows the track and its colour.
        model.open_track_color_dialog(&[id], now);
        assert_eq!(model.dialog, Some(Dialog::TrackColor { ids: vec![id] }));
        assert!(!model.dialog.as_ref().unwrap().has_text_field());
        assert_eq!(model.dialog_title(), "Track color");
        assert_eq!(
            model.track_color_dialog_hint(),
            format!("Track 1 · {}", model.tracks()[0].name)
        );
        assert_eq!(model.track_color_dialog_current(), Some(old));
        assert!(engine.sent().is_empty(), "opening sends nothing");

        // A swatch applies at once, closes the dialog and offers Undo.
        model.choose_track_color(green, now);
        assert_eq!(model.dialog, None);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Edit {
                event: SessionEvent::TrackColorChanged {
                    id,
                    color: green,
                    locked: true
                }
            }]
        );
        model.tick(now);
        assert_eq!(model.tracks()[0].color, green);
        assert!(model.tracks()[0].color_locked);
        let toast = model.toasts.back().expect("toast").clone();
        assert_eq!(toast.tone, ToastTone::Success);
        assert!(toast.text.ends_with("color: Green"), "{}", toast.text);
        assert!(toast.undo.is_some() && toast.undo_more.is_empty());

        model.undo_toast(toast.id);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Edit {
                event: SessionEvent::TrackColorChanged {
                    id,
                    color: old,
                    locked: false
                }
            }]
        );
        model.tick(now);
        assert_eq!(model.tracks()[0].color, old);
        assert!(!model.tracks()[0].color_locked, "the lock is restored too");

        // The same colour again on an unlocked track still locks it; on a locked one it
        // is a note and no command.
        model.set_track_colors(&[id], old, now);
        model.tick(now);
        assert!(model.tracks()[0].color_locked);
        engine.sent();
        model.set_track_colors(&[id], old, now);
        assert!(engine.sent().is_empty());
        assert_eq!(model.toasts.back().unwrap().text, "Already Blue.");
        assert!(model.toasts.back().unwrap().undo.is_none());

        // Escape / scrim / Cancel: nothing changes.
        model.open_track_color_dialog(&[id], now);
        assert!(model.dismiss_dialog());
        assert!(engine.sent().is_empty());
        // A choice without a dialog does nothing.
        model.choose_track_color(green, now);
        assert!(engine.sent().is_empty());
    }

    #[test]
    fn colouring_selected_tracks_is_one_edit_each_and_one_undo_for_all() {
        use oldaw_core::color::DEFAULT_TRACK_PALETTE;
        let (engine, mut model, now) = setup(plain());
        // Three tracks with different colours; one of them already locked by hand.
        let picks = [0usize, 9, 12];
        let ids: Vec<TrackId> = picks.iter().map(|i| model.tracks()[*i].id).collect();
        let pink = DEFAULT_TRACK_PALETTE[6];
        model.set_track_colors(&ids[1..2], pink, now);
        model.tick(now);
        engine.sent();
        let before: Vec<(Rgb, bool)> = picks
            .iter()
            .map(|i| (model.tracks()[*i].color, model.tracks()[*i].color_locked))
            .collect();
        assert_eq!(before[1], (pink, true));
        assert_ne!(before[0].0, before[2].0);

        model.open_track_color_dialog(&ids, now);
        assert_eq!(model.track_color_dialog_hint(), "3 selected tracks");
        assert_eq!(
            model.track_color_dialog_current(),
            None,
            "they differ: no swatch is marked"
        );
        let purple = DEFAULT_TRACK_PALETTE[7];
        model.choose_track_color(purple, now);
        let sent = engine.sent();
        assert_eq!(sent.len(), 3, "one edit per track");
        for (command, id) in sent.iter().zip(&ids) {
            assert_eq!(
                *command,
                EngineCommand::Edit {
                    event: SessionEvent::TrackColorChanged {
                        id: *id,
                        color: purple,
                        locked: true
                    }
                }
            );
        }
        model.tick(now);
        for i in picks {
            assert_eq!(model.tracks()[i].color, purple);
            assert!(model.tracks()[i].color_locked);
        }
        let toast = model.toasts.back().expect("toast").clone();
        assert_eq!(toast.text, "3 tracks colored Purple");
        assert_eq!(toast.undo_more.len(), 2);

        // One Undo restores every colour and every lock.
        model.undo_toast(toast.id);
        assert_eq!(engine.sent().len(), 3);
        model.tick(now);
        let after: Vec<(Rgb, bool)> = picks
            .iter()
            .map(|i| (model.tracks()[*i].color, model.tracks()[*i].color_locked))
            .collect();
        assert_eq!(after, before);

        // Only the tracks that change are edited (and counted).
        model.set_track_colors(&ids, pink, now);
        assert_eq!(
            engine.sent().len(),
            2,
            "the pink, locked track is left alone"
        );
        assert_eq!(model.toasts.back().unwrap().text, "2 tracks colored Pink");

        // Nothing selected: a note, no dialog.
        model.open_track_color_dialog(&[], now);
        assert_eq!(model.dialog, None);
        assert_eq!(model.toasts.back().unwrap().text, "No tracks selected.");
    }

    #[test]
    fn the_color_dialog_offers_24_distinct_named_colors_that_read_on_dark_surfaces() {
        use crate::model::actions::{TRACK_COLOR_COLUMNS, TRACK_COLORS, track_color_name};
        use oldaw_core::color::{DEFAULT_TRACK_PALETTE, NEUTRAL_TRACK_COLOR};
        // Four full rows of six.
        assert_eq!(TRACK_COLORS.len(), 24);
        assert_eq!(TRACK_COLORS.len() % TRACK_COLOR_COLUMNS, 0);
        // Every automatic color (and the neutral gray) is offered with its RGB unchanged, so
        // a track that was never recolored still shows its swatch ringed.
        for color in DEFAULT_TRACK_PALETTE.iter().chain([&NEUTRAL_TRACK_COLOR]) {
            assert!(track_color_name(*color).is_some(), "{color} is missing");
        }
        assert_eq!(track_color_name(DEFAULT_TRACK_PALETTE[0]), Some("Blue"));
        assert_eq!(track_color_name(NEUTRAL_TRACK_COLOR), Some("Gray"));
        // No two swatches share a color or a name.
        for (i, (a, name_a)) in TRACK_COLORS.iter().enumerate() {
            for (b, name_b) in &TRACK_COLORS[i + 1..] {
                assert_ne!(a, b, "{name_a} and {name_b} are the same color");
                assert_ne!(name_a, name_b);
            }
        }
        let surfaces = [
            Rgb::from_u32(0x0F172A), // theme BG
            Rgb::from_u32(0x192134), // theme SURFACE (the dialog card)
            Rgb::from_u32(0x232D45), // theme SURFACE_RAISED
        ];
        for (color, name) in TRACK_COLORS {
            // Visible as a non-text element on every dark surface (WCAG 1.4.11).
            for surface in surfaces {
                let contrast = color.contrast_ratio(surface);
                assert!(contrast >= 3.0, "{name} on {surface}: {contrast:.2}");
            }
            // The name on a swatch (and the number on a row's chip) is readable: AA for text.
            let contrast = color.contrast_ratio(color.readable_text());
            assert!(contrast >= 4.5, "{name}: {contrast:.2}");
            // Short enough for a swatch, and found again by its color.
            assert!(name.len() <= 8, "{name} is too long for a swatch");
            assert_eq!(track_color_name(color), Some(name));
        }
        assert_eq!(track_color_name(Rgb::from_u32(0x123456)), None);
    }

    #[test]
    fn the_colour_dialog_closes_with_its_session() {
        let (engine, mut model, now) = setup(plain());
        let id = model.tracks()[0].id;
        model.open_track_color_dialog(&[id], now);
        engine.send(EngineCommand::CloseSession);
        model.tick(now);
        assert!(model.session.is_none());
        assert_eq!(model.dialog, None);
    }

    #[test]
    fn entering_setup_refreshes_the_device_list_and_the_button_confirms() {
        let (engine, mut model, now) = setup(plain());
        model.set_view(ViewId::Tracks);
        assert!(engine.sent().is_empty());
        model.set_view(ViewId::Setup);
        assert_eq!(engine.sent(), vec![EngineCommand::RefreshDevices]);
        model.set_view(ViewId::Setup);
        assert!(engine.sent().is_empty(), "already there: no second refresh");
        model.tick(now);
        assert_eq!(model.devices.len(), 4);
        assert!(model.toasts.is_empty(), "the automatic refresh is silent");

        // The button says that it worked (the list often looks the same afterwards).
        model.refresh_devices();
        assert_eq!(engine.sent(), vec![EngineCommand::RefreshDevices]);
        model.tick(now);
        assert_eq!(
            model.toasts.back().unwrap().text,
            "Device list refreshed: 4 devices"
        );

        // Not while recording: the audio comes first.
        model.set_view(ViewId::Meters);
        model.press_record(now);
        model.tick(now);
        engine.sent();
        model.set_view(ViewId::Setup);
        assert!(engine.sent().is_empty());
    }

    #[test]
    fn arm_selected_and_arm_all() {
        let (engine, mut model, now) = setup(plain());
        let ids: Vec<TrackId> = model.tracks()[2..5].iter().map(|t| t.id).collect();
        model.arm_tracks(&ids, false, now);
        model.tick(now);
        assert_eq!(model.tracks().iter().filter(|t| !t.armed).count(), 3);
        assert_eq!(engine.sent().len(), 3);
        // Nothing to do: no command, only a note.
        model.arm_tracks(&ids, false, now);
        assert!(engine.sent().is_empty());
        model.arm_tracks(&[], true, now);
        assert!(engine.sent().is_empty());

        model.arm_all(true, now);
        model.tick(now);
        assert!(model.tracks().iter().all(|t| t.armed));
        assert_eq!(
            engine.sent().len(),
            3,
            "only the three disarmed tracks change"
        );

        model.arm_all(false, now);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Edit {
                event: SessionEvent::AllTracksArmChanged { armed: false }
            }]
        );
        model.tick(now);
        let toast = model.toasts.back().expect("undo toast").id;
        model.undo_toast(toast);
        model.tick(now);
        assert!(model.tracks().iter().all(|t| t.armed));

        // Mute and solo are plain toggles.
        let id = model.tracks()[0].id;
        model.toggle_mute(id);
        model.toggle_solo(id);
        model.tick(now);
        assert!(model.tracks()[0].muted && model.tracks()[0].soloed);
        model.clear_solos();
        model.tick(now);
        assert!(!model.tracks()[0].soloed);
    }

    #[test]
    fn locating_while_stopped_asks_for_a_redraw_but_playback_does_not() {
        let (engine, mut model, now) = setup(DemoConfig::default());
        model.tick(now);
        assert!(!model.tick(now).chrome_changed, "idle: nothing to redraw");
        model.locate(48_000 * 20, now);
        assert!(
            model.tick(now).chrome_changed,
            "the playhead moved while stopped"
        );
        assert!(!model.tick(now).chrome_changed);

        model.press_play(now);
        model.tick(now);
        engine.advance(0.5);
        model.tick(now + Duration::from_millis(500));
        assert!(model.is_playing());
        // A moving playhead is not part of what redraws the chrome.
        assert_eq!(model.status_face.parked_position, None);
        model.press_stop(now);
        model.tick(now + Duration::from_millis(600));
        assert_eq!(
            model.status_face.parked_position,
            Some(model.status.position)
        );
    }

    #[test]
    fn loop_is_built_from_two_taps() {
        let (engine, mut model, now) = setup(DemoConfig::default());
        model.locate(48_000 * 30, now);
        model.tick(now);
        model.set_loop_start(now);
        assert_eq!(model.loop_display(), (None, Some(48_000 * 30)));
        // An end before the start is refused.
        model.locate(48_000 * 10, now);
        model.tick(now);
        engine.sent();
        model.set_loop_end(now);
        assert!(engine.sent().is_empty());
        model.locate(48_000 * 60, now);
        model.tick(now);
        model.set_loop_end(now);
        model.tick(now);
        assert_eq!(
            model.loop_display(),
            (Some((48_000 * 30, 48_000 * 60)), None)
        );
        // Moving the start keeps the end.
        model.locate(48_000 * 40, now);
        model.tick(now);
        model.set_loop_start(now);
        model.tick(now);
        assert_eq!(model.status.loop_range, Some((48_000 * 40, 48_000 * 60)));
        model.clear_loop();
        model.tick(now);
        assert_eq!(model.loop_display(), (None, None));
    }

    #[test]
    fn marker_toast_offers_rename_and_delete_can_be_undone() {
        let (_engine, mut model, now) = setup(plain());
        model.add_marker(now);
        model.tick(now);
        let toast = model.toasts.back().expect("marker toast").clone();
        let id = toast.rename_marker.expect("rename action");
        assert!(toast.undo.is_some());

        model.rename_marker_from_toast(toast.id);
        assert_eq!(model.dialog, Some(Dialog::EditMarker { id }));
        assert!(model.toasts.iter().all(|t| t.id != toast.id));
        model.submit_text("Guitar solo", now);
        model.tick(now);
        let marker = |m: &AppModel| m.session.as_ref().unwrap().marker(id).cloned();
        assert_eq!(marker(&model).unwrap().name, "Guitar solo");

        model.open_dialog(Dialog::EditMarker { id });
        model.delete_marker(id, now);
        assert_eq!(model.dialog, None);
        model.tick(now);
        assert!(marker(&model).is_none());
        let undo = model.toasts.back().expect("undo toast").id;
        model.undo_toast(undo);
        model.tick(now);
        assert_eq!(marker(&model).unwrap().name, "Guitar solo");
    }

    #[test]
    fn new_session_dialog_creates_a_session() {
        let (engine, mut model, now) = setup(plain());
        model.open_new_session_dialog(now);
        let Some(Dialog::NewSession {
            tracks,
            sample_rate,
            folder,
            ..
        }) = model.dialog.clone()
        else {
            panic!("dialog");
        };
        assert_eq!((tracks, sample_rate), (48, SampleRate::SR_48000));
        assert_eq!(folder, PathBuf::from("/Volumes/Recordings"));
        model.step_new_session_tracks(false);
        model.step_new_session_tracks(false);
        model.set_new_session_rate(SampleRate::SR_96000);
        model.set_new_session_folder(PathBuf::from("/tmp/shows"));
        engine.sent();
        model.submit_text("Club: Night", now);
        let sent = engine.sent();
        let [EngineCommand::NewSession { session }] = sent.as_slice() else {
            panic!("{sent:?}")
        };
        assert_eq!(session.dir, PathBuf::from("/tmp/shows/Club- Night"));
        assert_eq!((session.name.as_str(), session.tracks), ("Club: Night", 32));
        assert_eq!(session.sample_rate, SampleRate::SR_96000);
        model.tick(now);
        assert_eq!(model.dialog, None);
        let mirror = model.session.as_ref().unwrap();
        assert_eq!(
            (mirror.name.as_str(), mirror.tracks.len()),
            ("Club: Night", 32)
        );
        // Exports need material, except the marker list.
        engine.sent();
        model.export(oldaw_core::engine_api::ExportFormat::Aaf, now);
        assert!(engine.sent().is_empty());
        model.export(oldaw_core::engine_api::ExportFormat::MarkersCsv, now);
        assert_eq!(engine.sent().len(), 1);
    }

    #[test]
    fn console_settings_follow_the_link_state() {
        let (engine, mut model, now) = setup(plain());
        assert!(model.console_enabled());
        assert_eq!(model.console_draft.host, "192.168.0.128");
        // Linked: a toggle is sent at once.
        model.toggle_console_option(actions::ConsoleOption::SceneMarkers);
        assert_eq!(engine.sent().len(), 1);
        model.tick(now);
        assert!(
            !model
                .session
                .as_ref()
                .unwrap()
                .console
                .as_ref()
                .unwrap()
                .scene_markers
        );

        model.set_console_connected(false, now);
        model.tick(now);
        assert!(!model.console_enabled());
        assert_eq!(model.status.console, ConsoleState::Disabled);
        engine.sent();
        // Unlinked: edits only change the draft.
        model.open_dialog(Dialog::ConsoleHost);
        model.submit_text("not a host", now);
        assert_eq!(model.dialog, Some(Dialog::ConsoleHost));
        model.submit_text("dm5.local:50000", now);
        assert_eq!(model.dialog, None);
        assert!(engine.sent().is_empty());
        assert_eq!(
            (model.console_draft.host.as_str(), model.console_draft.port),
            ("dm5.local", 50000)
        );
        model.set_console_connected(true, now);
        model.tick(now);
        assert_eq!(model.status.console, ConsoleState::Connected);
        assert!(model.console_description.contains("dm5.local:50000"));
    }

    #[test]
    fn setup_offers_a_found_console_and_connects_to_it() {
        let (engine, mut model, now) = setup(plain());
        // No console set: the first visit to Setup looks quietly.
        model.set_console_connected(false, now);
        model.tick(now);
        model.console_draft.host.clear();
        engine.sent();
        model.set_view(ViewId::Setup);
        assert!(
            engine
                .sent()
                .contains(&EngineCommand::FindConsoles { quiet: true })
        );
        model.tick(now);
        let search = model.console_search.clone().expect("offer");
        assert_eq!(search.reason, ConsoleSearchReason::Quiet);
        assert!(!search.searching);
        assert_eq!(search.found[0].model, "DM5 Compact");
        // Only once.
        model.set_view(ViewId::Meters);
        model.set_view(ViewId::Setup);
        assert!(
            !engine
                .sent()
                .iter()
                .any(|c| matches!(c, EngineCommand::FindConsoles { .. }))
        );
        // A tap connects, remembering who the console is.
        model.choose_found_console(0, now);
        assert!(model.console_search.is_none());
        let sent = engine.sent();
        let config = sent
            .iter()
            .find_map(|c| match c {
                EngineCommand::Edit {
                    event: SessionEvent::ConsoleConfigChanged { console: Some(c) },
                } => Some(c.clone()),
                _ => None,
            })
            .expect("connect");
        assert_eq!(
            (config.host.as_str(), config.port),
            ("192.168.0.128", 49280)
        );
        assert_eq!(config.identity.unwrap().product, "DM5C");
        model.tick(now);
        assert_eq!(model.status.console, ConsoleState::Connected);
        assert!(model.toasts.iter().any(|t| t.text.contains("DM5 Compact")));

        // Typing another host by hand forgets the identity.
        model.open_dialog(Dialog::ConsoleHost);
        model.submit_text("192.168.0.129", now);
        model.tick(now);
        assert_eq!(model.console_draft.identity, None);
    }

    #[test]
    fn find_console_shows_progress_then_results_and_can_be_closed() {
        let (engine, mut model, now) = setup(plain());
        model.find_consoles();
        assert!(model.console_search.as_ref().unwrap().searching);
        assert!(
            engine
                .sent()
                .contains(&EngineCommand::FindConsoles { quiet: false })
        );
        model.tick(now);
        let s = model.console_search.clone().unwrap();
        assert_eq!(s.reason, ConsoleSearchReason::Requested);
        assert_eq!(s.found.len(), 1);
        model.close_console_search();
        assert!(model.console_search.is_none());
        // A quiet look that finds nothing leaves nothing behind.
        model.on_console_search(ConsoleSearch {
            reason: ConsoleSearchReason::Quiet,
            ..ConsoleSearch::default()
        });
        assert!(model.console_search.is_none());
        // The engine asking which console to follow is always shown.
        model.on_console_search(ConsoleSearch {
            reason: ConsoleSearchReason::Reconnect,
            found: s.found.clone(),
            ..ConsoleSearch::default()
        });
        assert!(model.console_search.is_some());
        assert_eq!(
            crate::views::setup::search_progress(2),
            "Searching 2 networks…"
        );
    }

    #[test]
    fn follow_console_clears_the_hand_made_locks() {
        let (engine, mut model, now) = setup(plain());
        assert!(model.console_enabled());
        let id = model.tracks()[0].id;
        model.rename_track(id, "My kick".into(), now);
        let green = model.tracks()[1].color;
        model.set_track_colors(&[id], green, now);
        model.tick(now);
        assert!(model.tracks()[0].name_locked && model.tracks()[0].color_locked);
        engine.sent();

        model.open_track_color_dialog(&[id], now);
        assert!(model.track_color_dialog_can_follow_console());
        model.follow_console(now);
        assert_eq!(model.dialog, None);
        assert_eq!(
            engine.sent(),
            vec![
                EngineCommand::Edit {
                    event: SessionEvent::TrackRenamed {
                        id,
                        name: "My kick".into(),
                        locked: false
                    }
                },
                EngineCommand::Edit {
                    event: SessionEvent::TrackColorChanged {
                        id,
                        color: green,
                        locked: false
                    }
                },
            ]
        );
        model.tick(now);
        assert!(!model.tracks()[0].name_locked && !model.tracks()[0].color_locked);
        let toast = model.toasts.back().expect("toast").clone();
        assert!(toast.text.contains("follows the console"), "{}", toast.text);
        assert_eq!(toast.undo_more.len(), 1);

        // Nothing locked: a note, no command.
        model.open_track_color_dialog(&[id], now);
        model.follow_console(now);
        assert!(engine.sent().is_empty());

        // Without a console link the dialog does not offer it.
        model.set_console_connected(false, now);
        model.tick(now);
        model.open_track_color_dialog(&[id], now);
        assert!(!model.track_color_dialog_can_follow_console());
    }

    #[test]
    fn setup_actions_reach_the_engine() {
        let (engine, mut model, now) = setup(plain());
        model.step_pre_record(true);
        assert_eq!(model.pre_record_target, 15);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::SetPreRecordSecs { secs: 15 }]
        );
        for _ in 0..40 {
            model.step_pre_record(false);
        }
        assert_eq!(model.pre_record_target, 0);
        engine.sent();
        model.step_pre_record(false);
        assert!(engine.sent().is_empty(), "already at the limit");

        model.run_preflight();
        model.tick(now);
        assert!(!model.preflight.is_empty());

        model.close_device(now);
        model.tick(now);
        assert!(model.device_config.is_none());
        let device = |model: &AppModel, name: &str| {
            let found = model.devices.iter().find(|d| d.id.name == name);
            found.expect("demo device").clone()
        };
        // A device that runs at 96 kHz is not opened at 48 kHz (its rate is never changed)
        // and, with a 48 kHz session open, not at 96 kHz either: each is explained.
        let fast = device(&model, "Loopback Audio 2");
        model.open_device(&fast, SampleRate::SR_48000, Some(128), now);
        model.tick(now);
        assert!(model.device_config.is_none());
        let said = |model: &AppModel, needle: &str| {
            let mut texts = model.toasts.iter().map(|t| t.text.clone());
            let mut alerts = model.banners.iter().map(|b| b.alert.message.clone());
            texts.any(|t| t.contains(needle)) || alerts.any(|t| t.contains(needle))
        };
        assert!(said(&model, "Loopback Audio 2 is running at 96 kHz"));
        model.open_device(&fast, SampleRate::SR_96000, Some(128), now);
        model.tick(now);
        assert!(model.device_config.is_none());
        assert!(said(&model, "The session is 48 kHz"));

        let builtin = device(&model, "Built-in Audio");
        model.open_device(&builtin, SampleRate::SR_48000, Some(128), now);
        model.tick(now);
        assert_eq!(model.device_name(), Some("Built-in Audio"));
        assert_eq!(model.meters.len(), 2);

        model.set_timeline_mode(oldaw_core::TimelineMode::TimeOfDay, now);
        model.tick(now);
        assert_eq!(
            model.session.as_ref().unwrap().timeline_mode,
            oldaw_core::TimelineMode::TimeOfDay
        );
    }

    #[test]
    fn record_says_what_is_missing_instead_of_sending_a_refused_command() {
        // No session, no device: the session comes first.
        let (engine, mut model, now) = setup(DemoConfig {
            open_session: false,
            open_device: false,
            ..DemoConfig::default()
        });
        model.press_record(now);
        let text = model.toasts.back().unwrap().text.clone();
        assert!(text.contains("no session is open") && text.contains("SESSION"));
        assert!(engine.sent().is_empty());

        // A session but no device.
        let (engine, mut model, now) = setup(DemoConfig {
            open_device: false,
            ..plain()
        });
        model.press_record(now);
        let text = model.toasts.back().unwrap().text.clone();
        assert!(text.contains("no audio device is open") && text.contains("SETUP"));
        assert!(engine.sent().is_empty());

        // Session and device, nothing armed.
        let (engine, mut model, now) = setup(plain());
        assert_eq!(model.record_blocker(), None);
        model.arm_all(false, now);
        model.tick(now);
        engine.sent();
        model.press_record(now);
        let text = model.toasts.back().unwrap().text.clone();
        assert!(text.contains("no track is armed") && text.contains("TRACKS"));
        assert!(engine.sent().is_empty());

        // Everything in place: the command goes out.
        model.arm_all(true, now);
        model.tick(now);
        model.press_record(now);
        assert_eq!(engine.sent().last(), Some(&EngineCommand::Record));
    }

    #[test]
    fn demo_can_start_without_session_or_device() {
        let (_engine, mut model, now) = setup(DemoConfig {
            open_session: false,
            open_device: false,
            ..DemoConfig::default()
        });
        assert!(model.session.is_none());
        assert!(model.device_config.is_none());
        assert_eq!(model.clock.caption, "NO SESSION");
        model.open_new_session_dialog(now);
        assert!(matches!(
            model.dialog,
            Some(Dialog::NewSession { tracks: 48, .. })
        ));
        model.add_marker(now);
        assert!(model.toasts.back().unwrap().text.contains("No session"));
    }

    #[test]
    fn the_follow_mode_is_saved_with_the_other_preferences() {
        use crate::arrange_layout::FollowMode;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.txt");
        let (_, mut model, _) = setup(plain());
        // Nothing saved yet: Page, and choosing a mode without a file is harmless.
        assert_eq!(model.prefs.follow, FollowMode::Page);
        model.set_follow_mode(FollowMode::Off);
        assert!(!path.exists());

        model.load_prefs(path.clone());
        assert_eq!(model.prefs.follow, FollowMode::Page);
        // Three taps on the Follow button, each one saved.
        for expected in [FollowMode::Continuous, FollowMode::Off, FollowMode::Page] {
            let mode = model.prefs.follow.next();
            model.set_follow_mode(mode);
            assert_eq!(mode, expected);
            assert_eq!(Prefs::load(&path).follow, expected);
        }
        // The other preferences stay as they were, and the next start reads the mode back.
        model.set_follow_mode(FollowMode::Continuous);
        model.step_row_height(true);
        let (_, mut restarted, _) = setup(plain());
        restarted.load_prefs(path);
        assert_eq!(restarted.prefs, model.prefs);
        assert_eq!(restarted.prefs.follow, FollowMode::Continuous);
    }

    fn frame_rate_edits(sent: &[EngineCommand]) -> Vec<FrameRate> {
        sent.iter()
            .filter_map(|command| match command {
                EngineCommand::Edit {
                    event: SessionEvent::FrameRateChanged { frame_rate },
                } => Some(*frame_rate),
                _ => None,
            })
            .collect()
    }

    fn frame_rate(model: &AppModel) -> FrameRate {
        model.session.as_ref().unwrap().frame_rate
    }

    #[test]
    fn choosing_a_frame_rate_sends_one_edit_and_confirms_it() {
        let (engine, mut model, now) = setup(plain());
        assert_eq!(frame_rate(&model), FrameRate::Fps25);
        model.open_frame_rate_dialog(now);
        assert_eq!(model.dialog, Some(Dialog::FrameRate));
        assert!(!Dialog::FrameRate.has_text_field());
        let toasts = model.toasts.len();
        model.choose_frame_rate(FrameRate::Fps29_97Df);
        assert_eq!(model.dialog, None);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Edit {
                event: SessionEvent::FrameRateChanged {
                    frame_rate: FrameRate::Fps29_97Df
                }
            }]
        );
        // The mirror follows the engine's echo, and so does the confirmation.
        assert_eq!(frame_rate(&model), FrameRate::Fps25);
        assert_eq!(model.toasts.len(), toasts);
        model.tick(now);
        assert_eq!(frame_rate(&model), FrameRate::Fps29_97Df);
        assert_eq!(
            model.toasts.back().unwrap().text,
            "Frame rate: 29.97 fps drop-frame"
        );
        // The time display counts in the new frames: drop-frame is written with ';'.
        assert!(model.clock.secondary.starts_with("TC "));
        assert!(model.clock.secondary.contains(';'), "{:?}", model.clock);

        // The rate that is already set: the dialog closes, nothing is sent or said.
        let toasts = model.toasts.len();
        model.open_frame_rate_dialog(now);
        model.choose_frame_rate(FrameRate::Fps29_97Df);
        model.tick(now);
        assert_eq!(model.dialog, None);
        assert!(engine.sent().is_empty());
        assert_eq!(model.toasts.len(), toasts);
    }

    #[test]
    fn changing_the_timeline_mode_asks_about_existing_takes() {
        const SEC: Frames = 48_000;
        let sequential = TimelineMode::Sequential { gap_secs: 2 };
        // The demo show: "Soundcheck" 3:20 recorded at 17:30, "Set 1" 12:05 at 20:00.
        let (engine, mut model, now) = setup(DemoConfig::default());
        let (soundcheck, set_1) = {
            let takes = &model.session.as_ref().unwrap().takes;
            (takes[0].id, takes[1].id)
        };
        let (tod_a, tod_b) = ((17 * 3600 + 1800) * SEC, 20 * 3600 * SEC);
        let starts = |m: &AppModel| -> Vec<Frames> {
            let takes = &m.session.as_ref().unwrap().takes;
            takes.iter().map(|t| t.timeline_start).collect()
        };
        let mode = |m: &AppModel| m.session.as_ref().unwrap().timeline_mode;
        let marker = |m: &AppModel, name: &str| {
            let markers = &m.session.as_ref().unwrap().markers;
            markers.iter().find(|x| x.name == name).unwrap().position
        };
        assert_eq!(starts(&model), vec![0, 202 * SEC]);
        assert_eq!(model.takes_out_of_place_hint(), None);

        // The tap asks first; nothing is sent, and closing the dialog changes nothing.
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        assert_eq!(
            model.dialog,
            Some(Dialog::MoveTakes {
                mode: TimelineMode::TimeOfDay
            })
        );
        assert!(!model.dialog.as_ref().unwrap().has_text_field());
        let body = model.move_takes_dialog_body();
        assert!(
            body.starts_with("This session already has 2 takes."),
            "{body}"
        );
        assert!(body.contains("clock time they were recorded at"), "{body}");
        assert!(engine.sent().is_empty());
        assert!(model.dismiss_dialog());
        model.tick(now);
        assert_eq!(mode(&model), sequential);

        // [Only new takes]: the mode changes, the takes stay, and Setup says so.
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        model.choose_move_takes(false, now);
        assert_eq!(model.dialog, None);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Edit {
                event: SessionEvent::TimelineModeChanged {
                    timeline_mode: TimelineMode::TimeOfDay
                }
            }]
        );
        model.tick(now);
        assert_eq!(mode(&model), TimelineMode::TimeOfDay);
        assert_eq!(starts(&model), vec![0, 202 * SEC]);
        assert_eq!(
            model.toasts.back().unwrap().text,
            "Timeline: Time of day. New takes sit at the clock time they are recorded. \
             2 existing takes stay where they are."
        );
        assert_eq!(
            model.takes_out_of_place_hint().as_deref(),
            Some(
                "2 takes recorded earlier are not at their clock time. Tap Time of day again \
                 to move them."
            )
        );

        // A second tap on the chosen mode asks again: [Move existing takes].
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        assert!(matches!(model.dialog, Some(Dialog::MoveTakes { .. })));
        model.choose_move_takes(true, now);
        assert_eq!(
            engine.sent(),
            vec![EngineCommand::Edit {
                event: SessionEvent::TakesMoved {
                    starts: vec![(soundcheck, tod_a), (set_1, tod_b)]
                }
            }]
        );
        // The mirror follows the engine's echo.
        assert_eq!(starts(&model), vec![0, 202 * SEC]);
        model.tick(now);
        assert_eq!(starts(&model), vec![tod_a, tod_b]);
        assert_eq!(marker(&model, "Line check done"), tod_a + 45 * SEC);
        assert_eq!(marker(&model, "Opener"), tod_b + 8 * SEC);
        assert_eq!(
            model.toasts.back().unwrap().text,
            "Time of day: 2 takes moved to the clock time of recording."
        );
        assert_eq!(model.takes_out_of_place_hint(), None);
        // Everything is in place now: another tap neither asks nor sends.
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        assert_eq!(model.dialog, None);
        assert!(engine.sent().is_empty());

        // Back to Sequential, moving the takes: mode and move, one toast.
        model.set_timeline_mode(sequential, now);
        let body = model.move_takes_dialog_body();
        assert!(body.contains("follow each other"), "{body}");
        let toasts = model.toasts.len();
        model.choose_move_takes(true, now);
        assert_eq!(
            engine.sent(),
            vec![
                EngineCommand::Edit {
                    event: SessionEvent::TimelineModeChanged {
                        timeline_mode: sequential
                    }
                },
                EngineCommand::Edit {
                    event: SessionEvent::TakesMoved {
                        starts: vec![(soundcheck, 0), (set_1, 202 * SEC)]
                    }
                }
            ]
        );
        model.tick(now);
        assert_eq!(mode(&model), sequential);
        assert_eq!(starts(&model), vec![0, 202 * SEC]);
        assert_eq!(marker(&model, "Opener"), 210 * SEC);
        assert_eq!(model.toasts.len(), toasts + 1);
        assert_eq!(
            model.toasts.back().unwrap().text,
            "Sequential: 2 takes moved, now one after the other, 2 s apart."
        );

        // Never while recording: neither the tap nor a dialog that was already open.
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        assert!(matches!(model.dialog, Some(Dialog::MoveTakes { .. })));
        model.press_record(now);
        engine.advance(1.0);
        model.tick(now);
        assert!(model.is_recording());
        engine.sent();
        model.choose_move_takes(true, now);
        assert_eq!(model.dialog, None);
        assert!(model.toasts.back().unwrap().text.contains("Stop the take"));
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        assert_eq!(model.dialog, None);
        assert!(engine.sent().is_empty());
        assert_eq!(model.takes_out_of_place_hint(), None);
    }

    #[test]
    fn a_session_without_takes_changes_its_timeline_mode_at_once() {
        let (engine, mut model, now) = setup(plain());
        model.set_timeline_mode(TimelineMode::TimeOfDay, now);
        assert_eq!(model.dialog, None);
        assert_eq!(engine.sent().len(), 1);
        model.tick(now);
        assert_eq!(
            model.toasts.back().unwrap().text,
            "Timeline: Time of day. New takes sit at the clock time they are recorded."
        );
        // A take recorded now sits at the clock time, so nothing is out of place.
        model.press_record(now);
        engine.advance(1.0);
        model.tick(now);
        model.press_stop(now);
        model.confirm_stop_recording();
        engine.advance(0.1);
        model.tick(now);
        assert!(!model.is_recording());
        let take = model.session.as_ref().unwrap().takes[0].clone();
        assert_eq!(take.timeline_start, take.time_of_day_frames);
        assert_eq!(model.takes_out_of_place_hint(), None);
    }

    #[test]
    fn the_frame_rate_can_change_while_recording() {
        let (engine, mut model, now) = setup(plain());
        model.press_record(now);
        engine.advance(1.0);
        model.tick(now);
        assert!(model.is_recording());
        engine.sent();
        model.open_frame_rate_dialog(now);
        model.choose_frame_rate(FrameRate::Fps24);
        assert_eq!(frame_rate_edits(&engine.sent()), vec![FrameRate::Fps24]);
        model.tick(now);
        assert_eq!(frame_rate(&model), FrameRate::Fps24);
        assert!(model.is_recording());
    }

    #[test]
    fn the_frame_rate_dialog_needs_a_session() {
        let (engine, mut model, now) = setup(DemoConfig {
            open_session: false,
            ..DemoConfig::default()
        });
        model.open_frame_rate_dialog(now);
        assert_eq!(model.dialog, None);
        assert!(model.toasts.back().unwrap().text.contains("No session"));
        model.choose_frame_rate(FrameRate::Fps30);
        assert!(frame_rate_edits(&engine.sent()).is_empty());
    }

    #[test]
    fn a_new_session_gets_the_chosen_frame_rate_once() {
        let (engine, mut model, now) = setup(plain());
        model.open_new_session_dialog(now);
        assert!(matches!(
            model.dialog,
            Some(Dialog::NewSession {
                frame_rate: FrameRate::Fps25,
                ..
            })
        ));
        // 25 -> 29.97 DF is one step up; the ends do not wrap.
        model.step_new_session_frame_rate(true);
        assert!(matches!(
            model.dialog,
            Some(Dialog::NewSession {
                frame_rate: FrameRate::Fps29_97Df,
                ..
            })
        ));
        for _ in 0..10 {
            model.step_new_session_frame_rate(true);
        }
        assert!(matches!(
            model.dialog,
            Some(Dialog::NewSession {
                frame_rate: FrameRate::Fps30,
                ..
            })
        ));
        for _ in 0..10 {
            model.step_new_session_frame_rate(false);
        }
        assert!(matches!(
            model.dialog,
            Some(Dialog::NewSession {
                frame_rate: FrameRate::Fps23_976,
                ..
            })
        ));
        model.set_new_session_folder(PathBuf::from("/tmp/shows"));
        engine.sent();
        model.submit_text("Film night", now);
        // Only the request so far: the edit waits for the session to open.
        let sent = engine.sent();
        assert!(matches!(
            sent.as_slice(),
            [EngineCommand::NewSession { .. }]
        ));
        assert_eq!(
            model.pending_frame_rate,
            Some(PendingFrameRate {
                dir: PathBuf::from("/tmp/shows/Film night"),
                name: "Film night".into(),
                frame_rate: FrameRate::Fps23_976,
            })
        );
        let toasts = model.toasts.len();
        model.tick(now);
        assert_eq!(frame_rate_edits(&engine.sent()), vec![FrameRate::Fps23_976]);
        assert_eq!(model.pending_frame_rate, None);
        model.tick(now);
        assert_eq!(frame_rate(&model), FrameRate::Fps23_976);
        // Part of creating the session: no toast of its own, and never a second edit.
        assert_eq!(model.toasts.len(), toasts);
        model.tick(now);
        assert!(frame_rate_edits(&engine.sent()).is_empty());
    }

    #[test]
    fn a_new_session_at_the_default_frame_rate_needs_no_edit() {
        let (engine, mut model, now) = setup(plain());
        model.open_new_session_dialog(now);
        model.submit_text("Plain", now);
        model.tick(now);
        model.tick(now);
        assert_eq!(model.session.as_ref().unwrap().name, "Plain");
        assert!(frame_rate_edits(&engine.sent()).is_empty());
        assert_eq!(model.pending_frame_rate, None);
    }

    #[test]
    fn a_recovered_take_says_how_many_files_it_kept_and_opens_on_them() {
        let (_, mut model, now) = setup(DemoConfig::default());
        let mut session = model.session.clone().unwrap();
        let take = session.takes.last_mut().unwrap();
        take.status = oldaw_core::TakeStatus::Recovered;
        let total = take.files.len();
        take.files[total - 1].frames = 0;
        let (id, number) = (take.id, take.number);
        let lost_path = take.files[total - 1].path.clone();
        let report = oldaw_core::journal::OpenReport {
            interrupted_takes: vec![id],
            ..Default::default()
        };
        let event = EngineEvent::SessionOpened {
            session: Box::new(session),
            dir: PathBuf::from("/tmp/shows/Recovered"),
            report,
        };
        model.apply_event(event, now);
        let take = model
            .session
            .as_ref()
            .unwrap()
            .takes
            .last()
            .unwrap()
            .clone();
        let lost: Vec<_> = lost_files(&take).iter().map(|f| f.path.clone()).collect();
        assert_eq!(lost, vec![lost_path]);
        let toast = model.toasts.back().expect("restore toast").clone();
        assert_eq!(toast.tone, ToastTone::Warning);
        assert!(
            toast.text.contains(&format!(
                "Take {number}: recovered {}/{total} files",
                total - 1
            )),
            "{}",
            toast.text
        );
        assert_eq!(toast.show_take, Some(id));
        // "Files" opens Session on that take, whose list starts with the missing file.
        model.show_take_from_toast(toast.id);
        assert_eq!(model.view, ViewId::Session);
        assert_eq!(model.selected_take, Some(id));
    }

    #[test]
    fn a_pending_frame_rate_never_reaches_another_session() {
        let report = oldaw_core::journal::OpenReport::default;
        let pending = |dir: &str, name: &str| PendingFrameRate {
            dir: PathBuf::from(dir),
            name: name.into(),
            frame_rate: FrameRate::Fps30,
        };
        let opened = |model: &AppModel, dir: &str| EngineEvent::SessionOpened {
            session: Box::new(model.session.clone().unwrap()),
            dir: PathBuf::from(dir),
            report: report(),
        };

        // Another folder opens first (the request failed, a file was opened instead).
        let (engine, mut model, now) = setup(plain());
        let name = model.session.as_ref().unwrap().name.clone();
        model.pending_frame_rate = Some(pending("/tmp/shows/A", &name));
        let event = opened(&model, "/tmp/shows/B");
        model.apply_event(event, now);
        assert_eq!(model.pending_frame_rate, None);
        // ... and the right folder later is too late: the request was used up.
        let event = opened(&model, "/tmp/shows/A");
        model.apply_event(event, now);
        assert!(frame_rate_edits(&engine.sent()).is_empty());

        // The same folder under another name is not the session that was asked for.
        model.pending_frame_rate = Some(pending("/tmp/shows/A", "Someone else's show"));
        let event = opened(&model, "/tmp/shows/A");
        model.apply_event(event, now);
        assert!(frame_rate_edits(&engine.sent()).is_empty());

        // The matching session gets the edit, exactly once.
        model.pending_frame_rate = Some(pending("/tmp/shows/A", &name));
        let event = opened(&model, "/tmp/shows/A");
        model.apply_event(event.clone(), now);
        model.apply_event(event, now);
        assert_eq!(frame_rate_edits(&engine.sent()), vec![FrameRate::Fps30]);

        // Opening a file by hand, or a refused command, withdraws the request.
        model.pending_frame_rate = Some(pending("/tmp/shows/A", &name));
        model.open_session_file(PathBuf::from("/tmp/shows/A/session.oldaw"), now);
        assert_eq!(model.pending_frame_rate, None);
        model.pending_frame_rate = Some(pending("/tmp/shows/A", &name));
        model.show_alert(
            Alert {
                severity: Severity::Warning,
                kind: AlertKind::CommandRejected,
                message: "The folder already contains a session.".into(),
            },
            now,
        );
        assert_eq!(model.pending_frame_rate, None);
    }

    #[test]
    fn the_last_frame_rate_is_the_default_of_the_next_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.txt");
        let (_, mut model, now) = setup(plain());
        model.load_prefs(path.clone());
        assert_eq!(model.prefs.frame_rate, FrameRate::Fps25);

        // Chosen in the Session view ...
        model.open_frame_rate_dialog(now);
        model.choose_frame_rate(FrameRate::Fps29_97Df);
        assert_eq!(Prefs::load(&path).frame_rate, FrameRate::Fps29_97Df);
        // ... or in the New session dialog, once Create is tapped.
        model.open_new_session_dialog(now);
        assert!(matches!(
            model.dialog,
            Some(Dialog::NewSession {
                frame_rate: FrameRate::Fps29_97Df,
                ..
            })
        ));
        model.step_new_session_frame_rate(true);
        assert_eq!(Prefs::load(&path).frame_rate, FrameRate::Fps29_97Df);
        model.submit_text("Tour", now);
        assert_eq!(Prefs::load(&path).frame_rate, FrameRate::Fps29_97);

        // The next start offers it again, and the other preferences are untouched.
        let (_, mut restarted, now) = setup(plain());
        restarted.load_prefs(path);
        assert_eq!(restarted.prefs, model.prefs);
        restarted.open_new_session_dialog(now);
        assert!(matches!(
            restarted.dialog,
            Some(Dialog::NewSession {
                frame_rate: FrameRate::Fps29_97,
                ..
            })
        ));
    }
}
