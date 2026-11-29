//! The console link inside the engine, against the mock RCP console on localhost.

mod common;

use common::{Rig, config};
use oldaw_console::mock::{MockConfig, MockConsole, refused_port};
use oldaw_console::profile::color_for;
use oldaw_core::engine_api::{AlertKind, ConsoleState, EngineCommand, EngineEvent};
use oldaw_core::session::{ConsoleChannelKind as K, ConsoleConfig, MarkerKind, TakeStatus};
use oldaw_core::{Session, SessionEvent};

fn console_config(port: u16) -> ConsoleConfig {
    ConsoleConfig {
        protocol: "yamaha-rcp".into(),
        host: "127.0.0.1".into(),
        port,
        sync_names: true,
        sync_colors: true,
        scene_markers: true,
        first_channel: 0,
    }
}

fn set_console(rig: &mut Rig, console: Option<ConsoleConfig>) {
    rig.send(EngineCommand::Edit {
        event: SessionEvent::ConsoleConfigChanged { console },
    });
}

fn wait_console(rig: &mut Rig, state: ConsoleState) -> String {
    rig.wait_event(&format!("console {state:?}"), |e| match e {
        EngineEvent::ConsoleChanged { state: s, description } if *s == state => {
            Some(description.clone())
        }
        _ => None,
    })
}

fn wait_track_name(rig: &mut Rig, index: usize, name: &str) {
    rig.wait_status(&format!("track {index} named {name}"), |_| true);
    let deadline = std::time::Instant::now() + common::PATIENCE;
    while rig.mirror().tracks[index].name != name {
        assert!(
            std::time::Instant::now() < deadline,
            "track {index} is {:?}",
            rig.mirror().tracks[index].name
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn scene_markers(s: &Session) -> Vec<(String, u64)> {
    s.markers
        .iter()
        .filter(|m| matches!(m.kind, MarkerKind::Scene { .. }))
        .map(|m| (m.name.clone(), m.position))
        .collect()
}

#[test]
fn names_and_colours_follow_the_console() {
    let mock = MockConsole::start(MockConfig::demo()).unwrap();
    let mut rig = Rig::new(config(0));
    rig.new_session("Show", 4, oldaw_core::SampleRate::SR_48000);
    // Track 2 was renamed by hand earlier: protected.
    let t2 = rig.mirror().tracks[2].id;
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackRenamed {
            id: t2,
            name: "My snare".into(),
            locked: true,
        },
    });
    set_console(&mut rig, Some(console_config(mock.port())));
    let description = wait_console(&mut rig, ConsoleState::Connected);
    assert!(description.contains("DM5 Compact"), "{description}");
    assert!(description.contains("V2.00"), "{description}");
    assert_eq!(rig.status().console, ConsoleState::Connected);
    wait_track_name(&mut rig, 0, "Kick In");
    let s = rig.mirror();
    assert_eq!(s.tracks[1].name, "Kick Out");
    assert_eq!(s.tracks[0].color, color_for("Red").unwrap().rgb);
    assert!(!s.tracks[0].name_locked && !s.tracks[0].color_locked);
    assert_eq!(s.tracks[2].name, "My snare");
    assert!(s.tracks[2].name_locked);
    assert_eq!(s.tracks[3].name, "Snare Bot");

    // A rename on the console arrives as a delta.
    mock.rename(K::Input, 3, "Snare Btm");
    wait_track_name(&mut rig, 3, "Snare Btm");

    // "Follow console": clearing the lock brings the console name back.
    let current = rig.mirror().tracks[2].name.clone();
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackRenamed {
            id: t2,
            name: current,
            locked: false,
        },
    });
    wait_track_name(&mut rig, 2, "Snare Top");

    // Turning the link off.
    set_console(&mut rig, None);
    wait_console(&mut rig, ConsoleState::Disabled);
    assert_eq!(rig.status().console, ConsoleState::Disabled);
    rig.assert_alerts_are_helpful();
}

#[test]
fn scene_recall_while_recording_drops_a_marker_at_the_record_head() {
    let mock = MockConsole::start(MockConfig::demo()).unwrap();
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    set_console(&mut rig, Some(console_config(mock.port())));
    wait_console(&mut rig, ConsoleState::Connected);

    // Not recording: no marker.
    mock.recall_scene("2.00", "Opener");
    rig.sync();
    std::thread::sleep(std::time::Duration::from_millis(200));
    rig.sync();
    assert!(scene_markers(rig.mirror()).is_empty());

    rig.record_frames(4_800);
    let before = rig.status().position;
    mock.recall_scene("12.00", "Encore");
    let marker = rig.wait_event("scene marker", |e| match e {
        EngineEvent::Session {
            event: SessionEvent::MarkerAdded { marker },
            ..
        } => Some(marker.clone()),
        _ => None,
    });
    let after = rig.status().position;
    rig.stop();
    assert_eq!(marker.name, "Scene 12 Encore");
    assert_eq!(
        marker.kind,
        MarkerKind::Scene {
            number: "12.00".into()
        }
    );
    assert!(marker.position >= before && marker.position <= after);
    assert_eq!(scene_markers(rig.mirror()).len(), 1);
}

#[test]
fn an_unreachable_console_never_affects_recording() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    set_console(&mut rig, Some(console_config(refused_port())));
    let description = wait_console(&mut rig, ConsoleState::Connecting);
    assert!(description.contains("127.0.0.1"), "{description}");
    rig.record_frames(48_000);
    rig.stop();
    let s = rig.mirror();
    assert_eq!(s.takes.len(), 1);
    assert_eq!(s.takes[0].status, TakeStatus::Complete);
    assert_ne!(rig.status().console, ConsoleState::Connected);
}

#[test]
fn a_lost_console_is_reported_and_comes_back() {
    let mock = MockConsole::start(MockConfig::demo()).unwrap();
    let mut rig = Rig::new(config(0));
    rig.new_session("Show", 2, oldaw_core::SampleRate::SR_48000);
    set_console(&mut rig, Some(console_config(mock.port())));
    wait_console(&mut rig, ConsoleState::Connected);
    mock.drop_connections();
    let alert = rig.wait_alert(AlertKind::ConsoleLost);
    assert!(alert.message.contains("Recording is not affected"), "{alert:?}");
    rig.wait_alert(AlertKind::ConsoleRestored);
    assert_eq!(rig.status().console, ConsoleState::Connected);
    rig.assert_alerts_are_helpful();
}
