//! Yamaha Remote Control Protocol (RCP) wire format: one ASCII line per message,
//! ended by LF, tokens separated by spaces, strings in double quotes with `\"` and
//! `\\` escapes (Yamaha "Remote Control Protocol Specifications", section 3.1).
//!
//! Replies start with `OK`, `OKM` or `ERROR`; unsolicited change notifications with
//! `NOTIFY`. This module only splits and classifies lines; it never panics on input.

/// Longest line accepted from a console. Longer lines are dropped as malformed.
pub const MAX_LINE: usize = 4096;

/// One token of an RCP line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub text: String,
    /// The token was written in double quotes.
    pub quoted: bool,
}

/// Split a line into tokens. Returns `None` for an unterminated quote or a
/// non-ASCII / control character.
pub fn tokenize(line: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek() == Some(&' ') || chars.peek() == Some(&'\t') {
            chars.next();
        }
        let Some(&c) = chars.peek() else { break };
        if c == '"' {
            chars.next();
            let mut text = String::new();
            loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => text.push(chars.next()?),
                    ch if ch.is_control() => return None,
                    ch => text.push(ch),
                }
            }
            out.push(Token { text, quoted: true });
        } else {
            let mut text = String::new();
            while let Some(&ch) = chars.peek() {
                if ch == ' ' || ch == '\t' {
                    break;
                }
                if ch.is_control() || ch == '"' {
                    return None;
                }
                text.push(ch);
                chars.next();
            }
            out.push(Token {
                text,
                quoted: false,
            });
        }
    }
    if out.iter().any(|t| !t.text.is_ascii()) {
        return None;
    }
    Some(out)
}

/// Quote a string for sending (RCP accepts ASCII only; anything else becomes `?`).
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii() && !c.is_control() => out.push(c),
            _ => out.push('?'),
        }
    }
    out.push('"');
    out
}

/// Kind of a received line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Notify,
    Error,
}

/// A classified line from the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// `OK|NOTIFY get|set <address> <x> <y> <value> [...]`
    Param {
        status: Status,
        address: String,
        x: u32,
        y: u32,
        value: String,
    },
    /// `OK devinfo <what> "<value>"`
    DevInfo { what: String, value: String },
    /// `OK devstatus <what> "<value>"` (also NOTIFY)
    DevStatus { what: String, value: String },
    /// `OK|NOTIFY sscurrent(t)_ex <list> <number>`, `NOTIFY ssrecall(t)_ex <list> <number>`
    SceneCurrent {
        status: Status,
        recall: bool,
        list: String,
        number: String,
    },
    /// `OK ssinfo(t)_ex <list> <number> ... "<title>" ...`
    SceneInfo {
        list: String,
        number: String,
        title: String,
    },
    /// `ERROR <command> <code>`
    Error { command: String, code: String },
    /// Any other well-formed `OK` / `NOTIFY` line (for example `OK scpmode ...`).
    Other { status: Status, command: String },
}

/// Classify one line (without its LF). `None` means malformed.
pub fn parse(line: &str) -> Option<Message> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.len() > MAX_LINE {
        return None;
    }
    let tokens = tokenize(line)?;
    let first = tokens.first()?;
    if first.quoted {
        return None;
    }
    let status = match first.text.as_str() {
        "OK" | "OKM" => Status::Ok,
        "NOTIFY" => Status::Notify,
        "ERROR" => Status::Error,
        _ => return None,
    };
    let command = tokens.get(1).filter(|t| !t.quoted)?.text.clone();
    let rest = &tokens[2..];
    if status == Status::Error {
        return Some(Message::Error {
            command,
            code: rest.first().map(|t| t.text.clone()).unwrap_or_default(),
        });
    }
    let msg = match command.as_str() {
        "get" | "set" => {
            if rest.len() < 4 {
                return None;
            }
            Message::Param {
                status,
                address: rest[0].text.clone(),
                x: rest[1].text.parse().ok()?,
                y: rest[2].text.parse().ok()?,
                value: rest[3].text.clone(),
            }
        }
        "devinfo" | "devstatus" => {
            let what = rest.first()?.text.clone();
            let value = rest.get(1).map(|t| t.text.clone()).unwrap_or_default();
            if command == "devinfo" {
                Message::DevInfo { what, value }
            } else {
                Message::DevStatus { what, value }
            }
        }
        "sscurrent_ex" | "sscurrentt_ex" | "ssrecall_ex" | "ssrecallt_ex" => {
            if rest.len() < 2 {
                return None;
            }
            Message::SceneCurrent {
                status,
                recall: command.starts_with("ssrecall"),
                list: rest[0].text.clone(),
                number: rest[1].text.clone(),
            }
        }
        "ssinfo_ex" | "ssinfot_ex" => {
            if rest.len() < 2 {
                return None;
            }
            let number = rest[1].text.clone();
            // Observed layouts (third-party clients disagree): `<n> "<n>" "<title>" ...`,
            // `"<n>" "<title>" ...` and `<n> "<title>" ...`. Skip a repeat of the number.
            let mut i = 2;
            if rest
                .get(i)
                .is_some_and(|t| same_scene_number(&t.text, &number))
            {
                i += 1;
            }
            let title = rest.get(i).map(|t| t.text.clone()).unwrap_or_default();
            Message::SceneInfo {
                list: rest[0].text.clone(),
                number,
                title,
            }
        }
        _ => Message::Other { status, command },
    };
    Some(msg)
}

/// `"12"`, `"12.00"` and `"12.0"` name the same scene.
pub fn same_scene_number(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => (x - y).abs() < 1e-9,
        _ => false,
    }
}

/// Scene number for display: `"12.00"` becomes `"12"`, `"12.50"` stays.
pub fn display_scene_number(n: &str) -> String {
    match n.strip_suffix(".00").or_else(|| n.strip_suffix(".0")) {
        Some(whole) if !whole.is_empty() => whole.to_string(),
        _ => n.to_string(),
    }
}

/// `get <address> <x> <y>`
pub fn get(address: &str, x: u16, y: u16) -> String {
    format!("get {address} {x} {y}")
}

/// `set <address> <x> <y> "<value>"`
pub fn set_string(address: &str, x: u16, y: u16, value: &str) -> String {
    format!("set {address} {x} {y} {}", quote(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_quotes_and_escapes() {
        let t = tokenize(r#"OK get MIXER:Current/InCh/Label/Name 0 0 "Lead \"Vox\" \\1""#).unwrap();
        assert_eq!(t.len(), 6);
        assert_eq!(t[5].text, r#"Lead "Vox" \1"#);
        assert!(t[5].quoted);
        assert!(tokenize(r#"OK get "open"#).is_none());
        assert!(tokenize("OK get caf\u{e9}").is_none());
    }

    #[test]
    fn quote_round_trips() {
        let q = quote(r#"a "b" \c"#);
        let t = tokenize(&q).unwrap();
        assert_eq!(t[0].text, r#"a "b" \c"#);
        assert_eq!(quote("Grüße"), "\"Gr??e\"");
    }

    #[test]
    fn parses_params() {
        let m = parse(r#"NOTIFY set MIXER:Current/InCh/Label/Color 3 0 "SkyBlue""#).unwrap();
        assert_eq!(
            m,
            Message::Param {
                status: Status::Notify,
                address: "MIXER:Current/InCh/Label/Color".into(),
                x: 3,
                y: 0,
                value: "SkyBlue".into()
            }
        );
        let m = parse("OK get MIXER:Current/InCh/Label/Name 0 0 \"\"\r").unwrap();
        assert!(matches!(m, Message::Param { value, .. } if value.is_empty()));
        assert!(parse("OK get MIXER:Current/InCh/Label/Name zero 0 \"x\"").is_none());
        assert!(parse("OK get MIXER:Current/InCh/Label/Name 0").is_none());
    }

    #[test]
    fn parses_scenes_in_every_layout() {
        for line in [
            r#"OK ssinfot_ex scene_a 12.00 "12.00" "Encore" "comment" """#,
            r#"OK ssinfot_ex scene_a "12.00" "Encore" "comment""#,
            r#"OK ssinfo_ex scene_a 12 "Encore" "comment""#,
        ] {
            match parse(line).unwrap() {
                Message::SceneInfo {
                    list,
                    title,
                    number,
                } => {
                    assert_eq!(list, "scene_a");
                    assert_eq!(title, "Encore", "{line}");
                    assert!(same_scene_number(&number, "12"));
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(
            parse("NOTIFY sscurrentt_ex scene_a 4.00").unwrap(),
            Message::SceneCurrent {
                status: Status::Notify,
                recall: false,
                list: "scene_a".into(),
                number: "4.00".into()
            }
        );
        assert_eq!(display_scene_number("4.00"), "4");
        assert_eq!(display_scene_number("4.50"), "4.50");
    }

    #[test]
    fn errors_and_garbage() {
        assert_eq!(
            parse("ERROR get UnknownAddress").unwrap(),
            Message::Error {
                command: "get".into(),
                code: "UnknownAddress".into()
            }
        );
        for junk in ["", "hello", "\"OK\" get", "OK", "\u{0}\u{1}", "OK get \"x"] {
            assert!(parse(junk).is_none(), "{junk:?}");
        }
        assert!(parse(&"x".repeat(MAX_LINE + 1)).is_none());
    }
}
