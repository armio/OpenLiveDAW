//! The record path end to end, on the simulated device: what lands in the files and
//! in the session when takes are recorded.

mod common;

use common::{Rig, assert_ramp, config, read_pcm24};
use oldaw_bwf::BwfReader;
use oldaw_core::engine_api::{AlertKind, EngineCommand, EngineEvent, TransportState};
use oldaw_core::naming::take_file_name;
use oldaw_core::session::{MarkerKind, TakeStatus};
use oldaw_core::{SessionEvent, TrackId};
use std::collections::HashSet;

/// Read every file of take `index` of the mirror session and check it against the
/// ramp. Returns `(absolute frame of the first sample, frames)`, which must be the
/// same for every file.
fn check_take_files(rig: &mut Rig, index: usize) -> (u64, u64) {
    let session = rig.mirror().clone();
    let take = &session.takes[index];
    assert!(!take.files.is_empty());
    let mut span = None;
    for file in &take.files {
        let track = session.track(file.track).expect("file of a known track");
        let channel = track.input.expect("recorded tracks have an input") as usize;
        let path = rig.audio_path(&file.path);
        let samples = read_pcm24(&path);
        let first = assert_ramp(&samples, channel, &file.path);
        let this = (first, samples.len() as u64);
        assert_eq!(
            *span.get_or_insert(this),
            this,
            "{} is not aligned",
            file.path
        );
        assert_eq!(file.frames, take.frames, "{}", file.path);
    }
    span.unwrap()
}

#[test]
fn records_sample_exact_files_for_every_armed_track() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(8);
    rig.record_frames(48_000);
    assert_eq!(rig.status().transport, TransportState::Recording);
    rig.stop();

    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 1);
    let take = &session.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    assert_eq!(take.number, 1);
    assert_eq!(take.files.len(), 8);
    assert!(take.frames >= 48_000);
    assert!(take.dropouts.is_empty());

    let (_, frames) = check_take_files(&mut rig, 0);
    assert_eq!(frames, take.frames);

    for (i, track) in session.tracks.iter().enumerate() {
        let file = take
            .file_for(track.id)
            .expect("every armed track has a file");
        let expected = format!("Audio/{}", take_file_name(i + 1, &track.name, 1));
        assert_eq!(file.path, expected);
        let reader = BwfReader::open(&rig.audio_path(&file.path)).unwrap();
        assert_eq!(reader.frames(), take.frames);
        assert_eq!(reader.spec().sample_rate, 48_000);
        let bext = reader.bext().expect("a bext chunk");
        assert_eq!(bext.time_reference, take.time_of_day_frames);
        assert_eq!(bext.description, track.name);
        assert_eq!(bext.originator, "OpenLiveDAW");
        let ixml = reader.ixml().expect("an iXML chunk");
        assert_eq!(
            oldaw_bwf::ixml::first_track_name(ixml).as_deref(),
            Some(track.name.as_str())
        );
    }
    assert_eq!(rig.audio_files().len(), 8);

    // The take start is marked on the timeline.
    assert!(session.markers.iter().any(|m| {
        m.kind == MarkerKind::TakeStart { take: take.id } && m.position == take.timeline_start
    }));
    let status = rig.status();
    assert_eq!(status.transport, TransportState::Stopped);
    assert_eq!(status.dropouts, 0);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn two_takes_in_a_row_do_not_touch_each_other() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    rig.record_frames(20_000);
    rig.stop();
    let first_paths: Vec<String> = rig.mirror().takes[0]
        .files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let first_files: Vec<(String, Vec<u8>)> = first_paths
        .into_iter()
        .map(|p| (p.clone(), std::fs::read(rig.audio_path(&p)).unwrap()))
        .collect();

    rig.record_frames(20_000);
    rig.stop();

    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 2);
    let (a, b) = (&session.takes[0], &session.takes[1]);
    assert_eq!((a.number, b.number), (1, 2));
    assert_ne!(a.id, b.id);
    assert_ne!(a.family_uid, b.family_uid);
    assert_eq!(b.status, TakeStatus::Complete);
    assert!(
        b.timeline_start >= a.end(),
        "take 2 starts at {} inside take 1 ({}..{})",
        b.timeline_start,
        a.timeline_start,
        a.end()
    );
    let paths: HashSet<&str> = a
        .files
        .iter()
        .chain(&b.files)
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(paths.len(), 8, "file names must be distinct");
    assert_eq!(rig.audio_files().len(), 8);
    for (path, bytes) in &first_files {
        assert_eq!(
            &std::fs::read(rig.audio_path(path)).unwrap(),
            bytes,
            "{path} changed while take 2 was recorded"
        );
    }
    let (first_a, frames_a) = check_take_files(&mut rig, 0);
    let (first_b, _) = check_take_files(&mut rig, 1);
    assert!(
        first_b >= first_a + frames_a,
        "take 2 holds later audio than take 1"
    );
    rig.shutdown();
}

#[test]
fn only_armed_tracks_with_a_valid_input_record() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    let ids: Vec<TrackId> = rig.mirror().tracks.iter().map(|t| t.id).collect();
    // Track 2 is disarmed; track 3 points at an input the device does not have.
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackArmChanged {
            id: ids[1],
            armed: false,
        },
    });
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackInputChanged {
            id: ids[2],
            input: Some(40),
        },
    });
    rig.record_frames(10_000);
    let skipped = rig.wait_alert(AlertKind::Other);
    assert!(skipped.message.contains("1 armed track"), "{skipped:?}");
    // The message names the track, so the operator knows which one to fix.
    assert!(skipped.message.contains("(track 3)"), "{skipped:?}");
    rig.stop();

    let session = rig.mirror().clone();
    let take = &session.takes[0];
    let recorded: Vec<TrackId> = take.files.iter().map(|f| f.track).collect();
    assert_eq!(recorded, vec![ids[0], ids[3]]);
    assert_eq!(
        rig.audio_files(),
        vec![
            take_file_name(1, &session.tracks[0].name, 1),
            take_file_name(4, &session.tracks[3].name, 1),
        ]
    );
    check_take_files(&mut rig, 0);

    // With nothing armed, Record is refused and leaves no trace.
    rig.send(EngineCommand::Edit {
        event: SessionEvent::AllTracksArmChanged { armed: false },
    });
    rig.send(EngineCommand::Record);
    let rejected = rig.wait_alert(AlertKind::CommandRejected);
    assert!(rejected.message.contains("armed"), "{rejected:?}");
    rig.sync();
    assert_eq!(rig.mirror().takes.len(), 1);
    assert_eq!(rig.status().transport, TransportState::Stopped);
    assert_eq!(rig.audio_files().len(), 2);
    assert!(
        !rig.events.iter().any(|e| matches!(
            e,
            EngineEvent::Session {
                event: SessionEvent::TakeStarted { take },
                ..
            } if take.number == 2
        )),
        "a rejected Record must not start a take"
    );
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn pre_record_puts_audio_from_before_the_command_into_the_take() {
    const PRE_ROLL: u64 = 2 * 48_000;
    let mut rig = Rig::new(config(2));
    rig.session_and_device(4);
    // Idle until the pre-record buffer is full and the stream is much older than
    // the buffer is long.
    let sim = rig.sim.clone();
    rig.wait_status("a full pre-record buffer", |s| {
        s.pre_record_secs >= 2.0 && sim.frames_delivered() > 500_000
    });
    assert_eq!(rig.status().transport, TransportState::Stopped);

    let before = rig.sim.frames_delivered();
    rig.record();
    let after = rig.sim.frames_delivered();
    rig.wait_status("take length", |s| s.take_frames >= PRE_ROLL + 20_000);
    rig.stop();

    let (first, frames) = check_take_files(&mut rig, 0);
    assert!(frames >= PRE_ROLL + 20_000);
    assert!(
        first < before,
        "the take starts at stream frame {first}, not before the Record command ({before})"
    );
    // The whole buffer went into the take, and nothing older: the take starts a
    // full pre-record length before the point the writer had reached, which lies
    // between the two snapshots of the stream position (less what was still in
    // the ring; allow the writer five seconds of audio of lag).
    assert!(first + PRE_ROLL <= after, "first {first}, after {after}");
    assert!(
        first + PRE_ROLL + 240_000 >= before,
        "first {first}, before {before}"
    );
    let take = &rig.mirror().takes[0];
    assert_eq!(take.frames, frames);
    assert_eq!(take.status, TakeStatus::Complete);
    rig.shutdown();
}

#[test]
fn markers_added_while_recording_land_inside_the_take() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    rig.record_frames(5_000);
    let mut last = rig.status().position;
    for name in [Some("Song 1".to_string()), None, Some("Encore".to_string())] {
        rig.wait_status("the record head to move", |s| s.position > last + 2_000);
        rig.send(EngineCommand::AddMarker { name });
        rig.sync();
        last = rig.status().position;
    }
    rig.wait_status("the record head to move", |s| s.position > last + 2_000);
    rig.stop();

    let session = rig.mirror().clone();
    let take = &session.takes[0];
    let user: Vec<_> = session
        .markers
        .iter()
        .filter(|m| m.kind == MarkerKind::User)
        .collect();
    assert_eq!(user.len(), 3);
    assert_eq!(user[0].name, "Song 1");
    assert!(!user[1].name.is_empty());
    assert_eq!(user[2].name, "Encore");
    let mut previous = take.timeline_start;
    for marker in &user {
        assert!(
            marker.position > previous && marker.position < take.end(),
            "marker {:?} at {} is not after {previous} inside the take {}..{}",
            marker.name,
            marker.position,
            take.timeline_start,
            take.end()
        );
        previous = marker.position;
    }
    rig.shutdown();
}

#[test]
fn a_full_console_of_128_tracks_records_in_one_take() {
    use oldaw_core::engine_api::DeviceConfig;
    use oldaw_core::{SampleFormat, SampleRate};
    use oldaw_engine::{Durability, EngineConfig, SimBackend};

    let mut rig = Rig::new(EngineConfig {
        pre_record_secs: 1,
        checkpoint_secs: 1,
        durability: Durability::Balanced,
        ring_secs: 5.0,
        ..EngineConfig::default()
    });
    let dir = rig.tmp.path().join("Festival");
    rig.send(EngineCommand::NewSession {
        session: oldaw_core::engine_api::NewSession {
            dir,
            name: "Festival".into(),
            sample_rate: SampleRate::SR_96000,
            sample_format: SampleFormat::Pcm24,
            tracks: 128,
        },
    });
    rig.send(EngineCommand::OpenDevice {
        config: DeviceConfig {
            device: SimBackend::device_id(128),
            sample_rate: SampleRate::SR_96000,
            inputs: 128,
            outputs: 128,
            buffer_frames: Some(256),
        },
    });
    let buffer_frames = rig.wait_event("device opened", |e| match e {
        EngineEvent::DeviceOpened { buffer_frames, .. } => Some(*buffer_frames),
        _ => None,
    });
    assert_eq!(buffer_frames, 256);
    rig.record_frames(30_000);
    rig.stop();

    let session = rig.mirror().clone();
    let take = &session.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    assert_eq!(take.files.len(), 128);
    assert!(take.dropouts.is_empty());
    let (_, frames) = check_take_files(&mut rig, 0);
    assert_eq!(frames, take.frames);
    assert_eq!(rig.audio_files().len(), 128);
    let reader = BwfReader::open(&rig.audio_path(&take.files[127].path)).unwrap();
    assert_eq!(reader.spec().sample_rate, 96_000);
    assert_eq!(rig.status().dropouts, 0);
    rig.shutdown();
}

#[test]
fn an_existing_file_is_never_overwritten() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    // Somebody's audio already sits where take 1 of track 1 would go.
    let name = take_file_name(1, &rig.mirror().tracks[0].name, 1);
    let audio = rig.dir().join("Audio");
    std::fs::create_dir_all(&audio).unwrap();
    std::fs::write(audio.join(&name), b"precious").unwrap();

    rig.record_frames(10_000);
    rig.stop();

    assert_eq!(std::fs::read(audio.join(&name)).unwrap(), b"precious");
    let session = rig.mirror().clone();
    let take = &session.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    assert_eq!(take.files.len(), 2);
    let renamed = format!("Audio/{}", name.replace(".wav", "_2.wav"));
    assert_eq!(take.files[0].path, renamed);
    assert_eq!(
        take.files[1].path,
        format!("Audio/{}", take_file_name(2, &session.tracks[1].name, 1))
    );
    check_take_files(&mut rig, 0);
    assert_eq!(rig.audio_files().len(), 3);
    rig.shutdown();
}

/// A file that cannot be created costs that track only: the others record, and
/// the operator is told which track is missing.
#[cfg(unix)]
#[test]
fn a_track_whose_file_cannot_be_created_does_not_stop_the_others() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    let session = rig.mirror().clone();
    // A dangling link where track 3's file belongs: the path does not "exist",
    // yet nothing can be created there.
    let audio = rig.dir().join("Audio");
    std::fs::create_dir_all(&audio).unwrap();
    let blocked = audio.join(take_file_name(3, &session.tracks[2].name, 1));
    std::os::unix::fs::symlink(rig.tmp.path().join("nowhere").join("x.wav"), &blocked).unwrap();

    rig.record_frames(10_000);
    let alert = rig.wait_alert(AlertKind::WriteError);
    assert!(
        alert.message.contains(&session.tracks[2].name) && alert.message.contains("NOT"),
        "{alert:?}"
    );
    rig.stop();

    let after = rig.mirror().clone();
    let take = &after.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    let recorded: Vec<TrackId> = take.files.iter().map(|f| f.track).collect();
    assert_eq!(
        recorded,
        vec![
            session.tracks[0].id,
            session.tracks[1].id,
            session.tracks[3].id
        ]
    );
    check_take_files(&mut rig, 0);
    assert!(
        std::fs::symlink_metadata(&blocked)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}
