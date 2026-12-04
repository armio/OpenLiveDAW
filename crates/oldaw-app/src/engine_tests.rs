//! The UI model against the REAL audio engine (simulated device, no window): the first-run
//! flow of an operator, and a device failure in the middle of a take. These tests are what
//! keeps the UI from relying on behaviour only the demo engine has.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oldaw_core::engine_api::{AlertKind, DeviceState, EngineCommand, EngineControl};
use oldaw_core::meter::MeterBallistics;
use oldaw_core::session::TakeStatus;
use oldaw_core::{FrameRate, MarkerKind, SampleRate};
use oldaw_engine::{Durability, Engine, EngineConfig, SimBackend, SimHandle, SimOptions};

use crate::model::{AppModel, Dialog};

const TIMEOUT: Duration = Duration::from_secs(20);

/// Tick the model like the window does until `done` holds.
fn pump(model: &mut AppModel, what: &str, done: impl Fn(&AppModel) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        model.tick(Instant::now());
        if done(model) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn last_toast(model: &AppModel) -> String {
    model
        .toasts
        .back()
        .map(|t| t.text.clone())
        .unwrap_or_default()
}

/// A real engine with the simulated devices the application ships (real-time tone), and the
/// model a window would hold.
fn start() -> (Engine, SimHandle, AppModel) {
    let sim = SimBackend::new(SimOptions::realtime_tone());
    let handle = sim.handle();
    let engine = Engine::spawn(
        EngineConfig {
            pre_record_secs: 1,
            durability: Durability::Fast,
            ..EngineConfig::default()
        },
        vec![Arc::new(sim)],
    );
    let mut model = AppModel::new(Arc::new(engine.clone()));
    model.refresh_devices();
    pump(&mut model, "the device list", |m| !m.devices.is_empty());
    (engine, handle, model)
}

fn wav_files(session_dir: &Path) -> Vec<(String, u64)> {
    let mut files: Vec<(String, u64)> = std::fs::read_dir(session_dir.join("Audio"))
        .expect("the session has an Audio folder")
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.metadata().unwrap().len(),
            )
        })
        .filter(|(name, _)| name.ends_with(".wav"))
        .collect();
    files.sort();
    files
}

#[test]
fn first_run_flow_records_to_disk() {
    let parent = tempfile::tempdir().unwrap();
    let (engine, _handle, mut model) = start();
    let now = Instant::now();

    // RECORD before anything is set up: the operator is told what to do, nothing is sent.
    model.press_record(now);
    assert!(last_toast(&model).contains("Go to SESSION"));

    // SETUP: open "Sim 64".
    let info = model
        .devices
        .iter()
        .find(|d| d.id.name == "Sim 64")
        .expect("the simulated 64-channel device is listed")
        .clone();
    model.open_device(&info, SampleRate::SR_48000, Some(256), now);
    pump(&mut model, "the device to open", |m| {
        m.device_config.is_some() && m.status.device == DeviceState::Running
    });
    assert_eq!(model.status.input_channels, 64);
    assert_eq!(model.status.sample_rate, Some(48_000));
    assert!(model.banners.is_empty(), "{:?}", model.banners);

    // A device but no session yet.
    model.press_record(now);
    assert!(last_toast(&model).contains("Go to SESSION"));

    // SESSION: New session, one track per device input, in the chosen folder.
    model.session_parent_override = Some(parent.path().to_path_buf());
    model.open_new_session_dialog(now);
    assert_eq!(
        model.dialog,
        Some(Dialog::NewSession {
            tracks: 64,
            sample_rate: SampleRate::SR_48000,
            frame_rate: FrameRate::Fps25,
            folder: parent.path().to_path_buf(),
        })
    );
    // One step up from 25 fps: the engine creates the session at its own default and the
    // chosen frame rate follows as an edit.
    model.step_new_session_frame_rate(true);
    model.submit_text("First Night", now);
    pump(&mut model, "the new session", |m| m.session.is_some());
    pump(&mut model, "the chosen frame rate", |m| {
        m.session
            .as_ref()
            .is_some_and(|s| s.frame_rate == FrameRate::Fps29_97Df)
    });
    assert_eq!(model.pending_frame_rate, None);
    let session_dir = parent.path().join("First Night");
    assert_eq!(model.session_dir.as_deref(), Some(session_dir.as_path()));
    assert_eq!(model.tracks().len(), 64);
    assert!(model.tracks().iter().all(|t| t.armed), "arm is the default");
    assert!(session_dir.join("First Night.oldaw").is_file());
    assert_eq!(model.record_blocker(), None);

    // The meters follow the device before anything is recorded.
    pump(&mut model, "moving input meters", |m| {
        m.meters.len() == 64
            && m.meters
                .iter()
                .all(|meter| meter.level_db > MeterBallistics::FLOOR_DB)
    });

    // RECORD, a marker, then STOP through the confirmation dialog.
    model.press_record(now);
    pump(&mut model, "the take to start", |m| {
        m.is_recording()
            && m.session
                .as_ref()
                .is_some_and(|s| s.recording_take().is_some())
    });
    assert_eq!(model.stop_dialog_body().split(' ').next(), Some("Take"));
    model.add_marker(now);
    pump(&mut model, "the marker", |m| {
        m.session.as_ref().is_some_and(|s| {
            s.markers
                .iter()
                .any(|marker| marker.kind == MarkerKind::User)
        })
    });
    assert!(last_toast(&model).contains("added at"));
    pump(&mut model, "one second of take", |m| {
        m.status.take_frames >= 48_000
    });
    model.press_stop(Instant::now());
    assert_eq!(model.dialog, Some(Dialog::ConfirmStop));
    assert!(model.is_recording(), "STOP alone never ends a take");
    model.confirm_stop_recording();
    pump(&mut model, "the take to finish", |m| {
        !m.is_recording()
            && m.session
                .as_ref()
                .is_some_and(|s| s.takes.len() == 1 && s.takes[0].status == TakeStatus::Complete)
    });
    assert!(model.banners.is_empty(), "{:?}", model.banners);

    // On disk: one file per armed track, each as long as the take.
    let take = model.session.as_ref().unwrap().takes[0].clone();
    assert_eq!(take.files.len(), 64);
    assert!(take.frames >= 48_000);
    assert!(take.dropouts.is_empty());
    let files = wav_files(&session_dir);
    assert_eq!(files.len(), 64, "{files:?}");
    let audio_bytes = take.frames * 3; // mono, 24-bit
    for (name, len) in &files {
        assert!(
            *len >= audio_bytes && *len < audio_bytes + 64 * 1024,
            "{name}: {len} bytes for {audio_bytes} bytes of audio"
        );
    }

    // Quitting is allowed now and the engine stops by itself.
    assert!(model.request_quit(Instant::now()));
    assert!(engine.wait_stopped(TIMEOUT));
}

#[test]
fn a_lost_device_ends_the_take_and_stays_on_screen() {
    let parent = tempfile::tempdir().unwrap();
    let (engine, handle, mut model) = start();
    let now = Instant::now();
    let info = model
        .devices
        .iter()
        .find(|d| d.id.name == "Sim 64")
        .unwrap()
        .clone();
    model.open_device(&info, SampleRate::SR_48000, Some(256), now);
    pump(&mut model, "the device to open", |m| {
        m.status.device == DeviceState::Running
    });
    model.session_parent_override = Some(parent.path().to_path_buf());
    model.open_new_session_dialog(now);
    model.submit_text("Cable", now);
    pump(&mut model, "the new session", |m| m.session.is_some());
    model.press_record(now);
    pump(&mut model, "half a second of take", |m| {
        m.is_recording() && m.status.take_frames >= 24_000
    });
    // The stop question is open when the device goes away.
    model.press_stop(Instant::now());
    assert_eq!(model.dialog, Some(Dialog::ConfirmStop));

    handle.fail("cable pulled");
    pump(&mut model, "the device-lost banner", |m| {
        m.banners
            .iter()
            .any(|b| b.alert.kind == AlertKind::DeviceLost)
    });
    // The engine reports the stopped transport and the closed take before the alert; by the
    // time the banner is up the model shows all of it.
    assert!(!model.is_recording());
    assert_eq!(model.dialog, None, "the stop question is withdrawn");
    let session = model.session.as_ref().unwrap();
    assert_eq!(session.takes.len(), 1);
    assert_ne!(session.takes[0].status, TakeStatus::Recording);
    assert!(
        session.takes[0].frames >= 24_000,
        "the audio so far is kept"
    );
    assert_eq!(wav_files(&parent.path().join("Cable")).len(), 64);

    // RECORD now explains that the device has to be reopened, and reopening works.
    pump(&mut model, "the device state", |m| {
        m.status.device == DeviceState::Reconnecting
    });
    model.press_record(Instant::now());
    assert!(last_toast(&model).contains("open it again"));
    model.open_device(&info, SampleRate::SR_48000, Some(256), Instant::now());
    pump(&mut model, "the device to reopen", |m| {
        m.status.device == DeviceState::Running
    });
    assert_eq!(model.record_blocker(), None);
    model.press_record(Instant::now());
    pump(&mut model, "the second take", |m| {
        m.is_recording() && m.session.as_ref().is_some_and(|s| s.takes.len() == 2)
    });

    // Quitting while recording asks first; confirming lets the engine close the take.
    assert!(!model.request_quit(Instant::now()));
    assert_eq!(model.dialog, Some(Dialog::ConfirmQuitWhileRecording));
    assert!(model.confirm_quit());
    assert!(engine.wait_stopped(TIMEOUT));
    engine.send(EngineCommand::Shutdown); // harmless after the engine has stopped
    assert_eq!(wav_files(&parent.path().join("Cable")).len(), 128);
}

#[test]
fn playback_loop_mute_and_solo_show_in_the_model() {
    let parent = tempfile::tempdir().unwrap();
    let (engine, _handle, mut model) = start();
    let now = Instant::now();
    let info = model
        .devices
        .iter()
        .find(|d| d.id.name == "Sim 64")
        .expect("the simulated 64-channel device is listed")
        .clone();
    model.open_device(&info, SampleRate::SR_48000, Some(256), now);
    pump(&mut model, "the device to open", |m| {
        m.status.device == DeviceState::Running
    });
    model.session_parent_override = Some(parent.path().to_path_buf());
    model.open_new_session_dialog(now);
    model.submit_text("Soundcheck", now);
    pump(&mut model, "the new session", |m| m.session.is_some());
    model.press_record(now);
    pump(&mut model, "two seconds of take", |m| {
        m.status.take_frames >= 96_000
    });
    model.press_stop(Instant::now());
    model.confirm_stop_recording();
    pump(&mut model, "the take to finish", |m| {
        !m.is_recording()
            && m.session
                .as_ref()
                .is_some_and(|s| s.takes.len() == 1 && s.takes[0].status == TakeStatus::Complete)
    });
    let take = model.session.as_ref().unwrap().takes[0].clone();
    let tracks = model.tracks().to_vec();
    let (first, second) = (tracks[0].clone(), tracks[1].clone());

    // PLAY right after a take: the playhead rests at the end of the session, so playback
    // starts at the last take instead of stopping at once.
    assert_eq!(model.status.position, take.timeline_start + take.frames);
    model.press_play(Instant::now());
    pump(&mut model, "playback from the start of the take", |m| {
        m.status.is_playing() && m.status.position < take.timeline_start + take.frames
    });
    model.press_stop(Instant::now());
    pump(&mut model, "the stop", |m| !m.status.is_playing());

    // Stopped: the track meters show the inputs, the outputs are silent.
    pump(&mut model, "silent outputs", |m| {
        m.output_meters.len() == 64
            && m.output_meters
                .iter()
                .all(|meter| meter.level_db <= MeterBallistics::FLOOR_DB + 0.01)
    });
    assert!(model.track_meter(&first).unwrap().level_db > MeterBallistics::FLOOR_DB);

    // A loop and a locate arrive in the status the views draw from.
    let range = (take.timeline_start + 24_000, take.timeline_start + 72_000);
    model.set_loop_range(range);
    model.locate(range.0 + 100, Instant::now());
    pump(&mut model, "the loop and the playhead", |m| {
        m.status.loop_range == Some(range) && m.status.position == range.0 + 100
    });

    // PLAY: the playhead moves and stays inside the loop for longer than the loop lasts.
    model.press_play(Instant::now());
    pump(&mut model, "playback", |m| {
        m.status.is_playing() && m.status.position > range.0 + 100
    });
    let started = Instant::now();
    let mut wrapped = false;
    let mut last = model.status.position;
    while started.elapsed() < Duration::from_millis(1_800) {
        model.tick(Instant::now());
        let position = model.status.position;
        assert!(
            (range.0..range.1).contains(&position),
            "the playhead {position} left the loop {range:?}"
        );
        wrapped |= position < last;
        last = position;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(wrapped, "a one-second loop wraps within 1.8 s");
    let live = |m: &AppModel, t: &oldaw_core::session::Track| {
        m.track_meter(t).unwrap().level_db > MeterBallistics::FLOOR_DB + 1.0
    };
    pump(&mut model, "both output meters", |m| {
        live(m, &first) && live(m, &second)
    });

    // MUTE the first track: its meter falls silent, the second keeps moving.
    model.toggle_mute(first.id);
    pump(&mut model, "the muted track to fall silent", |m| {
        !live(m, &first) && live(m, &second)
    });
    model.toggle_mute(first.id);
    pump(&mut model, "the unmuted track", |m| live(m, &first));

    // SOLO the first track: only it moves.
    model.toggle_solo(first.id);
    pump(&mut model, "only the soloed track", |m| {
        live(m, &first) && m.tracks().iter().skip(1).all(|t| !live(m, t))
    });
    model.toggle_solo(first.id);
    pump(&mut model, "all tracks again", |m| live(m, &second));

    model.press_stop(Instant::now());
    pump(&mut model, "the stop", |m| !m.status.is_playing());
    assert!(model.banners.is_empty(), "{:?}", model.banners);

    // Close and open the session again: the loop comes back with it.
    let file = parent.path().join("Soundcheck").join("Soundcheck.oldaw");
    engine.send(EngineCommand::CloseSession);
    pump(&mut model, "the session to close", |m| {
        m.session.is_none() && m.status.loop_range.is_none()
    });
    model.open_session_file(file, Instant::now());
    pump(&mut model, "the session and its loop", |m| {
        m.session.is_some() && m.status.loop_range == Some(range)
    });

    engine.send(EngineCommand::Shutdown);
    assert!(engine.wait_stopped(TIMEOUT));
}

/// Record one take of about `frames` and stop it through the confirmation dialog.
fn record_one_take(model: &mut AppModel, frames: u64) {
    let before = model.session.as_ref().map_or(0, |s| s.takes.len());
    model.press_record(Instant::now());
    pump(model, "the take to start", |m| m.is_recording());
    pump(model, "the take to grow", |m| {
        m.status.take_frames >= frames
    });
    model.press_stop(Instant::now());
    model.confirm_stop_recording();
    pump(model, "the take to finish", |m| {
        !m.is_recording()
            && m.session.as_ref().is_some_and(|s| {
                s.takes.len() == before + 1 && s.takes[before].status == TakeStatus::Complete
            })
    });
}

/// "I changed a session from sequential to time of day but it did not do it": the whole
/// path against the real engine. The mode is committed, echoed, saved and survives
/// reopening; the next take sits at its clock time; and the takes recorded before can be
/// moved there (and back), on disk as well.
#[test]
fn the_timeline_mode_changes_where_takes_are_and_survives_reopening() {
    use oldaw_core::TimelineMode;

    let parent = tempfile::tempdir().unwrap();
    let (engine, _handle, mut model) = start();
    let now = Instant::now();
    let info = model
        .devices
        .iter()
        .find(|d| d.id.name == "Sim 64")
        .unwrap()
        .clone();
    model.open_device(&info, SampleRate::SR_48000, Some(256), now);
    pump(&mut model, "the device to open", |m| {
        m.status.device == DeviceState::Running
    });
    model.session_parent_override = Some(parent.path().to_path_buf());
    model.open_new_session_dialog(now);
    model.submit_text("Clock", now);
    pump(&mut model, "the new session", |m| m.session.is_some());
    let file = parent.path().join("Clock").join("Clock.oldaw");
    let session = |m: &AppModel| m.session.clone().unwrap();
    assert_eq!(
        session(&model).timeline_mode,
        TimelineMode::Sequential { gap_secs: 2 }
    );

    // Two takes in Sequential mode: at 0 and 2 s after the first.
    record_one_take(&mut model, 12_000);
    record_one_take(&mut model, 12_000);
    let before = session(&model);
    let (first, second) = (before.takes[0].clone(), before.takes[1].clone());
    assert_eq!(first.timeline_start, 0);
    assert_eq!(second.timeline_start, first.frames + 2 * 48_000);
    assert!(first.time_of_day_frames > 0, "takes know their clock time");
    // Pre-record reaches back: a take started right after another one can begin, by the
    // clock, before that one ended. It then sits right after it, as it would have if it
    // had been recorded in Time of day mode.
    let first_at = first.time_of_day_frames;
    let second_at = second.time_of_day_frames.max(first_at + first.frames);

    // Time of day, [Only new takes]: committed and echoed, the old takes stay.
    model.set_timeline_mode(TimelineMode::TimeOfDay, now);
    assert_eq!(
        model.dialog,
        Some(Dialog::MoveTakes {
            mode: TimelineMode::TimeOfDay
        })
    );
    model.choose_move_takes(false, now);
    pump(&mut model, "the mode", |m| {
        session(m).timeline_mode == TimelineMode::TimeOfDay
    });
    assert!(last_toast(&model).starts_with("Timeline: Time of day."));
    assert!(last_toast(&model).contains("2 existing takes stay"));
    assert_eq!(
        session(&model).takes[1].timeline_start,
        second.timeline_start
    );

    // The NEXT take sits at its clock time.
    record_one_take(&mut model, 12_000);
    let third = session(&model).takes[2].clone();
    assert_eq!(third.timeline_start, third.time_of_day_frames);
    assert!(third.timeline_start > second.end());
    let third_at = third.timeline_start.max(second_at + second.frames);

    // Saved, and still there after closing and opening the session.
    model.save_session();
    engine.send(EngineCommand::CloseSession);
    pump(&mut model, "the session to close", |m| m.session.is_none());
    let on_disk = oldaw_core::journal::load_snapshot(&file).unwrap();
    assert_eq!(on_disk.timeline_mode, TimelineMode::TimeOfDay);
    model.open_session_file(file.clone(), Instant::now());
    pump(&mut model, "the session to open again", |m| {
        m.session.is_some()
    });
    assert_eq!(session(&model).timeline_mode, TimelineMode::TimeOfDay);
    // (Three when the third take, by the clock, begins before the second one ends there.)
    let out_of_place = if third_at == third.timeline_start {
        2
    } else {
        3
    };
    assert_eq!(
        model.takes_out_of_place_hint(),
        Some(format!(
            "{out_of_place} takes recorded earlier are not at their clock time. Tap Time of \
             day again to move them."
        ))
    );

    // A marker in the first take and a loop in the second, then [Move existing takes].
    model.locate(first.timeline_start + 4_800, now);
    model.add_marker(now);
    pump(&mut model, "the marker", |m| {
        session(m)
            .markers
            .iter()
            .any(|x| x.kind == MarkerKind::User)
    });
    let loop_range = (second.timeline_start + 1_000, second.timeline_start + 9_000);
    engine.send(EngineCommand::SetLoop {
        range: Some(loop_range),
    });
    pump(&mut model, "the loop", |m| {
        m.status.loop_range == Some(loop_range)
    });
    model.set_timeline_mode(TimelineMode::TimeOfDay, now);
    model.choose_move_takes(true, now);
    pump(&mut model, "the moved takes", |m| {
        session(m).takes[0].timeline_start == first_at
    });
    let moved = session(&model);
    assert_eq!(moved.takes[1].timeline_start, second_at);
    assert_eq!(moved.takes[2].timeline_start, third_at);
    let toast = last_toast(&model);
    assert!(toast.starts_with("Time of day: "), "{toast}");
    assert!(
        toast.contains("moved to the clock time of recording."),
        "{toast}"
    );
    assert_eq!(
        toast.contains("right after"),
        second_at != second.time_of_day_frames || third_at != third.time_of_day_frames,
        "{toast}"
    );
    let user_marker = moved
        .markers
        .iter()
        .find(|x| x.kind == MarkerKind::User)
        .unwrap();
    assert_eq!(user_marker.position, first_at + 4_800);
    for take in &moved.takes {
        let start_marker = moved
            .markers
            .iter()
            .find(|x| x.kind == MarkerKind::TakeStart { take: take.id })
            .unwrap();
        assert_eq!(start_marker.position, take.timeline_start);
    }
    let moved_loop = (second_at + 1_000, second_at + 9_000);
    pump(&mut model, "the loop to follow its take", |m| {
        m.status.loop_range == Some(moved_loop)
    });
    assert_eq!(
        model.status.position,
        first_at + 4_800,
        "the playhead went with its take"
    );
    assert_eq!(model.takes_out_of_place_hint(), None);
    assert!(model.banners.is_empty(), "{:?}", model.banners);

    // Playback runs at the new positions: the playhead moves on inside the moved take.
    model.press_play(Instant::now());
    pump(&mut model, "playback in the moved take", |m| {
        m.status.is_playing() && m.status.position > second_at + 2_000
    });
    model.press_stop(Instant::now());
    pump(&mut model, "the stop", |m| !m.status.is_playing());

    // Not while recording: refused in the model, nothing reaches the engine.
    model.press_record(Instant::now());
    pump(&mut model, "the take to start", |m| m.is_recording());
    model.set_timeline_mode(TimelineMode::Sequential { gap_secs: 2 }, Instant::now());
    assert_eq!(model.dialog, None);
    assert!(last_toast(&model).contains("while recording"));
    model.press_stop(Instant::now());
    model.confirm_stop_recording();
    pump(&mut model, "the take to finish", |m| !m.is_recording());

    // Back to Sequential with the takes: packed in recording order, 2 s apart; and the
    // journal alone (no save) brings that back after reopening.
    model.set_timeline_mode(TimelineMode::Sequential { gap_secs: 2 }, now);
    assert!(matches!(model.dialog, Some(Dialog::MoveTakes { .. })));
    model.choose_move_takes(true, now);
    pump(&mut model, "the packed takes", |m| {
        let s = session(m);
        s.timeline_mode == (TimelineMode::Sequential { gap_secs: 2 })
            && s.takes[0].timeline_start == 0
    });
    let packed = session(&model);
    for pair in packed.takes.windows(2) {
        assert_eq!(pair[1].timeline_start, pair[0].end() + 2 * 48_000);
    }
    assert!(last_toast(&model).starts_with("Sequential: 4 takes moved"));
    engine.send(EngineCommand::CloseSession);
    pump(&mut model, "the session to close", |m| m.session.is_none());
    model.open_session_file(file, Instant::now());
    pump(&mut model, "the session to open again", |m| {
        m.session.is_some()
    });
    let reopened = session(&model);
    assert_eq!(
        reopened.timeline_mode,
        TimelineMode::Sequential { gap_secs: 2 }
    );
    let starts = |s: &oldaw_core::Session| -> Vec<u64> {
        s.takes.iter().map(|t| t.timeline_start).collect()
    };
    assert_eq!(starts(&reopened), starts(&packed));

    engine.send(EngineCommand::Shutdown);
    assert!(engine.wait_stopped(TIMEOUT));
}
