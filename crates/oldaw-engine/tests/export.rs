//! `EngineCommand::Export`: the three interchange formats, written by a worker
//! thread and announced with `ExportFinished` / `ExportFailed` alerts.

mod common;

use common::{Rig, config};
use oldaw_core::engine_api::{
    Alert, AlertKind, EngineCommand, ExportFormat, ExportRequest, Severity,
};
use oldaw_core::{SampleRate, SessionEvent};
use std::path::{Path, PathBuf};

fn export(rig: &Rig, format: ExportFormat, path: Option<PathBuf>) {
    rig.send(EngineCommand::Export {
        request: ExportRequest {
            format,
            path,
            range: None,
        },
    });
}

fn finished(rig: &mut Rig, file: &Path) -> Alert {
    let alert = rig.wait_alert(AlertKind::ExportFinished);
    assert_eq!(alert.severity, Severity::Info);
    assert!(
        alert.message.starts_with("Exported ")
            && alert.message.contains(&file.display().to_string()),
        "{alert:?}"
    );
    assert!(file.is_file(), "{} was not written", file.display());
    alert
}

/// Session-relative paths of the first take's files, in track order.
fn take_files(rig: &mut Rig) -> Vec<String> {
    rig.mirror().takes[0]
        .files
        .iter()
        .map(|f| f.path.clone())
        .collect()
}

/// A stopped session named `Club: Night` with two named tracks and one take.
fn recorded_rig() -> Rig {
    let mut rig = Rig::new(config(0));
    rig.new_session("Club: Night", 2, SampleRate::SR_48000);
    rig.open_device(2, SampleRate::SR_48000);
    for (i, name) in ["Kick", "Snare Top"].into_iter().enumerate() {
        let id = rig.mirror().tracks[i].id;
        rig.send(EngineCommand::Edit {
            event: SessionEvent::TrackRenamed {
                id,
                name: name.into(),
                locked: true,
            },
        });
    }
    rig.record_frames(10_000);
    rig.send(EngineCommand::AddMarker {
        name: Some("Song 1".into()),
    });
    rig.stop();
    rig
}

#[test]
fn all_three_formats_land_in_the_exports_folder() {
    let mut rig = recorded_rig();
    let exports = rig.dir().join("Exports");
    assert!(!exports.exists() || std::fs::read_dir(&exports).unwrap().next().is_none());

    // The session name is sanitized for the file name (':' is not allowed).
    let aaf = exports.join("Club_ Night.aaf");
    export(&rig, ExportFormat::Aaf, None);
    let alert = finished(&mut rig, &aaf);
    assert!(alert.message.starts_with("Exported AAF to "), "{alert:?}");
    assert!(!alert.message.contains("skipped"), "{alert:?}");
    let bytes = std::fs::read(&aaf).unwrap();
    assert_eq!(bytes[..8], [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    assert!(bytes.len() > 4096);

    let rpp = exports.join("Club_ Night.rpp");
    export(&rig, ExportFormat::ReaperProject, None);
    let alert = finished(&mut rig, &rpp);
    assert!(alert.message.contains("Reaper project"), "{alert:?}");
    let text = std::fs::read_to_string(&rpp).unwrap();
    assert!(text.starts_with("<REAPER_PROJECT"));
    assert!(text.contains("NAME \"Kick\"") && text.contains("NAME \"Snare Top\""));
    let files: Vec<&str> = text
        .lines()
        .filter(|l| l.trim_start().starts_with("FILE "))
        .collect();
    assert_eq!(files.len(), 2, "{text}");
    for (line, relative) in files.iter().zip(take_files(&mut rig)) {
        // Referenced relative to Exports/, and the file is really there.
        assert!(
            line.contains(&format!("../{relative}")),
            "{line} / {relative}"
        );
        assert!(rig.audio_path(&relative).is_file());
    }
    assert!(text.contains("\"Song 1\""));

    let csv = exports.join("Club_ Night-markers.csv");
    export(&rig, ExportFormat::MarkersCsv, None);
    let alert = finished(&mut rig, &csv);
    assert!(alert.message.contains("markers CSV"), "{alert:?}");
    let text = std::fs::read_to_string(&csv).unwrap();
    assert!(text.starts_with("Number,Name,Time,Timecode,Samples,Kind,Take,Note\r\n"));
    assert!(text.contains(",Song 1,"), "{text}");

    // Exporting again never replaces the earlier file: the new one gets a number. An
    // explicit destination is honoured, folders included.
    let first = std::fs::read(&aaf).unwrap();
    export(&rig, ExportFormat::Aaf, None);
    finished(&mut rig, &exports.join("Club_ Night-2.aaf"));
    assert_eq!(
        std::fs::read(&aaf).unwrap(),
        first,
        "the first AAF is untouched"
    );
    let elsewhere = rig.dir().join("Handover").join("Mix").join("show.rpp");
    export(&rig, ExportFormat::ReaperProject, Some(elsewhere.clone()));
    finished(&mut rig, &elsewhere);
    assert!(
        std::fs::read_to_string(&elsewhere)
            .unwrap()
            .contains("FILE \"../../Audio/")
    );

    assert!(rig.alerts(AlertKind::ExportFailed).is_empty());
    assert!(rig.alerts(AlertKind::CommandRejected).is_empty());
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_missing_audio_file_is_skipped_and_mentioned() {
    let mut rig = recorded_rig();
    let files = take_files(&mut rig);
    std::fs::remove_file(rig.audio_path(&files[0])).unwrap();
    let aaf = rig.dir().join("Exports").join("Club_ Night.aaf");
    export(&rig, ExportFormat::Aaf, None);
    let alert = rig.wait_alert(AlertKind::ExportPartial);
    assert_eq!(alert.severity, Severity::Warning, "{alert:?}");
    assert!(aaf.is_file());
    assert!(
        alert.message.starts_with("Partial AAF")
            && alert.message.contains("1 clip was skipped")
            && alert.message.contains(&files[0]),
        "{alert:?}"
    );
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_partial_aaf_never_replaces_a_complete_one_and_audio_files_stay() {
    let mut rig = recorded_rig();
    let files = take_files(&mut rig);
    let exports = rig.dir().join("Exports");
    let complete = exports.join("Club_ Night.aaf");
    export(&rig, ExportFormat::Aaf, None);
    finished(&mut rig, &complete);
    let complete_bytes = std::fs::read(&complete).unwrap();

    // One WAV goes missing; the next export is partial and lands beside the first.
    std::fs::remove_file(rig.audio_path(&files[1])).unwrap();
    export(&rig, ExportFormat::Aaf, None);
    let alert = rig.wait_alert(AlertKind::ExportPartial);
    let partial = exports.join("Club_ Night-2.aaf");
    assert!(
        alert.message.contains(&partial.display().to_string()),
        "{alert:?}"
    );
    assert!(partial.is_file());
    assert_eq!(
        std::fs::read(&complete).unwrap(),
        complete_bytes,
        "the complete AAF survives"
    );
    // The remaining audio file is untouched.
    assert!(rig.audio_path(&files[0]).is_file());
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn export_needs_an_open_session_and_a_stopped_transport() {
    let mut rig = Rig::new(config(0));
    export(&rig, ExportFormat::Aaf, None);
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("no session is open"), "{alert:?}");

    rig.session_and_device(2);
    rig.record_frames(5_000);
    for format in [
        ExportFormat::Aaf,
        ExportFormat::ReaperProject,
        ExportFormat::MarkersCsv,
    ] {
        export(&rig, format, None);
        let alert = rig.wait_alert(AlertKind::CommandRejected);
        assert!(
            alert.message.contains("while recording") && alert.message.contains("Stop"),
            "{alert:?}"
        );
    }
    rig.stop();
    let exports = rig.dir().join("Exports");
    assert!(!exports.exists() || std::fs::read_dir(&exports).unwrap().next().is_none());
    assert!(rig.alerts(AlertKind::ExportFinished).is_empty());
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_destination_that_cannot_be_written_fails_with_advice() {
    let mut rig = recorded_rig();
    // The destination's parent is a file, so the folder cannot be created.
    let blocker = rig.dir().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    for (format, name) in [
        (ExportFormat::Aaf, "x.aaf"),
        (ExportFormat::ReaperProject, "x.rpp"),
        (ExportFormat::MarkersCsv, "x.csv"),
    ] {
        export(&rig, format, Some(blocker.join("sub").join(name)));
        let alert = rig.wait_alert(AlertKind::ExportFailed);
        assert_eq!(alert.severity, Severity::Warning);
        assert!(
            alert.message.contains("export failed") && alert.message.contains("export again"),
            "{alert:?}"
        );
    }
    // The engine is unaffected: recording still works afterwards.
    rig.record_frames(2_000);
    rig.stop();
    assert_eq!(rig.mirror().takes.len(), 2);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}
