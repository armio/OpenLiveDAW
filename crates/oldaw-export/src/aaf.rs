//! AAF export with linked media.
//!
//! The AAF references the session's Broadcast WAV files in place (nothing is copied
//! or embedded): one AAF track per session track in session order, one clip per take
//! file at the take's timeline position, plus the session's markers. The container
//! is written by [`oldaw_aaf`].
//!
//! Mapping:
//!
//! * Media paths are absolute (`session_dir` joined with the session-relative path),
//!   because AAF locators are `file://` URLs. Moving the session folder afterwards
//!   means relinking in the importing DAW (or exporting again).
//! * Each source carries the take's time of day as its BWF time reference.
//! * Timecode: AAF stores an integer frame rate plus a drop-frame flag, so
//!   23.976 fps is written as 24 fps non-drop and 29.97 fps non-drop as 30 fps
//!   non-drop; 24, 25, 30 and 29.97 drop-frame are exact. Clip and marker positions
//!   are in samples and are not affected. The timeline starts at timecode 00:00:00:00.
//! * Sample format (bits, float) comes from the session, which all of its files share.
//!
//! Not verified against a DAW in CI; the files are read back with pyaaf2 in the
//! tests when it is installed.

use crate::ExportError;
use oldaw_aaf::{
    AafApplication, AafClip, AafComposition, AafMarker, AafSource, AafTimestamp, AafTrack,
    write_aaf,
};
use oldaw_core::FrameRate;
use oldaw_core::session::Session;
use std::path::{Path, PathBuf};

/// What [`export_aaf`] wrote and what it had to leave out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AafExportReport {
    /// Clips written.
    pub clips: usize,
    /// Session-relative paths of audio files that were not found on disk; their
    /// clips are not in the AAF.
    pub missing_files: Vec<String>,
    /// Clips left out because they start before the previous clip on the same track
    /// ends (AAF tracks cannot hold overlapping clips).
    pub overlapping: usize,
}

impl AafExportReport {
    /// Number of clips that are in the session but not in the AAF.
    pub fn skipped(&self) -> usize {
        self.missing_files.len() + self.overlapping
    }
}

/// AAF timecode settings `(fps, drop_frame)` for a session frame rate (see the
/// module documentation for the approximation of the fractional rates).
pub fn aaf_timecode(rate: FrameRate) -> (u16, bool) {
    (rate.nominal() as u16, rate.is_drop_frame())
}

fn absolute_audio_path(session_dir: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .filter(|part| !part.is_empty())
        .fold(session_dir.to_path_buf(), |p, part| p.join(part))
}

fn file_stem(relative: &str) -> String {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name.to_string(),
    }
}

fn build(
    session: &Session,
    session_dir: &Path,
    exists: &dyn Fn(&Path) -> bool,
) -> (AafComposition, AafExportReport) {
    let sample_rate = session.sample_rate.hz();
    let (timecode_fps, timecode_drop) = aaf_timecode(session.frame_rate);
    let mut report = AafExportReport::default();
    let mut sources = Vec::new();
    let mut tracks = Vec::with_capacity(session.tracks.len());
    for track in &session.tracks {
        let mut clips = Vec::new();
        let mut previous_end = 0u64;
        for clip in session.clips_for_track(track.id) {
            if clip.frames == 0 {
                continue;
            }
            let path = absolute_audio_path(session_dir, &clip.file.path);
            if !exists(&path) {
                report.missing_files.push(clip.file.path.clone());
                continue;
            }
            if clip.timeline_start < previous_end {
                report.overlapping += 1;
                continue;
            }
            previous_end = clip.timeline_start.saturating_add(clip.frames);
            let name = file_stem(&clip.file.path);
            clips.push(AafClip {
                name: name.clone(),
                timeline_start: clip.timeline_start,
                length: clip.frames,
                source_offset: 0,
                source: sources.len(),
            });
            sources.push(AafSource {
                name,
                path,
                sample_rate,
                bits: session.sample_format.bits(),
                float: session.sample_format.is_float(),
                length: clip.frames,
                time_reference: Some(clip.take.time_of_day_frames),
            });
        }
        report.clips += clips.len();
        tracks.push(AafTrack {
            name: track.name.clone(),
            clips,
        });
    }
    let markers = session
        .markers
        .iter()
        .map(|m| AafMarker {
            position: m.position,
            name: m.name.clone(),
            comment: m.note.clone(),
        })
        .collect();
    let comp = AafComposition {
        name: session.name.clone(),
        sample_rate,
        timecode_fps,
        timecode_drop,
        start_timecode_frames: 0,
        tracks,
        sources,
        markers,
        created: AafTimestamp::now(),
        application: AafApplication::default(),
        id_seed: None,
    };
    (comp, report)
}

/// Describe the session as an AAF composition. Does not look at the disk: every
/// take file with audio becomes a clip. `session_dir` must be absolute.
pub fn session_to_aaf(session: &Session, session_dir: &Path) -> AafComposition {
    build(session, session_dir, &|_| true).0
}

/// Write the session as an AAF file at `path` (atomically; an existing file is
/// replaced).
///
/// Clips whose audio file does not exist are left out and listed in the report
/// instead of failing the export, so a session with a lost file can still be handed
/// over.
pub fn export_aaf(
    session: &Session,
    session_dir: &Path,
    path: &Path,
) -> Result<AafExportReport, ExportError> {
    if session.tracks.is_empty() {
        return Err(ExportError::Empty("the session has no tracks".into()));
    }
    let session_dir = std::path::absolute(session_dir).map_err(|e| ExportError::Io {
        path: session_dir.to_path_buf(),
        source: e,
    })?;
    let (comp, report) = build(session, &session_dir, &|p| p.is_file());
    if report.clips == 0 {
        return Err(ExportError::Empty(if report.missing_files.is_empty() {
            "the session has no recorded audio".into()
        } else {
            format!(
                "none of the session's {} audio files were found in {}",
                report.missing_files.len(),
                session_dir.display()
            )
        }));
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| ExportError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;
    }
    write_aaf(&comp, path).map_err(|e| match e {
        oldaw_aaf::AafError::Io(source) => ExportError::Io {
            path: path.to_path_buf(),
            source,
        },
        other => ExportError::Aaf(other),
    })?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpp::tests::demo_session;
    use oldaw_core::SessionEvent;
    use oldaw_core::session::MarkerKind;
    use std::process::Command;

    /// The demo session with a note on its user marker and empty files on disk for
    /// every take file except the ones in `missing`.
    fn session_on_disk(dir: &Path, missing: &[&str]) -> Session {
        let mut s = demo_session();
        let id = s
            .markers
            .iter()
            .find(|m| m.kind == MarkerKind::User)
            .unwrap()
            .id;
        s.apply(&SessionEvent::MarkerNoteChanged {
            id,
            note: "check the bridge".into(),
        })
        .unwrap();
        for take in &mut s.takes {
            take.time_of_day_frames = 48_000 * 3600 * 20 + take.timeline_start;
        }
        std::fs::create_dir_all(dir.join("Audio")).unwrap();
        for clip in s.clips() {
            if !missing.contains(&clip.file.path.as_str()) {
                std::fs::write(absolute_audio_path(dir, &clip.file.path), b"").unwrap();
            }
        }
        s
    }

    #[test]
    fn timecode_mapping() {
        assert_eq!(aaf_timecode(FrameRate::Fps23_976), (24, false));
        assert_eq!(aaf_timecode(FrameRate::Fps24), (24, false));
        assert_eq!(aaf_timecode(FrameRate::Fps25), (25, false));
        assert_eq!(aaf_timecode(FrameRate::Fps29_97Df), (30, true));
        assert_eq!(aaf_timecode(FrameRate::Fps29_97), (30, false));
        assert_eq!(aaf_timecode(FrameRate::Fps30), (30, false));
    }

    #[test]
    fn composition_structure() {
        let s = demo_session();
        let dir = std::path::absolute("/shows/club").unwrap();
        let comp = session_to_aaf(&s, &dir);
        comp.validate().unwrap();
        assert_eq!(comp.name, s.name);
        assert_eq!(comp.sample_rate, 48_000);
        assert_eq!((comp.timecode_fps, comp.timecode_drop), (25, false));
        assert_eq!(comp.start_timecode_frames, 0);
        // Three tracks in session order; the two armed ones have both takes.
        let names: Vec<&str> = comp.tracks.iter().map(|t| t.name.as_str()).collect();
        let expected: Vec<&str> = s.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, expected);
        let counts: Vec<usize> = comp.tracks.iter().map(|t| t.clips.len()).collect();
        assert_eq!(counts, [2, 2, 0]);
        assert_eq!(comp.sources.len(), 4);
        let first = &comp.tracks[0].clips[0];
        assert_eq!(
            (first.timeline_start, first.length, first.source_offset),
            (0, 480_000, 0)
        );
        let second = &comp.tracks[0].clips[1];
        assert_eq!((second.timeline_start, second.length), (576_000, 24_000));
        let source = &comp.sources[first.source];
        assert_eq!(first.name, "001_T1_T001");
        assert_eq!(source.name, "001_T1_T001");
        assert_eq!(source.path, dir.join("Audio").join("001_T1_T001.wav"));
        assert_eq!(
            (source.bits, source.float, source.length),
            (24, false, 480_000)
        );
        assert_eq!(source.time_reference, Some(0));
        assert_eq!(comp.markers.len(), s.markers.len());
        assert!(comp.markers.iter().any(|m| m.name == "Song 1"));
        // Every frame rate and sample format the session can have is accepted.
        for rate in FrameRate::ALL {
            let mut s = demo_session();
            s.frame_rate = rate;
            s.sample_format = oldaw_core::SampleFormat::Float32;
            let comp = session_to_aaf(&s, &dir);
            comp.validate().unwrap();
            assert!(comp.sources.iter().all(|src| src.float && src.bits == 32));
        }
    }

    #[test]
    fn missing_files_are_skipped_and_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let s = session_on_disk(dir, &["Audio/002_T2_T001.wav"]);
        let out = dir.join("Exports").join("show.aaf");
        let report = export_aaf(&s, dir, &out).unwrap();
        assert_eq!(report.clips, 3);
        assert_eq!(report.missing_files, ["Audio/002_T2_T001.wav"]);
        assert_eq!(report.skipped(), 1);
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(bytes[..8], [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        // Exporting again replaces the file.
        assert_eq!(export_aaf(&s, dir, &out).unwrap(), report);

        let nothing = tempfile::tempdir().unwrap();
        let err = export_aaf(&s, nothing.path(), &nothing.path().join("x.aaf")).unwrap_err();
        assert!(matches!(&err, ExportError::Empty(why) if why.contains("4 audio files")));
        assert!(!nothing.path().join("x.aaf").exists());
        let empty = Session::new(
            "x",
            oldaw_core::SampleRate::SR_48000,
            oldaw_core::SampleFormat::Pcm24,
        );
        assert!(matches!(
            export_aaf(&empty, dir, &out),
            Err(ExportError::Empty(_))
        ));
    }

    #[test]
    fn overlapping_clips_are_left_out() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = session_on_disk(tmp.path(), &[]);
        s.takes[1].timeline_start = 100;
        let report = export_aaf(&s, tmp.path(), &tmp.path().join("x.aaf")).unwrap();
        assert_eq!((report.clips, report.overlapping), (2, 2));
    }

    // ---- pyaaf2 read-back (same oracle and skip rule as the oldaw-aaf tests) ----

    fn readback_script() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("oldaw-aaf")
            .join("tests")
            .join("readback.py")
    }

    fn python() -> String {
        std::env::var("OLDAW_PYTHON").unwrap_or_else(|_| "python3".to_string())
    }

    fn aaf2_available() -> bool {
        let why = match Command::new(python())
            .arg(readback_script())
            .arg("--probe")
            .output()
        {
            Ok(out) if out.status.success() => return true,
            Ok(out) => format!(
                "python3 could not import aaf2: {} {}",
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => format!("could not run {}: {e}", python()),
        };
        if std::env::var("OLDAW_REQUIRE_AAF2").as_deref() == Ok("1") {
            panic!("OLDAW_REQUIRE_AAF2=1 but the pyaaf2 oracle is unavailable: {why}");
        }
        eprintln!(
            "SKIP: pyaaf2 read-back test not run ({why}). Install with `pip install pyaaf2==1.7.1`; \
             set OLDAW_REQUIRE_AAF2=1 to turn this into a failure."
        );
        false
    }

    #[test]
    fn pyaaf2_reads_the_session_back() {
        let tmp = tempfile::tempdir().unwrap();
        // A folder name that needs percent-encoding in the file URLs.
        let dir = tmp.path().join("Club Night #1");
        let s = session_on_disk(&dir, &[]);
        let out = dir.join("Exports").join("Club Night.aaf");
        let report = export_aaf(&s, &dir, &out).unwrap();
        assert_eq!((report.clips, report.skipped()), (4, 0));
        if !aaf2_available() {
            return;
        }
        let run = Command::new(python())
            .arg(readback_script())
            .arg(&out)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "readback.py failed:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let v: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();

        assert_eq!(v["composition"]["name"], s.name.as_str());
        assert_eq!(v["timecode"]["start"], 0);
        assert_eq!(v["timecode"]["fps"], 25);
        assert_eq!(v["timecode"]["drop"], false);
        let tracks = v["tracks"].as_array().unwrap();
        assert_eq!(tracks.len(), s.tracks.len());
        for (track, read) in s.tracks.iter().zip(tracks) {
            assert_eq!(read["name"], track.name.as_str());
            assert_eq!(read["edit_rate"], serde_json::json!([48_000, 1]));
            let expected = s.clips_for_track(track.id);
            let clips = read["clips"].as_array().unwrap();
            assert_eq!(clips.len(), expected.len(), "track {}", track.name);
            for (clip, read) in expected.iter().zip(clips) {
                let path = absolute_audio_path(&dir, &clip.file.path);
                assert_eq!(read["timeline_start"], clip.timeline_start);
                assert_eq!(read["length"], clip.frames);
                assert_eq!(read["source_offset"], 0);
                assert_eq!(read["source_length"], clip.frames);
                assert_eq!(read["master_name"], file_stem(&clip.file.path).as_str());
                assert_eq!(read["url_scheme"], "file");
                assert!(
                    read["url"]
                        .as_str()
                        .unwrap()
                        .contains("Club%20Night%20%231"),
                    "{}",
                    read["url"]
                );
                assert_eq!(
                    Path::new(read["path"].as_str().unwrap()),
                    path,
                    "{}",
                    read["url"]
                );
                assert_eq!(read["bits"], 24);
                assert_eq!(read["format_tag"], 1);
                assert_eq!(read["time_reference"], clip.take.time_of_day_frames);
            }
        }
        let markers = v["markers"].as_array().unwrap();
        assert_eq!(markers.len(), s.markers.len());
        assert!(
            markers
                .iter()
                .any(|m| m["name"] == "Song 1" && m["comment"] == "Song 1 - check the bridge"),
            "{markers:?}"
        );
    }
}
