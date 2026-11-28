//! What happens to a recording when things go wrong: a crash, a disk that stops
//! taking data, a device that hangs or disappears, a shutdown in the middle of a
//! take.

mod common;

use common::{
    PATIENCE, Rig, assert_ramp, assert_ramp_with_gaps, assert_saved_matches, config, read_pcm24,
};
use oldaw_bwf::BwfReader;
use oldaw_core::engine_api::{
    AlertKind, DeviceState, EngineCommand, EngineEvent, Severity, TransportState,
};
use oldaw_core::journal::load_snapshot;
use oldaw_core::session::TakeStatus;
use oldaw_core::{SessionEvent, TakeId};
use oldaw_engine::backend::sim::ramp_pcm24;
use oldaw_engine::{Durability, EngineConfig};
use std::time::Duration;

fn wait_progress(rig: &mut Rig) -> (TakeId, u64) {
    rig.wait_event("take progress", |e| match e {
        EngineEvent::Session {
            event: SessionEvent::TakeProgress { id, frames },
            ..
        } => Some((*id, *frames)),
        _ => None,
    })
}

#[test]
fn a_crash_loses_nothing_that_was_checkpointed() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    rig.record();
    let (take_id, _) = wait_progress(&mut rig);
    let (_, durable) = wait_progress(&mut rig);
    assert!(durable > 0);
    let session_file = rig.session_file();

    // Crash: no file is finalized, the take is not closed, nothing is saved.
    rig.engine.abort_for_test();
    assert!(rig.engine.wait_stopped(PATIENCE));
    let Rig { tmp, engine, .. } = rig;
    drop(engine);

    let mut rig = Rig::in_dir(config(0), tmp);
    rig.send(EngineCommand::OpenSession { file: session_file });
    let report = rig.wait_event("session opened", |e| match e {
        EngineEvent::SessionOpened { report, .. } => Some(report.clone()),
        _ => None,
    });
    assert_eq!(report.interrupted_takes, vec![take_id]);
    let alert = rig.wait_alert(AlertKind::SessionRecovered);
    assert_eq!(alert.severity, Severity::Info, "{alert:?}");
    assert!(alert.message.contains("4 of 4 files"), "{alert:?}");

    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 1);
    let take = &session.takes[0];
    assert_eq!(take.id, take_id);
    assert_eq!(take.status, TakeStatus::Recovered);
    assert!(
        take.frames >= durable,
        "recovered {} frames, {durable} were reported durable",
        take.frames
    );
    let mut first_frame = None;
    for file in &take.files {
        let channel = session.track(file.track).unwrap().input.unwrap() as usize;
        let samples = read_pcm24(&rig.audio_path(&file.path));
        assert!(samples.len() as u64 >= take.frames);
        assert_eq!(samples.len() as u64, file.frames, "{}", file.path);
        let first = assert_ramp(&samples, channel, &file.path);
        assert_eq!(*first_frame.get_or_insert(first), first);
    }
    // The repaired state is on disk, so the next open is uneventful.
    let saved = load_snapshot(&rig.session_file()).unwrap();
    assert_eq!(saved.takes[0].status, TakeStatus::Recovered);
    assert_eq!(saved.takes[0].frames, take.frames);

    // And the session can go straight on recording.
    rig.open_device(4, session.sample_rate);
    rig.record_frames(10_000);
    rig.stop();
    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 2);
    assert_eq!(session.takes[1].number, 2);
    assert_eq!(session.takes[1].status, TakeStatus::Complete);
    assert!(session.takes[1].timeline_start >= session.takes[0].end());
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn an_overflow_becomes_silence_of_exactly_the_lost_length() {
    // A one-second ring and a writer that stops serving it for a while, as a
    // blocked disk would make it.
    let mut rig = Rig::new(EngineConfig {
        pre_record_secs: 0,
        checkpoint_secs: 1,
        durability: Durability::Fast,
        ring_secs: 1.0,
    });
    rig.session_and_device(4);
    rig.record_frames(20_000);
    let dropouts_before = rig.status().dropouts;
    let delivered = rig.sim.frames_delivered();
    rig.engine.pause_writer_for_test(Duration::from_millis(800));
    // The device goes on delivering: far more than the ring holds.
    let sim = rig.sim.clone();
    rig.wait_status("the device to outrun the ring", |_| {
        sim.frames_delivered() > delivered + 4 * 48_000
    });
    rig.wait_status("the overflow to be counted", |s| {
        s.dropouts > dropouts_before
    });
    let dropout = rig.wait_event("a dropout in the take", |e| match e {
        EngineEvent::Session {
            event: SessionEvent::TakeDropout { dropout, .. },
            ..
        } => Some(*dropout),
        _ => None,
    });
    assert!(dropout.frames > 0);
    let alert = rig.wait_alert(AlertKind::Dropout);
    assert_eq!(alert.severity, Severity::Warning);
    // Record on well past the gap.
    let resume = rig.status().take_frames;
    rig.wait_status("audio after the gap", |s| s.take_frames >= resume + 30_000);
    rig.stop();

    let session = rig.mirror().clone();
    let take = &session.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    assert!(!take.dropouts.is_empty());
    let gaps: Vec<(u64, u64)> = take
        .dropouts
        .iter()
        .map(|d| (d.at, d.at + d.frames))
        .collect();
    let lost: u64 = take.dropouts.iter().map(|d| d.frames).sum();
    assert!(lost >= 512, "only {lost} frames lost");
    assert!(gaps.iter().all(|&(_, end)| end <= take.frames));
    let mut first_frame = None;
    for file in &take.files {
        let channel = session.track(file.track).unwrap().input.unwrap() as usize;
        let samples = read_pcm24(&rig.audio_path(&file.path));
        assert_eq!(samples.len() as u64, take.frames);
        // Every sample outside the gaps sits at its absolute position, so the
        // audio after a gap is exactly as late as the gap is long.
        let (first, silent) = assert_ramp_with_gaps(&samples, channel, &gaps, &file.path);
        assert_eq!(*first_frame.get_or_insert(first), first);
        // The device drops whole blocks of 512 frames, so that is what the
        // silence is made of (the ramp itself passes through zero once per
        // period, which can hide one silent frame). Dropouts close together are
        // reported as one affected span, so `lost` is an upper bound.
        assert!(
            silent >= 511 && silent <= lost && (silent % 512 == 0 || silent % 512 == 511),
            "{}: {silent} silent frames, {lost} reported as affected",
            file.path
        );
        // There is audio after the gap, at its absolute position.
        let resume = gaps[0].1 as usize;
        let aligned = samples[resume..]
            .iter()
            .enumerate()
            .filter(|&(i, &v)| v == ramp_pcm24(first + (resume + i) as u64, channel))
            .count();
        assert!(
            aligned >= 20_000,
            "{}: {aligned} frames after the gap",
            file.path
        );
    }
    assert!(
        session
            .markers
            .iter()
            .any(|m| m.kind == oldaw_core::session::MarkerKind::Dropout)
    );
    assert!(rig.status().dropouts > dropouts_before);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

/// Check that the take of the mirror session is complete on disk: every file
/// readable, as long as the session says, and the ramp throughout.
fn assert_take_is_whole(rig: &mut Rig) {
    let session = rig.mirror().clone();
    let take = session.takes.last().expect("a take");
    assert_eq!(take.status, TakeStatus::Complete);
    assert!(take.frames > 0);
    for file in &take.files {
        let channel = session.track(file.track).unwrap().input.unwrap() as usize;
        let path = rig.audio_path(&file.path);
        let reader = BwfReader::open(&path).unwrap();
        assert!(!reader.length_inferred(), "{} was not finalized", file.path);
        let samples = read_pcm24(&path);
        assert_eq!(samples.len() as u64, take.frames, "{}", file.path);
        assert_ramp(&samples, channel, &file.path);
    }
}

#[test]
fn a_lost_device_ends_the_take_cleanly() {
    let mut rig = Rig::new(config(0));
    // This test is about the manual way back; automatic reconnection has its own.
    rig.engine.set_reconnect_interval_for_test(None);
    rig.session_and_device(4);
    rig.record_frames(20_000);
    rig.sim.fail("cable pulled");
    // The take is closed first, then the operator is told.
    rig.wait_transport(TransportState::Stopped);
    let alert = rig.wait_alert(AlertKind::DeviceLost);
    assert_eq!(alert.severity, Severity::Critical);
    assert!(alert.message.contains("cable pulled"), "{alert:?}");
    assert!(alert.message.contains("closed safely"), "{alert:?}");
    let status = rig.wait_status("the device to leave Running", |s| {
        s.device != DeviceState::Running
    });
    assert_eq!(status.transport, TransportState::Stopped);
    assert_take_is_whole(&mut rig);

    // Nothing records until the device is back.
    rig.send(EngineCommand::Record);
    rig.wait_alert(AlertKind::CommandRejected);
    rig.sync();
    assert_eq!(rig.mirror().takes.len(), 1);

    // Reopening the device by hand brings everything back.
    rig.open_device(4, oldaw_core::SampleRate::SR_48000);
    assert_eq!(rig.status().device, DeviceState::Running);
    rig.record_frames(10_000);
    rig.stop();
    assert_eq!(rig.mirror().takes.len(), 2);
    assert_take_is_whole(&mut rig);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_stalled_device_ends_the_take_cleanly() {
    let mut rig = Rig::new(config(0));
    rig.engine.set_reconnect_interval_for_test(None);
    rig.session_and_device(4);
    rig.record_frames(20_000);
    // The device hangs for longer than the engine is willing to wait.
    rig.sim.stall(Duration::from_secs(600));
    rig.wait_transport(TransportState::Stopped);
    let alert = rig.wait_alert(AlertKind::DeviceLost);
    assert_eq!(alert.severity, Severity::Critical);
    assert!(alert.message.contains("closed safely"), "{alert:?}");
    rig.wait_status("the device to leave Running", |s| {
        s.device != DeviceState::Running
    });
    assert_take_is_whole(&mut rig);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn shutdown_while_recording_finalizes_the_take_and_saves() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(4);
    rig.record_frames(20_000);
    let session_file = rig.session_file();
    rig.send(EngineCommand::Shutdown);
    assert!(rig.engine.wait_stopped(PATIENCE), "engine did not stop");
    rig.wait_event("the Stopped event", |e| {
        matches!(e, EngineEvent::Stopped).then_some(())
    });
    assert_take_is_whole(&mut rig);

    let saved = load_snapshot(&session_file).unwrap();
    assert_saved_matches(&saved, rig.mirror());
    assert_eq!(saved.takes[0].status, TakeStatus::Complete);
    assert!(saved.takes[0].frames >= 20_000);
}

#[test]
fn dropping_the_last_handle_finalizes_the_take_and_saves() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    rig.record_frames(20_000);
    let session_file = rig.session_file();
    let Rig { engine, tmp, .. } = rig;
    drop(engine);

    let saved = load_snapshot(&session_file).unwrap();
    assert_eq!(saved.takes.len(), 1);
    let take = &saved.takes[0];
    assert_eq!(take.status, TakeStatus::Complete);
    assert!(take.frames >= 20_000);
    for file in &take.files {
        let path = file
            .path
            .split('/')
            .fold(session_file.parent().unwrap().to_path_buf(), |p, part| {
                p.join(part)
            });
        let reader = BwfReader::open(&path).unwrap();
        assert!(!reader.length_inferred());
        assert_eq!(reader.frames(), take.frames);
    }
    drop(tmp);
}
