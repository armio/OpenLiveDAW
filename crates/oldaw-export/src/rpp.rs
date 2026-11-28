//! Reaper project (`.rpp`) export.
//!
//! The project references the session's Broadcast WAV files in place: one Reaper
//! track per session track (same order, name and colour), one media item per take
//! at its timeline position, plus the session's markers and song regions. Reaper
//! reads this minimal subset of its chunk format and fills in defaults for the rest.
//!
//! Positions are written in seconds with sub-sample precision. Track colours use
//! Reaper's `PEAKCOL` encoding (`0x1000000 | b << 16 | g << 8 | r`).
//!
//! Not verified against Reaper in CI (there is no headless Reaper); the structure
//! follows project files written by Reaper itself.

use crate::{ExportError, audio_reference, write_text};
use oldaw_core::session::{RegionKind, Session};
use oldaw_core::{Frames, Rgb};
use std::fmt::Write;
use std::path::Path;

/// Quote a string the way Reaper does: double quotes normally, single quotes if the
/// text contains a double quote, back-ticks if it contains both (remaining
/// back-ticks become single quotes). Line breaks are replaced by spaces.
pub fn quote(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    if !text.contains('"') {
        format!("\"{text}\"")
    } else if !text.contains('\'') {
        format!("'{text}'")
    } else {
        format!("`{}`", text.replace('`', "'"))
    }
}

fn peakcol(c: Rgb) -> u32 {
    0x0100_0000 | ((c.b as u32) << 16) | ((c.g as u32) << 8) | c.r as u32
}

fn secs(frames: Frames, sample_rate: u32) -> String {
    let s = format!("{:.10}", frames as f64 / sample_rate as f64);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Render the session as Reaper project text. `rpp_path` is where the project will
/// be saved; it decides whether audio is referenced relatively or absolutely.
pub fn session_to_rpp(session: &Session, session_dir: &Path, rpp_path: &Path) -> String {
    let sr = session.sample_rate.hz();
    let mut out = String::with_capacity(4096 + session.tracks.len() * 512);
    out.push_str("<REAPER_PROJECT 0.1 \"7.0\" 0\n");
    let _ = writeln!(out, "  SAMPLERATE {sr} 1 0");
    out.push_str("  TEMPO 120 4 4\n");

    // Markers and regions share one index space.
    let mut index = 0u32;
    for m in &session.markers {
        index += 1;
        let _ = writeln!(
            out,
            "  MARKER {index} {} {} 0",
            secs(m.position, sr),
            quote(&m.name)
        );
    }
    for r in session
        .regions
        .iter()
        .filter(|r| r.kind == RegionKind::Song)
    {
        index += 1;
        let _ = writeln!(
            out,
            "  MARKER {index} {} {} 1",
            secs(r.start, sr),
            quote(&r.name)
        );
        let _ = writeln!(out, "  MARKER {index} {} \"\" 1", secs(r.end, sr));
    }

    for track in &session.tracks {
        out.push_str("  <TRACK\n");
        let _ = writeln!(out, "    NAME {}", quote(&track.name));
        let _ = writeln!(out, "    PEAKCOL {}", peakcol(track.color));
        if track.muted {
            out.push_str("    MUTESOLO 1 0 0\n");
        }
        for clip in session.clips_for_track(track.id) {
            if clip.frames == 0 {
                continue;
            }
            let file = audio_reference(session_dir, &clip.file.path, rpp_path);
            let name = clip.file.path.rsplit('/').next().unwrap_or(&clip.file.path);
            out.push_str("    <ITEM\n");
            let _ = writeln!(out, "      POSITION {}", secs(clip.timeline_start, sr));
            let _ = writeln!(out, "      LENGTH {}", secs(clip.frames, sr));
            out.push_str("      LOOP 0\n");
            let _ = writeln!(out, "      NAME {}", quote(name));
            out.push_str("      SOFFS 0\n");
            out.push_str("      <SOURCE WAVE\n");
            let _ = writeln!(out, "        FILE {}", quote(&file));
            out.push_str("      >\n");
            out.push_str("    >\n");
        }
        out.push_str("  >\n");
    }
    out.push_str(">\n");
    out
}

/// Write the session as a Reaper project at `rpp_path`.
pub fn export_rpp(
    session: &Session,
    session_dir: &Path,
    rpp_path: &Path,
) -> Result<(), ExportError> {
    if session.tracks.is_empty() {
        return Err(ExportError::Empty("the session has no tracks".into()));
    }
    write_text(rpp_path, &session_to_rpp(session, session_dir, rpp_path))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::Utc;
    use oldaw_core::session::{MarkerKind, Region, Take, TakeFile, TakeStatus};
    use oldaw_core::{SampleFormat, SampleRate, SessionEvent, TrackId};
    use uuid::Uuid;

    pub(crate) fn demo_session() -> Session {
        let mut s = Session::new("Club \"Night\"", SampleRate::SR_48000, SampleFormat::Pcm24);
        let ev = s.tracks_added_event(3, 0, "Ch");
        s.apply(&ev).unwrap();
        s.apply(&SessionEvent::TrackRenamed {
            id: TrackId(1),
            name: "Kick \"In\"".into(),
            locked: true,
        })
        .unwrap();
        s.apply(&SessionEvent::TrackColorChanged {
            id: TrackId(1),
            color: Rgb::new(0x11, 0x22, 0x33),
            locked: true,
        })
        .unwrap();
        s.apply(&SessionEvent::TrackArmChanged {
            id: TrackId(3),
            armed: false,
        })
        .unwrap();
        for (number, start, frames) in [(1u32, 0u64, 480_000u64), (2, 576_000, 24_000)] {
            let take = Take {
                id: s.next_take_id(),
                number,
                name: String::new(),
                timeline_start: start,
                frames,
                started_utc: Utc::now(),
                utc_offset_secs: 0,
                time_of_day_frames: 0,
                status: TakeStatus::Complete,
                files: s
                    .armed_tracks()
                    .enumerate()
                    .map(|(i, t)| TakeFile {
                        track: t.id,
                        path: format!("Audio/{:03}_{}_T{number:03}.wav", i + 1, t.id),
                        frames,
                    })
                    .collect(),
                dropouts: vec![],
                family_uid: Uuid::new_v4(),
            };
            s.apply(&SessionEvent::TakeStarted { take }).unwrap();
        }
        let ev = s.marker_added_event(72_000, Some("Song 1".into()), MarkerKind::User);
        s.apply(&ev).unwrap();
        let region = Region {
            id: s.next_region_id(),
            start: 0,
            end: 480_000,
            name: "Opener".into(),
            kind: RegionKind::Song,
        };
        s.apply(&SessionEvent::RegionAdded { region }).unwrap();
        s
    }

    #[test]
    fn quoting_follows_reaper_rules() {
        assert_eq!(quote("Kick"), "\"Kick\"");
        assert_eq!(quote("Kick \"In\""), "'Kick \"In\"'");
        assert_eq!(quote("it's \"x\" `y`"), "`it's \"x\" 'y'`");
        assert_eq!(quote("a\nb"), "\"a b\"");
    }

    #[test]
    fn seconds_have_sub_sample_precision_without_noise() {
        assert_eq!(secs(0, 48_000), "0");
        assert_eq!(secs(48_000, 48_000), "1");
        assert_eq!(secs(72_000, 48_000), "1.5");
        assert_eq!(secs(1, 48_000), "0.0000208333");
        let back: f64 = secs(123_456_789, 96_000).parse().unwrap();
        assert!((back * 96_000.0 - 123_456_789.0).abs() < 0.01);
    }

    #[test]
    fn colour_encoding() {
        assert_eq!(peakcol(Rgb::new(0x11, 0x22, 0x33)), 0x0133_2211);
    }

    #[test]
    fn project_structure() {
        let s = demo_session();
        let dir = Path::new("/shows/club");
        let text = session_to_rpp(&s, dir, &dir.join("club.rpp"));
        // Chunks are balanced.
        let opens = text
            .lines()
            .filter(|l| l.trim_start().starts_with('<'))
            .count();
        let closes = text.lines().filter(|l| l.trim() == ">").count();
        assert_eq!(opens, closes);
        assert!(text.starts_with("<REAPER_PROJECT 0.1"));
        assert!(text.contains("  SAMPLERATE 48000 1 0\n"));
        // Three tracks in order, two armed tracks x two takes = four items.
        assert_eq!(text.matches("<TRACK").count(), 3);
        assert_eq!(text.matches("<ITEM").count(), 4);
        assert_eq!(text.matches("<SOURCE WAVE").count(), 4);
        assert!(text.contains("    NAME 'Kick \"In\"'\n"));
        assert!(text.contains("    PEAKCOL 20128273\n"));
        assert!(text.contains("      POSITION 12\n      LENGTH 0.5\n"));
        assert!(text.contains("        FILE \"Audio/001_T1_T001.wav\"\n"));
        // Marker, then the song region as a start/end pair with a shared index.
        assert!(
            text.contains("  MARKER 1 0 \"Take 1\" 0\n")
                || text.contains("  MARKER 1 1.5 \"Song 1\" 0\n")
        );
        assert!(text.contains("  MARKER 2 0 \"Opener\" 1\n  MARKER 2 10 \"\" 1\n"));
        let first_track = text.find("<TRACK").unwrap();
        assert!(text.find("MARKER").unwrap() < first_track);
    }

    #[test]
    fn export_inside_a_subfolder_points_back_at_the_audio() {
        let s = demo_session();
        let tmp = tempfile::tempdir().unwrap();
        let rpp = tmp.path().join("Exports").join("show.rpp");
        export_rpp(&s, tmp.path(), &rpp).unwrap();
        let text = std::fs::read_to_string(&rpp).unwrap();
        assert!(text.contains("FILE \"../Audio/001_T1_T001.wav\""));
        let empty = Session::new("x", SampleRate::SR_48000, SampleFormat::Pcm24);
        assert!(matches!(
            export_rpp(&empty, tmp.path(), &rpp),
            Err(ExportError::Empty(_))
        ));
    }
}
