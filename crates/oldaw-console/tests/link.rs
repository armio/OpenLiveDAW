//! The link against the mock console on a local port.

use oldaw_console::mock::{MockConfig, MockConsole, refused_port};
use oldaw_console::{ChannelMeta, ConsoleEvent, ConsoleLink, LinkOptions, PROTOCOL_RCP, profile};
use oldaw_core::engine_api::ConsoleState;
use oldaw_core::session::{ConsoleChannelKind as K, ConsoleConfig};
use std::time::{Duration, Instant};

/// Ceiling for waits on a condition; generous because CI machines (notably macOS
/// runners with coarse timers) can be much slower than a workstation. Passing tests
/// return as soon as their condition holds.
const WAIT: Duration = Duration::from_secs(30);

fn config(port: u16) -> ConsoleConfig {
    ConsoleConfig {
        protocol: PROTOCOL_RCP.into(),
        host: "127.0.0.1".into(),
        port,
        sync_names: true,
        sync_colors: true,
        scene_markers: true,
        first_channel: 0,
        identity: None,
    }
}

fn inputs_only() -> LinkOptions {
    LinkOptions {
        kinds: vec![K::Input],
        ..LinkOptions::fast()
    }
}

/// Collect events until `done` says stop; panics after [`WAIT`].
fn collect_until(
    link: &ConsoleLink,
    mut done: impl FnMut(&[ConsoleEvent]) -> bool,
) -> Vec<ConsoleEvent> {
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < WAIT {
        if let Some(e) = link.recv_timeout(Duration::from_millis(20)) {
            seen.push(e);
            if done(&seen) {
                return seen;
            }
        }
    }
    panic!("timed out; events: {seen:#?}");
}

fn connected(seen: &[ConsoleEvent]) -> bool {
    matches!(
        seen.last(),
        Some(ConsoleEvent::State {
            state: ConsoleState::Connected,
            ..
        })
    )
}

fn channels(seen: &[ConsoleEvent]) -> Vec<&ChannelMeta> {
    seen.iter()
        .filter_map(|e| match e {
            ConsoleEvent::Channel(m) => Some(m),
            _ => None,
        })
        .collect()
}

fn connect_demo(options: LinkOptions) -> (MockConsole, ConsoleLink, Vec<ConsoleEvent>) {
    let mock = MockConsole::start(MockConfig::demo()).unwrap();
    let link = ConsoleLink::start_with(&config(mock.port()), options).unwrap();
    let seen = collect_until(&link, connected);
    (mock, link, seen)
}

#[test]
fn initial_snapshot_of_48_channels() {
    let (_mock, link, seen) = connect_demo(inputs_only());
    let ch = channels(&seen);
    assert_eq!(ch.len(), 48);
    assert_eq!(ch[0].source.kind, K::Input);
    assert_eq!(ch[0].name.as_deref(), Some("Kick In"));
    assert_eq!(ch[0].color_name.as_deref(), Some("Red"));
    assert_eq!(ch[0].color, Some(profile::color_for("Red").unwrap().rgb));
    assert_eq!(ch[14].name.as_deref(), Some("Lead Vox"));
    assert_eq!(ch[47].source.index, 47);
    assert_eq!(ch[47].name.as_deref(), Some("ch 48"));
    assert!(seen.contains(&ConsoleEvent::Identity {
        model: "DM5 Compact".into(),
        firmware: Some("V2.00".into()),
        product: "DM5C".into(),
        device_name: None,
    }));
    // The current scene is reported, not as a recall.
    assert!(seen.iter().any(|e| matches!(e,
        ConsoleEvent::Scene { number, title, recalled: false } if number == "1.00" && title == "Soundcheck")));
    match seen.last().unwrap() {
        ConsoleEvent::State { description, .. } => {
            assert!(description.contains("DM5 Compact"), "{description}");
            assert!(description.contains("V2.00"), "{description}");
        }
        _ => unreachable!(),
    }
    assert_eq!(link.state(), ConsoleState::Connected);
}

#[test]
fn default_kinds_cover_mixes_matrices_and_stereo() {
    let (_mock, _link, seen) = connect_demo(LinkOptions::fast());
    let ch = channels(&seen);
    let count = |k| ch.iter().filter(|m| m.source.kind == k).count();
    assert_eq!(
        (
            count(K::Input),
            count(K::Mix),
            count(K::Matrix),
            count(K::Main)
        ),
        (48, 24, 12, 4)
    );
}

#[test]
fn renames_and_colour_changes_arrive_as_deltas() {
    let (mock, link, _) = connect_demo(inputs_only());
    mock.rename(K::Input, 2, "Snare \"Top\"");
    let seen = collect_until(&link, |s| !channels(s).is_empty());
    let m = channels(&seen)[0];
    assert_eq!(m.source.index, 2);
    assert_eq!(m.name.as_deref(), Some("Snare \"Top\""));
    assert_eq!(m.color_name.as_deref(), Some("Red"));

    mock.set_color(K::Input, 2, "SkyBlue");
    let seen = collect_until(&link, |s| !channels(s).is_empty());
    let m = channels(&seen)[0];
    assert_eq!(m.color_name.as_deref(), Some("SkyBlue"));
    assert_eq!(m.color, Some(profile::color_for("SkyBlue").unwrap().rgb));

    // The same value again is not a change.
    mock.set_color(K::Input, 2, "SkyBlue");
    std::thread::sleep(Duration::from_millis(100));
    assert!(channels(&link.drain()).is_empty());
}

#[test]
fn scene_recall_is_reported_once() {
    let (mock, link, _) = connect_demo(inputs_only());
    mock.recall_scene("12.00", "Encore");
    let seen = collect_until(&link, |s| {
        s.iter()
            .any(|e| matches!(e, ConsoleEvent::Scene { recalled: true, .. }))
    });
    assert!(seen.iter().any(|e| matches!(e,
        ConsoleEvent::Scene { number, title, recalled: true } if number == "12.00" && title == "Encore")));
    // The re-read of the labels after a recall finds nothing changed.
    std::thread::sleep(Duration::from_millis(300));
    let later = link.drain();
    assert!(channels(&later).is_empty(), "{later:?}");
    assert!(
        !later
            .iter()
            .any(|e| matches!(e, ConsoleEvent::Scene { .. }))
    );
}

#[test]
fn reconnects_after_the_console_drops_the_connection() {
    let (mock, link, _) = connect_demo(inputs_only());
    mock.drop_connections();
    let seen = collect_until(&link, |s| {
        s.iter().any(|e| {
            matches!(
                e,
                ConsoleEvent::State {
                    state: ConsoleState::Lost,
                    ..
                }
            )
        }) && connected(s)
    });
    // A fresh full snapshot after the reconnect.
    assert_eq!(channels(&seen).len(), 48);
    assert!(mock.connections() >= 2);
}

#[test]
fn garbage_is_counted_and_ignored() {
    let (mock, link, _) = connect_demo(inputs_only());
    mock.send_garbage();
    mock.rename(K::Input, 0, "Kick");
    let seen = collect_until(&link, |s| !channels(s).is_empty());
    assert_eq!(channels(&seen)[0].name.as_deref(), Some("Kick"));
    assert!(
        link.stats()
            .malformed
            .load(std::sync::atomic::Ordering::Relaxed)
            >= 4
    );
    assert_eq!(link.state(), ConsoleState::Connected);
    assert_eq!(mock.connections(), 1);
}

#[test]
fn connection_refused_keeps_retrying_and_reports_state() {
    let port = refused_port();
    let link = ConsoleLink::start_with(&config(port), inputs_only()).unwrap();
    let seen = collect_until(&link, |s| {
        s.iter()
            .filter(|e| matches!(e, ConsoleEvent::State { description, .. } if description.contains("cannot reach")))
            .count()
            >= 1
    });
    assert!(seen.iter().all(|e| matches!(
        e,
        ConsoleEvent::State {
            state: ConsoleState::Connecting,
            ..
        }
    )));
    // Still trying: a console appearing on that port is found.
    let mock = MockConsole::bind(&format!("127.0.0.1:{port}"), MockConfig::demo());
    if let Ok(_mock) = mock {
        collect_until(&link, connected);
    }
}

#[test]
fn channels_are_reported_as_soon_as_they_are_read() {
    // The console answers the first 20 reads (10 channels: name and colour) and then
    // stalls: those channels must already be visible while the snapshot is unfinished.
    let mut cfg = MockConfig::demo();
    cfg.answered_gets = Some(20);
    let mock = MockConsole::start(cfg).unwrap();
    let link = ConsoleLink::start_with(&config(mock.port()), LinkOptions::default()).unwrap();
    let seen = collect_until(&link, |seen| channels(seen).len() == 10);
    let ch = channels(&seen);
    assert_eq!(ch[0].name.as_deref(), Some("Kick In"));
    assert_eq!(ch[0].color_name.as_deref(), Some("Red"));
    assert_eq!(ch[9].name.as_deref(), Some("Bass DI"));
    assert_eq!(link.state(), ConsoleState::Connecting);
    assert!(!seen.iter().any(|e| matches!(
        e,
        ConsoleEvent::State {
            state: ConsoleState::Connected,
            ..
        }
    )));
}

#[test]
fn full_default_snapshot_completes() {
    // All default kinds with default pacing: 88 channels of a DM5 Compact (no stereo
    // inputs), about 180 requests at 5 ms, i.e. about one second.
    let (mock, link, seen) = connect_demo(LinkOptions::default());
    let ch = channels(&seen);
    assert_eq!(ch.len(), 48 + 24 + 12 + 4);
    assert_eq!(
        link.stats()
            .timeouts
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert!(mock.requests() >= 176);
}

#[test]
fn shuts_down_promptly() {
    let (_mock, link, _) = connect_demo(LinkOptions::default());
    let t = Instant::now();
    drop(link);
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "{:?}",
        t.elapsed()
    );

    // Also while waiting between attempts.
    let link = ConsoleLink::start_with(&config(refused_port()), LinkOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    link.shutdown();
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn rejects_unusable_configurations() {
    let mut c = config(1);
    c.protocol = "osc".into();
    assert!(ConsoleLink::start(&c).is_err());
    let mut c = config(1);
    c.host = "  ".into();
    assert!(ConsoleLink::start(&c).is_err());
}

#[test]
fn pacing_limits_outstanding_requests() {
    // With default pacing (5 ms) a 48-input snapshot takes about a quarter second.
    let opts = LinkOptions {
        kinds: vec![K::Input],
        ..LinkOptions::default()
    };
    let t = Instant::now();
    let (mock, _link, seen) = connect_demo(opts);
    assert_eq!(channels(&seen).len(), 48);
    assert!(
        t.elapsed() >= Duration::from_millis(400),
        "{:?}",
        t.elapsed()
    );
    assert!(mock.requests() >= 96);
}

#[test]
fn a_console_that_ignores_gets_is_not_waited_on_forever() {
    let mut cfg = MockConfig::demo();
    cfg.silent_gets = true;
    let mock = MockConsole::start(cfg).unwrap();
    let link = ConsoleLink::start_with(&config(mock.port()), inputs_only()).unwrap();
    let seen = collect_until(&link, connected);
    assert!(channels(&seen).is_empty());
    match seen.last().unwrap() {
        ConsoleEvent::State { description, .. } => {
            assert!(description.contains("did not answer"), "{description}")
        }
        _ => unreachable!(),
    }
    // One persistent connection throughout.
    assert_eq!(mock.connections(), 1);
}

#[test]
fn the_real_dm5_compact_product_name_selects_its_profile() {
    // Verified on the owner's console: `devinfo productname` -> `OK devinfo productname "DM5C"`.
    assert_eq!(profile::profile_for_product("DM5C").id, "dm5-compact");
}

#[test]
fn identity_includes_the_console_name_when_reported() {
    let mut cfg = MockConfig::demo();
    cfg.device_name = Some("FOH".into());
    let mock = MockConsole::start(cfg).unwrap();
    let link = ConsoleLink::start_with(&config(mock.port()), inputs_only()).unwrap();
    let seen = collect_until(&link, connected);
    assert!(seen.contains(&ConsoleEvent::Identity {
        model: "DM5 Compact".into(),
        firmware: Some("V2.00".into()),
        product: "DM5C".into(),
        device_name: Some("FOH".into()),
    }));
    let log = mock.request_log();
    assert_eq!(
        &log[..3],
        [
            "devinfo productname",
            "devinfo devicename",
            "devinfo version"
        ]
    );
    link.shutdown();
}
