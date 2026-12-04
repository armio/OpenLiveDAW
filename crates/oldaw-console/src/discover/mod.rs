//! Finding Yamaha consoles on the local network ("Find console").
//!
//! Candidate addresses come from, in this order:
//!
//! 1. addresses given by the caller ([`DiscoverOptions::extra`]; tests, simulators);
//! 2. the hosts the system already knows: the ARP / neighbour table (macOS `arp -an`,
//!    Linux `/proc/net/arp`). This is how a console on a link-local `169.254.x.x`
//!    address is found, since that network is far too large to sweep;
//! 3. every host of each small local network (`/24` or narrower) on interfaces that
//!    are up and not loopback;
//! 4. hosts that answer an mDNS / DNS-SD query, and hosts that show up in the ARP table
//!    after one broadcast ping on each larger network (both best effort, see
//!    [`net::broadcast_ping`] and [`mdns`]).
//!
//! Each candidate is probed on the RCP port with at most
//! [`DiscoverOptions::max_in_flight`] connections at a time (see [`probe`] for exactly
//! what is sent). Discovery opens its own short connections and never touches a
//! running [`crate::ConsoleLink`].
//!
//! [`discover`] blocks until the deadline; [`Discovery`] runs in the background,
//! reports consoles as they are found and can be cancelled.

pub mod mdns;
pub mod net;
pub mod probe;

use crate::RCP_PORT;
use crate::profile::{self, ModelProfile};
use net::Interface;
use std::collections::{HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How to search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoverOptions {
    /// RCP port probed on discovered hosts.
    pub port: u16,
    /// The whole search ends by then.
    pub deadline: Duration,
    /// Per-candidate TCP connect timeout.
    pub connect_timeout: Duration,
    /// How long a connected candidate has to answer.
    pub reply_timeout: Duration,
    /// Connections at most in flight at once.
    pub max_in_flight: usize,
    /// Use the ARP / neighbour table.
    pub neighbours: bool,
    /// Sweep every host of small local networks.
    pub local_networks: bool,
    /// Ask over mDNS / DNS-SD and broadcast-ping larger networks.
    pub mdns: bool,
    /// Probed first, exactly as given (address and port).
    pub extra: Vec<SocketAddr>,
}

impl Default for DiscoverOptions {
    fn default() -> Self {
        DiscoverOptions {
            port: RCP_PORT,
            deadline: Duration::from_secs(3),
            connect_timeout: Duration::from_millis(300),
            reply_timeout: Duration::from_millis(600),
            max_in_flight: 64,
            neighbours: true,
            local_networks: true,
            mdns: true,
            extra: Vec::new(),
        }
    }
}

impl DiscoverOptions {
    /// Only the given addresses (tests, a simulated console): no system tables, no
    /// network sweep, no multicast.
    pub fn only(extra: Vec<SocketAddr>) -> Self {
        DiscoverOptions {
            neighbours: false,
            local_networks: false,
            mdns: false,
            extra,
            ..DiscoverOptions::default()
        }
    }
}

/// Where a candidate address came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CandidateSource {
    /// Given by the caller.
    Extra,
    /// The system's ARP / neighbour table.
    Neighbour,
    /// A host of a local network.
    Network,
    /// Answered the mDNS query.
    Mdns,
}

impl CandidateSource {
    pub fn describe(self) -> &'static str {
        match self {
            CandidateSource::Extra => "given address",
            CandidateSource::Neighbour => "known neighbor",
            CandidateSource::Network => "network scan",
            CandidateSource::Mdns => "Bonjour",
        }
    }
}

/// A console that answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundConsole {
    pub address: IpAddr,
    pub port: u16,
    /// `devinfo productname`, e.g. `"DM5C"`.
    pub product: String,
    /// The matching documented profile; `None` when the product is not one the app
    /// knows (it still works with the generic profile).
    pub model: Option<&'static ModelProfile>,
    /// `devinfo version`, e.g. `"V2.00"`.
    pub version: Option<String>,
    /// `devinfo devicename`, the name set on the console, when it reports one.
    pub device_name: Option<String>,
    /// Interface the address was found on, e.g. `"en5"`.
    pub interface: Option<String>,
    pub source: CandidateSource,
}

impl FoundConsole {
    /// `"DM5 Compact"` for a known model, else the product name.
    pub fn model_name(&self) -> String {
        match self.model {
            Some(p) => p.name.to_string(),
            None => self.product.clone(),
        }
    }

    /// `"DM5 Compact · 169.254.145.212 · firmware V2.00"` (port shown when not 49280).
    pub fn summary(&self) -> String {
        let mut s = format!("{} · {}", self.model_name(), self.address);
        if self.port != RCP_PORT {
            s.push_str(&format!(":{}", self.port));
        }
        if let Some(v) = &self.version {
            s.push_str(&format!(" · firmware {v}"));
        }
        s
    }
}

/// Something a running [`Discovery`] learned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryEvent {
    /// What is searched: one line per local network (`"en0 192.168.0.10/24"`,
    /// `"en5 169.254.20.7/16 (known neighbors only)"`). Sent first.
    Scope {
        networks: Vec<String>,
    },
    Found(FoundConsole),
    /// The search is over; no events follow.
    Finished {
        probed: usize,
        cancelled: bool,
    },
}

/// A candidate address to probe.
#[derive(Clone, Debug)]
struct Candidate {
    addr: SocketAddr,
    interface: Option<String>,
    index: u32,
    source: CandidateSource,
}

/// The work queue shared by the producers and the probe workers.
struct Queue {
    items: VecDeque<Candidate>,
    seen: HashSet<SocketAddr>,
    /// Producers still adding candidates.
    producers: usize,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    probed: AtomicUsize,
    /// Own addresses: never probed.
    own: HashSet<Ipv4Addr>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }

    fn push(&self, c: Candidate) {
        if let IpAddr::V4(ip) = c.addr.ip()
            && self.own.contains(&ip)
        {
            return;
        }
        let mut q = self.lock();
        if q.seen.insert(c.addr) {
            q.items.push_back(c);
            self.ready.notify_one();
        }
    }

    fn producer_done(&self) {
        let mut q = self.lock();
        q.producers = q.producers.saturating_sub(1);
        self.ready.notify_all();
    }

    /// The next candidate; `None` when there is nothing left to do.
    fn next(&self) -> Option<Candidate> {
        let mut q = self.lock();
        loop {
            if self.stopped() {
                return None;
            }
            if let Some(c) = q.items.pop_front() {
                return Some(c);
            }
            if q.producers == 0 {
                return None;
            }
            q = self
                .ready
                .wait_timeout(q, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// A search running in the background. Dropping it cancels the search without
/// waiting (the threads end within the connect timeout).
pub struct Discovery {
    events: Receiver<DiscoveryEvent>,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Discovery {
    /// Start searching.
    pub fn start(options: DiscoverOptions) -> std::io::Result<Self> {
        let (tx, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let join = {
            let cancel = cancel.clone();
            std::thread::Builder::new()
                .name("console-discovery".into())
                .spawn(move || run(options, tx, cancel))?
        };
        Ok(Discovery {
            events,
            cancel,
            join: Some(join),
        })
    }

    /// The next event, without waiting.
    pub fn try_recv(&self) -> Option<DiscoveryEvent> {
        self.events.try_recv().ok()
    }

    /// The next event, waiting up to `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<DiscoveryEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// Stop early; a `Finished { cancelled: true }` event follows.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Wait for the search to end and collect what it found.
    pub fn wait(mut self) -> Vec<FoundConsole> {
        let mut found = Vec::new();
        while let Ok(e) = self.events.recv() {
            match e {
                DiscoveryEvent::Found(c) => found.push(c),
                DiscoveryEvent::Finished { .. } => break,
                DiscoveryEvent::Scope { .. } => {}
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        found
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Search and return every console found by the deadline (blocking).
pub fn discover(options: DiscoverOptions) -> Vec<FoundConsole> {
    match Discovery::start(options) {
        Ok(d) => d.wait(),
        Err(e) => {
            log::warn!("console discovery could not start: {e}");
            Vec::new()
        }
    }
}

/// One line per local network for [`DiscoveryEvent::Scope`].
fn scope_lines(interfaces: &[Interface], options: &DiscoverOptions) -> Vec<String> {
    interfaces
        .iter()
        .filter(|i| i.usable())
        .filter_map(|i| {
            let small = net::network_hosts(i.addr, i.prefix()).is_some();
            if small && options.local_networks {
                Some(i.describe())
            } else if options.neighbours || options.mdns {
                Some(format!("{} (known neighbors only)", i.describe()))
            } else {
                None
            }
        })
        .collect()
}

fn run(options: DiscoverOptions, tx: Sender<DiscoveryEvent>, cancel: Arc<AtomicBool>) {
    let started = Instant::now();
    let deadline = started + options.deadline;
    let system = options.neighbours || options.local_networks || options.mdns;
    let interfaces: Vec<Interface> = if system {
        net::interfaces()
            .into_iter()
            .filter(|i| i.usable())
            .collect()
    } else {
        Vec::new()
    };
    let _ = tx.send(DiscoveryEvent::Scope {
        networks: scope_lines(&interfaces, &options),
    });
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            items: VecDeque::new(),
            seen: HashSet::new(),
            producers: 1 + usize::from(options.mdns && !interfaces.is_empty()),
        }),
        ready: Condvar::new(),
        cancel,
        deadline,
        probed: AtomicUsize::new(0),
        own: interfaces.iter().map(|i| i.addr).collect(),
    });

    // Probe workers.
    let workers = options.max_in_flight.max(1);
    let mut handles = Vec::with_capacity(workers);
    for n in 0..workers {
        let (shared, tx, o) = (shared.clone(), tx.clone(), options.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("console-probe-{n}"))
            .spawn(move || worker(&shared, &tx, &o));
        match spawned {
            Ok(h) => handles.push(h),
            Err(e) => {
                log::warn!("console discovery: only {n} probe threads ({e})");
                break;
            }
        }
    }
    if handles.is_empty() {
        let _ = tx.send(DiscoveryEvent::Finished {
            probed: 0,
            cancelled: shared.cancel.load(Ordering::Relaxed),
        });
        return;
    }

    // Slow sources in the background: mDNS answers and hosts that appear in the ARP
    // table after a broadcast ping.
    let slow = if options.mdns && !interfaces.is_empty() {
        let (bg, o, ifs) = (shared.clone(), options.clone(), interfaces.clone());
        let spawned = std::thread::Builder::new()
            .name("console-discovery-mdns".into())
            .spawn(move || {
                slow_sources(&bg, &o, &ifs);
                bg.producer_done();
            });
        if spawned.is_err() {
            shared.producer_done();
        }
        spawned.ok()
    } else {
        None
    };

    // Fast sources, in order of likelihood.
    for addr in &options.extra {
        shared.push(Candidate {
            addr: *addr,
            interface: None,
            index: 0,
            source: CandidateSource::Extra,
        });
    }
    if options.neighbours {
        push_neighbours(&shared, &options, &interfaces);
    }
    if options.local_networks {
        for iface in &interfaces {
            let Some(hosts) = net::network_hosts(iface.addr, iface.prefix()) else {
                continue;
            };
            for ip in hosts {
                shared.push(Candidate {
                    addr: SocketAddr::V4(SocketAddrV4::new(ip, options.port)),
                    interface: Some(iface.name.clone()),
                    index: iface.index,
                    source: CandidateSource::Network,
                });
            }
        }
    }
    shared.producer_done();

    for h in handles {
        let _ = h.join();
    }
    if let Some(h) = slow {
        let _ = h.join();
    }
    let probed = shared.probed.load(Ordering::Relaxed);
    let cancelled = shared.cancel.load(Ordering::Relaxed);
    log::info!(
        "console discovery: {probed} addresses probed in {:.1} s{}",
        started.elapsed().as_secs_f32(),
        if cancelled { " (cancelled)" } else { "" }
    );
    let _ = tx.send(DiscoveryEvent::Finished { probed, cancelled });
}

fn push_neighbours(shared: &Shared, options: &DiscoverOptions, interfaces: &[Interface]) {
    for n in net::neighbours() {
        // Only neighbours on an interface being searched (when the table says which).
        let iface = match &n.interface {
            Some(name) => match interfaces.iter().find(|i| &i.name == name) {
                Some(i) => Some(i),
                None => continue,
            },
            None => None,
        };
        shared.push(Candidate {
            addr: SocketAddr::V4(SocketAddrV4::new(n.ip, options.port)),
            interface: n.interface.clone(),
            index: iface.map_or(0, |i| i.index),
            source: CandidateSource::Neighbour,
        });
    }
}

fn worker(shared: &Shared, tx: &Sender<DiscoveryEvent>, options: &DiscoverOptions) {
    while let Some(c) = shared.next() {
        shared.probed.fetch_add(1, Ordering::Relaxed);
        let Some(reply) = probe::probe(
            c.addr,
            c.index,
            options.connect_timeout,
            options.reply_timeout,
            shared.deadline,
        ) else {
            continue;
        };
        let p = profile::profile_for_product(&reply.product);
        let found = FoundConsole {
            address: c.addr.ip(),
            port: c.addr.port(),
            model: p.documented.then_some(p),
            product: reply.product,
            version: reply.version,
            device_name: reply.device_name,
            interface: c.interface,
            source: c.source,
        };
        log::info!(
            "console discovery: found {} ({})",
            found.summary(),
            c.source.describe()
        );
        if shared.cancel.load(Ordering::Relaxed) {
            return;
        }
        let _ = tx.send(DiscoveryEvent::Found(found));
    }
}

/// mDNS on every interface, plus a broadcast ping on networks too large to sweep and
/// a second look at the ARP table.
fn slow_sources(shared: &Shared, options: &DiscoverOptions, interfaces: &[Interface]) {
    let mut pinged = false;
    if options.neighbours {
        for iface in interfaces {
            if net::network_hosts(iface.addr, iface.prefix()).is_none() {
                pinged |= net::broadcast_ping(iface);
            }
        }
    }
    let sockets: Vec<(UdpSocket, &Interface)> = interfaces
        .iter()
        .filter_map(|i| net::multicast_socket(i).map(|s| (s, i)))
        .collect();
    let id = (std::process::id() & 0xffff) as u16;
    for (s, _) in &sockets {
        let _ = s.set_nonblocking(true);
        let _ = s.send_to(&mdns::query(mdns::SERVICES, id), mdns::GROUP);
    }
    let listen_until = (Instant::now() + Duration::from_millis(700))
        .min(shared.deadline - Duration::from_millis(400).min(options.deadline / 2));
    let mut asked: HashSet<String> = HashSet::new();
    let mut buf = [0u8; 4096];
    while Instant::now() < listen_until && !shared.stopped() {
        let mut idle = true;
        for (s, iface) in &sockets {
            while let Ok((n, from)) = s.recv_from(&mut buf) {
                idle = false;
                let SocketAddr::V4(from) = from else { continue };
                let Some(targets) = mdns::ptr_targets(&buf[..n]) else {
                    continue;
                };
                shared.push(Candidate {
                    addr: SocketAddr::V4(SocketAddrV4::new(*from.ip(), options.port)),
                    interface: Some(iface.name.clone()),
                    index: iface.index,
                    source: CandidateSource::Mdns,
                });
                for t in targets {
                    if mdns::looks_like_yamaha(&t) && asked.insert(t.clone()) {
                        log::info!("console discovery: mDNS service type {t} from {from}");
                        let _ = s.send_to(&mdns::query(&t, id), mdns::GROUP);
                    }
                }
            }
        }
        if idle {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    if pinged && !shared.stopped() {
        push_neighbours(shared, options, interfaces);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(port: u16, version: Option<&str>) -> FoundConsole {
        let p = profile::profile_for_product("DM5C");
        FoundConsole {
            address: "169.254.145.212".parse().unwrap(),
            port,
            product: "DM5C".into(),
            model: Some(p),
            version: version.map(str::to_string),
            device_name: None,
            interface: Some("en5".into()),
            source: CandidateSource::Neighbour,
        }
    }

    #[test]
    fn summaries_read_like_the_setup_rows() {
        assert_eq!(
            found(RCP_PORT, Some("V2.00")).summary(),
            "DM5 Compact · 169.254.145.212 · firmware V2.00"
        );
        assert_eq!(
            found(50000, None).summary(),
            "DM5 Compact · 169.254.145.212:50000"
        );
        let mut odd = found(RCP_PORT, None);
        odd.model = None;
        odd.product = "TF5".into();
        assert_eq!(odd.model_name(), "TF5");
    }

    #[test]
    fn scope_marks_large_networks() {
        let ifs = vec![
            Interface {
                name: "en0".into(),
                index: 4,
                addr: Ipv4Addr::new(192, 168, 0, 10),
                netmask: Ipv4Addr::new(255, 255, 255, 0),
                up: true,
                loopback: false,
            },
            Interface {
                name: "en5".into(),
                index: 9,
                addr: Ipv4Addr::new(169, 254, 20, 7),
                netmask: Ipv4Addr::new(255, 255, 0, 0),
                up: true,
                loopback: false,
            },
            Interface {
                name: "lo0".into(),
                index: 1,
                addr: Ipv4Addr::LOCALHOST,
                netmask: Ipv4Addr::new(255, 0, 0, 0),
                up: true,
                loopback: true,
            },
        ];
        assert_eq!(
            scope_lines(&ifs, &DiscoverOptions::default()),
            vec![
                "en0 192.168.0.10/24".to_string(),
                "en5 169.254.20.7/16 (known neighbors only)".to_string()
            ]
        );
        assert!(scope_lines(&ifs, &DiscoverOptions::only(vec![])).is_empty());
    }
}
