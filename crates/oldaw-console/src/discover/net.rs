//! What the operating system knows about the local network: interfaces with their IPv4
//! networks (`getifaddrs`), the ARP / neighbour table, and two small socket helpers
//! (a TCP connect pinned to one interface, a broadcast ping that makes quiet hosts
//! show up in the ARP table). Everything here is best effort: a failure yields an
//! empty list, never an error, because discovery must work with whatever is left.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

/// One IPv4 address of a network interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// System name, e.g. `"en5"` (macOS) or `"eth0"` (Linux).
    pub name: String,
    /// Interface index (`if_nametoindex`), 0 when unknown.
    pub index: u32,
    pub addr: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub up: bool,
    pub loopback: bool,
}

impl Interface {
    /// Prefix length of the netmask (`24` for `255.255.255.0`).
    pub fn prefix(&self) -> u8 {
        u32::from(self.netmask).leading_ones() as u8
    }

    /// The network address (`192.168.0.0` for `192.168.0.10/24`).
    pub fn network(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.addr) & u32::from(self.netmask))
    }

    /// The directed broadcast address of the network.
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.addr) | !u32::from(self.netmask))
    }

    /// Up, not loopback, with a real address: worth searching.
    pub fn usable(&self) -> bool {
        self.up && !self.loopback && !self.addr.is_unspecified() && !self.addr.is_loopback()
    }

    /// `"en5 169.254.20.7/16"`.
    pub fn describe(&self) -> String {
        format!("{} {}/{}", self.name, self.addr, self.prefix())
    }
}

/// A host the system has recently talked to (an ARP / neighbour table entry).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neighbour {
    pub ip: Ipv4Addr,
    /// Interface the entry belongs to, when the table says.
    pub interface: Option<String>,
}

/// Every host address of the network `addr/prefix`, without the network and
/// broadcast addresses and without `addr` itself. `None` when the network is larger
/// than `/24` (more than 254 hosts): such networks are only searched through their
/// known neighbours.
pub fn network_hosts(addr: Ipv4Addr, prefix: u8) -> Option<Vec<Ipv4Addr>> {
    if !(24..=32).contains(&prefix) {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    let own = u32::from(addr);
    let network = own & mask;
    let last = network | !mask;
    let hosts: Vec<Ipv4Addr> = match prefix {
        32 => Vec::new(),
        // RFC 3021 point-to-point: both addresses are hosts.
        31 => vec![network, last],
        _ => (network + 1..last).collect(),
    }
    .into_iter()
    .filter(|&h| h != own)
    .map(Ipv4Addr::from)
    .collect();
    Some(hosts)
}

/// An address worth probing: not multicast, broadcast, unspecified or loopback.
pub fn plausible_host(ip: Ipv4Addr) -> bool {
    !(ip.is_multicast() || ip.is_broadcast() || ip.is_unspecified() || ip.is_loopback())
        && ip.octets()[3] != 255
        && ip.octets()[3] != 0
}

/// Parse macOS / BSD `arp -an` output:
///
/// ```text
/// ? (169.254.145.212) at 0:a0:de:4b:12:7 on en5 [ethernet]
/// ? (192.168.0.1) at (incomplete) on en0 ifscope [ethernet]
/// ```
///
/// Incomplete entries, broadcast/multicast entries and malformed lines are skipped.
pub fn parse_arp_an(text: &str) -> Vec<Neighbour> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(open) = line.find('(') else { continue };
        let Some(close) = line[open..].find(')').map(|i| open + i) else {
            continue;
        };
        let Ok(ip) = line[open + 1..close].trim().parse::<Ipv4Addr>() else {
            continue;
        };
        let rest = &line[close + 1..];
        let mut words = rest.split_whitespace();
        if words.next() != Some("at") {
            continue;
        }
        let Some(mac) = words.next() else { continue };
        if mac.starts_with('(') || mac.eq_ignore_ascii_case("ff:ff:ff:ff:ff:ff") {
            continue; // (incomplete) or broadcast
        }
        let interface = if words.next() == Some("on") {
            words.next().map(str::to_string)
        } else {
            None
        };
        if plausible_host(ip) {
            out.push(Neighbour { ip, interface });
        }
    }
    out
}

/// Parse Linux `/proc/net/arp`:
///
/// ```text
/// IP address       HW type     Flags       HW address            Mask     Device
/// 192.168.0.1      0x1         0x2         00:11:22:33:44:55     *        eth0
/// ```
///
/// Entries without the "complete" flag (0x2) or with an all-zero address are skipped.
pub fn parse_proc_net_arp(text: &str) -> Vec<Neighbour> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let Ok(ip) = cols[0].parse::<Ipv4Addr>() else {
            continue;
        };
        let flags = u32::from_str_radix(cols[2].trim_start_matches("0x"), 16).unwrap_or(0);
        if flags & 0x2 == 0 || cols[3] == "00:00:00:00:00:00" {
            continue;
        }
        if plausible_host(ip) {
            out.push(Neighbour {
                ip,
                interface: Some(cols[5].to_string()),
            });
        }
    }
    out
}

/// The current ARP / neighbour table (macOS: `/usr/sbin/arp -an`; Linux:
/// `/proc/net/arp`; elsewhere empty).
pub fn neighbours() -> Vec<Neighbour> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/net/arp")
            .map(|t| parse_proc_net_arp(&t))
            .unwrap_or_default()
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        // `-n`: no name lookups, so this returns at once.
        std::process::Command::new("/usr/sbin/arp")
            .arg("-an")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map(|o| parse_arp_an(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        Vec::new()
    }
}

/// IPv4 addresses of every interface (`getifaddrs`). Empty on Windows for now.
pub fn interfaces() -> Vec<Interface> {
    #[cfg(unix)]
    {
        sys::interfaces()
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

/// Connect to `addr` within `timeout`. On macOS a non-zero `interface` index pins the
/// connection to that interface (`IP_BOUND_IF`), so with two link-local interfaces the
/// probe leaves through the one the address was seen on.
pub fn connect(addr: SocketAddr, interface: u32, timeout: Duration) -> io::Result<TcpStream> {
    #[cfg(unix)]
    {
        sys::connect(addr, interface, timeout)
    }
    #[cfg(not(unix))]
    {
        let _ = interface;
        TcpStream::connect_timeout(&addr, timeout)
    }
}

/// Send one ICMP echo request to the broadcast address of `iface`. Hosts that answer
/// must first resolve our address, which puts them in our ARP table, where the next
/// read of [`neighbours`] finds them. Needs no privileges on macOS; on Linux it only
/// works where unprivileged ping sockets are allowed. Returns whether it was sent.
pub fn broadcast_ping(iface: &Interface) -> bool {
    #[cfg(unix)]
    {
        sys::broadcast_ping(iface)
    }
    #[cfg(not(unix))]
    {
        let _ = iface;
        false
    }
}

/// A UDP socket bound to `iface` whose multicast goes out through it (for the mDNS
/// query).
pub fn multicast_socket(iface: &Interface) -> Option<std::net::UdpSocket> {
    let sock = std::net::UdpSocket::bind((iface.addr, 0)).ok()?;
    let _ = sock.set_multicast_ttl_v4(255);
    #[cfg(unix)]
    sys::set_multicast_if(&sock, iface.addr);
    Some(sock)
}

/// ICMP echo request: type 8, code 0, checksum, identifier, sequence, payload.
pub fn echo_request(id: u16, seq: u16) -> Vec<u8> {
    let mut p = vec![8u8, 0, 0, 0];
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&seq.to_be_bytes());
    p.extend_from_slice(b"oldaw-discovery");
    let sum = internet_checksum(&p);
    p[2..4].copy_from_slice(&sum.to_be_bytes());
    p
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for chunk in data.chunks(2) {
        let word = u16::from_be_bytes([chunk[0], *chunk.get(1).unwrap_or(&0)]);
        sum += u32::from(word);
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(unix)]
mod sys {
    use super::Interface;
    use std::ffi::CStr;
    use std::io;
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    fn sockaddr_v4(sa: *const libc::sockaddr) -> Option<Ipv4Addr> {
        if sa.is_null() {
            return None;
        }
        // SAFETY: `sa` points to a sockaddr from getifaddrs; the family is checked
        // before it is read as sockaddr_in.
        unsafe {
            if i32::from((*sa).sa_family) != libc::AF_INET {
                return None;
            }
            let sin = sa as *const libc::sockaddr_in;
            Some(Ipv4Addr::from(u32::from_be((*sin).sin_addr.s_addr)))
        }
    }

    pub fn interfaces() -> Vec<Interface> {
        let mut out = Vec::new();
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: getifaddrs fills `head` with a list we free below with freeifaddrs.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            // SAFETY: `cur` is a node of the list returned by getifaddrs.
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;
            let (Some(addr), Some(netmask)) =
                (sockaddr_v4(ifa.ifa_addr), sockaddr_v4(ifa.ifa_netmask))
            else {
                continue;
            };
            if ifa.ifa_name.is_null() {
                continue;
            }
            // SAFETY: ifa_name is a NUL-terminated string owned by the list.
            let cname = unsafe { CStr::from_ptr(ifa.ifa_name) };
            let name = cname.to_string_lossy().into_owned();
            // SAFETY: plain libc call with a valid C string.
            let index = unsafe { libc::if_nametoindex(cname.as_ptr()) };
            let flags = ifa.ifa_flags as libc::c_int;
            out.push(Interface {
                name,
                index,
                addr,
                netmask,
                up: flags & libc::IFF_UP != 0 && flags & libc::IFF_RUNNING != 0,
                loopback: flags & libc::IFF_LOOPBACK != 0,
            });
        }
        // SAFETY: `head` came from getifaddrs and is freed once.
        unsafe { libc::freeifaddrs(head) };
        out
    }

    fn socket(kind: libc::c_int, proto: libc::c_int) -> io::Result<OwnedFd> {
        // SAFETY: plain socket(2); the descriptor is owned right away.
        let fd = unsafe { libc::socket(libc::AF_INET, kind, proto) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a fresh descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            // No SIGPIPE when writing to a closed connection (macOS has no MSG_NOSIGNAL).
            set_int(&fd, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1);
        }
        // Close-on-exec, so `arp` started by another thread does not inherit it.
        // SAFETY: fcntl on a valid descriptor.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        Ok(fd)
    }

    fn set_int(fd: &impl AsRawFd, level: libc::c_int, name: libc::c_int, value: libc::c_int) {
        // SAFETY: setsockopt with a pointer to a live c_int and its size.
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                level,
                name,
                (&value as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }

    #[allow(unused_variables)]
    fn bind_to_interface(fd: &OwnedFd, index: u32) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if index != 0 {
            set_int(
                fd,
                libc::IPPROTO_IP,
                libc::IP_BOUND_IF,
                index as libc::c_int,
            );
        }
    }

    fn sockaddr_in(ip: Ipv4Addr, port: u16) -> libc::sockaddr_in {
        // SAFETY: sockaddr_in is plain data; all-zero is a valid starting value.
        let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        {
            sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
        }
        sin.sin_family = libc::AF_INET as libc::sa_family_t;
        sin.sin_port = port.to_be();
        sin.sin_addr = libc::in_addr {
            s_addr: u32::from(ip).to_be(),
        };
        sin
    }

    pub fn connect(addr: SocketAddr, interface: u32, timeout: Duration) -> io::Result<TcpStream> {
        let SocketAddr::V4(v4) = addr else {
            return TcpStream::connect_timeout(&addr, timeout);
        };
        let fd = socket(libc::SOCK_STREAM, 0)?;
        bind_to_interface(&fd, interface);
        let raw = fd.as_raw_fd();
        // SAFETY: fcntl on a valid descriptor.
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);
            libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let sin = sockaddr_in(*v4.ip(), v4.port());
        // SAFETY: connect with a valid sockaddr_in and its size.
        let rc = unsafe {
            libc::connect(
                raw,
                (&sin as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(err);
            }
            let deadline = Instant::now() + timeout;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let mut pfd = libc::pollfd {
                    fd: raw,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let ms = left.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
                // SAFETY: poll on one valid pollfd.
                let n = unsafe { libc::poll(&mut pfd, 1, ms) };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e);
                }
                if n > 0 {
                    break;
                }
            }
            let mut so_error: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: getsockopt into a live c_int with its size.
            unsafe {
                libc::getsockopt(
                    raw,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&mut so_error as *mut libc::c_int).cast(),
                    &mut len,
                );
            }
            if so_error != 0 {
                return Err(io::Error::from_raw_os_error(so_error));
            }
        }
        // Back to blocking; reads and writes use timeouts from here on.
        // SAFETY: fcntl on a valid descriptor.
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);
            libc::fcntl(raw, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
        Ok(TcpStream::from(fd))
    }

    pub fn broadcast_ping(iface: &Interface) -> bool {
        let Ok(fd) = socket(libc::SOCK_DGRAM, libc::IPPROTO_ICMP) else {
            return false;
        };
        set_int(&fd, libc::SOL_SOCKET, libc::SO_BROADCAST, 1);
        bind_to_interface(&fd, iface.index);
        let local = sockaddr_in(iface.addr, 0);
        // SAFETY: bind with a valid sockaddr_in and its size.
        let bound = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&local as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        if bound != 0 {
            return false;
        }
        let packet = super::echo_request(std::process::id() as u16, 1);
        let dest = sockaddr_in(iface.broadcast(), 0);
        // SAFETY: sendto with a live buffer and a valid sockaddr_in.
        let sent = unsafe {
            libc::sendto(
                fd.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                0,
                (&dest as *const libc::sockaddr_in).cast(),
                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        };
        sent == packet.len() as isize
    }

    pub fn set_multicast_if(sock: &std::net::UdpSocket, addr: Ipv4Addr) {
        let value = libc::in_addr {
            s_addr: u32::from(addr).to_be(),
        };
        // SAFETY: setsockopt with a pointer to a live in_addr and its size.
        unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_IF,
                (&value as *const libc::in_addr).cast(),
                std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_ARP: &str = "\
? (169.254.145.212) at 0:a0:de:4b:12:7 on en5 [ethernet]
? (169.254.255.255) at ff:ff:ff:ff:ff:ff on en5 [ethernet]
? (192.168.0.1) at (incomplete) on en0 ifscope [ethernet]
? (192.168.0.20) at 3c:22:fb:1:2:3 on en0 ifscope [ethernet]
? (224.0.0.251) at 1:0:5e:0:0:fb on en0 ifscope permanent [ethernet]
router.local (192.168.0.254) at 0:11:22:33:44:55 on en0 ifscope [ethernet]
garbage line
? (not-an-ip) at 0:1:2:3:4:5 on en0 [ethernet]
";

    #[test]
    fn parses_macos_arp_output() {
        let n = parse_arp_an(MAC_ARP);
        let got: Vec<(String, Option<&str>)> = n
            .iter()
            .map(|n| (n.ip.to_string(), n.interface.as_deref()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("169.254.145.212".to_string(), Some("en5")),
                ("192.168.0.20".to_string(), Some("en0")),
                ("192.168.0.254".to_string(), Some("en0")),
            ]
        );
    }

    #[test]
    fn parses_linux_proc_net_arp() {
        let text = "\
IP address       HW type     Flags       HW address            Mask     Device
192.168.10.16    0x1         0x2         00:a0:de:4b:12:07     *        enp3s0
192.168.10.17    0x1         0x0         00:00:00:00:00:00     *        enp3s0
169.254.145.212  0x1         0x2         00:a0:de:4b:12:08     *        enx0
224.0.0.251      0x1         0x6         01:00:5e:00:00:fb     *        enp3s0
short line
";
        let n = parse_proc_net_arp(text);
        assert_eq!(
            n,
            vec![
                Neighbour {
                    ip: "192.168.10.16".parse().unwrap(),
                    interface: Some("enp3s0".into())
                },
                Neighbour {
                    ip: "169.254.145.212".parse().unwrap(),
                    interface: Some("enx0".into())
                },
            ]
        );
        assert!(parse_proc_net_arp("").is_empty());
    }

    #[test]
    fn enumerates_small_networks_only() {
        let me: Ipv4Addr = "192.168.0.10".parse().unwrap();
        let hosts = network_hosts(me, 24).unwrap();
        assert_eq!(hosts.len(), 253);
        assert_eq!(hosts[0], Ipv4Addr::new(192, 168, 0, 1));
        assert_eq!(*hosts.last().unwrap(), Ipv4Addr::new(192, 168, 0, 254));
        assert!(!hosts.contains(&me));
        let hosts = network_hosts(Ipv4Addr::new(10, 0, 0, 5), 30).unwrap();
        assert_eq!(hosts, vec![Ipv4Addr::new(10, 0, 0, 6)]);
        let hosts = network_hosts(Ipv4Addr::new(10, 0, 0, 4), 31).unwrap();
        assert_eq!(hosts, vec![Ipv4Addr::new(10, 0, 0, 5)]);
        assert_eq!(network_hosts(Ipv4Addr::new(10, 0, 0, 4), 32), Some(vec![]));
        // Link-local /16 and other large networks: neighbours only.
        assert_eq!(network_hosts(Ipv4Addr::new(169, 254, 20, 7), 16), None);
        assert_eq!(network_hosts(Ipv4Addr::new(10, 1, 2, 3), 23), None);
    }

    #[test]
    fn interface_helpers() {
        let i = Interface {
            name: "en5".into(),
            index: 7,
            addr: Ipv4Addr::new(169, 254, 20, 7),
            netmask: Ipv4Addr::new(255, 255, 0, 0),
            up: true,
            loopback: false,
        };
        assert_eq!(i.prefix(), 16);
        assert_eq!(i.network(), Ipv4Addr::new(169, 254, 0, 0));
        assert_eq!(i.broadcast(), Ipv4Addr::new(169, 254, 255, 255));
        assert_eq!(i.describe(), "en5 169.254.20.7/16");
        assert!(i.usable());
        let lo = Interface {
            name: "lo0".into(),
            addr: Ipv4Addr::LOCALHOST,
            netmask: Ipv4Addr::new(255, 0, 0, 0),
            loopback: true,
            ..i.clone()
        };
        assert!(!lo.usable());
        let down = Interface { up: false, ..i };
        assert!(!down.usable());
    }

    #[test]
    fn echo_request_checksum_verifies() {
        let p = echo_request(0x1234, 1);
        assert_eq!(p[0], 8);
        assert_eq!(internet_checksum(&p), 0);
    }

    #[test]
    fn this_machine_lists_its_interfaces() {
        // Runs the real getifaddrs; every machine has at least a loopback interface.
        let all = interfaces();
        #[cfg(unix)]
        assert!(all.iter().any(|i| i.loopback), "{all:?}");
        let _ = neighbours();
    }

    #[test]
    fn bound_connect_reaches_a_local_listener_and_reports_refusal() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let s = connect(addr, 0, Duration::from_millis(500)).unwrap();
        assert_eq!(s.peer_addr().unwrap(), addr);
        drop(l);
        assert!(connect(addr, 0, Duration::from_millis(500)).is_err());
    }
}
