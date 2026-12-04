//! Mixing-console metadata link for OpenLiveDAW.
//!
//! A [`ConsoleLink`] connects to a Yamaha console over the Remote Control Protocol
//! (RCP, TCP port 49280), reads every channel's name and colour and the current scene,
//! then follows the console's change notifications. It runs on its own thread with
//! std networking only; the engine polls its events without blocking and turns them
//! into session edits with [`session_events`].
//!
//! OSC is not implemented: the DM-series OSC specification (V2.0.0) only documents
//! commands that *set* parameters, with no way to read names or be told about
//! changes, so it cannot keep track names in sync.
//!
//! [`mock`] is an RCP console simulator on a local port for tests and demos.

use oldaw_core::engine_api::ConsoleState;
use oldaw_core::session::{ConsoleSource, MarkerKind};
use oldaw_core::{Rgb, Session, SessionEvent};

pub mod discover;
mod link;
pub mod mock;
pub mod profile;
pub mod rcp;

pub use discover::{DiscoverOptions, Discovery, DiscoveryEvent, FoundConsole, discover};
pub use link::{ConsoleLink, LinkOptions, LinkStats};
pub use profile::{ConsoleColor, ModelProfile};

/// `ConsoleConfig::protocol` value for Yamaha RCP.
pub const PROTOCOL_RCP: &str = "yamaha-rcp";
/// The TCP port Yamaha consoles accept RCP connections on.
pub const RCP_PORT: u16 = 49280;
/// Longest track name produced from a console name.
pub const NAME_MAX_CHARS: usize = 64;

/// Errors starting a link. Network failures are not errors: they are reported as
/// [`ConsoleEvent::State`] while the link keeps retrying.
#[derive(Debug, thiserror::Error)]
pub enum ConsoleError {
    #[error("console protocol \"{0}\" is not supported (only \"yamaha-rcp\")")]
    UnsupportedProtocol(String),
    #[error("no console address set")]
    NoHost,
    #[error("could not start the console link thread: {0}")]
    Thread(std::io::Error),
}

/// Name and colour of one console channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelMeta {
    pub source: ConsoleSource,
    /// `None` when the console did not report a name.
    pub name: Option<String>,
    /// Track colour for the console colour; `None` when unknown.
    pub color: Option<Rgb>,
    /// The console's colour name (`"SkyBlue"`, `"Off"`), or the raw value when the
    /// colour is not in the table.
    pub color_name: Option<String>,
}

/// Something the link learned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsoleEvent {
    /// Connection state changed. `description` is a sentence for the operator.
    State {
        state: ConsoleState,
        description: String,
    },
    /// The console identified itself.
    Identity {
        /// Model for people (`"DM5 Compact"`).
        model: String,
        firmware: Option<String>,
        /// `devinfo productname` as reported (`"DM5C"`); empty when unknown.
        product: String,
        /// `devinfo devicename`, when the console reports one.
        device_name: Option<String>,
    },
    /// A channel's name or colour: every channel once after each (re)connect, then
    /// only channels that changed.
    Channel(ChannelMeta),
    /// The current scene. `recalled` is true when the console just recalled it and
    /// false when it is only being reported (after a connect).
    Scene {
        number: String,
        title: String,
        recalled: bool,
    },
}

/// A marker the engine should add for a scene recall, at the position it chooses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneMarker {
    /// Marker name, e.g. `"Scene 12 Encore"`.
    pub name: String,
    pub kind: MarkerKind,
}

/// What to do with the session for one console event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConsoleEdits {
    /// Events to commit, in order.
    pub events: Vec<SessionEvent>,
    /// Set for a scene recall when the session wants scene markers. The caller adds it
    /// only while recording, at the record head.
    pub scene_marker: Option<SceneMarker>,
}

/// Clean a console name for use as a track name: trimmed, at most
/// [`NAME_MAX_CHARS`] characters; `None` when nothing is left.
pub fn track_name_from_console(name: &str) -> Option<String> {
    let t = name.trim();
    if t.is_empty() {
        return None;
    }
    Some(t.chars().take(NAME_MAX_CHARS).collect())
}

/// Marker name for a scene: `"Scene 12 Encore"` (`"Scene 12"` without a title).
pub fn scene_marker_name(number: &str, title: &str) -> String {
    let n = rcp::display_scene_number(number.trim());
    let t = title.trim();
    if t.is_empty() {
        format!("Scene {n}")
    } else {
        format!("Scene {n} {t}")
    }
}

/// Map a console event onto session edits.
///
/// Channel events rename / recolour every track whose `source` is that channel,
/// unless the session's console settings turn that sync off, the track's name or
/// colour is locked (set by hand), or nothing would change. Edits carry
/// `locked: false`. A recalled scene yields a [`SceneMarker`] when `scene_markers` is
/// on. Without a console configuration nothing is returned.
pub fn session_events(session: &Session, event: &ConsoleEvent) -> ConsoleEdits {
    let mut out = ConsoleEdits::default();
    let Some(config) = &session.console else {
        return out;
    };
    match event {
        ConsoleEvent::Channel(meta) => {
            let name = meta.name.as_deref().and_then(track_name_from_console);
            for track in &session.tracks {
                if track.source != Some(meta.source) {
                    continue;
                }
                if config.sync_names
                    && !track.name_locked
                    && let Some(name) = &name
                    && *name != track.name
                {
                    out.events.push(SessionEvent::TrackRenamed {
                        id: track.id,
                        name: name.clone(),
                        locked: false,
                    });
                }
                if config.sync_colors
                    && !track.color_locked
                    && let Some(color) = meta.color
                    && color != track.color
                {
                    out.events.push(SessionEvent::TrackColorChanged {
                        id: track.id,
                        color,
                        locked: false,
                    });
                }
            }
        }
        ConsoleEvent::Scene {
            number,
            title,
            recalled: true,
        } if config.scene_markers => {
            out.scene_marker = Some(SceneMarker {
                name: scene_marker_name(number, title),
                kind: MarkerKind::Scene {
                    number: number.clone(),
                },
            });
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_core::session::{ConsoleChannelKind, ConsoleConfig};
    use oldaw_core::{SampleFormat, SampleRate};

    fn session() -> Session {
        let mut s = Session::new("Gig", SampleRate::SR_48000, SampleFormat::Pcm24);
        let ev = s.tracks_added_event(4, 0, "Ch");
        s.apply(&ev).unwrap();
        s.console = Some(ConsoleConfig {
            protocol: PROTOCOL_RCP.into(),
            host: "169.254.145.212".into(),
            port: RCP_PORT,
            sync_names: true,
            sync_colors: true,
            scene_markers: true,
            first_channel: 0,
            identity: None,
        });
        s
    }

    fn channel(index: u16, name: &str, color: &str) -> ConsoleEvent {
        let c = profile::color_for(color);
        ConsoleEvent::Channel(ChannelMeta {
            source: ConsoleSource {
                kind: ConsoleChannelKind::Input,
                index,
            },
            name: Some(name.into()),
            color: c.map(|c| c.rgb),
            color_name: c.map(|c| c.name.into()),
        })
    }

    #[test]
    fn renames_and_recolours_unlocked_tracks() {
        let s = session();
        let edits = session_events(&s, &channel(1, " Snare Top ", "Red"));
        assert_eq!(
            edits.events,
            vec![
                SessionEvent::TrackRenamed {
                    id: s.tracks[1].id,
                    name: "Snare Top".into(),
                    locked: false
                },
                SessionEvent::TrackColorChanged {
                    id: s.tracks[1].id,
                    color: profile::color_for("Red").unwrap().rgb,
                    locked: false
                },
            ]
        );
        assert!(edits.scene_marker.is_none());
    }

    #[test]
    fn respects_locks_flags_and_unchanged_values() {
        let mut s = session();
        s.tracks[0].name_locked = true;
        s.tracks[0].color_locked = true;
        assert!(
            session_events(&s, &channel(0, "Kick", "Red"))
                .events
                .is_empty()
        );

        let mut s = session();
        s.console.as_mut().unwrap().sync_names = false;
        let e = session_events(&s, &channel(0, "Kick", "Red")).events;
        assert!(matches!(
            e.as_slice(),
            [SessionEvent::TrackColorChanged { .. }]
        ));

        let mut s = session();
        s.console.as_mut().unwrap().sync_colors = false;
        let e = session_events(&s, &channel(0, "Kick", "Red")).events;
        assert!(matches!(e.as_slice(), [SessionEvent::TrackRenamed { .. }]));

        // Unchanged values, empty names, unknown colours and unmatched channels: nothing.
        let s = session();
        let same = channel(0, &s.tracks[0].name, "Mauve");
        assert!(session_events(&s, &same).events.is_empty());
        assert!(
            session_events(&s, &channel(0, "  ", "Mauve"))
                .events
                .is_empty()
        );
        assert!(
            session_events(&s, &channel(40, "Kick", "Red"))
                .events
                .is_empty()
        );

        let mut s = session();
        s.console = None;
        assert_eq!(
            session_events(&s, &channel(0, "Kick", "Red")),
            ConsoleEdits::default()
        );
    }

    #[test]
    fn long_names_are_cut() {
        let s = session();
        let long = "x".repeat(100);
        match &session_events(&s, &channel(0, &long, "Off")).events[0] {
            SessionEvent::TrackRenamed { name, .. } => assert_eq!(name.chars().count(), 64),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn scene_recall_yields_a_marker_only_when_wanted() {
        let s = session();
        let recall = ConsoleEvent::Scene {
            number: "12.00".into(),
            title: "Encore".into(),
            recalled: true,
        };
        let m = session_events(&s, &recall).scene_marker.unwrap();
        assert_eq!(m.name, "Scene 12 Encore");
        assert_eq!(
            m.kind,
            MarkerKind::Scene {
                number: "12.00".into()
            }
        );
        let report = ConsoleEvent::Scene {
            number: "12.00".into(),
            title: "Encore".into(),
            recalled: false,
        };
        assert!(session_events(&s, &report).scene_marker.is_none());
        let mut s = session();
        s.console.as_mut().unwrap().scene_markers = false;
        assert!(session_events(&s, &recall).scene_marker.is_none());
        assert_eq!(scene_marker_name("3.50", ""), "Scene 3.50");
    }
}
