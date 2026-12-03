//! A simulated Yamaha console speaking RCP on a local TCP port.
//!
//! It answers the requests the link sends (`devinfo`, `devstatus`, `scpmode`,
//! `get`/`set` of channel label names and colours, `sscurrent(t)_ex`, `ssinfo(t)_ex`)
//! in the reply layout described in `docs/console-yamaha.md`, and pushes `NOTIFY`
//! lines to every connected client when a test (or a demo) renames a channel, changes
//! a colour or recalls a scene. It is not a full console: other addresses answer
//! `ERROR get UnknownAddress`.

use crate::profile::{self, LabelField, ModelProfile, SceneCommands};
use crate::rcp;
use oldaw_core::session::ConsoleChannelKind;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Contents of a simulated console.
#[derive(Clone, Debug)]
pub struct MockConfig {
    pub profile: &'static ModelProfile,
    /// Reply to `devinfo productname`.
    pub product: String,
    /// Reply to `devinfo version`.
    pub firmware: String,
    /// Reply to `devinfo devicename` (the name set on the console); `None` answers
    /// `ERROR devinfo UnknownCommand`.
    pub device_name: Option<String>,
    /// Names and colours per kind, indexed by channel. Missing entries read as
    /// `"ch N"` / `"Blue"`.
    pub channels: HashMap<ConsoleChannelKind, Vec<(String, String)>>,
    /// Scene list: `(number, title)`, numbers as the console writes them (`"12.00"`).
    pub scenes: Vec<(String, String)>,
    /// Number of the current scene.
    pub current_scene: String,
    /// Leave `get` requests unanswered (a console that ignores them).
    pub silent_gets: bool,
    /// Answer only this many `get` requests, then leave the rest unanswered (a console
    /// that stalls in the middle of a snapshot).
    pub answered_gets: Option<u64>,
}

impl MockConfig {
    /// A console of `profile` with default names (`"ch 1"`...) and colours.
    pub fn new(profile: &'static ModelProfile, product: &str) -> Self {
        MockConfig {
            profile,
            product: product.into(),
            firmware: "V2.00".into(),
            device_name: None,
            channels: HashMap::new(),
            scenes: vec![("1.00".into(), "Soundcheck".into())],
            current_scene: "1.00".into(),
            silent_gets: false,
            answered_gets: None,
        }
    }

    /// A DM5 Compact set up for a band, used by the demo and screenshots.
    pub fn demo() -> Self {
        let mut c = MockConfig::new(&profile::DM5_COMPACT, "DM5C");
        let inputs: [(&str, &str); 16] = [
            ("Kick In", "Red"),
            ("Kick Out", "Red"),
            ("Snare Top", "Red"),
            ("Snare Bot", "Red"),
            ("Hi-Hat", "Orange"),
            ("Tom 1", "Orange"),
            ("Tom 2", "Orange"),
            ("OH L", "Yellow"),
            ("OH R", "Yellow"),
            ("Bass DI", "Green"),
            ("Gtr L", "Blue"),
            ("Gtr R", "Blue"),
            ("Keys L", "Purple"),
            ("Keys R", "Purple"),
            ("Lead Vox", "Magenta"),
            ("BV 1", "Pink"),
        ];
        c.channels.insert(
            ConsoleChannelKind::Input,
            inputs
                .iter()
                .map(|(n, col)| (n.to_string(), col.to_string()))
                .collect(),
        );
        c.scenes = vec![
            ("1.00".into(), "Soundcheck".into()),
            ("2.00".into(), "Opener".into()),
            ("12.00".into(), "Encore".into()),
        ];
        c
    }

    fn label(&self, kind: ConsoleChannelKind, index: u16) -> (String, String) {
        self.channels
            .get(&kind)
            .and_then(|v| v.get(index as usize))
            .cloned()
            .unwrap_or_else(|| (format!("ch {}", index + 1), "Blue".into()))
    }
}

struct State {
    config: MockConfig,
    clients: Vec<TcpStream>,
    /// `get` requests answered so far.
    gets: u64,
    /// The first request lines received, in order.
    log: Vec<String>,
}

/// A running simulated console. Dropping it closes the port and every connection.
pub struct MockConsole {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    accepted: Arc<AtomicU64>,
    requests: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

impl MockConsole {
    /// Listen on `127.0.0.1` with a free port.
    pub fn start(config: MockConfig) -> std::io::Result<Self> {
        Self::bind("127.0.0.1:0", config)
    }

    /// Listen on `addr` (for example `"0.0.0.0:49280"` for a demo reachable from the
    /// network).
    pub fn bind(addr: &str, config: MockConfig) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State {
            config,
            clients: Vec::new(),
            gets: 0,
            log: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let accepted = Arc::new(AtomicU64::new(0));
        let requests = Arc::new(AtomicU64::new(0));
        let join = {
            let (state, stop, accepted, requests) = (
                state.clone(),
                stop.clone(),
                accepted.clone(),
                requests.clone(),
            );
            std::thread::Builder::new()
                .name("mock-console".into())
                .spawn(move || accept_loop(listener, state, stop, accepted, requests))?
        };
        Ok(MockConsole {
            addr,
            state,
            stop,
            accepted,
            requests,
            join: Some(join),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Connections accepted so far.
    pub fn connections(&self) -> u64 {
        self.accepted.load(Ordering::Relaxed)
    }

    /// Request lines received so far.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    /// The first 1000 request lines received, in order.
    pub fn request_log(&self) -> Vec<String> {
        self.lock().log.clone()
    }

    /// Clients connected now.
    pub fn clients(&self) -> usize {
        self.lock().clients.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_label(&self, kind: ConsoleChannelKind, index: u16, field: LabelField, value: &str) {
        let mut st = self.lock();
        let Some(group) = st.config.profile.group(kind).copied() else {
            return;
        };
        if index >= group.count {
            return;
        }
        let labels = st.config.channels.entry(kind).or_default();
        while labels.len() <= index as usize {
            let i = labels.len() as u16;
            labels.push((format!("ch {}", i + 1), "Blue".into()));
        }
        let (address, slot) = match field {
            LabelField::Name => (group.name_address(), &mut labels[index as usize].0),
            LabelField::Color => (group.color_address(), &mut labels[index as usize].1),
        };
        *slot = value.to_string();
        let line = format!("NOTIFY set {address} {index} 0 {}", rcp::quote(value));
        broadcast(&mut st, &line);
    }

    /// Rename a channel on the "console surface" and notify clients.
    pub fn rename(&self, kind: ConsoleChannelKind, index: u16, name: &str) {
        self.set_label(kind, index, LabelField::Name, name);
    }

    /// Change a channel colour (console colour name, e.g. `"Green"`) and notify clients.
    pub fn set_color(&self, kind: ConsoleChannelKind, index: u16, color: &str) {
        self.set_label(kind, index, LabelField::Color, color);
    }

    /// Recall a scene (adding it to the list with `title` if new) and notify clients.
    pub fn recall_scene(&self, number: &str, title: &str) {
        let mut st = self.lock();
        if !st.config.scenes.iter().any(|(n, _)| n == number) {
            st.config.scenes.push((number.into(), title.into()));
        }
        st.config.current_scene = number.into();
        let line = match st.config.profile.scenes {
            SceneCommands::Text { lists } => {
                format!("NOTIFY sscurrentt_ex {} {number}", lists[0])
            }
            SceneCommands::Integer { lists } => {
                format!("NOTIFY sscurrent_ex {} {number}", lists[0])
            }
        };
        broadcast(&mut st, &line);
    }

    /// Close every client connection (the port stays open).
    pub fn drop_connections(&self) {
        let mut st = self.lock();
        for c in st.clients.drain(..) {
            let _ = c.shutdown(Shutdown::Both);
        }
    }

    /// Send raw bytes to every client.
    pub fn send_raw(&self, bytes: &[u8]) {
        let mut st = self.lock();
        st.clients.retain_mut(|c| c.write_all(bytes).is_ok());
    }

    /// Send a burst of malformed lines to every client.
    pub fn send_garbage(&self) {
        let mut junk: Vec<u8> = Vec::new();
        junk.extend_from_slice(b"hello console\n");
        junk.extend_from_slice(b"OK get \"unterminated\n");
        junk.extend_from_slice(b"\xff\xfe\x00binary\n");
        junk.extend_from_slice(b"NOTIFY set MIXER:Current/InCh/Label/Name x y \"z\"\n");
        junk.extend_from_slice(b"OK\n");
        junk.extend_from_slice(&[b'A'; 5000]);
        junk.push(b'\n');
        self.send_raw(&junk);
    }
}

impl Drop for MockConsole {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.drop_connections();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn broadcast(st: &mut State, line: &str) {
    let mut data = line.as_bytes().to_vec();
    data.push(b'\n');
    st.clients.retain_mut(|c| c.write_all(&data).is_ok());
}

fn accept_loop(
    listener: TcpListener,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    accepted: Arc<AtomicU64>,
    requests: Arc<AtomicU64>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                accepted.fetch_add(1, Ordering::Relaxed);
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_nodelay(true);
                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
                let Ok(writer) = stream.try_clone() else {
                    continue;
                };
                state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clients
                    .push(writer);
                let (state, stop, requests) = (state.clone(), stop.clone(), requests.clone());
                if let Ok(j) = std::thread::Builder::new()
                    .name("mock-console-client".into())
                    .spawn(move || serve(stream, state, stop, requests))
                {
                    workers.push(j);
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
        workers.retain(|j| !j.is_finished());
    }
    for j in workers {
        let _ = j.join();
    }
}

fn serve(
    stream: TcpStream,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    requests: Arc<AtomicU64>,
) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while !stop.load(Ordering::Acquire) {
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if !line.ends_with('\n') {
                    continue; // partial line after a timeout; keep reading
                }
                let req = line.trim_end().to_string();
                line.clear();
                if req.is_empty() {
                    continue; // LF heartbeat
                }
                requests.fetch_add(1, Ordering::Relaxed);
                let (reply, notify) = {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.log.len() < 1000 {
                        st.log.push(req.clone());
                    }
                    if req.starts_with("get ") {
                        if st.config.silent_gets
                            || st.config.answered_gets.is_some_and(|n| st.gets >= n)
                        {
                            continue;
                        }
                        st.gets += 1;
                    }
                    handle(&mut st.config, &req)
                };
                if out.write_all(format!("{reply}\n").as_bytes()).is_err() {
                    break;
                }
                if let Some(n) = notify {
                    // Other clients hear about a change made through RCP.
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    let me = out.peer_addr().ok();
                    let data = format!("{n}\n");
                    st.clients.retain_mut(|c| {
                        c.peer_addr().ok() == me || c.write_all(data.as_bytes()).is_ok()
                    });
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    let me = out.peer_addr().ok();
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.clients.retain(|c| c.peer_addr().ok() != me);
}

/// Answer one request: the reply line and an optional notification for other clients.
fn handle(cfg: &mut MockConfig, req: &str) -> (String, Option<String>) {
    let Some(tokens) = rcp::tokenize(req) else {
        return ("ERROR unknown WrongFormat".into(), None);
    };
    let words: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
    let cmd = words.first().copied().unwrap_or("");
    let err = |code: &str| (format!("ERROR {cmd} {code}"), None);
    match (cmd, &words[1..]) {
        ("devinfo", ["productname"]) => (
            format!("OK devinfo productname {}", rcp::quote(&cfg.product)),
            None,
        ),
        ("devinfo", ["version"]) => (
            format!("OK devinfo version {}", rcp::quote(&cfg.firmware)),
            None,
        ),
        ("devinfo", ["devicename"]) => match &cfg.device_name {
            Some(name) => (format!("OK devinfo devicename {}", rcp::quote(name)), None),
            None => err("UnknownCommand"),
        },
        ("devstatus", ["runmode"]) => ("OK devstatus runmode \"normal\"".into(), None),
        ("scpmode", [what, value]) => {
            let value = if tokens[2].quoted {
                rcp::quote(value)
            } else {
                value.to_string()
            };
            (format!("OK scpmode {what} {value}"), None)
        }
        ("sscurrentt_ex" | "sscurrent_ex", [list]) => {
            if *list != "scene_a" {
                return err("InvalidArgument");
            }
            (format!("OK {cmd} {list} {}", cfg.current_scene), None)
        }
        ("ssinfot_ex" | "ssinfo_ex", [list, number]) => {
            match cfg
                .scenes
                .iter()
                .find(|(n, _)| rcp::same_scene_number(n, number))
            {
                Some((n, title)) if *list == "scene_a" => (
                    format!(
                        "OK {cmd} {list} {n} {} {} \"\" \"\"",
                        rcp::quote(n),
                        rcp::quote(title)
                    ),
                    None,
                ),
                _ => err("InvalidArgument"),
            }
        }
        ("get", [address, x, y]) => {
            let Some((group, field)) = cfg.profile.group_for_address(address) else {
                return err("UnknownAddress");
            };
            let Ok(index) = x.parse::<u16>() else {
                return err("WrongFormat");
            };
            if index >= group.count || *y != "0" {
                return err("InvalidArgument");
            }
            let (name, color) = cfg.label(group.kind, index);
            let value = match field {
                LabelField::Name => name,
                LabelField::Color => color,
            };
            (
                format!("OK get {address} {x} {y} {}", rcp::quote(&value)),
                None,
            )
        }
        ("set", [address, x, y, _]) => {
            let Some((group, field)) = cfg.profile.group_for_address(address) else {
                return err("UnknownAddress");
            };
            let Ok(index) = x.parse::<u16>() else {
                return err("WrongFormat");
            };
            if index >= group.count {
                return err("InvalidArgument");
            }
            let value = tokens[4].text.clone();
            let labels = cfg.channels.entry(group.kind).or_default();
            while labels.len() <= index as usize {
                let i = labels.len() as u16;
                labels.push((format!("ch {}", i + 1), "Blue".into()));
            }
            match field {
                LabelField::Name => labels[index as usize].0 = value.clone(),
                LabelField::Color => labels[index as usize].1 = value.clone(),
            }
            let tail = format!("{address} {x} {y} {}", rcp::quote(&value));
            (format!("OK set {tail}"), Some(format!("NOTIFY set {tail}")))
        }
        ("get" | "set" | "devinfo" | "devstatus" | "scpmode", _) => err("WrongFormat"),
        _ => err("UnknownCommand"),
    }
}

/// A local port that refuses connections (nothing listens on it), for tests.
pub fn refused_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    port
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_requests() {
        let mut cfg = MockConfig::demo();
        assert_eq!(
            handle(&mut cfg, "devinfo productname").0,
            "OK devinfo productname \"DM5C\""
        );
        assert_eq!(
            handle(&mut cfg, "get MIXER:Current/InCh/Label/Name 0 0").0,
            "OK get MIXER:Current/InCh/Label/Name 0 0 \"Kick In\""
        );
        assert_eq!(
            handle(&mut cfg, "get MIXER:Current/InCh/Label/Color 47 0").0,
            "OK get MIXER:Current/InCh/Label/Color 47 0 \"Blue\""
        );
        assert_eq!(
            handle(&mut cfg, "get MIXER:Current/InCh/Label/Name 48 0").0,
            "ERROR get InvalidArgument"
        );
        assert_eq!(
            handle(&mut cfg, "ssinfot_ex scene_a 12.00").0,
            "OK ssinfot_ex scene_a 12.00 \"12.00\" \"Encore\" \"\" \"\""
        );
        assert_eq!(
            handle(&mut cfg, "scpmode sstype \"text\"").0,
            "OK scpmode sstype \"text\""
        );
        let (r, n) = handle(&mut cfg, "set MIXER:Current/InCh/Label/Name 2 0 \"Snare\"");
        assert!(r.starts_with("OK set"));
        assert!(n.unwrap().starts_with("NOTIFY set"));
        assert_eq!(handle(&mut cfg, "bogus").0, "ERROR bogus UnknownCommand");
    }
}
