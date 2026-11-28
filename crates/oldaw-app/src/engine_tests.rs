//! The UI model against the REAL audio engine (simulated device, no window): the first-run
//! flow of an operator, and a device failure in the middle of a take. These tests are what
//! keeps the UI from relying on behaviour only the demo engine has.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oldaw_core::engine_api::{AlertKind, DeviceState, EngineCommand, EngineControl};
use oldaw_core::meter::MeterBallistics;
use oldaw_core::session::TakeStatus;
use oldaw_core::{MarkerKind, SampleRate};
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
            folder: parent.path().to_path_buf(),
        })
    );
    model.submit_text("First Night", now);
    pump(&mut model, "the new session", |m| m.session.is_some());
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
