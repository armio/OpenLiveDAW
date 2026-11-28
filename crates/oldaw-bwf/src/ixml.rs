//! Minimal iXML document builder.
//!
//! iXML (<http://www.ixml.info>) is the de-facto metadata chunk of location and live
//! recorders. DAWs and dailies tools read track names, take/scene and the time stamp
//! from it. Unlike `bext`, it is UTF-8, so track names keep their accents here.

use std::fmt::Write;

/// One audio channel of the file.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct IxmlTrack {
    /// One-based channel number on the recorder (the track number).
    pub channel_index: u32,
    /// One-based position of the channel inside this file (1 for mono files).
    pub interleave_index: u32,
    pub name: String,
    /// Optional role, e.g. `"L"`, `"R"`, `"M"`.
    pub function: String,
}

/// Content of an iXML chunk for one file of a take.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct IxmlInfo {
    pub project: String,
    pub scene: String,
    pub take: String,
    pub tape: String,
    pub note: String,
    /// Unique id of this file.
    pub file_uid: String,
    /// Id shared by all files recorded in the same take.
    pub family_uid: String,
    pub family_name: String,
    /// Number of files in the family.
    pub total_files: u32,
    /// One-based index of this file within the family.
    pub file_index: u32,
    pub sample_rate: u32,
    pub bit_depth: u16,
    /// Samples since midnight of the first sample (same value as bext TimeReference).
    pub timestamp_samples: u64,
    /// Timecode rate as a fraction, e.g. `(25, 1)` or `(30000, 1001)`.
    pub timecode_rate: (u32, u32),
    pub timecode_drop_frame: bool,
    pub tracks: Vec<IxmlTrack>,
}

/// Escape text for XML element content and drop characters XML 1.0 forbids.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn tag(out: &mut String, indent: usize, name: &str, value: &str) {
    let _ = writeln!(out, "{:indent$}<{name}>{}</{name}>", "", escape(value));
}

/// Build the iXML document.
pub fn build(info: &IxmlInfo) -> String {
    let mut x = String::with_capacity(1024);
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<BWFXML>\n");
    tag(&mut x, 2, "IXML_VERSION", "2.10");
    tag(&mut x, 2, "PROJECT", &info.project);
    tag(&mut x, 2, "SCENE", &info.scene);
    tag(&mut x, 2, "TAKE", &info.take);
    tag(&mut x, 2, "TAPE", &info.tape);
    tag(&mut x, 2, "NOTE", &info.note);
    tag(&mut x, 2, "FILE_UID", &info.file_uid);
    x.push_str("  <FILE_SET>\n");
    tag(&mut x, 4, "TOTAL_FILES", &info.total_files.to_string());
    tag(&mut x, 4, "FAMILY_UID", &info.family_uid);
    tag(&mut x, 4, "FAMILY_NAME", &info.family_name);
    tag(&mut x, 4, "FILE_SET_INDEX", &info.file_index.to_string());
    x.push_str("  </FILE_SET>\n");
    let rate = format!("{}/{}", info.timecode_rate.0, info.timecode_rate.1.max(1));
    x.push_str("  <SPEED>\n");
    tag(&mut x, 4, "MASTER_SPEED", &rate);
    tag(&mut x, 4, "CURRENT_SPEED", &rate);
    tag(&mut x, 4, "TIMECODE_RATE", &rate);
    tag(
        &mut x,
        4,
        "TIMECODE_FLAG",
        if info.timecode_drop_frame {
            "DF"
        } else {
            "NDF"
        },
    );
    tag(&mut x, 4, "FILE_SAMPLE_RATE", &info.sample_rate.to_string());
    tag(&mut x, 4, "AUDIO_BIT_DEPTH", &info.bit_depth.to_string());
    tag(
        &mut x,
        4,
        "DIGITIZER_SAMPLE_RATE",
        &info.sample_rate.to_string(),
    );
    tag(
        &mut x,
        4,
        "TIMESTAMP_SAMPLES_SINCE_MIDNIGHT_HI",
        &(info.timestamp_samples >> 32).to_string(),
    );
    tag(
        &mut x,
        4,
        "TIMESTAMP_SAMPLES_SINCE_MIDNIGHT_LO",
        &(info.timestamp_samples & 0xFFFF_FFFF).to_string(),
    );
    tag(
        &mut x,
        4,
        "TIMESTAMP_SAMPLE_RATE",
        &info.sample_rate.to_string(),
    );
    x.push_str("  </SPEED>\n");
    x.push_str("  <TRACK_LIST>\n");
    tag(&mut x, 4, "TRACK_COUNT", &info.tracks.len().to_string());
    for t in &info.tracks {
        x.push_str("    <TRACK>\n");
        tag(&mut x, 6, "CHANNEL_INDEX", &t.channel_index.to_string());
        tag(
            &mut x,
            6,
            "INTERLEAVE_INDEX",
            &t.interleave_index.to_string(),
        );
        tag(&mut x, 6, "NAME", &t.name);
        tag(&mut x, 6, "FUNCTION", &t.function);
        x.push_str("    </TRACK>\n");
    }
    x.push_str("  </TRACK_LIST>\n</BWFXML>\n");
    x
}

/// Pull the text of the first `<NAME>` inside `<TRACK_LIST>` out of an iXML document
/// (a convenience for importing foreign mono files; not a general XML parser).
pub fn first_track_name(ixml: &str) -> Option<String> {
    let list = &ixml[ixml.find("<TRACK_LIST>")?..];
    let start = list.find("<NAME>")? + "<NAME>".len();
    let end = start + list[start..].find("</NAME>")?;
    let raw = &list[start..end];
    Some(
        raw.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> IxmlInfo {
        IxmlInfo {
            project: "Club Night".into(),
            take: "3".into(),
            file_uid: "F-1".into(),
            family_uid: "FAM-1".into(),
            family_name: "Club Night T003".into(),
            total_files: 48,
            file_index: 12,
            sample_rate: 48_000,
            bit_depth: 24,
            timestamp_samples: (1u64 << 32) + 7,
            timecode_rate: (30_000, 1001),
            timecode_drop_frame: true,
            tracks: vec![IxmlTrack {
                channel_index: 12,
                interleave_index: 1,
                name: "Gtr <L> & \"Amp\" Señal".into(),
                function: String::new(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn document_structure() {
        let x = build(&sample());
        assert!(x.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<BWFXML>\n"));
        assert!(x.ends_with("</BWFXML>\n"));
        for needle in [
            "<IXML_VERSION>2.10</IXML_VERSION>",
            "<PROJECT>Club Night</PROJECT>",
            "<TOTAL_FILES>48</TOTAL_FILES>",
            "<FAMILY_UID>FAM-1</FAMILY_UID>",
            "<FILE_SET_INDEX>12</FILE_SET_INDEX>",
            "<TIMECODE_RATE>30000/1001</TIMECODE_RATE>",
            "<TIMECODE_FLAG>DF</TIMECODE_FLAG>",
            "<FILE_SAMPLE_RATE>48000</FILE_SAMPLE_RATE>",
            "<AUDIO_BIT_DEPTH>24</AUDIO_BIT_DEPTH>",
            "<TIMESTAMP_SAMPLES_SINCE_MIDNIGHT_HI>1</TIMESTAMP_SAMPLES_SINCE_MIDNIGHT_HI>",
            "<TIMESTAMP_SAMPLES_SINCE_MIDNIGHT_LO>7</TIMESTAMP_SAMPLES_SINCE_MIDNIGHT_LO>",
            "<TRACK_COUNT>1</TRACK_COUNT>",
            "<CHANNEL_INDEX>12</CHANNEL_INDEX>",
            "<NAME>Gtr &lt;L&gt; &amp; &quot;Amp&quot; Señal</NAME>",
        ] {
            assert!(x.contains(needle), "missing {needle} in\n{x}");
        }
        // Every opening tag has its closing tag.
        assert_eq!(x.matches("<TRACK>").count(), x.matches("</TRACK>").count());
    }

    #[test]
    fn escaping_drops_forbidden_control_characters() {
        assert_eq!(escape("a\u{0}b\u{1F}c\td"), "abc\td");
        assert_eq!(escape("AT&T's <b>"), "AT&amp;T&apos;s &lt;b&gt;");
    }

    #[test]
    fn track_name_round_trip() {
        let x = build(&sample());
        assert_eq!(first_track_name(&x).unwrap(), "Gtr <L> & \"Amp\" Señal");
        assert_eq!(first_track_name("<BWFXML></BWFXML>"), None);
    }
}
