//! Asking one address whether it is a Yamaha console.
//!
//! The probe connects to the RCP port and sends `devinfo productname`. Only a reply of
//! exactly the form `OK devinfo productname "<name>"` counts; anything else (no
//! reply, an `ERROR`, another protocol's banner, binary data) means "not a console"
//! and the connection is closed at once. A console then gets `devinfo version` and
//! `devinfo devicename` (both read-only, both sent by the Bitfocus Companion module to
//! every DM console it controls) and the connection is closed: the console accepts
//! only a few RCP clients, so a probe never stays connected.

use super::net;
use crate::rcp;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// Longest reply line accepted from an unknown server.
const MAX_REPLY: usize = 512;
/// Lines that may precede the reply (an `RCP` console sends none, but a `NOTIFY`
/// arriving at the wrong moment must not hide a console).
const MAX_LINES: usize = 4;

/// What a console said about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeReply {
    pub product: String,
    pub version: Option<String>,
    pub device_name: Option<String>,
}

/// The value of a reply `OK devinfo <what> "<value>"`; `None` for any other line or an
/// empty value.
pub fn devinfo_reply(line: &str, what: &str) -> Option<String> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let tokens = rcp::tokenize(line)?;
    match tokens.as_slice() {
        [ok, cmd, field, value]
            if !ok.quoted
                && ok.text == "OK"
                && !cmd.quoted
                && cmd.text == "devinfo"
                && !field.quoted
                && field.text == what
                && value.quoted =>
        {
            let v = value.text.trim();
            (!v.is_empty()).then(|| v.to_string())
        }
        _ => None,
    }
}

/// Whether `line` is the console refusing a `devinfo` request.
fn devinfo_error(line: &str) -> bool {
    line.starts_with("ERROR devinfo")
}

/// Reads LF-terminated lines with an overall deadline.
struct Lines {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Lines {
    /// The next line, or `None` on timeout, close, oversize or non-ASCII data.
    fn next(&mut self, until: Instant) -> Option<String> {
        loop {
            if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                let line = &line[..line.len() - 1];
                if !line.is_ascii() {
                    return None;
                }
                return Some(String::from_utf8_lossy(line).into_owned());
            }
            if self.buf.len() > MAX_REPLY {
                return None;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left < Duration::from_millis(1) {
                return None;
            }
            self.stream.set_read_timeout(Some(left)).ok()?;
            let mut chunk = [0u8; 256];
            match self.stream.read(&mut chunk) {
                Ok(0) => return None,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }
}

/// Probe `addr`. `interface` pins the connection to an interface on macOS (0: let
/// the routing table decide). Nothing is left open when this returns, and it returns
/// by `deadline` at the latest (plus scheduling noise).
pub fn probe(
    addr: SocketAddr,
    interface: u32,
    connect_timeout: Duration,
    reply_timeout: Duration,
    deadline: Instant,
) -> Option<ProbeReply> {
    let left = deadline.saturating_duration_since(Instant::now());
    let timeout = connect_timeout.min(left);
    if timeout < Duration::from_millis(5) {
        return None;
    }
    let stream = net::connect(addr, interface, timeout).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let result = conversation(&stream, reply_timeout, deadline);
    let _ = stream.shutdown(Shutdown::Both);
    result
}

fn conversation(
    stream: &TcpStream,
    reply_timeout: Duration,
    deadline: Instant,
) -> Option<ProbeReply> {
    let mut writer = stream.try_clone().ok()?;
    let mut lines = Lines {
        stream: stream.try_clone().ok()?,
        buf: Vec::new(),
    };
    writer.write_all(b"devinfo productname\n").ok()?;
    let until = (Instant::now() + reply_timeout).min(deadline);
    let mut product = None;
    for _ in 0..MAX_LINES {
        let line = lines.next(until)?;
        if let Some(p) = devinfo_reply(&line, "productname") {
            product = Some(p);
            break;
        }
        // Only an RCP notification may come first; anything else is not a console.
        if !line.starts_with("NOTIFY ") {
            return None;
        }
    }
    let product = product?;
    let mut reply = ProbeReply {
        product,
        version: None,
        device_name: None,
    };
    // A console: two more read-only questions, answered in order.
    if writer
        .write_all(b"devinfo version\ndevinfo devicename\n")
        .is_err()
    {
        return Some(reply);
    }
    let until = (Instant::now() + reply_timeout).min(deadline);
    let mut answered = 0;
    for _ in 0..MAX_LINES + 2 {
        let Some(line) = lines.next(until) else { break };
        if let Some(v) = devinfo_reply(&line, "version") {
            reply.version = Some(v);
            answered += 1;
        } else if let Some(n) = devinfo_reply(&line, "devicename") {
            reply.device_name = Some(n);
            answered += 1;
        } else if devinfo_error(&line) {
            answered += 1;
        }
        if answered >= 2 {
            break;
        }
    }
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_exact_devinfo_replies() {
        assert_eq!(
            devinfo_reply("OK devinfo productname \"DM5C\"", "productname").as_deref(),
            Some("DM5C")
        );
        assert_eq!(
            devinfo_reply("OK devinfo productname \"DM5 Compact\"\r", "productname").as_deref(),
            Some("DM5 Compact")
        );
        assert_eq!(
            devinfo_reply("OK devinfo version \"V2.00\"", "version").as_deref(),
            Some("V2.00")
        );
        for bad in [
            "OK devinfo productname DM5C",              // unquoted
            "OK devinfo productname \"\"",              // empty
            "OK devinfo version \"V2.00\"",             // other field
            "OKM devinfo productname \"DM5C\"",         // not a plain OK
            "ERROR devinfo productname UnknownCommand", // refused
            "NOTIFY devinfo productname \"DM5C\"",      // not a reply
            "OK devinfo productname \"DM5C\" extra",    // trailing token
            "SSH-2.0-OpenSSH_9.6",                      // another protocol
            "HTTP/1.1 400 Bad Request",
            "OK devinfo productname \"unterminated",
            "",
        ] {
            assert_eq!(devinfo_reply(bad, "productname"), None, "{bad}");
        }
    }
}
