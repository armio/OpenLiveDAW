//! The console link thread: connect, identify, snapshot, follow notifications,
//! reconnect.
//!
//! State machine (one thread per link):
//!
//! ```text
//!  Connecting --tcp ok--> handshake (devinfo) --> snapshot (paced gets) --> Connected
//!      ^   |                                                              |
//!      |   +--refused/timeout: wait backoff (doubling, capped)            | closed, idle
//!      |                                                                  | timeout, error
//!      +------------------------- Lost <----------------------------------+
//! ```
//!
//! Pacing: at most [`LinkOptions::window`] requests are outstanding and requests go out
//! one per [`LinkOptions::pace`] (default 4 and 5 ms; the Companion module sends one
//! command every 5 ms to these consoles). The pace is kept on a schedule rather than by
//! sleeping `pace` after each send: on hosts with coarse timers (macOS sleeps and socket
//! timeouts can overshoot by tens of milliseconds) a late wake-up is made up by sending
//! the requests that fell due meanwhile, at most `window` back to back, so the rate does
//! not drop to one request per timer tick. A DM5 Compact snapshot is about 180
//! requests, so it completes in roughly one second; every channel is reported as soon
//! as its name and colour are read, so names appear progressively.

use crate::profile::{self, LabelField, ModelProfile, SceneCommands};
use crate::rcp::{self, Message, Status};
use crate::{ChannelMeta, ConsoleError, ConsoleEvent};
use oldaw_core::engine_api::ConsoleState;
use oldaw_core::session::{ConsoleChannelKind, ConsoleConfig, ConsoleSource};
use std::collections::{BTreeMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Tuning of a [`ConsoleLink`]. The defaults suit a real console on a local network.
#[derive(Clone, Debug)]
pub struct LinkOptions {
    /// Use this profile instead of choosing one from the product name the console reports.
    pub profile: Option<&'static ModelProfile>,
    /// Channel kinds included in the snapshot.
    pub kinds: Vec<ConsoleChannelKind>,
    pub connect_timeout: Duration,
    pub write_timeout: Duration,
    /// A request without reply for this long is given up (the link carries on).
    pub response_timeout: Duration,
    /// Nothing received for this long while requests are outstanding: connection dead.
    pub idle_timeout: Duration,
    /// A cheap query (`devstatus runmode`) is sent after this much silence.
    pub heartbeat: Duration,
    pub pace: Duration,
    pub window: usize,
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    /// Granularity at which the thread notices a shutdown request.
    pub poll: Duration,
}

impl Default for LinkOptions {
    fn default() -> Self {
        LinkOptions {
            profile: None,
            kinds: vec![
                ConsoleChannelKind::Input,
                ConsoleChannelKind::StereoInput,
                ConsoleChannelKind::Mix,
                ConsoleChannelKind::Matrix,
                ConsoleChannelKind::Main,
            ],
            connect_timeout: Duration::from_secs(3),
            write_timeout: Duration::from_secs(2),
            response_timeout: Duration::from_secs(3),
            idle_timeout: Duration::from_secs(12),
            heartbeat: Duration::from_secs(4),
            pace: Duration::from_millis(5),
            window: 4,
            backoff_initial: Duration::from_millis(500),
            backoff_max: Duration::from_secs(10),
            poll: Duration::from_millis(50),
        }
    }
}

impl LinkOptions {
    /// Short timeouts for tests against the local mock console.
    pub fn fast() -> Self {
        LinkOptions {
            connect_timeout: Duration::from_millis(500),
            response_timeout: Duration::from_millis(500),
            idle_timeout: Duration::from_secs(2),
            heartbeat: Duration::from_millis(500),
            pace: Duration::from_micros(200),
            window: 8,
            backoff_initial: Duration::from_millis(20),
            backoff_max: Duration::from_millis(200),
            poll: Duration::from_millis(10),
            ..LinkOptions::default()
        }
    }
}

/// Counters for diagnostics and tests.
#[derive(Debug, Default)]
pub struct LinkStats {
    /// Lines that could not be parsed (ignored).
    pub malformed: AtomicU64,
    /// Requests sent.
    pub requests: AtomicU64,
    /// Requests that got no reply within the response timeout.
    pub timeouts: AtomicU64,
    /// Successful TCP connections.
    pub connections: AtomicU64,
}

/// A running link to one console. Dropping it stops the thread.
pub struct ConsoleLink {
    events: Receiver<ConsoleEvent>,
    state: Arc<AtomicU8>,
    stats: Arc<LinkStats>,
    stop: Arc<AtomicBool>,
    stop_tx: Option<Sender<()>>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    done: Receiver<()>,
    join: Option<JoinHandle<()>>,
}

impl ConsoleLink {
    /// Start a link with default options. Fails only for a configuration that cannot
    /// work (unknown protocol, empty host); network problems are reported as events.
    pub fn start(config: &ConsoleConfig) -> Result<Self, ConsoleError> {
        Self::start_with(config, LinkOptions::default())
    }

    pub fn start_with(config: &ConsoleConfig, options: LinkOptions) -> Result<Self, ConsoleError> {
        if config.protocol != crate::PROTOCOL_RCP {
            return Err(ConsoleError::UnsupportedProtocol(config.protocol.clone()));
        }
        let host = config.host.trim().to_string();
        if host.is_empty() {
            return Err(ConsoleError::NoHost);
        }
        let port = if config.port == 0 {
            crate::RCP_PORT
        } else {
            config.port
        };
        let (tx, events) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let (done_tx, done) = mpsc::channel::<()>();
        let state = Arc::new(AtomicU8::new(state_code(ConsoleState::Connecting)));
        let stats = Arc::new(LinkStats::default());
        let stop = Arc::new(AtomicBool::new(false));
        let socket = Arc::new(Mutex::new(None));
        let mut worker = Worker {
            host,
            port,
            options,
            tx,
            stop_rx,
            stop: stop.clone(),
            state: state.clone(),
            stats: stats.clone(),
            socket: socket.clone(),
            last_state: None,
        };
        let join = std::thread::Builder::new()
            .name("console-link".into())
            .spawn(move || {
                let _done = done_tx;
                worker.run();
            })
            .map_err(ConsoleError::Thread)?;
        Ok(ConsoleLink {
            events,
            state,
            stats,
            stop,
            stop_tx: Some(stop_tx),
            socket,
            done,
            join: Some(join),
        })
    }

    /// The next event, if one is waiting. Never blocks.
    pub fn try_recv(&self) -> Option<ConsoleEvent> {
        self.events.try_recv().ok()
    }

    /// Wait up to `timeout` for the next event.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<ConsoleEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// Every event waiting now.
    pub fn drain(&self) -> Vec<ConsoleEvent> {
        self.events.try_iter().collect()
    }

    pub fn state(&self) -> ConsoleState {
        code_state(self.state.load(Ordering::Acquire))
    }

    pub fn stats(&self) -> &LinkStats {
        &self.stats
    }

    /// Stop the thread and wait (briefly) for it to end.
    pub fn shutdown(mut self) {
        self.stop_now();
    }

    fn stop_now(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stop_tx.take();
        if let Some(s) = self
            .socket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = s.shutdown(Shutdown::Both);
        }
        // A connect attempt cannot be interrupted; do not hold the caller longer than
        // a moment for it. The thread ends on its own when the attempt times out.
        if let Some(join) = self.join.take() {
            match self.done.recv_timeout(Duration::from_millis(500)) {
                Err(RecvTimeoutError::Disconnected) | Ok(()) => {
                    let _ = join.join();
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// The thread has ended (test use).
    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(|j| j.is_finished())
    }
}

impl Drop for ConsoleLink {
    fn drop(&mut self) {
        self.stop_now();
    }
}

fn state_code(s: ConsoleState) -> u8 {
    match s {
        ConsoleState::Disabled => 0,
        ConsoleState::Connecting => 1,
        ConsoleState::Connected => 2,
        ConsoleState::Lost => 3,
    }
}

fn code_state(c: u8) -> ConsoleState {
    match c {
        1 => ConsoleState::Connecting,
        2 => ConsoleState::Connected,
        3 => ConsoleState::Lost,
        _ => ConsoleState::Disabled,
    }
}

struct Worker {
    host: String,
    port: u16,
    options: LinkOptions,
    tx: Sender<ConsoleEvent>,
    stop_rx: Receiver<()>,
    stop: Arc<AtomicBool>,
    state: Arc<AtomicU8>,
    stats: Arc<LinkStats>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    last_state: Option<(ConsoleState, String)>,
}

/// Why a connection ended.
struct Ended {
    reason: String,
    /// The snapshot completed on this connection.
    synced: bool,
    model: Option<String>,
}

impl Worker {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn emit(&self, event: ConsoleEvent) {
        let _ = self.tx.send(event);
    }

    fn set_state(&mut self, state: ConsoleState, description: String) {
        if self.last_state.as_ref() == Some(&(state, description.clone())) {
            return;
        }
        self.state.store(state_code(state), Ordering::Release);
        self.last_state = Some((state, description.clone()));
        self.emit(ConsoleEvent::State { state, description });
    }

    /// Sleep for `d` unless asked to stop. Returns false when stopping.
    fn wait(&self, d: Duration) -> bool {
        match self.stop_rx.recv_timeout(d) {
            Err(RecvTimeoutError::Timeout) => !self.stopping(),
            _ => false,
        }
    }

    fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn run(&mut self) {
        let mut ever_connected = false;
        let mut backoff = self.options.backoff_initial;
        let endpoint = self.endpoint();
        while !self.stopping() {
            let waiting = if ever_connected {
                ConsoleState::Lost
            } else {
                ConsoleState::Connecting
            };
            if !ever_connected && self.last_state.is_none() {
                self.set_state(waiting, format!("Connecting to {endpoint}"));
            }
            match self.connect() {
                Err(e) => {
                    let what = if ever_connected {
                        "Console link lost"
                    } else {
                        "No answer"
                    };
                    self.set_state(
                        waiting,
                        format!(
                            "{what}: cannot reach {endpoint} ({e}). Check the console's \
                             address and network; retrying."
                        ),
                    );
                }
                Ok(stream) => {
                    self.stats.connections.fetch_add(1, Ordering::Relaxed);
                    self.set_state(
                        waiting,
                        format!("Connected to {endpoint}; reading channel names"),
                    );
                    let ended = self.serve(stream);
                    *self.socket.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    if self.stopping() {
                        break;
                    }
                    if ended.synced {
                        ever_connected = true;
                        backoff = self.options.backoff_initial;
                    }
                    let who = ended.model.unwrap_or_else(|| "console".into());
                    let state = if ever_connected {
                        ConsoleState::Lost
                    } else {
                        ConsoleState::Connecting
                    };
                    self.set_state(
                        state,
                        format!(
                            "Link to {who} at {endpoint} lost ({}); reconnecting",
                            ended.reason
                        ),
                    );
                }
            }
            if !self.wait(backoff) {
                break;
            }
            backoff = (backoff * 2).min(self.options.backoff_max);
        }
    }

    fn connect(&self) -> std::io::Result<TcpStream> {
        let addrs: Vec<SocketAddr> = (self.host.as_str(), self.port).to_socket_addrs()?.collect();
        let mut last = std::io::Error::new(ErrorKind::NotFound, "address not found");
        for addr in addrs {
            if self.stopping() {
                break;
            }
            match TcpStream::connect_timeout(&addr, self.options.connect_timeout) {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn serve(&mut self, stream: TcpStream) -> Ended {
        let setup = (|| {
            stream.set_nodelay(true)?;
            stream.set_read_timeout(Some(self.options.poll))?;
            stream.set_write_timeout(Some(self.options.write_timeout))?;
            stream.try_clone()
        })();
        let reader = match setup {
            Ok(r) => r,
            Err(e) => {
                return Ended {
                    reason: e.to_string(),
                    synced: false,
                    model: None,
                };
            }
        };
        if let Ok(c) = stream.try_clone() {
            *self.socket.lock().unwrap_or_else(|e| e.into_inner()) = Some(c);
        }
        let mut conn = Conn::new(self, stream);
        let reason = conn.run(reader);
        Ended {
            reason,
            synced: conn.snapshot_sent,
            model: conn.model_name(),
        }
    }
}

/// What a request was for, so its reply can be routed.
#[derive(Clone, Debug)]
enum Req {
    DevInfo,
    /// `devinfo devicename`: optional, a refusal changes nothing.
    DeviceName,
    /// A snapshot read of one label field of channel `key`.
    Get {
        key: (u8, u16),
        retried: bool,
    },
    SceneCurrent,
    SceneInfo {
        recalled: bool,
    },
    Other,
}

struct Pending {
    family: &'static str,
    line: String,
    req: Req,
    sent: Instant,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Label {
    name: Option<String>,
    color: Option<String>,
}

struct Sweep {
    initial: bool,
    remaining: usize,
    /// Label fields of each channel still to be read (answered or failed).
    pending: BTreeMap<(u8, u16), u8>,
    /// What has been read of channels not yet complete.
    labels: BTreeMap<(u8, u16), Label>,
}

fn kind_rank(k: ConsoleChannelKind) -> u8 {
    match k {
        ConsoleChannelKind::Input => 0,
        ConsoleChannelKind::StereoInput => 1,
        ConsoleChannelKind::Mix => 2,
        ConsoleChannelKind::Matrix => 3,
        ConsoleChannelKind::Main => 4,
        ConsoleChannelKind::Dca => 5,
        ConsoleChannelKind::Other => 6,
    }
}

fn rank_kind(r: u8) -> ConsoleChannelKind {
    match r {
        0 => ConsoleChannelKind::Input,
        1 => ConsoleChannelKind::StereoInput,
        2 => ConsoleChannelKind::Mix,
        3 => ConsoleChannelKind::Matrix,
        4 => ConsoleChannelKind::Main,
        5 => ConsoleChannelKind::Dca,
        _ => ConsoleChannelKind::Other,
    }
}

/// Command family used to pair replies with requests (`sscurrentt_ex` and
/// `sscurrent_ex` are the same family).
fn family(cmd: &str) -> &'static str {
    match cmd {
        "get" => "get",
        "set" => "set",
        "devinfo" => "devinfo",
        "devstatus" => "devstatus",
        "scpmode" => "scpmode",
        c if c.starts_with("sscurrent") => "sscurrent",
        c if c.starts_with("ssinfo") => "ssinfo",
        c if c.starts_with("ssrecall") => "ssrecall",
        _ => "other",
    }
}

/// Snapshot requests without any reply after which the snapshot is abandoned.
const SILENT_GIVE_UP: u32 = 3;

/// Two notifications for the same scene within this time are one recall.
const SCENE_DEDUPE: Duration = Duration::from_secs(1);

struct Conn<'a> {
    w: &'a mut Worker,
    stream: TcpStream,
    queue: VecDeque<(String, Req)>,
    inflight: VecDeque<Pending>,
    last_send: Instant,
    /// Earliest time the next request may go out (see the module notes on pacing).
    next_send: Instant,
    last_rx: Instant,
    product: Option<String>,
    firmware: Option<String>,
    device_name: Option<String>,
    identity_sent: bool,
    profile: Option<&'static ModelProfile>,
    sweep: Option<Sweep>,
    sweep_wanted: bool,
    known: BTreeMap<(u8, u16), Label>,
    snapshot_sent: bool,
    last_scene: Option<(String, Instant)>,
    /// Some snapshot request of this connection got a reply.
    sweep_answered: bool,
    /// Snapshot requests that timed out before any reply.
    sweep_silent: u32,
    names_unanswered: bool,
}

impl<'a> Conn<'a> {
    fn new(w: &'a mut Worker, stream: TcpStream) -> Self {
        let now = Instant::now();
        let mut c = Conn {
            w,
            stream,
            queue: VecDeque::new(),
            inflight: VecDeque::new(),
            last_send: now - Duration::from_secs(1),
            next_send: now,
            last_rx: now,
            product: None,
            firmware: None,
            device_name: None,
            identity_sent: false,
            profile: None,
            sweep: None,
            sweep_wanted: false,
            known: BTreeMap::new(),
            snapshot_sent: false,
            last_scene: None,
            sweep_answered: false,
            sweep_silent: 0,
            names_unanswered: false,
        };
        c.queue
            .push_back(("devinfo productname".into(), Req::DevInfo));
        // The name set on the console tells two consoles of one model apart (asked
        // before the version, whose reply completes the identity).
        c.queue
            .push_back(("devinfo devicename".into(), Req::DeviceName));
        c.queue.push_back(("devinfo version".into(), Req::DevInfo));
        c
    }

    /// The model for people: the profile's name (`"DM5 Compact"` for a console that
    /// reports `"DM5C"`), or the reported product name when no profile matches.
    fn model_name(&self) -> Option<String> {
        match (self.profile, &self.product) {
            (Some(p), _) if p.documented => Some(p.name.to_string()),
            (_, Some(product)) => Some(product.clone()),
            (Some(p), None) => Some(p.name.to_string()),
            (None, None) => None,
        }
    }

    fn run(&mut self, mut reader: TcpStream) -> String {
        let mut buf: Vec<u8> = Vec::with_capacity(8192);
        let mut chunk = [0u8; 4096];
        let mut discarding = false;
        let mut read_timeout = self.w.options.poll;
        loop {
            if self.w.stopping() {
                return "stopped".into();
            }
            if let Err(e) = self.pump_out() {
                return format!("send failed: {e}");
            }
            // More to send and room in the window: wait only until the next request is
            // due. With nothing outstanding sleep (no reply can come); otherwise read
            // with a short timeout so a slow reply does not hold back the next request.
            let sendable = !self.queue.is_empty() && self.inflight.len() < self.window();
            let due = self.next_send.saturating_duration_since(Instant::now());
            if sendable && self.inflight.is_empty() {
                std::thread::sleep(due.min(self.w.options.poll));
                continue;
            }
            let timeout = if sendable {
                due.clamp(Duration::from_millis(1), self.w.options.poll)
            } else {
                self.w.options.poll
            };
            if timeout != read_timeout {
                if let Err(e) = reader.set_read_timeout(Some(timeout)) {
                    return e.to_string();
                }
                read_timeout = timeout;
            }
            match reader.read(&mut chunk) {
                Ok(0) => return "closed by the console".into(),
                Ok(n) => {
                    self.last_rx = Instant::now();
                    buf.extend_from_slice(&chunk[..n]);
                    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = buf.drain(..=pos).collect();
                        if discarding {
                            discarding = false;
                            continue;
                        }
                        self.on_line(&line[..line.len() - 1]);
                    }
                    if buf.len() > rcp::MAX_LINE {
                        // An endless line: drop it up to its LF.
                        self.w.stats.malformed.fetch_add(1, Ordering::Relaxed);
                        buf.clear();
                        discarding = true;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return e.to_string(),
            }
            let now = Instant::now();
            // Give up on requests without a reply; the console may ignore some.
            while let Some(front) = self.inflight.front() {
                if now.duration_since(front.sent) < self.w.options.response_timeout {
                    break;
                }
                let p = self.inflight.pop_front().expect("front exists");
                self.w.stats.timeouts.fetch_add(1, Ordering::Relaxed);
                self.on_timeout(p);
            }
            let silent = now.duration_since(self.last_rx);
            if silent >= self.w.options.idle_timeout {
                return format!("no reply for {} s", silent.as_secs());
            }
            if self.queue.is_empty()
                && self.inflight.is_empty()
                && silent >= self.w.options.heartbeat
                && now.duration_since(self.last_send) >= self.w.options.heartbeat
            {
                self.queue
                    .push_back(("devstatus runmode".into(), Req::Other));
            }
        }
    }

    fn window(&self) -> usize {
        self.w.options.window.max(1)
    }

    fn pump_out(&mut self) -> std::io::Result<()> {
        let pace = self.w.options.pace;
        while self.inflight.len() < self.window() {
            if Instant::now() < self.next_send {
                break;
            }
            let Some((line, req)) = self.queue.pop_front() else {
                break;
            };
            let cmd = line.split(' ').next().unwrap_or("");
            let fam = family(cmd);
            let mut bytes = line.into_bytes();
            bytes.push(b'\n');
            self.stream.write_all(&bytes)?;
            self.w.stats.requests.fetch_add(1, Ordering::Relaxed);
            let now = Instant::now();
            self.last_send = now;
            // Keep the schedule: a late wake-up may be made up, but by no more than
            // `window` requests back to back; after a pause the schedule restarts.
            let catch_up = pace.saturating_mul(u32::try_from(self.window() - 1).unwrap_or(0));
            let base = self.next_send.max(now.checked_sub(catch_up).unwrap_or(now));
            self.next_send = base + pace;
            self.inflight.push_back(Pending {
                family: fam,
                line: String::from_utf8_lossy(&bytes[..bytes.len() - 1]).into_owned(),
                req,
                sent: now,
            });
        }
        Ok(())
    }

    /// Remove the oldest outstanding request of `fam` and return what it was for.
    fn take_reply(&mut self, fam: &str) -> Option<Req> {
        let i = self.inflight.iter().position(|p| p.family == fam)?;
        self.inflight.remove(i).map(|p| p.req)
    }

    fn on_line(&mut self, raw: &[u8]) {
        let Some(msg) = std::str::from_utf8(raw).ok().and_then(rcp::parse) else {
            if raw.iter().any(|b| !b.is_ascii_whitespace()) {
                self.w.stats.malformed.fetch_add(1, Ordering::Relaxed);
            }
            return;
        };
        match msg {
            Message::Error { command, .. } => {
                if let Some(req) = self.take_reply(family(&command)) {
                    self.on_failed(req);
                }
            }
            Message::DevInfo { what, value } => {
                self.take_reply("devinfo");
                match what.as_str() {
                    "productname" => {
                        self.product = Some(value);
                        self.choose_profile();
                    }
                    "version" => {
                        self.firmware = Some(value);
                        self.send_identity();
                    }
                    "devicename" => {
                        let name = value.trim();
                        self.device_name = (!name.is_empty()).then(|| name.to_string());
                    }
                    _ => {}
                }
            }
            Message::DevStatus { .. } => {
                self.take_reply("devstatus");
            }
            Message::Param {
                status,
                address,
                x,
                y,
                value,
            } => {
                let req = if status == Status::Ok {
                    self.take_reply("get")
                } else {
                    None
                };
                self.on_param(&address, x, y, value, status, req);
            }
            Message::SceneCurrent {
                status,
                list,
                number,
                ..
            } => {
                if status == Status::Ok {
                    if let Some(Req::SceneCurrent) = self.take_reply("sscurrent") {
                        self.queue_scene_info(&list, &number, false, true);
                    }
                } else {
                    self.on_scene_notify(&list, &number);
                }
            }
            Message::SceneInfo {
                list: _,
                number,
                title,
            } => {
                let recalled = matches!(
                    self.take_reply("ssinfo"),
                    Some(Req::SceneInfo { recalled: true })
                );
                self.w.emit(ConsoleEvent::Scene {
                    number,
                    title,
                    recalled,
                });
            }
            Message::Other { status, command } => {
                if status == Status::Ok {
                    self.take_reply(family(&command));
                }
            }
        }
    }

    /// A request got no reply: a snapshot request is tried once more; when the console
    /// answers none of the first few, the snapshot is abandoned instead of taking minutes.
    fn on_timeout(&mut self, p: Pending) {
        if let Req::Get { key, retried } = p.req {
            if !self.sweep_answered {
                self.sweep_silent += 1;
                if self.sweep_silent >= SILENT_GIVE_UP {
                    self.abandon_sweep();
                    return;
                }
            }
            if !retried {
                self.queue
                    .push_front((p.line, Req::Get { key, retried: true }));
                return;
            }
        }
        self.on_failed(p.req);
    }

    fn abandon_sweep(&mut self) {
        self.queue.retain(|(_, r)| !matches!(r, Req::Get { .. }));
        self.inflight.retain(|p| !matches!(p.req, Req::Get { .. }));
        self.names_unanswered = true;
        if let Some(s) = &mut self.sweep {
            s.remaining = 0;
        }
        self.finish_sweep();
    }

    fn on_failed(&mut self, req: Req) {
        match req {
            Req::DevInfo => {
                if self.profile.is_none() {
                    self.choose_profile();
                } else {
                    self.send_identity();
                }
            }
            Req::Get { key, .. } => self.sweep_step(key),
            Req::SceneInfo { recalled: true } => {
                // Recalled, but the title is unknown: still worth a marker.
                if let Some((number, _)) = self.last_scene.clone() {
                    self.w.emit(ConsoleEvent::Scene {
                        number,
                        title: String::new(),
                        recalled: true,
                    });
                }
            }
            _ => {}
        }
    }

    fn send_identity(&mut self) {
        if self.identity_sent || self.profile.is_none() {
            return;
        }
        self.identity_sent = true;
        let model = self.model_name().unwrap_or_else(|| "Console".into());
        self.w.emit(ConsoleEvent::Identity {
            model,
            firmware: self.firmware.clone(),
            product: self.product.clone().unwrap_or_default(),
            device_name: self.device_name.clone(),
        });
    }

    fn choose_profile(&mut self) {
        if self.profile.is_some() {
            return;
        }
        let profile = self.w.options.profile.unwrap_or_else(|| {
            self.product
                .as_deref()
                .map_or(&profile::GENERIC, profile::profile_for_product)
        });
        self.profile = Some(profile);
        if self.firmware.is_some() {
            self.send_identity();
        }
        match profile.scenes {
            SceneCommands::Text { lists } => {
                self.queue
                    .push_back(("scpmode sstype \"text\"".into(), Req::Other));
                for l in lists {
                    self.queue
                        .push_back((format!("sscurrentt_ex {l}"), Req::SceneCurrent));
                }
            }
            SceneCommands::Integer { lists } => {
                for l in lists {
                    self.queue
                        .push_back((format!("sscurrent_ex {l}"), Req::SceneCurrent));
                }
            }
        }
        self.start_sweep();
    }

    fn start_sweep(&mut self) {
        let Some(profile) = self.profile else { return };
        if self.sweep.is_some() {
            self.sweep_wanted = true;
            return;
        }
        let mut n = 0;
        let mut pending = BTreeMap::new();
        for kind in &self.w.options.kinds {
            let Some(group) = profile.group(*kind) else {
                continue;
            };
            let (name, color) = (group.name_address(), group.color_address());
            for i in 0..group.count {
                let key = (kind_rank(group.kind), i);
                for address in [&name, &color] {
                    self.queue.push_back((
                        rcp::get(address, i, 0),
                        Req::Get {
                            key,
                            retried: false,
                        },
                    ));
                }
                pending.insert(key, 2);
                n += 2;
            }
        }
        self.sweep = Some(Sweep {
            initial: !self.snapshot_sent,
            remaining: n,
            pending,
            labels: BTreeMap::new(),
        });
        if n == 0 {
            self.finish_sweep();
        }
    }

    /// One label field of channel `key` was read (or could not be). A channel is
    /// reported as soon as both its fields are in, not when the whole sweep ends.
    fn sweep_step(&mut self, key: (u8, u16)) {
        let Some(s) = &mut self.sweep else { return };
        s.remaining = s.remaining.saturating_sub(1);
        let complete = s.pending.get_mut(&key).is_some_and(|left| {
            *left = left.saturating_sub(1);
            *left == 0
        });
        let (initial, done) = (s.initial, s.remaining == 0);
        let label = if complete {
            s.pending.remove(&key);
            s.labels.remove(&key)
        } else {
            None
        };
        if let Some(label) = label {
            self.report(key, label, initial);
        }
        if done {
            self.finish_sweep();
        }
    }

    /// Report a channel read by a sweep: always during the first snapshot, afterwards
    /// only when it changed.
    fn report(&mut self, key: (u8, u16), label: Label, always: bool) {
        if always || self.known.get(&key) != Some(&label) {
            self.w.emit(ConsoleEvent::Channel(meta(key, &label)));
        }
        self.known.insert(key, label);
    }

    fn finish_sweep(&mut self) {
        let Some(sweep) = self.sweep.take() else {
            return;
        };
        // Channels left incomplete (an abandoned sweep): report what was read.
        for (key, label) in sweep.labels {
            self.report(key, label, sweep.initial);
        }
        if sweep.initial {
            self.snapshot_sent = true;
            let model = self.model_name().unwrap_or_else(|| "console".into());
            let fw = self
                .firmware
                .as_deref()
                .map(|f| format!(", firmware {f}"))
                .unwrap_or_default();
            let count = self.known.len();
            let endpoint = self.w.endpoint();
            let what = if self.names_unanswered && count == 0 {
                "connected, but the console did not answer channel name requests".to_string()
            } else {
                format!("{count} channel names in sync")
            };
            self.w.set_state(
                ConsoleState::Connected,
                format!("{model}{fw} at {endpoint}: {what}"),
            );
        }
        if std::mem::take(&mut self.sweep_wanted) {
            self.start_sweep();
        }
    }

    fn on_param(
        &mut self,
        address: &str,
        x: u32,
        _y: u32,
        value: String,
        status: Status,
        req: Option<Req>,
    ) {
        let sweep_key = match req {
            Some(Req::Get { key, .. }) => Some(key),
            _ => None,
        };
        let in_sweep = sweep_key.is_some();
        if in_sweep {
            self.sweep_answered = true;
        }
        let resolved = self.profile.and_then(|p| p.group_for_address(address));
        if let (Some((group, field)), Ok(index)) = (resolved, u16::try_from(x))
            && index < group.count
            && self.w.options.kinds.contains(&group.kind)
        {
            let key = (kind_rank(group.kind), index);
            let set = |l: &mut Label| match field {
                LabelField::Name => l.name = Some(value.clone()),
                LabelField::Color => l.color = Some(value.clone()),
            };
            // A channel the current sweep is still reading collects the value; one
            // already reported (by this sweep or an earlier one) takes a notification
            // as a change right away.
            let collecting = match &mut self.sweep {
                Some(s) if s.pending.contains_key(&key) => {
                    if in_sweep || status == Status::Notify {
                        set(s.labels.entry(key).or_default());
                    }
                    true
                }
                _ => false,
            };
            if status == Status::Notify
                && !collecting
                && (self.snapshot_sent || self.known.contains_key(&key))
            {
                let entry = self.known.entry(key).or_default();
                let before = entry.clone();
                set(entry);
                if *entry != before {
                    let m = meta(key, entry);
                    self.w.emit(ConsoleEvent::Channel(m));
                }
            }
        }
        if let Some(key) = sweep_key {
            self.sweep_step(key);
        }
    }

    fn on_scene_notify(&mut self, list: &str, number: &str) {
        let now = Instant::now();
        if let Some((last, at)) = &self.last_scene
            && rcp::same_scene_number(last, number)
            && now.duration_since(*at) < SCENE_DEDUPE
        {
            return;
        }
        self.last_scene = Some((number.to_string(), now));
        self.queue_scene_info(list, number, true, true);
        // A recall can change channel names and colours: read them again.
        if self.snapshot_sent || self.sweep.is_some() {
            self.start_sweep();
        }
    }

    fn queue_scene_info(&mut self, list: &str, number: &str, recalled: bool, urgent: bool) {
        let cmd = match self.profile.map(|p| p.scenes) {
            Some(SceneCommands::Integer { .. }) => "ssinfo_ex",
            _ => "ssinfot_ex",
        };
        let item = (
            format!("{cmd} {list} {number}"),
            Req::SceneInfo { recalled },
        );
        if urgent {
            self.queue.push_front(item);
        } else {
            self.queue.push_back(item);
        }
    }
}

fn meta(key: (u8, u16), label: &Label) -> ChannelMeta {
    let color = label.color.as_deref().and_then(profile::color_for);
    ChannelMeta {
        source: ConsoleSource {
            kind: rank_kind(key.0),
            index: key.1,
        },
        name: label.name.clone(),
        color: color.map(|c| c.rgb),
        color_name: color
            .map(|c| c.name.to_string())
            .or_else(|| label.color.clone()),
    }
}
