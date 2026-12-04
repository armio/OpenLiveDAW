//! The mixing-console link as seen from the control thread.
//!
//! The link runs on its own thread (see `oldaw-console`); here its events are polled
//! once per tick and turned into session edits. Nothing on this path can block or
//! fail a recording: a console that is unreachable only changes the reported state,
//! and an edit the journal refuses is logged and dropped.

use super::Service;
use oldaw_console::{
    ChannelMeta, ConsoleEvent, ConsoleLink, Discovery, DiscoveryEvent, FoundConsole, session_events,
};
use oldaw_core::SessionEvent;
use oldaw_core::engine_api::{
    AlertKind, ConsoleSearch, ConsoleSearchReason, ConsoleState, DiscoveredConsole, EngineEvent,
    Severity,
};
use oldaw_core::session::{ConsoleConfig, ConsoleIdentity, ConsoleSource};
use std::collections::HashMap;
use std::time::Instant;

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
    /// Since when the console has not been connected (`None` while connected).
    down_since: Option<Instant>,
    /// Last search for this console at another address.
    last_search: Option<Instant>,
    /// Several consoles matching the saved one were reported during this outage.
    ambiguity_reported: bool,
}

/// A console search running on its own threads.
pub(super) struct Search {
    discovery: Discovery,
    state: ConsoleSearch,
    /// Also looking for the saved console at a new address.
    reconnect: bool,
}

fn discovered(c: &FoundConsole, saved: Option<&ConsoleIdentity>) -> DiscoveredConsole {
    DiscoveredConsole {
        host: c.address.to_string(),
        port: c.port,
        product: c.product.clone(),
        model: c.model_name(),
        firmware: c.version.clone(),
        device_name: c.device_name.clone(),
        interface: c.interface.clone(),
        matches_saved: saved.is_some_and(|id| id.matches(&c.product, c.device_name.as_deref())),
    }
}

/// `"DM5 Compact"` for a saved identity.
fn identity_model(id: &ConsoleIdentity) -> String {
    let p = oldaw_console::profile::profile_for_product(&id.product);
    if p.documented {
        p.name.to_string()
    } else {
        id.product.clone()
    }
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
                    down_since: Some(Instant::now()),
                    last_search: None,
                    ambiguity_reported: false,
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
                break;
            };
            self.on_console_event(event);
        }
        self.search_tick();
        self.maybe_search_for_moved_console();
    }

    /// The saved console's identity, if the session has one.
    fn saved_identity(&self) -> Option<ConsoleIdentity> {
        self.store
            .as_ref()
            .and_then(|s| s.session().console.as_ref())
            .and_then(|c| c.identity.clone())
    }

    fn start_search(&mut self, reason: ConsoleSearchReason, reconnect: bool) -> bool {
        // A new search replaces a running one (dropping it cancels it).
        let carried = self.console_search.take().is_some_and(|s| s.reconnect);
        match Discovery::start(self.config.console_search.discovery.clone()) {
            Ok(discovery) => {
                let state = ConsoleSearch {
                    reason,
                    searching: true,
                    ..ConsoleSearch::default()
                };
                if reason != ConsoleSearchReason::Reconnect {
                    self.emit(EngineEvent::ConsoleSearch {
                        search: state.clone(),
                    });
                }
                self.console_search = Some(Search {
                    discovery,
                    state,
                    reconnect: reconnect || carried,
                });
                true
            }
            Err(e) => {
                log::warn!("console search could not start: {e}");
                if reason != ConsoleSearchReason::Reconnect {
                    self.emit(EngineEvent::ConsoleSearch {
                        search: ConsoleSearch {
                            reason,
                            ..ConsoleSearch::default()
                        },
                    });
                }
                false
            }
        }
    }

    /// [Find console] (or the front end's own quiet look).
    pub(super) fn find_consoles(&mut self, quiet: bool) {
        let reason = if quiet {
            ConsoleSearchReason::Quiet
        } else {
            ConsoleSearchReason::Requested
        };
        self.start_search(reason, false);
    }

    pub(super) fn cancel_console_search(&mut self) {
        let Some(mut search) = self.console_search.take() else {
            return;
        };
        search.discovery.cancel();
        search.state.searching = false;
        search.state.cancelled = true;
        if search.state.reason != ConsoleSearchReason::Reconnect {
            self.emit(EngineEvent::ConsoleSearch {
                search: search.state,
            });
        }
    }

    /// Collect what the running search found.
    fn search_tick(&mut self) {
        let saved = self.saved_identity();
        let Some(search) = self.console_search.as_mut() else {
            return;
        };
        let mut changed = false;
        let mut finished = false;
        while let Some(event) = search.discovery.try_recv() {
            match event {
                DiscoveryEvent::Scope { networks } => {
                    search.state.networks = networks;
                    changed = true;
                }
                DiscoveryEvent::Found(c) => {
                    let d = discovered(&c, saved.as_ref());
                    if !search
                        .state
                        .found
                        .iter()
                        .any(|f| f.host == d.host && f.port == d.port)
                    {
                        search.state.found.push(d);
                        changed = true;
                    }
                }
                DiscoveryEvent::Finished { cancelled, .. } => {
                    search.state.searching = false;
                    search.state.cancelled = cancelled;
                    changed = true;
                    finished = true;
                    break;
                }
            }
        }
        if changed && search.state.reason != ConsoleSearchReason::Reconnect {
            let state = search.state.clone();
            self.emit(EngineEvent::ConsoleSearch { search: state });
        }
        if finished
            && let Some(search) = self.console_search.take()
            && search.reconnect
        {
            self.after_reconnect_search(search.state);
        }
    }

    /// The saved console has not answered for a while: look for it at another address.
    fn maybe_search_for_moved_console(&mut self) {
        let (after, every) = (
            self.config.console_search.reconnect_after,
            self.config.console_search.research_every,
        );
        let Some(active) = self.console.as_mut() else {
            return;
        };
        if active.config.identity.is_none() {
            return;
        }
        let Some(since) = active.down_since else {
            return;
        };
        if since.elapsed() < after || active.last_search.is_some_and(|t| t.elapsed() < every) {
            return;
        }
        active.last_search = Some(Instant::now());
        let endpoint = format!("{}:{}", active.config.host.trim(), active.config.port);
        if let Some(search) = self.console_search.as_mut() {
            search.reconnect = true; // a search is already running: use its results
            return;
        }
        log::info!("console at {endpoint} not answering; looking for it on the network");
        self.start_search(ConsoleSearchReason::Reconnect, true);
    }

    /// Switch to the saved console's new address when exactly one console with its
    /// identity answered; ask the operator when several did.
    fn after_reconnect_search(&mut self, search: ConsoleSearch) {
        let Some(active) = self.console.as_ref() else {
            return;
        };
        if active.state == ConsoleState::Connected {
            return; // it came back by itself
        }
        let Some(config) = self
            .store
            .as_ref()
            .and_then(|s| s.session().console.clone())
        else {
            return;
        };
        let Some(identity) = config.identity.clone() else {
            return;
        };
        let at_saved =
            |f: &DiscoveredConsole| f.host == config.host.trim() && f.port == config.port;
        let matches: Vec<DiscoveredConsole> = search
            .found
            .iter()
            .filter(|f| identity.matches(&f.product, f.device_name.as_deref()))
            .cloned()
            .collect();
        let model = identity_model(&identity);
        let old = config.host.trim().to_string();
        if matches.iter().any(at_saved) {
            return; // answering at the saved address: the link reconnects on its own
        }
        match matches.as_slice() {
            [] => {
                let others = search.found.len();
                log::info!(
                    "console search: the {model} was not found ({others} other console(s) answered)"
                );
            }
            [found] => {
                let new = if found.port == oldaw_console::RCP_PORT {
                    found.host.clone()
                } else {
                    format!("{}:{}", found.host, found.port)
                };
                let mut moved = config.clone();
                moved.host = found.host.clone();
                moved.port = found.port;
                let event = SessionEvent::ConsoleConfigChanged {
                    console: Some(moved),
                };
                match self.commit(event.clone()) {
                    Ok(_) => {
                        self.console_after_edit(&event);
                        self.alert(
                            Severity::Info,
                            AlertKind::ConsoleRestored,
                            format!(
                                "The {model} stopped answering at {old} and was found at {new}. \
                                 The console link now uses {new}."
                            ),
                        );
                    }
                    Err(e) => log::warn!("console address not updated: {e}"),
                }
            }
            several => {
                let first_report = self
                    .console
                    .as_mut()
                    .is_some_and(|a| !std::mem::replace(&mut a.ambiguity_reported, true));
                if !first_report {
                    return;
                }
                self.emit(EngineEvent::ConsoleSearch {
                    search: ConsoleSearch {
                        found: several.to_vec(),
                        ..search
                    },
                });
                self.alert(
                    Severity::Warning,
                    AlertKind::ConsoleLost,
                    format!(
                        "The {model} stopped answering at {old}, and {} consoles of that model \
                         answer at other addresses. Open SETUP > Console and tap the one to use.",
                        several.len()
                    ),
                );
            }
        }
    }

    /// Save who the console is, so it can be found again if its address changes.
    fn remember_console_identity(&mut self, identity: ConsoleIdentity) {
        let Some(mut config) = self
            .store
            .as_ref()
            .and_then(|s| s.session().console.clone())
        else {
            return;
        };
        // Only for the link that reported it (the settings may have moved on).
        if !self
            .console
            .as_ref()
            .is_some_and(|a| same_endpoint(&a.config, &config))
            || config.identity.as_ref() == Some(&identity)
        {
            return;
        }
        config.identity = Some(identity);
        let event = SessionEvent::ConsoleConfigChanged {
            console: Some(config.clone()),
        };
        match self.commit(event) {
            Ok(_) => {
                if let Some(active) = self.console.as_mut() {
                    active.config = config;
                }
            }
            Err(e) => log::warn!("console identity not saved: {e}"),
        }
    }

    fn on_console_event(&mut self, event: ConsoleEvent) {
        match &event {
            ConsoleEvent::State { state, description } => {
                let previous = self.console.as_mut().map(|c| {
                    if *state == ConsoleState::Connected {
                        c.down_since = None;
                        c.last_search = None;
                        c.ambiguity_reported = false;
                    } else if c.down_since.is_none() {
                        c.down_since = Some(Instant::now());
                    }
                    std::mem::replace(&mut c.state, *state)
                });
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
            ConsoleEvent::Identity {
                model,
                firmware,
                product,
                device_name,
            } => {
                log::info!(
                    "console identified as {model} ({product:?}, name {device_name:?}, \
                     firmware {firmware:?})"
                );
                if !product.trim().is_empty() {
                    self.remember_console_identity(ConsoleIdentity {
                        product: product.trim().to_string(),
                        device_name: device_name.clone(),
                    });
                }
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
