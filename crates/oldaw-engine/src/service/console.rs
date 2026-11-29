//! The mixing-console link as seen from the control thread.
//!
//! The link runs on its own thread (see `oldaw-console`); here its events are polled
//! once per tick and turned into session edits. Nothing on this path can block or
//! fail a recording: a console that is unreachable only changes the reported state,
//! and an edit the journal refuses is logged and dropped.

use super::Service;
use oldaw_console::{ChannelMeta, ConsoleEvent, ConsoleLink, session_events};
use oldaw_core::SessionEvent;
use oldaw_core::engine_api::{AlertKind, ConsoleState, EngineEvent, Severity};
use oldaw_core::session::{ConsoleConfig, ConsoleSource};
use std::collections::HashMap;

/// Most console events handled per tick, so a burst cannot starve the control thread.
const EVENTS_PER_TICK: usize = 256;

/// A running link plus what it has told us so far.
pub(super) struct ActiveConsole {
    link: ConsoleLink,
    /// The configuration the link was started with (protocol, host, port matter).
    config: ConsoleConfig,
    state: ConsoleState,
    /// Last known name/colour of every channel, re-applied when tracks or settings change.
    channels: HashMap<ConsoleSource, ChannelMeta>,
}

fn same_endpoint(a: &ConsoleConfig, b: &ConsoleConfig) -> bool {
    a.protocol == b.protocol && a.host.trim() == b.host.trim() && a.port == b.port
}

impl Service {
    fn set_console_state(&mut self, state: ConsoleState, description: String) {
        log::info!("console link {state:?}: {description}");
        self.shared.set_console(state);
        self.emit(EngineEvent::ConsoleChanged { state, description });
    }

    /// Start, restart or stop the link to match the open session's configuration.
    pub(super) fn sync_console_link(&mut self) {
        let wanted = self
            .store
            .as_ref()
            .and_then(|s| s.session().console.clone());
        let host_set = wanted.as_ref().is_some_and(|c| !c.host.trim().is_empty());
        if let (Some(active), Some(cfg)) = (&mut self.console, &wanted)
            && host_set
            && same_endpoint(&active.config, cfg)
        {
            // Only the sync options changed: keep the connection, apply what is known.
            active.config = cfg.clone();
            self.reapply_console();
            return;
        }
        let had = self.console.take().is_some();
        let Some(cfg) = wanted.filter(|_| host_set) else {
            let description = match self.store.as_ref().map(|s| s.session().console.is_some()) {
                Some(true) => "No console address set.",
                _ => "Console link off.",
            };
            if had || self.shared.console() != ConsoleState::Disabled {
                self.set_console_state(ConsoleState::Disabled, description.into());
            }
            return;
        };
        match ConsoleLink::start(&cfg) {
            Ok(link) => {
                self.console = Some(ActiveConsole {
                    link,
                    config: cfg,
                    state: ConsoleState::Connecting,
                    channels: HashMap::new(),
                });
                self.shared.set_console(ConsoleState::Connecting);
            }
            Err(e) => {
                self.set_console_state(ConsoleState::Disabled, format!("Console link off: {e}."))
            }
        }
    }

    pub(super) fn stop_console_link(&mut self) {
        if self.console.take().is_some() {
            self.set_console_state(ConsoleState::Disabled, "Console link off.".into());
        }
    }

    /// Handle what the link reported since the last tick.
    pub(super) fn console_tick(&mut self) {
        for _ in 0..EVENTS_PER_TICK {
            let Some(event) = self.console.as_ref().and_then(|c| c.link.try_recv()) else {
                return;
            };
            self.on_console_event(event);
        }
    }

    fn on_console_event(&mut self, event: ConsoleEvent) {
        match &event {
            ConsoleEvent::State { state, description } => {
                let previous = self
                    .console
                    .as_mut()
                    .map(|c| std::mem::replace(&mut c.state, *state));
                self.set_console_state(*state, description.clone());
                match (previous, state) {
                    (Some(ConsoleState::Connected), ConsoleState::Lost) => self.alert(
                        Severity::Warning,
                        AlertKind::ConsoleLost,
                        format!(
                            "{description}. Recording is not affected; track names and colors \
                             update again when the console is back."
                        ),
                    ),
                    (Some(ConsoleState::Lost), ConsoleState::Connected) => self.alert(
                        Severity::Info,
                        AlertKind::ConsoleRestored,
                        format!("Console link restored: {description}."),
                    ),
                    _ => {}
                }
                return;
            }
            ConsoleEvent::Channel(meta) => {
                if let Some(c) = self.console.as_mut() {
                    c.channels.insert(meta.source, meta.clone());
                }
            }
            ConsoleEvent::Identity { model, firmware } => {
                log::info!("console identified as {model} (firmware {firmware:?})");
                return;
            }
            ConsoleEvent::Scene { .. } => {}
        }
        let Some(store) = &self.store else { return };
        let edits = session_events(store.session(), &event);
        for e in edits.events {
            self.commit_console(e);
        }
        // Scene markers only while recording, at the record head.
        if let Some(marker) = edits.scene_marker
            && self.rec.is_some()
            && let Some(store) = &self.store
        {
            let position = self.current_position();
            let e = store
                .session()
                .marker_added_event(position, Some(marker.name), marker.kind);
            self.commit_console(e);
        }
    }

    /// Commit an edit that came from the console. A refusal is logged, never escalated:
    /// the console must not be able to disturb a recording.
    fn commit_console(&mut self, event: SessionEvent) {
        if let Err(e) = self.commit(event) {
            log::warn!("console edit not applied: {e}");
        }
    }

    /// Apply every known console name/colour again (after the sync options, the track
    /// list or a track's lock changed).
    pub(super) fn reapply_console(&mut self) {
        let (Some(console), Some(_)) = (&self.console, &self.store) else {
            return;
        };
        let metas: Vec<ChannelMeta> = console.channels.values().cloned().collect();
        for meta in metas {
            let Some(store) = &self.store else { return };
            let edits = session_events(store.session(), &ConsoleEvent::Channel(meta));
            for e in edits.events {
                self.commit_console(e);
            }
        }
    }

    /// After a front-end edit: does it make console values apply again?
    pub(super) fn console_after_edit(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::ConsoleConfigChanged { .. } => self.sync_console_link(),
            SessionEvent::TracksAdded { .. }
            | SessionEvent::TrackSourceChanged { .. }
            | SessionEvent::TrackRenamed { locked: false, .. }
            | SessionEvent::TrackColorChanged { locked: false, .. } => self.reapply_console(),
            _ => {}
        }
    }
}
