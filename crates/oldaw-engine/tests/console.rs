//! The console link inside the engine, against the mock RCP console on localhost.

mod common;

use common::{Rig, config};
use oldaw_console::DiscoverOptions;
use oldaw_console::mock::{MockConfig, MockConsole, refused_port};
use oldaw_console::profile::color_for;
use oldaw_core::engine_api::{
    AlertKind, ConsoleSearch, ConsoleSearchReason, ConsoleState, EngineCommand, EngineEvent,
};
use oldaw_core::session::{
    ConsoleChannelKind as K, ConsoleConfig, ConsoleIdentity, MarkerKind, TakeStatus,
};
use oldaw_core::{Session, SessionEvent};
use std::net::SocketAddr;
use std::time::Duration;

fn console_config(port: u16) -> ConsoleConfig {
    ConsoleConfig {
        protocol: "yamaha-rcp".into(),
        host: "127.0.0.1".into(),
        port,
        sync_names: true,
        sync_colors: true,
        scene_markers: true,
        first_channel: 0,
        identity: None,
    }
}

fn set_console(rig: &mut Rig, console: Option<ConsoleConfig>) {
    rig.send(EngineCommand::Edit {
        event: SessionEvent::ConsoleConfigChanged { console },
    });
}

fn wait_console(rig: &mut Rig, state: ConsoleState) -> String {
    rig.wait_event(&format!("console {state:?}"), |e| match e {
        EngineEvent::ConsoleChanged {
            state: s,
            description,
        } if *s == state => Some(description.clone()),
        _ => None,
    })
}

fn wait_track_name(rig: &mut Rig, index: usize, name: &str) {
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
    assert!(
        alert.message.contains("Recording is not affected"),
        "{alert:?}"
    );
    rig.wait_alert(AlertKind::ConsoleRestored);
    assert_eq!(rig.status().console, ConsoleState::Connected);
    rig.assert_alerts_are_helpful();
}

/// Engine settings whose console searches only look at the given local ports, and
/// look for a missing console after one second.
fn search_config(ports: &[u16]) -> oldaw_engine::EngineConfig {
    let mut c = config(0);
    c.console_search.discovery = DiscoverOptions::only(
        ports
            .iter()
            .map(|p| SocketAddr::from(([127, 0, 0, 1], *p)))
            .collect(),
    );
    c.console_search.reconnect_after = Duration::from_secs(1);
    c.console_search.research_every = Duration::from_secs(2);
    c
}

fn foh(product: &str, name: &str) -> MockConsole {
    let mut c = MockConfig::new(&oldaw_console::profile::DM5_COMPACT, product);
    c.device_name = Some(name.into());
    MockConsole::start(c).unwrap()
}

fn wait_identity(rig: &mut Rig) -> ConsoleIdentity {
    let deadline = std::time::Instant::now() + common::PATIENCE;
    loop {
        if let Some(id) = rig
            .mirror()
            .console
            .as_ref()
            .and_then(|c| c.identity.clone())
        {
            return id;
        }
        assert!(std::time::Instant::now() < deadline, "identity not saved");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn find_consoles_reports_progress_and_results() {
    let a = foh("DM5C", "FOH");
    let mut rig = Rig::new(search_config(&[a.port(), refused_port()]));
    rig.send(EngineCommand::FindConsoles { quiet: false });
    let first = rig.wait_event("search started", |e| match e {
        EngineEvent::ConsoleSearch { search } => Some(search.clone()),
        _ => None,
    });
    assert!(first.searching);
    assert_eq!(first.reason, ConsoleSearchReason::Requested);
    let done: ConsoleSearch = rig.wait_event("search finished", |e| match e {
        EngineEvent::ConsoleSearch { search } if !search.searching => Some(search.clone()),
        _ => None,
    });
    assert!(!done.cancelled);
    assert_eq!(done.found.len(), 1, "{done:?}");
    let f = &done.found[0];
    assert_eq!((f.host.as_str(), f.port), ("127.0.0.1", a.port()));
    assert_eq!(f.model, "DM5 Compact");
    assert_eq!(f.firmware.as_deref(), Some("V2.00"));
    assert_eq!(f.device_name.as_deref(), Some("FOH"));
    assert!(!f.matches_saved); // no session, nothing saved
    // The probe hung up.
    let deadline = std::time::Instant::now() + common::PATIENCE;
    while a.clients() > 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Cancel: a search that cannot finish quickly ends at once.
    // Listeners that accept and never answer: each probe waits its full reply time.
    let silent: Vec<std::net::TcpListener> = (0..20)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let mut slow = search_config(&[]);
    slow.console_search.discovery = DiscoverOptions {
        deadline: Duration::from_secs(30),
        max_in_flight: 1,
        ..DiscoverOptions::only(silent.iter().map(|l| l.local_addr().unwrap()).collect())
    };
    let mut rig = Rig::new(slow);
    rig.send(EngineCommand::FindConsoles { quiet: true });
    let started = rig.wait_event("quiet search", |e| match e {
        EngineEvent::ConsoleSearch { search } => Some(search.clone()),
        _ => None,
    });
    assert_eq!(started.reason, ConsoleSearchReason::Quiet);
    rig.send(EngineCommand::CancelConsoleSearch);
    let end = rig.wait_event("cancelled", |e| match e {
        EngineEvent::ConsoleSearch { search } if search.cancelled => Some(search.clone()),
        _ => None,
    });
    assert!(!end.searching);
}

#[test]
fn a_console_that_moved_is_followed_to_its_new_address() {
    let a = foh("DM5C", "FOH");
    let b = foh("DM5C", "FOH");
    let (pa, pb) = (a.port(), b.port());
    let mut rig = Rig::new(search_config(&[pa, pb]));
    rig.new_session("Show", 4, oldaw_core::SampleRate::SR_48000);
    set_console(&mut rig, Some(console_config(pa)));
    wait_console(&mut rig, ConsoleState::Connected);
    assert_eq!(
        wait_identity(&mut rig),
        ConsoleIdentity {
            product: "DM5C".into(),
            device_name: Some("FOH".into())
        }
    );
    // The console at A goes away (new address after a restart): the link loses it,
    // a search finds the same console at B, and the link follows.
    drop(a);
    rig.wait_alert(AlertKind::ConsoleLost);
    let moved = rig.wait_alert(AlertKind::ConsoleRestored);
    assert!(
        moved.message.contains(&format!("127.0.0.1:{pb}")),
        "{moved:?}"
    );
    assert!(moved.message.contains("DM5 Compact"), "{moved:?}");
    wait_console(&mut rig, ConsoleState::Connected);
    let c = rig.mirror().console.clone().unwrap();
    assert_eq!((c.host.as_str(), c.port), ("127.0.0.1", pb));
    assert_eq!(c.identity.unwrap().device_name.as_deref(), Some("FOH"));
    wait_track_name(&mut rig, 0, "ch 1");
    rig.assert_alerts_are_helpful();
}

#[test]
fn a_different_console_is_never_taken_and_several_matches_are_asked_about() {
    let a = foh("DM5C", "FOH");
    // Same model with another name, and another model with the same name: not it.
    let other_name = foh("DM5C", "Monitor");
    let mut dm7 = MockConfig::new(&oldaw_console::profile::DM7, "DM7");
    dm7.device_name = Some("FOH".into());
    let other_model = MockConsole::start(dm7).unwrap();
    let pa = a.port();
    let ports = [pa, other_name.port(), other_model.port()];
    let mut rig = Rig::new(search_config(&ports));
    rig.new_session("Show", 2, oldaw_core::SampleRate::SR_48000);
    set_console(&mut rig, Some(console_config(pa)));
    wait_console(&mut rig, ConsoleState::Connected);
    wait_identity(&mut rig);
    drop(a);
    rig.wait_alert(AlertKind::ConsoleLost);
    // Two searches run (after 1 s, then 2 s later); the link stays where it was.
    std::thread::sleep(Duration::from_millis(3500));
    rig.pump();
    assert!(rig.alerts(AlertKind::ConsoleRestored).is_empty());
    let c = rig.mirror().console.clone().unwrap();
    assert_eq!(c.port, pa);
    assert_ne!(rig.status().console, ConsoleState::Connected);
    drop(rig);

    // Two consoles with the saved identity: the operator chooses.
    let a = foh("DM5C", "FOH");
    let b1 = foh("DM5C", "FOH");
    let b2 = foh("DM5C", "FOH");
    let pa = a.port();
    let mut rig = Rig::new(search_config(&[pa, b1.port(), b2.port()]));
    rig.new_session("Show", 2, oldaw_core::SampleRate::SR_48000);
    set_console(&mut rig, Some(console_config(pa)));
    wait_console(&mut rig, ConsoleState::Connected);
    wait_identity(&mut rig);
    drop(a);
    let ask = rig.wait_event("the choice", |e| match e {
        EngineEvent::ConsoleSearch { search } => Some(search.clone()),
        _ => None,
    });
    assert_eq!(ask.reason, ConsoleSearchReason::Reconnect);
    assert_eq!(ask.found.len(), 2);
    assert!(ask.found.iter().all(|f| f.matches_saved));
    let alert = rig.wait_alert(AlertKind::ConsoleLost);
    let alert = if alert.message.contains("tap the one") {
        alert
    } else {
        rig.wait_alert(AlertKind::ConsoleLost)
    };
    assert!(alert.message.contains("2 consoles"), "{alert:?}");
    assert_eq!(rig.mirror().console.as_ref().unwrap().port, pa);
    rig.assert_alerts_are_helpful();
}
