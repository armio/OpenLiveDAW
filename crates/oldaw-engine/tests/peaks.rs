//! Waveform peak files: written while recording, rebuilt in the background when
//! they are missing or stale, and never allowed to disturb the audio.

mod common;

use common::{PATIENCE, Rig, assert_ramp, config, read_pcm24};
use oldaw_bwf::BwfReader;
use oldaw_core::engine_api::{AlertKind, EngineCommand, EngineEvent, TransportState};
use oldaw_core::peaks::{
    DEFAULT_FRAMES_PER_PEAK, Peak, PeakAccumulator, PeakReader, peak_path_for,
};
use oldaw_core::session::{Take, TakeStatus};
use oldaw_core::{SampleRate, SessionEvent};
use oldaw_engine::{Durability, EngineConfig};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Peaks computed from the first `frames` frames of an audio file.
fn peaks_of_audio(path: &Path, frames: u64) -> Vec<Peak> {
    let mut reader = BwfReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(reader.frames() >= frames, "{}", path.display());
    let mut samples = vec![0f32; frames as usize];
    assert_eq!(reader.read_f32(0, &mut samples).unwrap(), samples.len());
    let mut acc = PeakAccumulator::new(DEFAULT_FRAMES_PER_PEAK);
    let mut peaks = Vec::new();
    acc.push(&samples, &mut peaks);
    acc.flush(&mut peaks);
    assert_eq!(
        peaks.len() as u64,
        frames.div_ceil(DEFAULT_FRAMES_PER_PEAK as u64)
    );
    peaks
}

/// The pairs of a peak file, or `None` when it is missing or not a peak file.
fn read_peaks(path: &Path, sample_rate: u32) -> Option<Vec<Peak>> {
    let mut reader = PeakReader::open(path).ok()?;
    assert_eq!(reader.sample_rate(), sample_rate, "{}", path.display());
    assert_eq!(reader.frames_per_peak(), DEFAULT_FRAMES_PER_PEAK);
    let mut peaks = Vec::new();
    reader.read_new(&mut peaks).unwrap();
    Some(peaks)
}

fn peak_file(rig: &Rig, audio_relative: &str) -> PathBuf {
    rig.audio_path(&peak_path_for(audio_relative))
}

/// Every file of the take has a peak file that says exactly what the audio says.
fn assert_peaks_match(rig: &Rig, take: &Take) {
    assert!(!take.files.is_empty());
    for file in &take.files {
        let path = peak_file(rig, &file.path);
        let peaks = read_peaks(&path, 48_000).unwrap_or_else(|| panic!("no {}", path.display()));
        let want = peaks_of_audio(&rig.audio_path(&file.path), file.frames);
        assert_eq!(peaks.len(), want.len(), "{}", path.display());
        assert_eq!(peaks, want, "{}", path.display());
    }
}

/// Wait for the background rebuild: until every file of the take has matching peaks.
fn wait_peaks_match(rig: &Rig, take: &Take) {
    let deadline = Instant::now() + PATIENCE;
    let done = |rig: &Rig| {
        take.files.iter().all(|file| {
            read_peaks(&peak_file(rig, &file.path), 48_000)
                .is_some_and(|p| p == peaks_of_audio(&rig.audio_path(&file.path), file.frames))
        })
    };
    while !done(rig) {
        assert!(Instant::now() < deadline, "the peaks were not rebuilt");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_peaks_match(rig, take);
}

fn no_temporary_files(rig: &Rig) {
    for entry in std::fs::read_dir(rig.dir().join("Peaks")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(name.ends_with(".olpk"), "left behind: {name}");
    }
}

#[test]
fn every_track_of_a_take_gets_exact_peaks() {
    // With pre-record audio at the head of the take.
    let mut rig = Rig::new(config(1));
    rig.session_and_device(6);
    rig.wait_status("pre-record audio", |s| s.pre_record_secs >= 0.4);
    rig.record_frames(150_000);
    rig.stop();
    let session = rig.mirror().clone();
    let take = &session.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    assert_eq!(take.files.len(), 6);
    // Not a multiple of the peak size on every run, so the last, partial peak counts.
    for file in &take.files {
        assert_eq!(file.frames, take.frames);
        let channel = session.track(file.track).unwrap().input.unwrap() as usize;
        assert_ramp(
            &read_pcm24(&rig.audio_path(&file.path)),
            channel,
            &file.path,
        );
    }
    assert_peaks_match(&rig, take);
    assert_eq!(
        std::fs::read_dir(rig.dir().join("Peaks")).unwrap().count(),
        6
    );

    // A second take gets its own files; the first take's are untouched.
    let before = std::fs::read(peak_file(&rig, &take.files[0].path)).unwrap();
    rig.record_frames(30_000);
    rig.stop();
    let session = rig.mirror().clone();
    assert_peaks_match(&rig, &session.takes[1]);
    assert_eq!(
        std::fs::read(peak_file(&rig, &take.files[0].path)).unwrap(),
        before
    );
    no_temporary_files(&rig);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn the_peak_file_grows_while_recording() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    rig.record();
    let files = rig.mirror().takes[0].files.clone();
    let path = peak_file(&rig, &files[0].path);
    // The file is there from the first moment of the take.
    let mut reader = PeakReader::open(&path).unwrap();
    let mut seen = Vec::new();
    let mut steps = Vec::new();
    let deadline = Instant::now() + PATIENCE;
    while steps.len() < 3 {
        if reader.read_new(&mut seen).unwrap() > 0 {
            steps.push(seen.len());
        }
        assert!(Instant::now() < deadline, "the peak file did not grow");
        assert_eq!(rig.status().transport, TransportState::Recording);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(steps[0] > 0 && steps[0] < steps[1] && steps[1] < steps[2]);
    // What a reader saw during the take stays valid: the file is append-only.
    rig.stop();
    reader.read_new(&mut seen).unwrap();
    let session = rig.mirror().clone();
    let file = &session.takes[0].files[0];
    assert_eq!(file.path, files[0].path);
    assert_eq!(
        seen,
        peaks_of_audio(&rig.audio_path(&file.path), file.frames)
    );
    assert_peaks_match(&rig, &session.takes[0]);
    rig.shutdown();
}

#[test]
fn silence_in_place_of_dropped_blocks_is_in_the_peaks() {
    let mut rig = Rig::new(EngineConfig {
        pre_record_secs: 0,
        checkpoint_secs: 1,
        durability: Durability::Fast,
        ring_secs: 1.0,
        ..EngineConfig::default()
    });
    rig.session_and_device(2);
    rig.record_frames(20_000);
    let dropouts_before = rig.status().dropouts;
    // The writer is held up until the full ring has cost several whole peaks of
    // audio, however long the device takes to get there.
    rig.engine
        .pause_writer_until_dropped_for_test(8 * DEFAULT_FRAMES_PER_PEAK as u64);
    rig.wait_status("an overflow", |s| s.dropouts > dropouts_before);
    rig.wait_event("a dropout in the take", |e| {
        matches!(
            e,
            EngineEvent::Session {
                event: SessionEvent::TakeDropout { .. },
                ..
            }
        )
        .then_some(())
    });
    let resume = rig.status().take_frames;
    rig.wait_status("audio after the gap", |s| s.take_frames >= resume + 30_000);
    rig.stop();
    let session = rig.mirror().clone();
    let take = &session.takes[0];
    assert!(!take.dropouts.is_empty());
    // The audio really contains a stretch of silence, and so do the peaks.
    let peaks = read_peaks(&peak_file(&rig, &take.files[0].path), 48_000).unwrap();
    assert!(peaks.contains(&Peak::SILENCE));
    assert_peaks_match(&rig, take);
    rig.shutdown();
}

#[test]
fn deleted_peaks_are_rebuilt_identically_when_the_session_is_opened() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    rig.record_frames(100_000);
    rig.stop();
    rig.record_frames(40_000);
    rig.stop();
    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 2);
    let peaks_dir = rig.dir().join("Peaks");
    let mut original = Vec::new();
    for take in &session.takes {
        assert_peaks_match(&rig, take);
        for file in &take.files {
            let path = peak_file(&rig, &file.path);
            original.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    assert_eq!(original.len(), 8);
    let session_file = rig.session_file();

    rig.send(EngineCommand::CloseSession);
    rig.wait_event("session closed", |e| {
        matches!(e, EngineEvent::SessionClosed).then_some(())
    });
    std::fs::remove_dir_all(&peaks_dir).unwrap();

    rig.send(EngineCommand::OpenSession {
        file: session_file.clone(),
    });
    rig.wait_event("session opened", |e| {
        matches!(e, EngineEvent::SessionOpened { .. }).then_some(())
    });
    for take in &session.takes {
        wait_peaks_match(&rig, take);
    }
    for (path, bytes) in &original {
        assert_eq!(&std::fs::read(path).unwrap(), bytes, "{}", path.display());
    }
    no_temporary_files(&rig);

    // A damaged file and a truncated one are repaired the same way, a good one is
    // left alone, on the next open.
    std::fs::write(&original[0].0, b"not a peak file").unwrap();
    std::fs::write(&original[1].0, &original[1].1[..16 + 4 * 7 + 2]).unwrap();
    rig.send(EngineCommand::CloseSession);
    rig.wait_event("session closed", |e| {
        matches!(e, EngineEvent::SessionClosed).then_some(())
    });
    rig.send(EngineCommand::OpenSession { file: session_file });
    rig.wait_event("session opened", |e| {
        matches!(e, EngineEvent::SessionOpened { .. }).then_some(())
    });
    for take in &session.takes {
        wait_peaks_match(&rig, take);
    }
    for (path, bytes) in &original {
        assert_eq!(&std::fs::read(path).unwrap(), bytes, "{}", path.display());
    }
    assert!(rig.alerts(AlertKind::WriteError).is_empty());
    rig.shutdown();
}

#[test]
fn a_crash_recovered_take_gets_peaks_for_the_recovered_frames() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(3);
    rig.record_frames(120_000);
    rig.wait_event("take progress", |e| {
        matches!(
            e,
            EngineEvent::Session {
                event: SessionEvent::TakeProgress { .. },
                ..
            }
        )
        .then_some(())
    });
    let session_file = rig.session_file();
    rig.engine.abort_for_test();
    assert!(rig.engine.wait_stopped(PATIENCE));
    let Rig { tmp, engine, .. } = rig;
    drop(engine);

    let mut rig = Rig::in_dir(config(0), tmp);
    rig.send(EngineCommand::OpenSession { file: session_file });
    rig.wait_alert(AlertKind::SessionRecovered);
    let session = rig.mirror().clone();
    let take = &session.takes[0];
    assert_eq!(take.status, TakeStatus::Recovered);
    assert_eq!(take.files.len(), 3);
    assert!(take.frames > 0);
    for file in &take.files {
        assert!(file.frames >= take.frames);
    }
    wait_peaks_match(&rig, take);
    no_temporary_files(&rig);

    // Recording goes on in the same session, with peaks.
    rig.open_device(3, SampleRate::SR_48000);
    rig.record_frames(20_000);
    rig.stop();
    let session = rig.mirror().clone();
    assert_peaks_match(&rig, &session.takes[1]);
    wait_peaks_match(&rig, &session.takes[0]);
    rig.shutdown();
}

/// The take is whole and nobody was alarmed.
fn assert_audio_unaffected(rig: &mut Rig, take_index: usize) -> Take {
    let session = rig.mirror().clone();
    let take = session.takes[take_index].clone();
    assert_eq!(take.status, TakeStatus::Complete);
    assert!(take.dropouts.is_empty());
    assert_eq!(take.files.len(), 4);
    for file in &take.files {
        assert_eq!(file.frames, take.frames);
        let channel = session.track(file.track).unwrap().input.unwrap() as usize;
        let samples = read_pcm24(&rig.audio_path(&file.path));
        assert_eq!(samples.len() as u64, take.frames);
        assert_ramp(&samples, channel, &file.path);
    }
    for event in &rig.events {
        assert!(
            !matches!(event, EngineEvent::Alert { .. }),
            "peaks are a cache and must not raise alerts: {event:?}"
        );
    }
    take
}

#[test]
fn a_peaks_folder_that_cannot_be_used_does_not_affect_the_recording() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    let peaks_dir = rig.dir().join("Peaks");

    // Missing: it is created again with the take.
    std::fs::remove_dir_all(&peaks_dir).unwrap();
    rig.record_frames(30_000);
    rig.stop();
    let take = assert_audio_unaffected(&mut rig, 0);
    assert_peaks_match(&rig, &take);

    // Impossible to create: a file is in its place.
    std::fs::remove_dir_all(&peaks_dir).unwrap();
    std::fs::write(&peaks_dir, b"in the way").unwrap();
    rig.record_frames(30_000);
    rig.stop();
    assert_audio_unaffected(&mut rig, 1);
    assert_eq!(std::fs::read(&peaks_dir).unwrap(), b"in the way");
    std::fs::remove_file(&peaks_dir).unwrap();

    // Read-only (where the system enforces it: not for a privileged user).
    std::fs::create_dir(&peaks_dir).unwrap();
    let mut permissions = std::fs::metadata(&peaks_dir).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&peaks_dir, permissions.clone()).unwrap();
    let probe = peaks_dir.join("probe");
    let enforced = std::fs::write(&probe, b"").is_err();
    let _ = std::fs::remove_file(&probe);
    rig.record_frames(30_000);
    rig.stop();
    let take = assert_audio_unaffected(&mut rig, 2);
    rig.sync();
    if enforced {
        assert_eq!(std::fs::read_dir(&peaks_dir).unwrap().count(), 0);
    } else {
        assert_peaks_match(&rig, &take);
    }
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    std::fs::set_permissions(&peaks_dir, permissions).unwrap();

    let session_file = rig.session_file();
    // Once the folder is usable again, the next open fills in what is missing.
    rig.send(EngineCommand::CloseSession);
    rig.wait_event("session closed", |e| {
        matches!(e, EngineEvent::SessionClosed).then_some(())
    });
    rig.send(EngineCommand::OpenSession { file: session_file });
    rig.wait_event("session opened", |e| {
        matches!(e, EngineEvent::SessionOpened { .. }).then_some(())
    });
    let session = rig.mirror().clone();
    for take in &session.takes {
        wait_peaks_match(&rig, take);
    }
    rig.shutdown();
}
