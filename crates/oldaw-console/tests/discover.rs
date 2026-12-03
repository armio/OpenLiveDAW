//! "Find console" against simulated consoles and impostors on localhost.

use oldaw_console::discover::{CandidateSource, DiscoverOptions, Discovery, DiscoveryEvent};
use oldaw_console::mock::{MockConfig, MockConsole, refused_port};
use oldaw_console::profile;
use oldaw_console::{ConsoleEvent, ConsoleLink, LinkOptions, discover};
use oldaw_core::engine_api::ConsoleState;
use oldaw_core::session::ConsoleConfig;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::time::{Duration, Instant};

fn local(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn finds_a_simulated_console_and_hangs_up() {
    let mut config = MockConfig::demo();
    config.device_name = Some("FOH".into());
    let mock = MockConsole::start(config).unwrap();
    let found = discover(DiscoverOptions::only(vec![local(mock.port())]));
    assert_eq!(found.len(), 1, "{found:?}");
    let c = &found[0];
    assert_eq!(c.address.to_string(), "127.0.0.1");
    assert_eq!(c.port, mock.port());
    assert_eq!(c.product, "DM5C");
    assert_eq!(c.model.map(|p| p.id), Some("dm5-compact"));
    assert_eq!(c.version.as_deref(), Some("V2.00"));
    assert_eq!(c.device_name.as_deref(), Some("FOH"));
    assert_eq!(c.source, CandidateSource::Extra);
    assert!(
        c.summary().starts_with("DM5 Compact · 127.0.0.1:"),
        "{}",
        c.summary()
    );
    // Exactly the three read-only questions, then the connection is closed.
    assert_eq!(
        mock.request_log(),
        vec![
            "devinfo productname",
            "devinfo version",
            "devinfo devicename"
        ]
    );
    assert_eq!(mock.connections(), 1);
    wait_until("the probe to hang up", || mock.clients() == 0);
}

#[test]
fn a_console_without_a_device_name_is_still_found() {
    let mock = MockConsole::start(MockConfig::new(&profile::DM7, "DM7")).unwrap();
    let found = discover(DiscoverOptions::only(vec![local(mock.port())]));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].model_name(), "DM7");
    assert_eq!(found[0].device_name, None);
}

/// A TCP server that is not a Yamaha console: it answers every line with `reply`.
fn impostor(reply: &'static [u8]) -> (u16, std::thread::JoinHandle<Vec<u8>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let _ = s.write_all(reply);
        let mut got = Vec::new();
        let mut buf = [0u8; 256];
        // Read until the prober hangs up.
        while let Ok(n) = s.read(&mut buf) {
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        got
    });
    (port, h)
}

#[test]
fn other_servers_on_the_port_are_ignored() {
    let (ssh, ssh_h) = impostor(b"SSH-2.0-OpenSSH_9.6\r\n");
    let (http, http_h) = impostor(b"HTTP/1.1 400 Bad Request\r\n\r\n");
    let (binary, bin_h) = impostor(b"\x00\xff\xfe\x01garbage\n");
    let (refusing, ref_h) = impostor(b"ERROR devinfo productname UnknownCommand\n");
    let (silent, silent_h) = impostor(b"");
    let found = discover(DiscoverOptions {
        reply_timeout: Duration::from_millis(300),
        ..DiscoverOptions::only(vec![
            local(ssh),
            local(http),
            local(binary),
            local(refusing),
            local(silent),
        ])
    });
    assert!(found.is_empty(), "{found:?}");
    // Each one heard the single question and nothing else.
    for h in [ssh_h, http_h, bin_h, ref_h, silent_h] {
        assert_eq!(h.join().unwrap(), b"devinfo productname\n");
    }
}

#[test]
fn ends_by_its_deadline_when_nothing_answers() {
    // Candidates that never answer: TEST-NET-2 addresses (RFC 5737, not routed), a
    // refused port, and a listener that accepts but stays silent.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut extra: Vec<SocketAddr> = (1..=40)
        .map(|i| SocketAddr::from(([198, 51, 100, i], 49280)))
        .collect();
    extra.push(local(refused_port()));
    extra.push(silent.local_addr().unwrap());
    let options = DiscoverOptions {
        deadline: Duration::from_millis(1200),
        max_in_flight: 8,
        ..DiscoverOptions::only(extra)
    };
    let t = Instant::now();
    let found = discover(options);
    let took = t.elapsed();
    assert!(found.is_empty());
    assert!(took < Duration::from_millis(1700), "took {took:?}");
}

#[test]
fn streams_results_and_can_be_cancelled() {
    let a = MockConsole::start(MockConfig::demo()).unwrap();
    // Listeners that accept and never answer: each probe waits its full reply time.
    let silent: Vec<TcpListener> = (0..20)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let mut extra = vec![local(a.port())];
    extra.extend(silent.iter().map(|l| l.local_addr().unwrap()));
    let d = Discovery::start(DiscoverOptions {
        deadline: Duration::from_secs(20),
        max_in_flight: 2,
        ..DiscoverOptions::only(extra)
    })
    .unwrap();
    assert!(matches!(
        d.recv_timeout(Duration::from_secs(5)),
        Some(DiscoveryEvent::Scope { .. })
    ));
    match d.recv_timeout(Duration::from_secs(5)) {
        Some(DiscoveryEvent::Found(c)) => assert_eq!(c.port, a.port()),
        other => panic!("{other:?}"),
    }
    let t = Instant::now();
    d.cancel();
    loop {
        match d.recv_timeout(Duration::from_secs(5)) {
            Some(DiscoveryEvent::Finished { cancelled, .. }) => {
                assert!(cancelled);
                break;
            }
            Some(_) => {}
            None => panic!("no Finished event after cancel"),
        }
    }
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}

#[test]
fn discovery_does_not_disturb_a_running_link() {
    let mock = MockConsole::start(MockConfig::demo()).unwrap();
    let config = ConsoleConfig {
        protocol: oldaw_console::PROTOCOL_RCP.into(),
        host: "127.0.0.1".into(),
        port: mock.port(),
        sync_names: true,
        sync_colors: true,
        scene_markers: true,
        first_channel: 0,
        identity: None,
    };
    let link = ConsoleLink::start_with(&config, LinkOptions::fast()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while link.state() != ConsoleState::Connected {
        assert!(Instant::now() < deadline);
        let _ = link.recv_timeout(Duration::from_millis(20));
    }
    let found = discover(DiscoverOptions::only(vec![local(mock.port())]));
    assert_eq!(found.len(), 1);
    // The link keeps its connection and still hears changes.
    mock.rename(
        oldaw_core::session::ConsoleChannelKind::Input,
        0,
        "Kick Sub",
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "rename not seen");
        if let Some(ConsoleEvent::Channel(m)) = link.recv_timeout(Duration::from_millis(50))
            && m.name.as_deref() == Some("Kick Sub")
        {
            break;
        }
    }
    assert_eq!(link.state(), ConsoleState::Connected);
    assert_eq!(
        link.stats()
            .connections
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    link.shutdown();
}

/// The full search on this machine's real networks (interfaces, ARP table, mDNS,
/// broadcast ping, sweep). Ignored by default because it probes every host of the
/// local networks: `cargo test -p oldaw-console --test discover -- --ignored`.
#[test]
#[ignore]
fn full_search_on_this_machine_ends_in_time() {
    let t = Instant::now();
    let d = Discovery::start(DiscoverOptions::default()).unwrap();
    let mut networks = Vec::new();
    let mut found = Vec::new();
    loop {
        match d.recv_timeout(Duration::from_secs(10)) {
            Some(DiscoveryEvent::Scope { networks: n }) => networks = n,
            Some(DiscoveryEvent::Found(c)) => found.push(c.summary()),
            Some(DiscoveryEvent::Finished { probed, .. }) => {
                eprintln!("networks {networks:?}, probed {probed}, found {found:?}");
                break;
            }
            None => panic!("no Finished event"),
        }
    }
    assert!(
        t.elapsed() < Duration::from_millis(3600),
        "{:?}",
        t.elapsed()
    );
}
