//! The smallest useful piece of DNS-SD over multicast DNS (RFC 6762/6763): one PTR
//! query and a parser for the PTR answers that come back.
//!
//! Whether Yamaha DM consoles announce anything over mDNS is not known (not
//! documented; not yet checked with `dns-sd -B _services._dns-sd._udp local.`), so this
//! is only an extra source of candidate addresses: every host that answers is
//! probed on the RCP port like any other candidate.
//!
//! The query is sent from an ephemeral port, which makes it a "legacy unicast" query:
//! responders answer straight to that port (RFC 6762 section 6.7), so no socket has to
//! bind 5353 next to the system's own responder.

use std::net::{Ipv4Addr, SocketAddrV4};

/// The mDNS multicast group and port.
pub const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);

/// "Which service types exist on this network?"
pub const SERVICES: &str = "_services._dns-sd._udp.local";

const TYPE_PTR: u16 = 12;
const CLASS_IN: u16 = 1;

/// A DNS query for the PTR records of `name`.
pub fn query(name: &str, id: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(64);
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0, 0]); // flags: standard query
    p.extend_from_slice(&1u16.to_be_bytes()); // one question
    p.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // no answers, authority, additional
    for label in name.trim_end_matches('.').split('.') {
        let bytes = &label.as_bytes()[..label.len().min(63)];
        p.push(bytes.len() as u8);
        p.extend_from_slice(bytes);
    }
    p.push(0);
    p.extend_from_slice(&TYPE_PTR.to_be_bytes());
    p.extend_from_slice(&CLASS_IN.to_be_bytes());
    p
}

/// The targets of every PTR record in a DNS response (answers and additional
/// records), e.g. `"_http._tcp.local"`. `None` for anything that is not a well-formed
/// response.
pub fn ptr_targets(packet: &[u8]) -> Option<Vec<String>> {
    if packet.len() < 12 || packet[2] & 0x80 == 0 {
        return None; // too short or not a response
    }
    let count = |i: usize| usize::from(u16::from_be_bytes([packet[i], packet[i + 1]]));
    let (qd, an, ns, ar) = (count(4), count(6), count(8), count(10));
    let mut pos = 12;
    for _ in 0..qd {
        let (_, next) = read_name(packet, pos)?;
        pos = next + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an + ns + ar {
        let (_, next) = read_name(packet, pos)?;
        pos = next;
        let header = packet.get(pos..pos + 10)?;
        let rtype = u16::from_be_bytes([header[0], header[1]]);
        let len = usize::from(u16::from_be_bytes([header[8], header[9]]));
        let data = pos + 10;
        packet.get(data..data + len)?;
        if rtype == TYPE_PTR
            && let Some((target, _)) = read_name(packet, data)
        {
            out.push(target);
        }
        pos = data + len;
    }
    Some(out)
}

/// Read a (possibly compressed) domain name at `pos`: the name and the position after
/// it in the record.
fn read_name(packet: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *packet.get(pos)?;
        match len & 0xc0 {
            0x00 => {
                if len == 0 {
                    pos += 1;
                    break;
                }
                let bytes = packet.get(pos + 1..pos + 1 + usize::from(len))?;
                labels.push(String::from_utf8_lossy(bytes).into_owned());
                pos += 1 + usize::from(len);
            }
            0xc0 => {
                let target = usize::from(u16::from_be_bytes([len & 0x3f, *packet.get(pos + 1)?]));
                end.get_or_insert(pos + 2);
                jumps += 1;
                if jumps > 16 {
                    return None; // pointer loop
                }
                pos = target;
            }
            _ => return None,
        }
    }
    Some((labels.join("."), end.unwrap_or(pos)))
}

/// Whether a DNS-SD service type looks like it belongs to a Yamaha console (worth a
/// second query to find the instances).
pub fn looks_like_yamaha(service: &str) -> bool {
    let s = service.to_ascii_lowercase();
    s.contains("yamaha") || s.contains("rcp") || s.contains("_dm7") || s.contains("_dm5")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encodes_the_name() {
        let q = query(SERVICES, 7);
        assert_eq!(&q[..2], &[0, 7]);
        assert_eq!(q[12], 9);
        assert_eq!(&q[13..22], b"_services");
        assert_eq!(&q[q.len() - 4..], &[0, 12, 0, 1]);
    }

    /// A response to the services query with two PTR answers, the second compressed.
    fn response() -> Vec<u8> {
        let mut p = vec![0, 7, 0x84, 0, 0, 1, 0, 2, 0, 0, 0, 0];
        // Question (copied back by legacy-unicast responders).
        let q = query(SERVICES, 7);
        let question = &q[12..];
        p.extend_from_slice(question);
        let services_at = 12u8;
        let ptr = |p: &mut Vec<u8>, rdata: &[u8]| {
            p.extend_from_slice(&[0xc0, services_at]);
            p.extend_from_slice(&[0, 12, 0, 1, 0, 0, 0, 10]);
            p.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            p.extend_from_slice(rdata);
        };
        // "_yamaha-rcp._tcp.local"
        let mut a = Vec::new();
        for l in ["_yamaha-rcp", "_tcp", "local"] {
            a.push(l.len() as u8);
            a.extend_from_slice(l.as_bytes());
        }
        a.push(0);
        ptr(&mut p, &a);
        // "_http._tcp" + pointer to "local" inside the services name (offset 12+10+8+5).
        let mut b = vec![5];
        b.extend_from_slice(b"_http");
        b.push(4);
        b.extend_from_slice(b"_tcp");
        b.extend_from_slice(&[0xc0, 12 + 10 + 8 + 5]);
        ptr(&mut p, &b);
        p
    }

    #[test]
    fn parses_ptr_answers_with_compression() {
        let got = ptr_targets(&response()).unwrap();
        assert_eq!(got, vec!["_yamaha-rcp._tcp.local", "_http._tcp.local"]);
        assert!(looks_like_yamaha(&got[0]));
        assert!(!looks_like_yamaha(&got[1]));
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert_eq!(ptr_targets(&[]), None);
        assert_eq!(ptr_targets(&query(SERVICES, 1)), None); // a query, not a response
        let mut r = response();
        r.truncate(r.len() - 3);
        assert_eq!(ptr_targets(&r), None);
        // Pointer loop.
        let mut l = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0xc0, 12];
        l.extend_from_slice(&[0; 10]);
        assert_eq!(ptr_targets(&l), None);
        for n in 0..200u8 {
            let junk: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37) ^ n).collect();
            let _ = ptr_targets(&junk);
        }
    }
}
