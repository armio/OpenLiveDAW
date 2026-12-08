//! Session lifecycle, edits and device rules as seen through `EngineControl`.

mod common;

use common::{Rig, assert_saved_matches, config};
use oldaw_core::engine_api::{
    AlertKind, DeviceConfig, DeviceState, EngineCommand, EngineControl, EngineEvent, TransportState,
};
use oldaw_core::journal::load_snapshot;
use oldaw_core::session::TakeStatus;
use oldaw_core::{SampleRate, SessionEvent, TrackId};
use oldaw_engine::SimBackend;

#[test]
fn edits_round_trip_and_invalid_edits_change_nothing() {
    let mut rig = Rig::new(config(0));
    rig.new_session("Show", 4, SampleRate::SR_48000);
    let id = rig.mirror().tracks[1].id;
    let rename = SessionEvent::TrackRenamed {
        id,
        name: "Kick".into(),
        locked: true,
    };
    rig.send(EngineCommand::Edit {
        event: rename.clone(),
    });
    let echoed = rig.wait_event("the edit to come back", |e| match e {
        EngineEvent::Session { event, .. } => Some(event.clone()),
        _ => None,
    });
    assert_eq!(echoed, rename);
    assert_eq!(rig.mirror().tracks[1].name, "Kick");
    assert!(rig.mirror().tracks[1].name_locked);

    rig.send(EngineCommand::SaveSession);
    rig.sync();
    let saved = load_snapshot(&rig.session_file()).unwrap();
    assert_saved_matches(&saved, rig.mirror());

    // Edits the session cannot take are refused and leave it as it was.
    let before = rig.mirror().clone();
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackRenamed {
            id: TrackId(999),
            name: "Ghost".into(),
            locked: false,
        },
    });
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("not applied"), "{alert:?}");
    // Takes belong to the engine: a front end cannot forge one.
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TakeFinished {
            id: oldaw_core::TakeId(1),
            frames: 10,
            status: TakeStatus::Complete,
            file_frames: Vec::new(),
        },
    });
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("engine itself"), "{alert:?}");
    rig.send(EngineCommand::SaveSession);
    rig.sync();
    assert_eq!(rig.mirror(), &before);
    assert_saved_matches(&load_snapshot(&rig.session_file()).unwrap(), &before);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_track_being_recorded_cannot_be_removed() {
    let mut rig = Rig::new(config(0));
    rig.session_and_device(2);
    rig.record_frames(5_000);
    let id = rig.mirror().tracks[0].id;
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackRemoved { id },
    });
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("being recorded"), "{alert:?}");
    // Harmless edits still go through while recording.
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TrackRenamed {
            id,
            name: "Vox".into(),
            locked: false,
        },
    });
    rig.stop();
    let session = rig.mirror().clone();
    assert_eq!(session.tracks.len(), 2);
    assert_eq!(session.tracks[0].name, "Vox");
    assert_eq!(session.takes[0].status, TakeStatus::Complete);
    assert_eq!(session.takes[0].files.len(), 2);
    rig.shutdown();
}

fn sim_config(rate: SampleRate) -> DeviceConfig {
    DeviceConfig {
        device: SimBackend::device_id(64),
        sample_rate: rate,
        inputs: 4,
        outputs: 2,
        buffer_frames: None,
    }
}

#[test]
fn a_device_at_another_rate_than_the_session_is_refused() {
    let mut rig = Rig::new(config(0));
    rig.new_session("Show", 4, SampleRate::SR_48000);
    rig.send(EngineCommand::OpenDevice {
        config: sim_config(SampleRate::SR_96000),
    });
    let alert = rig.wait_alert(AlertKind::SampleRateMismatch);
    assert!(
        alert.message.contains("48 kHz") && alert.message.contains("96 kHz"),
        "{alert:?}"
    );
    rig.sync();
    assert!(
        !rig.events
            .iter()
            .any(|e| matches!(e, EngineEvent::DeviceOpened { .. })),
        "the device must stay closed"
    );
    let status = rig.status();
    assert_eq!(status.device, DeviceState::Closed);
    assert_eq!(status.sample_rate, None);
    assert!(!rig.sim.is_streaming());

    // At the session's rate it opens.
    rig.open_device(4, SampleRate::SR_48000);
    let status = rig.status();
    assert_eq!(status.device, DeviceState::Running);
    assert_eq!(status.sample_rate, Some(48_000));
    assert_eq!((status.input_channels, status.output_channels), (4, 2));
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_session_at_another_rate_than_the_open_device_cannot_record() {
    let mut rig = Rig::new(config(0));
    rig.send(EngineCommand::OpenDevice {
        config: sim_config(SampleRate::SR_96000),
    });
    rig.wait_event("device opened", |e| {
        matches!(e, EngineEvent::DeviceOpened { .. }).then_some(())
    });
    rig.new_session("Show", 4, SampleRate::SR_48000);
    rig.wait_alert(AlertKind::SampleRateMismatch);
    rig.send(EngineCommand::Record);
    let alert = rig.wait_alert(AlertKind::SampleRateMismatch);
    assert!(alert.message.contains("Cannot record"), "{alert:?}");
    rig.sync();
    assert!(rig.mirror().takes.is_empty());
    assert_eq!(rig.status().transport, TransportState::Stopped);
    assert!(std::fs::read_dir(rig.dir().join("Audio")).map_or(true, |d| d.count() == 0));
    rig.shutdown();
}

#[test]
fn commands_that_cannot_be_carried_out_say_why() {
    let mut rig = Rig::new(config(0));
    // Nothing is open yet.
    rig.send(EngineCommand::Record);
    assert!(
        rig.wait_alert(AlertKind::CommandRejected)
            .message
            .contains("session")
    );
    rig.send(EngineCommand::AddMarker { name: None });
    rig.wait_alert(AlertKind::CommandRejected);
    rig.send(EngineCommand::OpenSession {
        file: rig.tmp.path().join("missing").join("missing.oldaw"),
    });
    rig.wait_alert(AlertKind::CommandRejected);

    // A session but no device.
    rig.new_session("Show", 2, SampleRate::SR_48000);
    rig.send(EngineCommand::Record);
    assert!(
        rig.wait_alert(AlertKind::CommandRejected)
            .message
            .contains("device")
    );

    // Playback belongs to the other half of the engine.
    rig.send(EngineCommand::Play);
    rig.wait_alert(AlertKind::CommandRejected);

    // The device list names the simulated devices.
    rig.send(EngineCommand::RefreshDevices);
    let devices = rig.wait_event("device list", |e| match e {
        EngineEvent::Devices { devices } => Some(devices.clone()),
        _ => None,
    });
    assert!(devices.iter().any(|d| d.id == SimBackend::device_id(64)));
    assert!(devices.iter().any(|d| d.id == SimBackend::device_id(128)));

    // Stop with nothing running is not an error, and closing works.
    rig.send(EngineCommand::Stop);
    rig.send(EngineCommand::CloseSession);
    rig.wait_event("session closed", |e| {
        matches!(e, EngineEvent::SessionClosed).then_some(())
    });
    assert!(rig.mirror.is_none());
    rig.assert_alerts_are_helpful();
    rig.shutdown();
    assert!(rig.events.iter().any(|e| matches!(e, EngineEvent::Stopped)));
}

#[test]
fn pre_record_length_can_be_changed_while_idle() {
    let mut rig = Rig::new(config(1));
    rig.session_and_device(2);
    rig.wait_status("one second of pre-record", |s| s.pre_record_secs >= 1.0);
    assert!(rig.status().pre_record_secs <= 1.01);
    rig.send(EngineCommand::SetPreRecordSecs { secs: 3 });
    rig.wait_status("three seconds of pre-record", |s| s.pre_record_secs >= 3.0);
    rig.send(EngineCommand::SetPreRecordSecs { secs: 0 });
    rig.wait_status("no pre-record", |s| s.pre_record_secs == 0.0);
    // Meters follow the device: the ramp is a full-scale signal.
    let (inputs, outputs) = (rig.engine.input_meters(), rig.engine.output_meters());
    assert_eq!((inputs.len(), outputs.len()), (2, 2));
    assert!(inputs.blocks() > 0);
    assert!(inputs.peek(0).peak > 0.0 && inputs.peek(1).peak > 0.0);
    assert_eq!(
        outputs.peek(0).peak,
        0.0,
        "nothing plays, the outputs are silent"
    );
    rig.shutdown();
}
