//! User actions of the Tracks, Timeline, Session and Setup views and of the text dialogs.
//!
//! Like everything in the model these only send commands; the mirror session changes when
//! the engine echoes the edit. Reversible actions apply at once and offer Undo in a toast.

use std::path::{Path, PathBuf};
use std::time::Instant;

use oldaw_core::color::{DEFAULT_TRACK_PALETTE, NEUTRAL_TRACK_COLOR};
use oldaw_core::engine_api::{ConsoleSearch, ConsoleSearchReason};
use oldaw_core::engine_api::{
    DeviceConfig, DeviceInfo, EngineCommand, ExportFormat, ExportRequest, NewSession,
};
use oldaw_core::session::{ConsoleConfig, ConsoleIdentity};
use oldaw_core::{
    FrameRate, Frames, Marker, MarkerId, Rgb, SampleFormat, SampleRate, SessionEvent, TakeId,
    TimelineMode, TrackId,
};

use super::{AppModel, Dialog, PendingFrameRate, TimelineToast, ToastTone, ViewId};

/// Pre-record length the engine starts with.
pub const PRE_RECORD_DEFAULT_SECS: u32 = 10;
/// Longest pre-record buffer offered.
pub const PRE_RECORD_MAX_SECS: u32 = 120;
/// One tap of the pre-record stepper.
pub const PRE_RECORD_STEP_SECS: u32 = 5;
/// One tap of the track-count stepper in the New session dialog.
pub const NEW_SESSION_TRACK_STEP: u16 = 8;
/// Track count the New session dialog starts with when neither a session nor an audio device
/// is open to take it from.
pub const NEW_SESSION_DEFAULT_TRACKS: u16 = 48;
/// Largest track count offered in the New session dialog.
pub const NEW_SESSION_MAX_TRACKS: u16 = 128;
/// Sample rates offered for a new session.
pub const NEW_SESSION_RATES: [SampleRate; 3] = [
    SampleRate::SR_44100,
    SampleRate::SR_48000,
    SampleRate::SR_96000,
];
/// Console protocols offered in Setup: `(identifier, label, default port)`.
/// OSC is not offered: the DM-series OSC specification has no way to read channel names
/// or be told about changes (see docs/console-yamaha.md).
pub const CONSOLE_PROTOCOLS: [(&str, &str, u16); 1] = [("yamaha-rcp", "Yamaha RCP", 49280)];
/// The colors offered in the Track color dialog, in grid order (6 columns), each with the
/// name shown on its swatch. Rows 1 and 3 hold the bright tones, rows 2 and 4 the deeper
/// tone of the same hue right under each one; the last column is the two grays. The default
/// palette of the session format and the neutral gray are all in the set, with their RGB
/// unchanged, so automatically colored tracks show as selected.
pub const TRACK_COLORS: [(Rgb, &str); 24] = [
    (DEFAULT_TRACK_PALETTE[5], "Red"),
    (DEFAULT_TRACK_PALETTE[4], "Orange"),
    (Rgb::from_u32(0xF59E0B), "Amber"),
    (DEFAULT_TRACK_PALETTE[3], "Yellow"),
    (Rgb::from_u32(0xA3E635), "Lime"),
    (DEFAULT_TRACK_PALETTE[2], "Green"),
    (Rgb::from_u32(0xE5383B), "Crimson"),
    (Rgb::from_u32(0xEA580C), "Rust"),
    (Rgb::from_u32(0xD97706), "Bronze"),
    (Rgb::from_u32(0xCA8A04), "Mustard"),
    (Rgb::from_u32(0x65A30D), "Olive"),
    (Rgb::from_u32(0x16A34A), "Forest"),
    (Rgb::from_u32(0x2DD4BF), "Aqua"),
    (DEFAULT_TRACK_PALETTE[1], "Cyan"),
    (Rgb::from_u32(0x60A5FA), "Sky"),
    (DEFAULT_TRACK_PALETTE[7], "Purple"),
    (DEFAULT_TRACK_PALETTE[6], "Pink"),
    (Rgb::from_u32(0xCBD5E1), "Silver"),
    (Rgb::from_u32(0x0D9488), "Teal"),
    (Rgb::from_u32(0x0891B2), "Ocean"),
    (DEFAULT_TRACK_PALETTE[0], "Blue"),
    (Rgb::from_u32(0x8B5CF6), "Violet"),
    (Rgb::from_u32(0xD946EF), "Magenta"),
    (NEUTRAL_TRACK_COLOR, "Gray"),
];
/// Columns of the Track color grid.
pub const TRACK_COLOR_COLUMNS: usize = 6;

/// The name of a colour of [`TRACK_COLORS`]; `None` for any other colour (one the console
/// sent, or one from a session written by another program).
pub fn track_color_name(color: Rgb) -> Option<&'static str> {
    TRACK_COLORS
        .iter()
        .find(|(c, _)| *c == color)
        .map(|(_, name)| *name)
}

/// Longest name accepted for tracks, markers and sessions.
pub const NAME_MAX_CHARS: usize = 64;

/// Console settings shown before anything is configured.
pub fn default_console_config() -> ConsoleConfig {
    ConsoleConfig {
        protocol: CONSOLE_PROTOCOLS[0].0.to_string(),
        host: String::new(),
        port: CONSOLE_PROTOCOLS[0].2,
        sync_names: true,
        sync_colors: true,
        scene_markers: true,
        first_channel: 0,
        identity: None,
    }
}

/// Which console option a toggle changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleOption {
    SyncNames,
    SyncColors,
    SceneMarkers,
}

/// Trim a typed name and cut it to [`NAME_MAX_CHARS`]. `None` when nothing is left.
pub fn clean_name(text: &str) -> Option<String> {
    let cleaned: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(NAME_MAX_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// A folder name that is safe on every platform, made from a session name.
pub fn folder_name(session_name: &str) -> String {
    let cleaned: String = session_name
        .chars()
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        "Session".to_string()
    } else {
        cleaned
    }
}

/// Split `host` or `host:port` as typed into the host field.
pub fn parse_host(text: &str, default_port: u16) -> Option<(String, u16)> {
    let text = text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    match text.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !host.contains(':') => port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .map(|p| (host.to_string(), p)),
        Some(_) => None,
        None => Some((text.to_string(), default_port)),
    }
}

impl AppModel {
    // ------------------------------------------------------------------ dialogs

    /// Open a dialog (replacing any other).
    pub fn open_dialog(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
    }

    /// Title of the open text dialog.
    pub fn dialog_title(&self) -> &'static str {
        match self.dialog {
            Some(Dialog::RenameTrack { .. }) => "Rename track",
            Some(Dialog::EditMarker { .. }) => "Edit marker",
            Some(Dialog::RenameSession) => "Rename session",
            Some(Dialog::ConsoleHost) => "Console host",
            Some(Dialog::NewSession { .. }) => "New session",
            Some(Dialog::ConfirmStop) => "Stop recording?",
            Some(Dialog::ConfirmQuitWhileRecording) => "Quit while recording?",
            Some(Dialog::FrameRate) => "Frame rate",
            Some(Dialog::TrackColor { .. }) => "Track color",
            Some(Dialog::MoveTakes { .. }) => "Move existing takes?",
            None => "",
        }
    }

    /// One line under the title of a text dialog.
    pub fn dialog_hint(&self) -> String {
        match &self.dialog {
            Some(Dialog::RenameTrack { id }) => match self
                .session
                .as_ref()
                .and_then(|s| s.track_index(*id).map(|i| (i, s.tracks[i].input)))
            {
                Some((index, Some(input))) => format!("Track {} · Input {}", index + 1, input + 1),
                Some((index, None)) => format!("Track {} · No input", index + 1),
                None => String::new(),
            },
            Some(Dialog::EditMarker { id }) => self
                .session
                .as_ref()
                .and_then(|s| s.marker(*id))
                .map(|m| {
                    format!(
                        "Marker at {}",
                        crate::format::clock_hms(m.position, self.sample_rate())
                    )
                })
                .unwrap_or_default(),
            Some(Dialog::RenameSession) => "The folder on disk keeps its name.".to_string(),
            Some(Dialog::ConsoleHost) => {
                "Host name or IP address of the console, optionally with :port.".to_string()
            }
            _ => String::new(),
        }
    }

    /// Text the field of the open dialog starts with.
    pub fn dialog_initial_text(&self) -> String {
        let session = self.session.as_ref();
        match &self.dialog {
            Some(Dialog::RenameTrack { id }) => session
                .and_then(|s| s.track(*id))
                .map(|t| t.name.clone())
                .unwrap_or_default(),
            Some(Dialog::EditMarker { id }) => session
                .and_then(|s| s.marker(*id))
                .map(|m| m.name.clone())
                .unwrap_or_default(),
            Some(Dialog::RenameSession) => session.map(|s| s.name.clone()).unwrap_or_default(),
            Some(Dialog::ConsoleHost) => {
                let c = &self.console_draft;
                let default_port = CONSOLE_PROTOCOLS
                    .iter()
                    .find(|p| p.0 == c.protocol)
                    .map(|p| p.2)
                    .unwrap_or(c.port);
                if c.host.is_empty() || c.port == default_port {
                    c.host.clone()
                } else {
                    format!("{}:{}", c.host, c.port)
                }
            }
            Some(Dialog::NewSession { .. }) => {
                format!("Show {}", chrono::Local::now().format("%Y-%m-%d"))
            }
            _ => String::new(),
        }
    }

    /// Placeholder of the text field of the open dialog.
    pub fn dialog_placeholder(&self) -> &'static str {
        match self.dialog {
            Some(Dialog::RenameTrack { .. }) => "Track name",
            Some(Dialog::EditMarker { .. }) => "Marker name",
            Some(Dialog::RenameSession) | Some(Dialog::NewSession { .. }) => "Session name",
            Some(Dialog::ConsoleHost) => "192.168.1.50",
            _ => "",
        }
    }

    /// Done (or Enter) in a text dialog. Invalid input keeps the dialog open and explains.
    pub fn submit_text(&mut self, text: &str, now: Instant) {
        let Some(dialog) = self.dialog.clone() else {
            return;
        };
        match dialog {
            Dialog::ConfirmStop
            | Dialog::ConfirmQuitWhileRecording
            | Dialog::FrameRate
            | Dialog::TrackColor { .. }
            | Dialog::MoveTakes { .. } => {}
            Dialog::RenameTrack { id } => {
                let Some(name) = clean_name(text) else {
                    return self.warn("A track needs a name.", now);
                };
                self.dialog = None;
                self.rename_track(id, name, now);
            }
            Dialog::EditMarker { id } => {
                let Some(name) = clean_name(text) else {
                    return self.warn(
                        "A marker needs a name. Use Delete marker to remove it.",
                        now,
                    );
                };
                self.dialog = None;
                self.rename_marker(id, name, now);
            }
            Dialog::RenameSession => {
                let Some(name) = clean_name(text) else {
                    return self.warn("A session needs a name.", now);
                };
                self.dialog = None;
                if self.session.as_ref().is_some_and(|s| s.name != name) {
                    self.edit(SessionEvent::SessionRenamed { name });
                }
            }
            Dialog::ConsoleHost => {
                let default_port = CONSOLE_PROTOCOLS
                    .iter()
                    .find(|p| p.0 == self.console_draft.protocol)
                    .map(|p| p.2)
                    .unwrap_or(self.console_draft.port);
                let Some((host, port)) = parse_host(text, default_port) else {
                    return self.warn(
                        "Enter a host name or IP address, for example 192.168.1.50.",
                        now,
                    );
                };
                self.dialog = None;
                self.change_console(|c| {
                    if c.host != host || c.port != port {
                        // Typed by hand: no longer the console saved before.
                        c.identity = None;
                    }
                    c.host = host;
                    c.port = port;
                });
            }
            Dialog::NewSession {
                tracks,
                sample_rate,
                frame_rate,
                folder,
            } => {
                let Some(name) = clean_name(text) else {
                    return self.warn("A session needs a name.", now);
                };
                if self.is_recording() {
                    return self.warn("Stop recording before creating a new session.", now);
                }
                self.dialog = None;
                let dir = folder.join(folder_name(&name));
                self.remember_frame_rate(frame_rate);
                // `NewSession` has no frame rate: it follows as an edit once this very
                // session has opened.
                self.pending_frame_rate = Some(PendingFrameRate {
                    dir: dir.clone(),
                    name: name.clone(),
                    frame_rate,
                });
                self.engine.send(EngineCommand::NewSession {
                    session: NewSession {
                        dir,
                        name,
                        sample_rate,
                        sample_format: SampleFormat::Pcm24,
                        tracks,
                    },
                });
            }
        }
    }

    fn warn(&mut self, text: &str, now: Instant) {
        self.push_toast(ToastTone::Warning, text.to_string(), None, now);
    }

    fn info(&mut self, text: &str, now: Instant) {
        self.push_toast(ToastTone::Info, text.to_string(), None, now);
    }

    fn edit(&self, event: SessionEvent) {
        self.engine.send(EngineCommand::Edit { event });
    }

    // ------------------------------------------------------------------- tracks

    /// Rename a track by hand (the name is then locked against console sync). Undo restores
    /// the previous name and lock.
    pub fn rename_track(&mut self, id: TrackId, name: String, now: Instant) {
        let Some((old, old_locked)) = self.track(id).map(|t| (t.name.clone(), t.name_locked))
        else {
            return;
        };
        if old == name {
            return;
        }
        self.edit(SessionEvent::TrackRenamed {
            id,
            name: name.clone(),
            locked: true,
        });
        let undo = EngineCommand::Edit {
            event: SessionEvent::TrackRenamed {
                id,
                name: old.clone(),
                locked: old_locked,
            },
        };
        self.push_toast(
            ToastTone::Success,
            format!("{old} renamed to {name}"),
            Some(undo),
            now,
        );
    }

    /// The colour chip of a track row, or the Colour button of select mode: open the Track
    /// colour dialog for these tracks. Allowed while recording (a colour is only a label).
    pub fn open_track_color_dialog(&mut self, ids: &[TrackId], now: Instant) {
        let ids: Vec<TrackId> = ids
            .iter()
            .copied()
            .filter(|id| self.track(*id).is_some())
            .collect();
        if ids.is_empty() {
            return self.info("No tracks selected.", now);
        }
        self.dialog = Some(Dialog::TrackColor { ids });
    }

    /// The colour the tracks of the open Track colour dialog have now: `None` when they
    /// differ, or when no such dialog is open.
    pub fn track_color_dialog_current(&self) -> Option<Rgb> {
        let Some(Dialog::TrackColor { ids }) = &self.dialog else {
            return None;
        };
        let mut colors = ids.iter().filter_map(|id| self.track(*id)).map(|t| t.color);
        let first = colors.next()?;
        colors.all(|c| c == first).then_some(first)
    }

    /// The line under the title of the Track colour dialog: which tracks it changes.
    pub fn track_color_dialog_hint(&self) -> String {
        let Some(Dialog::TrackColor { ids }) = &self.dialog else {
            return String::new();
        };
        match ids.as_slice() {
            [id] => match self
                .session
                .as_ref()
                .and_then(|s| s.track_index(*id).map(|i| (i, &s.tracks[i].name)))
            {
                Some((index, name)) => format!("Track {} · {name}", index + 1),
                None => String::new(),
            },
            _ => format!("{} selected tracks", ids.len()),
        }
    }

    /// A swatch of the Track colour dialog: apply the colour to the dialog's tracks and
    /// close it.
    pub fn choose_track_color(&mut self, color: Rgb, now: Instant) {
        if let Some(Dialog::TrackColor { ids }) = self.dialog.take() {
            self.set_track_colors(&ids, color, now);
        }
    }

    /// Colour the given tracks by hand (the colour is then locked against console sync):
    /// one edit per track, one toast, and one Undo that restores every previous colour and
    /// lock.
    pub fn set_track_colors(&mut self, ids: &[TrackId], color: Rgb, now: Instant) {
        // (id, previous colour, previous lock, name) of every track that changes.
        let changing: Vec<(TrackId, Rgb, bool, String)> = ids
            .iter()
            .filter_map(|id| self.track(*id))
            .filter(|t| t.color != color || !t.color_locked)
            .map(|t| (t.id, t.color, t.color_locked, t.name.clone()))
            .collect();
        let name = track_color_name(color)
            .map(str::to_string)
            .unwrap_or_else(|| color.to_hex());
        if changing.is_empty() {
            let text = if ids.is_empty() {
                "No tracks selected.".to_string()
            } else {
                format!("Already {name}.")
            };
            return self.push_toast(ToastTone::Info, text, None, now);
        }
        let mut undo = Vec::with_capacity(changing.len());
        for (id, old, old_locked, _) in &changing {
            self.edit(SessionEvent::TrackColorChanged {
                id: *id,
                color,
                locked: true,
            });
            undo.push(EngineCommand::Edit {
                event: SessionEvent::TrackColorChanged {
                    id: *id,
                    color: *old,
                    locked: *old_locked,
                },
            });
        }
        let text = match changing.as_slice() {
            [(_, _, _, track)] => format!("{track} color: {name}"),
            many => format!("{} tracks colored {name}", many.len()),
        };
        self.push_toast(ToastTone::Success, text, None, now);
        if let Some(toast) = self.toasts.back_mut() {
            let mut undo = undo.into_iter();
            toast.undo = undo.next();
            toast.undo_more = undo.collect();
        }
    }

    /// Whether the Track color dialog offers "Follow console": the session has a console
    /// link and one of the dialog's tracks mirrors a console channel.
    pub fn track_color_dialog_can_follow_console(&self) -> bool {
        let Some(Dialog::TrackColor { ids }) = &self.dialog else {
            return false;
        };
        self.console_enabled()
            && ids
                .iter()
                .filter_map(|id| self.track(*id))
                .any(|t| t.source.is_some())
    }

    /// "Follow console" in the Track color dialog: the dialog's tracks take the console's
    /// name and color again (a hand-made name or color stops protecting them). The engine
    /// applies the console's values as soon as the locks are gone. One toast, one Undo.
    pub fn follow_console(&mut self, now: Instant) {
        let Some(Dialog::TrackColor { ids }) = self.dialog.take() else {
            return;
        };
        let locked: Vec<(TrackId, String, bool, Rgb, bool)> = ids
            .iter()
            .filter_map(|id| self.track(*id))
            .filter(|t| t.source.is_some() && (t.name_locked || t.color_locked))
            .map(|t| (t.id, t.name.clone(), t.name_locked, t.color, t.color_locked))
            .collect();
        if locked.is_empty() {
            let text = if ids.len() == 1 {
                "This track already follows the console."
            } else {
                "These tracks already follow the console."
            };
            return self.info(text, now);
        }
        let mut undo = Vec::new();
        for (id, name, name_locked, color, color_locked) in &locked {
            if *name_locked {
                self.edit(SessionEvent::TrackRenamed {
                    id: *id,
                    name: name.clone(),
                    locked: false,
                });
                undo.push(EngineCommand::Edit {
                    event: SessionEvent::TrackRenamed {
                        id: *id,
                        name: name.clone(),
                        locked: true,
                    },
                });
            }
            if *color_locked {
                self.edit(SessionEvent::TrackColorChanged {
                    id: *id,
                    color: *color,
                    locked: false,
                });
                undo.push(EngineCommand::Edit {
                    event: SessionEvent::TrackColorChanged {
                        id: *id,
                        color: *color,
                        locked: true,
                    },
                });
            }
        }
        let text = match locked.as_slice() {
            [(_, name, ..)] => format!("{name} follows the console again"),
            many => format!("{} tracks follow the console again", many.len()),
        };
        self.push_toast(ToastTone::Success, text, None, now);
        if let Some(toast) = self.toasts.back_mut() {
            let mut undo = undo.into_iter();
            toast.undo = undo.next();
            toast.undo_more = undo.collect();
        }
    }

    /// Arm or disarm every track. Undo restores the previous arming exactly.
    pub fn arm_all(&mut self, armed: bool, now: Instant) {
        let ids: Vec<TrackId> = self.tracks().iter().map(|t| t.id).collect();
        self.arm_tracks(&ids, armed, now);
    }

    /// Arm or disarm the given tracks (multi-select mode). One toast, one Undo.
    pub fn arm_tracks(&mut self, ids: &[TrackId], armed: bool, now: Instant) {
        if self.is_recording() {
            return self.warn("Arming cannot change while recording.", now);
        }
        let changing: Vec<TrackId> = ids
            .iter()
            .copied()
            .filter(|id| self.track(*id).is_some_and(|t| t.armed != armed))
            .collect();
        let word = if armed { "armed" } else { "disarmed" };
        if changing.is_empty() {
            let text = if ids.is_empty() {
                "No tracks selected.".to_string()
            } else {
                format!("Already {word}.")
            };
            return self.push_toast(ToastTone::Info, text, None, now);
        }
        let all = changing.len() == self.tracks().len();
        if all {
            self.edit(SessionEvent::AllTracksArmChanged { armed });
        } else {
            for id in &changing {
                self.edit(SessionEvent::TrackArmChanged { id: *id, armed });
            }
        }
        // Undo restores exactly the tracks that changed (35 of 48 disarmed come back as those
        // 35, not as all 48), with the same multi-command Undo as a colour change.
        let undo: Vec<EngineCommand> = if all {
            vec![EngineCommand::Edit {
                event: SessionEvent::AllTracksArmChanged { armed: !armed },
            }]
        } else {
            changing
                .iter()
                .map(|id| EngineCommand::Edit {
                    event: SessionEvent::TrackArmChanged {
                        id: *id,
                        armed: !armed,
                    },
                })
                .collect()
        };
        let count = changing.len();
        let text = format!("{count} track{} {word}", if count == 1 { "" } else { "s" });
        self.push_toast(ToastTone::Success, text, None, now);
        if let Some(toast) = self.toasts.back_mut() {
            let mut undo = undo.into_iter();
            toast.undo = undo.next();
            toast.undo_more = undo.collect();
        }
    }

    /// Playback mute of one track.
    pub fn toggle_mute(&mut self, id: TrackId) {
        if let Some(muted) = self.track(id).map(|t| !t.muted) {
            self.edit(SessionEvent::TrackMuteChanged { id, muted });
        }
    }

    /// Playback solo of one track.
    pub fn toggle_solo(&mut self, id: TrackId) {
        if let Some(soloed) = self.track(id).map(|t| !t.soloed) {
            self.edit(SessionEvent::TrackSoloChanged { id, soloed });
        }
    }

    /// Clear every solo.
    pub fn clear_solos(&mut self) {
        if self.tracks().iter().any(|t| t.soloed) {
            self.edit(SessionEvent::SolosCleared);
        }
    }

    // ----------------------------------------------------------------- timeline

    /// Move the playhead (tap on the timeline or on a marker row).
    pub fn locate(&mut self, position: Frames, now: Instant) {
        if self.is_recording() {
            return self.info("The playhead cannot move while recording.", now);
        }
        if self.session.is_some() {
            self.engine.send(EngineCommand::Locate { position });
        }
    }

    // -------------------------------------------------------------- preferences

    /// Read the preferences file and remember where to save changes.
    pub fn load_prefs(&mut self, path: PathBuf) {
        self.prefs = crate::prefs::Prefs::load(&path);
        self.prefs_path = Some(path);
    }

    fn save_prefs(&self) {
        if let Some(path) = self.prefs_path.as_ref()
            && let Err(error) = self.prefs.save(path)
        {
            // Not worth an alert during a show: the choice still holds until the app quits.
            eprintln!(
                "openlivedaw: could not save preferences to {}: {error}",
                path.display()
            );
        }
    }

    /// [-] / [+] of the meter size stepper.
    pub fn step_meter_size(&mut self, up: bool) {
        let step = crate::meter_layout::step_strip_width(self.prefs.meter_step, up);
        if step != self.prefs.meter_step {
            self.prefs.meter_step = step;
            self.save_prefs();
        }
    }

    /// [-] / [+] of the row height stepper of the Tracks view.
    pub fn step_row_height(&mut self, up: bool) {
        let step = crate::arrange_layout::step_row_height(self.prefs.row_step, up);
        if step != self.prefs.row_step {
            self.prefs.row_step = step;
            self.save_prefs();
        }
    }

    /// The Follow button of the Tracks view: remember the mode for the next start.
    pub fn set_follow_mode(&mut self, mode: crate::arrange_layout::FollowMode) {
        if mode != self.prefs.follow {
            self.prefs.follow = mode;
            self.save_prefs();
        }
    }

    /// Open or close the Tracks view's "View & loop" panel; remembered on this computer.
    pub fn set_view_panel_open(&mut self, open: bool) {
        if open != self.prefs.view_panel_open {
            self.prefs.view_panel_open = open;
            self.save_prefs();
        }
    }

    /// The frame rate chosen last is the starting value of the next New session dialog.
    fn remember_frame_rate(&mut self, frame_rate: FrameRate) {
        if frame_rate != self.prefs.frame_rate {
            self.prefs.frame_rate = frame_rate;
            self.save_prefs();
        }
    }

    // --------------------------------------------------------------- frame rate

    /// The frame rate button of the Session view. Allowed while recording: the rate only
    /// changes how positions are written as timecode, never the audio.
    pub fn open_frame_rate_dialog(&mut self, now: Instant) {
        if self.session.is_none() {
            return self.warn("No session is open.", now);
        }
        self.dialog = Some(Dialog::FrameRate);
    }

    /// One of the six choices of the frame rate dialog. The mirror session changes when
    /// the engine echoes the edit; the toast confirms it then.
    pub fn choose_frame_rate(&mut self, frame_rate: FrameRate) {
        if self.dialog == Some(Dialog::FrameRate) {
            self.dialog = None;
        }
        let Some(current) = self.session.as_ref().map(|s| s.frame_rate) else {
            return;
        };
        self.remember_frame_rate(frame_rate);
        if frame_rate != current {
            self.frame_rate_toast_pending = true;
            self.edit(SessionEvent::FrameRateChanged { frame_rate });
        }
    }

    /// One step of a scrub (drag in the ruler): like [`AppModel::locate`] without the
    /// explanation, because the view has already said why a scrub cannot start.
    pub fn locate_scrub(&mut self, position: Frames) {
        if self.session.is_some() && !self.is_recording() {
            self.engine.send(EngineCommand::Locate { position });
        }
    }

    /// Set the loop to a range drawn or adjusted in the loop strip.
    pub fn set_loop_range(&mut self, range: (Frames, Frames)) {
        if self.session.is_none() || range.1 <= range.0 {
            return;
        }
        self.loop_start_pending = None;
        self.engine
            .send(EngineCommand::SetLoop { range: Some(range) });
    }

    /// The loop as the timeline should draw it: the active range, or a start waiting for
    /// its end.
    pub fn loop_display(&self) -> (Option<(Frames, Frames)>, Option<Frames>) {
        (
            self.status.loop_range,
            self.loop_start_pending
                .filter(|_| self.status.loop_range.is_none()),
        )
    }

    /// [Set loop start] at the playhead.
    pub fn set_loop_start(&mut self, now: Instant) {
        if self.session.is_none() {
            return;
        }
        let position = self.status.position;
        match self.status.loop_range {
            Some((_, end)) if position < end => {
                self.loop_start_pending = None;
                self.engine.send(EngineCommand::SetLoop {
                    range: Some((position, end)),
                });
            }
            Some(_) => {
                // The new start lies after the old end: the old loop no longer makes sense.
                self.engine.send(EngineCommand::SetLoop { range: None });
                self.loop_start_pending = Some(position);
                self.info(
                    "Loop start set. Move the playhead and set the loop end.",
                    now,
                );
            }
            None => {
                self.loop_start_pending = Some(position);
                self.info(
                    "Loop start set. Move the playhead and set the loop end.",
                    now,
                );
            }
        }
    }

    /// [Set loop end] at the playhead.
    pub fn set_loop_end(&mut self, now: Instant) {
        if self.session.is_none() {
            return;
        }
        let position = self.status.position;
        let start = self
            .status
            .loop_range
            .map(|(s, _)| s)
            .or(self.loop_start_pending)
            .unwrap_or(0);
        if position <= start {
            return self.warn("The loop end must be after the loop start.", now);
        }
        self.loop_start_pending = None;
        self.engine.send(EngineCommand::SetLoop {
            range: Some((start, position)),
        });
    }

    /// [Clear loop].
    pub fn clear_loop(&mut self) {
        self.loop_start_pending = None;
        self.engine.send(EngineCommand::SetLoop { range: None });
    }

    /// Rename a marker. Undo restores the previous name.
    pub fn rename_marker(&mut self, id: MarkerId, name: String, now: Instant) {
        let Some(old) = self
            .session
            .as_ref()
            .and_then(|s| s.marker(id))
            .map(|m| m.name.clone())
        else {
            return;
        };
        if old == name {
            return;
        }
        self.edit(SessionEvent::MarkerRenamed {
            id,
            name: name.clone(),
        });
        let undo = EngineCommand::Edit {
            event: SessionEvent::MarkerRenamed {
                id,
                name: old.clone(),
            },
        };
        self.push_toast(
            ToastTone::Success,
            format!("{old} renamed to {name}"),
            Some(undo),
            now,
        );
    }

    /// Delete a marker (the Delete button of the marker dialog). Undo puts it back.
    pub fn delete_marker(&mut self, id: MarkerId, now: Instant) {
        let Some(marker): Option<Marker> =
            self.session.as_ref().and_then(|s| s.marker(id)).cloned()
        else {
            self.dialog = None;
            return;
        };
        self.dialog = None;
        self.edit(SessionEvent::MarkerRemoved { id });
        let text = format!("{} deleted", marker.name);
        let undo = EngineCommand::Edit {
            event: SessionEvent::MarkerAdded { marker },
        };
        self.push_toast(ToastTone::Success, text, Some(undo), now);
    }

    /// The Files button of the toast after a take: its file list in the Session view.
    pub fn show_take_from_toast(&mut self, toast_id: u64) {
        let Some(index) = self.toasts.iter().position(|t| t.id == toast_id) else {
            return;
        };
        if let Some(id) = self.toasts.remove(index).and_then(|t| t.show_take) {
            self.selected_take = Some(id);
            self.set_view(ViewId::Session);
        }
    }

    /// A take row of the Session view: show its files.
    pub fn select_take(&mut self, id: TakeId) {
        self.selected_take = Some(id);
    }

    /// The Rename button of the marker toast.
    pub fn rename_marker_from_toast(&mut self, toast_id: u64) {
        let Some(index) = self.toasts.iter().position(|t| t.id == toast_id) else {
            return;
        };
        if let Some(id) = self.toasts.remove(index).and_then(|t| t.rename_marker)
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.marker(id).is_some())
        {
            self.dialog = Some(Dialog::EditMarker { id });
        }
    }

    // ------------------------------------------------------------------ session

    /// Folder new sessions are created in: the one named on the command line, else beside the
    /// open session, else the home folder.
    pub fn default_session_parent(&self) -> PathBuf {
        if let Some(dir) = &self.session_parent_override {
            return dir.clone();
        }
        self.session_dir
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|home| PathBuf::from(home).join("OpenLiveDAW Sessions"))
            })
            .unwrap_or_else(|| PathBuf::from("OpenLiveDAW Sessions"))
    }

    /// [New session]: opens the dialog with the current format as the starting point.
    pub fn open_new_session_dialog(&mut self, now: Instant) {
        if self.is_recording() {
            return self.warn("Stop recording before creating a new session.", now);
        }
        // As many tracks as the open session has, else one per input of the open device,
        // else a common console size (the device is often opened after the session).
        let tracks = match (self.tracks().len(), self.status.input_channels) {
            (0, 0) => NEW_SESSION_DEFAULT_TRACKS,
            (0, inputs) => inputs.clamp(2, NEW_SESSION_MAX_TRACKS),
            (n, _) => (n as u16).min(NEW_SESSION_MAX_TRACKS),
        };
        let device_rate = self
            .status
            .sample_rate
            .and_then(|hz| SampleRate::new(hz).ok());
        let sample_rate = self
            .session
            .as_ref()
            .map(|s| s.sample_rate)
            .or(device_rate)
            .filter(|sr| NEW_SESSION_RATES.contains(sr))
            .unwrap_or(SampleRate::SR_48000);
        self.dialog = Some(Dialog::NewSession {
            tracks,
            sample_rate,
            frame_rate: self.prefs.frame_rate,
            folder: self.default_session_parent(),
        });
    }

    /// The - / + buttons of the track count in the New session dialog.
    pub fn step_new_session_tracks(&mut self, up: bool) {
        if let Some(Dialog::NewSession { tracks, .. }) = self.dialog.as_mut() {
            *tracks = step_track_count(*tracks, up);
        }
    }

    pub fn set_new_session_rate(&mut self, rate: SampleRate) {
        if let Some(Dialog::NewSession { sample_rate, .. }) = self.dialog.as_mut() {
            *sample_rate = rate;
        }
    }

    /// The - / + buttons of the frame rate in the New session dialog (no wrap-around).
    pub fn step_new_session_frame_rate(&mut self, up: bool) {
        if let Some(Dialog::NewSession { frame_rate, .. }) = self.dialog.as_mut() {
            let index = FrameRate::ALL
                .iter()
                .position(|rate| rate == frame_rate)
                .unwrap_or(0);
            let next = if up {
                (index + 1).min(FrameRate::ALL.len() - 1)
            } else {
                index.saturating_sub(1)
            };
            *frame_rate = FrameRate::ALL[next];
        }
    }

    pub fn set_new_session_folder(&mut self, path: PathBuf) {
        if let Some(Dialog::NewSession { folder, .. }) = self.dialog.as_mut() {
            *folder = path;
        }
    }

    /// A session file was chosen in the platform dialog.
    pub fn open_session_file(&mut self, file: PathBuf, now: Instant) {
        if self.is_recording() {
            return self.warn("Stop recording before opening another session.", now);
        }
        // An unanswered New session request must not touch the session opened here.
        self.pending_frame_rate = None;
        self.engine.send(EngineCommand::OpenSession { file });
    }

    /// [Save].
    pub fn save_session(&mut self) {
        self.engine.send(EngineCommand::SaveSession);
    }

    /// One of the Export buttons. The engine reports the result as an alert.
    pub fn export(&mut self, format: ExportFormat, now: Instant) {
        if self.session.as_ref().is_none_or(|s| s.takes.is_empty())
            && format != ExportFormat::MarkersCsv
        {
            return self.warn("Nothing to export yet: the session has no takes.", now);
        }
        self.engine.send(EngineCommand::Export {
            request: ExportRequest {
                format,
                path: None,
                range: None,
            },
        });
    }

    // -------------------------------------------------------------------- setup

    /// [Refresh] in the device card.
    pub fn refresh_devices(&mut self) {
        self.devices_refresh_pending = true;
        self.engine.send(EngineCommand::RefreshDevices);
    }

    /// [Open device] with the chosen rate and buffer. Every channel the device offers is
    /// opened: tracks pick their inputs from it.
    pub fn open_device(
        &mut self,
        info: &DeviceInfo,
        rate: SampleRate,
        buffer: Option<u32>,
        now: Instant,
    ) {
        if self.is_recording() {
            return self.warn("Stop recording before changing the audio device.", now);
        }
        self.engine.send(EngineCommand::OpenDevice {
            config: DeviceConfig {
                device: info.id.clone(),
                sample_rate: rate,
                inputs: info.max_inputs,
                outputs: info.max_outputs,
                buffer_frames: buffer,
            },
        });
    }

    /// [Close device].
    pub fn close_device(&mut self, now: Instant) {
        if self.is_recording() {
            return self.warn("Stop recording before closing the audio device.", now);
        }
        self.engine.send(EngineCommand::CloseDevice);
    }

    /// The - / + buttons of the pre-record stepper.
    pub fn step_pre_record(&mut self, up: bool) {
        let secs = if up {
            (self.pre_record_target + PRE_RECORD_STEP_SECS).min(PRE_RECORD_MAX_SECS)
        } else {
            self.pre_record_target.saturating_sub(PRE_RECORD_STEP_SECS)
        };
        if secs != self.pre_record_target {
            self.pre_record_target = secs;
            self.engine.send(EngineCommand::SetPreRecordSecs { secs });
        }
    }

    /// Timeline mode buttons. With takes that are not where `mode` would put them, the
    /// operator is asked first whether they should move ([`Dialog::MoveTakes`]); that also
    /// holds for a tap on the mode that is already chosen, so "Only new takes" can be
    /// reconsidered later. The mirror session changes when the engine echoes the edit; the
    /// toast confirms it then.
    pub fn set_timeline_mode(&mut self, mode: TimelineMode, now: Instant) {
        if self.is_recording() {
            return self.warn(
                "The timeline mode cannot change while recording. Stop the take first.",
                now,
            );
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if !session.take_layout(mode).starts.is_empty() {
            self.dialog = Some(Dialog::MoveTakes { mode });
        } else if session.timeline_mode != mode {
            self.timeline_toast_pending = Some(TimelineToast::Mode { kept: 0 });
            self.edit(SessionEvent::TimelineModeChanged {
                timeline_mode: mode,
            });
        }
    }

    /// Setup, under the timeline mode: says when existing takes are not where the chosen
    /// mode puts takes, and how to move them.
    pub fn takes_out_of_place_hint(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        let mode = session.timeline_mode;
        let count = session.take_layout(mode).starts.len();
        (count > 0 && !self.is_recording()).then(|| crate::format::takes_out_of_place(mode, count))
    }

    /// The question of [`Dialog::MoveTakes`] in the operator's words.
    pub fn move_takes_dialog_body(&self) -> String {
        let (Some(Dialog::MoveTakes { mode }), Some(session)) = (&self.dialog, &self.session)
        else {
            return String::new();
        };
        let layout = session.take_layout(*mode);
        crate::format::move_takes_question(*mode, session.takes.len(), layout.collisions.len())
    }

    /// One of the two buttons of [`Dialog::MoveTakes`]: [Move existing takes] or
    /// [Only new takes].
    pub fn choose_move_takes(&mut self, move_existing: bool, now: Instant) {
        let Some(Dialog::MoveTakes { mode }) = self.dialog.take() else {
            return;
        };
        if self.is_recording() {
            return self.warn(
                "The timeline cannot change while recording. Stop the take first.",
                now,
            );
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let mode_changes = session.timeline_mode != mode;
        let layout = session.take_layout(mode);
        let kept = layout.starts.len();
        if mode_changes {
            self.edit(SessionEvent::TimelineModeChanged {
                timeline_mode: mode,
            });
        }
        if move_existing && !layout.starts.is_empty() {
            self.timeline_toast_pending = Some(TimelineToast::Moved {
                mode,
                moved: layout.starts.len(),
                collisions: layout.collisions.len(),
            });
            self.edit(SessionEvent::TakesMoved {
                starts: layout.starts,
            });
        } else if mode_changes {
            self.timeline_toast_pending = Some(TimelineToast::Mode { kept });
        }
    }

    /// Whether the session has the console link switched on.
    pub fn console_enabled(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.console.is_some())
    }

    /// Change the console settings. While the link is on the change is sent at once;
    /// while it is off only the draft changes.
    pub fn change_console(&mut self, change: impl FnOnce(&mut ConsoleConfig)) {
        let mut config = self.console_draft.clone();
        change(&mut config);
        if config == self.console_draft {
            return;
        }
        self.console_draft = config.clone();
        if self.console_enabled() {
            self.edit(SessionEvent::ConsoleConfigChanged {
                console: Some(config),
            });
        }
    }

    /// One of the three sync toggles.
    pub fn toggle_console_option(&mut self, option: ConsoleOption) {
        self.change_console(|c| match option {
            ConsoleOption::SyncNames => c.sync_names = !c.sync_names,
            ConsoleOption::SyncColors => c.sync_colors = !c.sync_colors,
            ConsoleOption::SceneMarkers => c.scene_markers = !c.scene_markers,
        });
    }

    /// Protocol buttons; the port follows the protocol's default.
    pub fn set_console_protocol(&mut self, protocol: &str) {
        if let Some((id, _, port)) = CONSOLE_PROTOCOLS.iter().find(|p| p.0 == protocol) {
            self.change_console(|c| {
                c.protocol = id.to_string();
                c.port = *port;
            });
        }
    }

    /// [Connect] / [Disconnect].
    pub fn set_console_connected(&mut self, connect: bool, now: Instant) {
        if self.session.is_none() {
            return self.warn(
                "Open a session first: the console link is saved with it.",
                now,
            );
        }
        if connect {
            if self.console_draft.host.trim().is_empty() {
                self.dialog = Some(Dialog::ConsoleHost);
                return;
            }
            let console = Some(self.console_draft.clone());
            self.edit(SessionEvent::ConsoleConfigChanged { console });
        } else if self.console_enabled() {
            self.edit(SessionEvent::ConsoleConfigChanged { console: None });
        }
    }

    /// [Find console]: search the local networks (a few seconds, in the engine).
    pub fn find_consoles(&mut self) {
        self.console_search = Some(ConsoleSearch {
            reason: ConsoleSearchReason::Requested,
            searching: true,
            ..ConsoleSearch::default()
        });
        self.engine
            .send(EngineCommand::FindConsoles { quiet: false });
    }

    /// [Cancel] while searching.
    pub fn cancel_console_search(&mut self) {
        if self.console_search.take().is_some_and(|s| s.searching) {
            self.engine.send(EngineCommand::CancelConsoleSearch);
        }
    }

    /// [Close] under the results.
    pub fn close_console_search(&mut self) {
        self.cancel_console_search();
    }

    /// A tap on a found console: use its address and connect.
    pub fn choose_found_console(&mut self, index: usize, now: Instant) {
        let Some(found) = self
            .console_search
            .as_ref()
            .and_then(|s| s.found.get(index))
            .cloned()
        else {
            return;
        };
        let was_searching = self.console_search.as_ref().is_some_and(|s| s.searching);
        let config = {
            let mut c = self.console_draft.clone();
            c.host = found.host.clone();
            c.port = found.port;
            c.identity = Some(ConsoleIdentity {
                product: found.product.clone(),
                device_name: found.device_name.clone(),
            });
            c
        };
        if self.session.is_none() {
            // Keep the address for later; the link is saved with a session.
            self.console_draft = config;
            return self.warn(
                "Console address filled in. Open or create a session, then tap Connect: \
                 the console link is saved with the session.",
                now,
            );
        }
        if was_searching {
            self.engine.send(EngineCommand::CancelConsoleSearch);
        }
        self.console_search = None;
        self.console_draft = config.clone();
        self.edit(SessionEvent::ConsoleConfigChanged {
            console: Some(config),
        });
        self.info(
            &format!("Connecting to the {} at {}", found.model, found.host),
            now,
        );
    }

    /// [Run pre-flight].
    pub fn run_preflight(&mut self) {
        self.engine.send(EngineCommand::RunPreflight);
    }
}

/// Next value of the New session track stepper: multiples of the step, at least 2.
pub fn step_track_count(current: u16, up: bool) -> u16 {
    let step = NEW_SESSION_TRACK_STEP;
    let next = if up {
        (current / step + 1) * step
    } else if current > step {
        (current - 1) / step * step
    } else {
        2
    };
    next.clamp(2, NEW_SESSION_MAX_TRACKS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_capped() {
        assert_eq!(clean_name("  Kick   In \n"), Some("Kick In".to_string()));
        assert_eq!(clean_name(" \t "), None);
        assert_eq!(
            clean_name(&"x".repeat(200)).map(|n| n.len()),
            Some(NAME_MAX_CHARS)
        );
    }

    #[test]
    fn folder_names_are_portable() {
        assert_eq!(folder_name("Club Night 2026/11"), "Club Night 2026-11");
        assert_eq!(folder_name("a:b*c?"), "a-b-c-");
        assert_eq!(folder_name(" .. "), "Session");
    }

    #[test]
    fn hosts_parse_with_optional_port() {
        assert_eq!(
            parse_host(" 192.168.1.50 ", 49280),
            Some(("192.168.1.50".into(), 49280))
        );
        assert_eq!(
            parse_host("dm5.local:50000", 49280),
            Some(("dm5.local".into(), 50000))
        );
        assert_eq!(parse_host("dm5:0", 1), None);
        assert_eq!(parse_host("dm5:abc", 1), None);
        assert_eq!(parse_host("two words", 1), None);
        assert_eq!(parse_host("", 1), None);
    }

    #[test]
    fn track_stepper_moves_in_eights() {
        assert_eq!(step_track_count(48, true), 56);
        assert_eq!(step_track_count(48, false), 40);
        assert_eq!(step_track_count(50, true), 56);
        assert_eq!(step_track_count(50, false), 48);
        assert_eq!(step_track_count(8, false), 2);
        assert_eq!(step_track_count(2, true), 8);
        assert_eq!(step_track_count(128, true), 128);
    }
}
