//! Marker list as CSV (RFC 4180 quoting, UTF-8 with a header row).

use crate::{ExportError, write_text};
use oldaw_core::session::{MarkerKind, Session};
use oldaw_core::time::{Timecode, format_clock};
use std::fmt::Write;
use std::path::Path;

fn field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// Render the session's markers, in timeline order.
pub fn markers_to_csv(session: &Session) -> String {
    let sr = session.sample_rate;
    let mut out = String::from("Number,Name,Time,Timecode,Samples,Kind,Take,Note\r\n");
    for (i, m) in session.markers.iter().enumerate() {
        let kind = match &m.kind {
            MarkerKind::User => "marker".to_string(),
            MarkerKind::Scene { number } => format!("scene {number}"),
            MarkerKind::TakeStart { .. } => "take start".to_string(),
            MarkerKind::Dropout => "dropout".to_string(),
        };
        let take = session
            .take_at(m.position)
            .map(|t| t.number.to_string())
            .unwrap_or_default();
        let _ = write!(
            out,
            "{},{},{},{},{},{},{},{}\r\n",
            i + 1,
            field(&m.name),
            format_clock(m.position, sr, true),
            Timecode::from_samples(m.position, sr, session.frame_rate),
            m.position,
            field(&kind),
            take,
            field(&m.note),
        );
    }
    out
}

/// Write the marker list to `path`.
pub fn export_markers_csv(session: &Session, path: &Path) -> Result<(), ExportError> {
    write_text(path, &markers_to_csv(session))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_core::{SampleFormat, SampleRate, SessionEvent};

    #[test]
    fn rows_are_quoted_and_ordered() {
        let mut s = Session::new("x", SampleRate::SR_48000, SampleFormat::Pcm24);
        for (pos, name, kind) in [
            (96_000u64, "Song, \"two\"", MarkerKind::User),
            (
                48_000,
                "Scene 12 - Encore",
                MarkerKind::Scene {
                    number: "12".into(),
                },
            ),
        ] {
            let ev = s.marker_added_event(pos, Some(name.into()), kind);
            s.apply(&ev).unwrap();
        }
        let id = s.markers[1].id;
        s.apply(&SessionEvent::MarkerNoteChanged {
            id,
            note: "line1\nline2".into(),
        })
        .unwrap();
        let csv = markers_to_csv(&s);
        let mut lines = csv.split("\r\n");
        assert_eq!(
            lines.next().unwrap(),
            "Number,Name,Time,Timecode,Samples,Kind,Take,Note"
        );
        assert_eq!(
            lines.next().unwrap(),
            "1,Scene 12 - Encore,00:00:01.000,00:00:01:00,48000,scene 12,,"
        );
        assert!(csv.contains(
            "2,\"Song, \"\"two\"\"\",00:00:02.000,00:00:02:00,96000,marker,,\"line1\nline2\"\r\n"
        ));
    }
}
