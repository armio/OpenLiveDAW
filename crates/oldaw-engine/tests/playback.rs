//! Playback, loop, mute/solo, transport rules, automatic reconnection and the
//! pre-flight check, on the simulated device (fast pacing, ramp signal). What the
//! engine sends to the device is captured through the `SimHandle`.

mod common;

use common::{Rig, assert_ramp, config, read_pcm24};
use oldaw_core::engine_api::{
    AlertKind, CheckStatus, DeviceConfig, DeviceState, EngineCommand, EngineControl, EngineEvent,
    Severity, TransportState,
};
use oldaw_core::session::{Take, TakeStatus};
use oldaw_core::{SampleRate, SessionEvent};
use oldaw_engine::SimBackend;
use std::time::Duration;

const TRACKS: usize = 4;
/// Two more outputs than tracks: they must stay silent.
const OUTPUTS: usize = 6;

/// A 4-track session on a device with 4 inputs and 6 outputs.
fn rig() -> Rig {
    let mut rig = Rig::new(config(0));
    rig.new_session("Show", TRACKS as u16, SampleRate::SR_48000);
    rig.send(EngineCommand::OpenDevice {
        config: DeviceConfig {
            device: SimBackend::device_id(64),
            sample_rate: SampleRate::SR_48000,
            inputs: TRACKS as u16,
            outputs: OUTPUTS as u16,
            buffer_frames: None,
        },
    });
    rig.wait_event("device opened", |e| {
        matches!(e, EngineEvent::DeviceOpened { .. }).then_some(())
    });
    rig
}

/// Record a take of at least `frames` frames and return it.
fn record_take(rig: &mut Rig, frames: u64) -> Take {
    rig.record_frames(frames);
    rig.stop();
    let take = rig.mirror().takes.last().unwrap().clone();
    assert_eq!(take.status, TakeStatus::Complete);
    take
}

/// The take's audio per output channel (track N plays on output N).
fn take_audio(rig: &mut Rig, take: &Take) -> Vec<Vec<i32>> {
    let session = rig.mirror().clone();
    let mut audio = vec![Vec::new(); TRACKS];
    for file in &take.files {
        let output = session.track(file.track).unwrap().output.unwrap() as usize;
        audio[output] = read_pcm24(&rig.audio_path(&file.path));
        assert_eq!(audio[output].len() as u64, take.frames);
    }
    audio
}

/// Captured device output as 24-bit frames.
fn frames_of(output: &[f32]) -> Vec<[i32; OUTPUTS]> {
    assert_eq!(output.len() % OUTPUTS, 0);
    output
        .chunks_exact(OUTPUTS)
        .map(|frame| std::array::from_fn(|ch| oldaw_bwf::f32_to_pcm24(frame[ch])))
        .collect()
}

/// Split the output into runs of sounding frames: `(index of the first frame, the
/// frames)`. The ramp never has all channels at zero, so a silent frame is a frame
/// the engine did not fill with audio.
fn runs(frames: &[[i32; OUTPUTS]]) -> Vec<(usize, Vec<[i32; OUTPUTS]>)> {
    let mut runs: Vec<(usize, Vec<[i32; OUTPUTS]>)> = Vec::new();
    let mut open = false;
    for (i, frame) in frames.iter().enumerate() {
        if frame.iter().all(|&s| s == 0) {
            open = false;
        } else if open {
            runs.last_mut().unwrap().1.push(*frame);
        } else {
            runs.push((i, vec![*frame]));
            open = true;
        }
    }
    runs
}

/// Assert that `run` is the take's audio from take offset `from` on, sample for
/// sample on the track outputs and silent on the others.
fn assert_run(run: &[[i32; OUTPUTS]], audio: &[Vec<i32>], from: usize, context: &str) {
    for (i, frame) in run.iter().enumerate() {
        for (ch, &sample) in frame.iter().enumerate() {
            let expected = if ch < TRACKS { audio[ch][from + i] } else { 0 };
            assert_eq!(
                sample,
                expected,
                "{context}: frame {i} of the run (take offset {}), output {ch}",
                from + i
            );
        }
    }
}

fn play(rig: &mut Rig) {
    rig.send(EngineCommand::Play);
    rig.wait_transport(TransportState::Playing);
}

fn wait_output(rig: &mut Rig, frames: usize) {
    let sim = rig.sim.clone();
    rig.wait_status("device output", |_| sim.output_len() >= frames * OUTPUTS);
}

#[test]
fn playback_reproduces_the_recording_sample_for_sample() {
    let mut rig = rig();
    let take = record_take(&mut rig, 20_000);
    let audio = take_audio(&mut rig, &take);
    // After a take the playhead rests at its end.
    assert_eq!(rig.status().position, take.end());

    // Locate while stopped just moves the playhead.
    rig.send(EngineCommand::Locate {
        position: take.timeline_start + 5,
    });
    rig.sync();
    assert_eq!(rig.status().position, take.timeline_start + 5);
    rig.send(EngineCommand::Locate {
        position: take.timeline_start,
    });
    rig.sim.set_capture_output(true);
    play(&mut rig);
    rig.wait_transport(TransportState::Stopped);
    rig.sync();
    let status = rig.status();
    assert_eq!(status.transport, TransportState::Stopped);
    assert_eq!(status.position, take.end(), "the playhead rests at the end");
    assert_eq!(rig.engine.playback_underruns_for_test(), 0);

    let frames = frames_of(&rig.sim.take_output());
    let runs = runs(&frames);
    assert_eq!(runs.len(), 1, "one uninterrupted stretch of audio");
    assert_eq!(runs[0].1.len() as u64, take.frames);
    assert_run(&runs[0].1, &audio, 0, "playback");
    // And it is the signal the device delivered, not merely what the files hold.
    for (ch, samples) in audio.iter().enumerate() {
        assert_ramp(samples, ch, "recorded audio");
    }
    // Output meters saw the audio.
    assert!(rig.engine.output_meters().blocks() > 0);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn locating_while_playing_never_plays_stale_audio() {
    let mut rig = rig();
    let take = record_take(&mut rig, 300_000);
    let audio = take_audio(&mut rig, &take);
    let target = 250_000usize;

    rig.send(EngineCommand::Locate {
        position: take.timeline_start,
    });
    rig.sim.set_capture_output(true);
    play(&mut rig);
    rig.wait_status("playback to move", |s| s.position > 2_000);
    rig.send(EngineCommand::Locate {
        position: take.timeline_start + target as u64,
    });
    rig.sync();
    let status = rig.status();
    assert!(
        status.position >= take.timeline_start + target as u64,
        "after the seek the playhead is at or past the target: {status:?}"
    );
    rig.wait_transport(TransportState::Stopped);
    rig.sync();
    assert_eq!(rig.status().position, take.end());
    assert_eq!(rig.engine.playback_underruns_for_test(), 0);

    let frames = frames_of(&rig.sim.take_output());
    let runs = runs(&frames);
    assert_eq!(runs.len(), 2, "audio before the seek, silence, audio after");
    let before = &runs[0].1;
    assert!(
        before.len() > 2_000 && before.len() < target,
        "{}",
        before.len()
    );
    assert_run(before, &audio, 0, "before the seek");
    // Everything after the flush comes from the new position, to the end.
    assert_eq!(runs[1].1.len(), take.frames as usize - target);
    assert_run(&runs[1].1, &audio, target, "after the seek");
    rig.shutdown();
}

#[test]
fn a_loop_repeats_seamlessly_and_the_playhead_stays_inside() {
    let mut rig = rig();
    let take = record_take(&mut rig, 60_000);
    let audio = take_audio(&mut rig, &take);
    let (a, b) = (take.timeline_start + 30_000, take.timeline_start + 33_000);

    // A loop that is too short to be played is refused.
    rig.send(EngineCommand::SetLoop {
        range: Some((a, a + 10)),
    });
    rig.wait_alert(AlertKind::CommandRejected);
    assert_eq!(rig.status().loop_range, None);

    rig.send(EngineCommand::SetLoop {
        range: Some((a, b)),
    });
    rig.send(EngineCommand::Locate { position: a });
    rig.sync();
    assert_eq!(rig.status().loop_range, Some((a, b)));
    rig.sim.set_capture_output(true);
    play(&mut rig);
    for _ in 0..200 {
        let status = rig.status();
        assert_eq!(status.transport, TransportState::Playing);
        assert!(
            status.position >= a && status.position < b,
            "playhead {} left the loop {a}..{b}",
            status.position
        );
        std::thread::sleep(Duration::from_micros(500));
    }
    wait_output(&mut rig, 40_000);
    rig.send(EngineCommand::Stop);
    rig.wait_transport(TransportState::Stopped);
    rig.sync();
    let position = rig.status().position;
    assert!(position >= a && position < b, "stopped at {position}");
    assert_eq!(rig.engine.playback_underruns_for_test(), 0);

    let frames = frames_of(&rig.sim.take_output());
    let runs = runs(&frames);
    assert_eq!(runs.len(), 1, "the loop plays without a gap");
    let run = &runs[0].1;
    assert!(run.len() > 3 * 3_000, "{} frames", run.len());
    for (i, frame) in run.iter().enumerate() {
        for (ch, &sample) in frame.iter().enumerate() {
            let expected = if ch < TRACKS {
                audio[ch][30_000 + i % 3_000]
            } else {
                0
            };
            assert_eq!(sample, expected, "loop frame {i}, output {ch}");
        }
    }

    // After Stop nothing reaches the outputs any more.
    rig.sim.take_output();
    wait_output(&mut rig, 4_000);
    assert!(rig.sim.take_output().iter().all(|&s| s == 0.0));

    rig.send(EngineCommand::SetLoop { range: None });
    rig.sync();
    assert_eq!(rig.status().loop_range, None);
    rig.shutdown();
}

#[test]
fn the_loop_is_saved_with_the_session_and_comes_back() {
    let mut rig = rig();
    let take = record_take(&mut rig, 30_000);
    let (a, b) = (take.timeline_start + 5_000, take.timeline_start + 20_000);
    rig.send(EngineCommand::SetLoop {
        range: Some((a, b)),
    });
    // Changing the loop keeps one saved range, it does not pile them up.
    rig.send(EngineCommand::SetLoop {
        range: Some((a, b + 1_000)),
    });
    rig.sync();
    assert_eq!(rig.mirror().regions.len(), 1);
    let session_file = rig.session_file();

    let reopen = |rig: &mut Rig| {
        rig.send(EngineCommand::CloseSession);
        rig.wait_event("session closed", |e| {
            matches!(e, EngineEvent::SessionClosed).then_some(())
        });
        assert_eq!(rig.status().loop_range, None);
        rig.send(EngineCommand::OpenSession {
            file: session_file.clone(),
        });
        rig.wait_event("session opened", |e| {
            matches!(e, EngineEvent::SessionOpened { .. }).then_some(())
        });
        rig.sync();
    };
    reopen(&mut rig);
    assert_eq!(rig.status().loop_range, Some((a, b + 1_000)));

    rig.send(EngineCommand::SetLoop { range: None });
    rig.sync();
    assert!(rig.mirror().regions.is_empty());
    reopen(&mut rig);
    assert_eq!(rig.status().loop_range, None);
    rig.shutdown();
}

/// Which outputs carry audio once the engine has settled after the last command.
fn sounding(rig: &mut Rig) -> [bool; OUTPUTS] {
    rig.sync();
    rig.sim.take_output();
    wait_output(rig, 6_000);
    let frames = frames_of(&rig.sim.take_output());
    // Skip the blocks in which a gain change was still being ramped.
    let settled = &frames[2_048..];
    std::array::from_fn(|ch| settled.iter().any(|f| f[ch] != 0))
}

#[test]
fn mute_and_solo_decide_which_outputs_sound() {
    let mut rig = rig();
    let take = record_take(&mut rig, 60_000);
    let ids: Vec<_> = rig.mirror().tracks.iter().map(|t| t.id).collect();
    rig.send(EngineCommand::SetLoop {
        range: Some((take.timeline_start + 10_000, take.timeline_start + 50_000)),
    });
    rig.send(EngineCommand::Locate {
        position: take.timeline_start + 10_000,
    });
    rig.sim.set_capture_output(true);
    play(&mut rig);
    // Audio is flowing once the playhead has left its starting point.
    rig.wait_status("playback to move", |s| {
        s.position > take.timeline_start + 10_000
    });
    let edit = |rig: &mut Rig, event: SessionEvent| rig.send(EngineCommand::Edit { event });

    assert_eq!(sounding(&mut rig), [true, true, true, true, false, false]);
    edit(
        &mut rig,
        SessionEvent::TrackMuteChanged {
            id: ids[1],
            muted: true,
        },
    );
    assert_eq!(sounding(&mut rig), [true, false, true, true, false, false]);
    // Solo wins over everything that is not soloed.
    edit(
        &mut rig,
        SessionEvent::TrackSoloChanged {
            id: ids[2],
            soloed: true,
        },
    );
    assert_eq!(
        sounding(&mut rig),
        [false, false, true, false, false, false]
    );
    edit(&mut rig, SessionEvent::SolosCleared);
    assert_eq!(sounding(&mut rig), [true, false, true, true, false, false]);
    edit(
        &mut rig,
        SessionEvent::TrackMuteChanged {
            id: ids[1],
            muted: false,
        },
    );
    assert_eq!(sounding(&mut rig), [true, true, true, true, false, false]);
    assert_eq!(rig.engine.playback_underruns_for_test(), 0);
    rig.stop();
    rig.shutdown();
}

#[test]
fn the_gap_between_two_takes_plays_as_silence_of_its_exact_length() {
    let mut rig = rig();
    let first = record_take(&mut rig, 20_000);
    let first_audio = take_audio(&mut rig, &first);
    let second = record_take(&mut rig, 20_000);
    let second_audio = take_audio(&mut rig, &second);
    let gap = second.timeline_start - first.end();
    assert!(gap > 0, "the session places takes with a gap");

    rig.send(EngineCommand::Locate {
        position: first.timeline_start,
    });
    rig.sim.set_capture_output(true);
    play(&mut rig);
    rig.wait_transport(TransportState::Stopped);
    rig.sync();
    assert_eq!(rig.status().position, second.end());
    assert_eq!(rig.engine.playback_underruns_for_test(), 0);

    let frames = frames_of(&rig.sim.take_output());
    let runs = runs(&frames);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].1.len() as u64, first.frames);
    assert_run(&runs[0].1, &first_audio, 0, "first take");
    assert_eq!(runs[1].1.len() as u64, second.frames);
    assert_run(&runs[1].1, &second_audio, 0, "second take");
    let silence = runs[1].0 - (runs[0].0 + runs[0].1.len());
    assert_eq!(silence as u64, gap, "silence between the takes");
    rig.shutdown();
}

#[test]
fn moved_takes_play_from_their_new_positions() {
    let mut rig = rig();
    let first = record_take(&mut rig, 20_000);
    let first_audio = take_audio(&mut rig, &first);
    let second = record_take(&mut rig, 20_000);
    let second_audio = take_audio(&mut rig, &second);
    // A loop inside the first take and the playhead 3000 frames into it.
    let loop_in_first = (first.timeline_start + 1_000, first.timeline_start + 9_000);
    rig.send(EngineCommand::SetLoop {
        range: Some(loop_in_first),
    });
    rig.send(EngineCommand::Locate {
        position: first.timeline_start + 3_000,
    });

    // Not while recording.
    rig.record();
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TakesMoved {
            starts: vec![(first.id, 9_000_000)],
        },
    });
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("Press Stop"), "{alert:?}");
    rig.stop();
    let third = rig.mirror().takes.last().unwrap().clone();
    assert_eq!(rig.mirror().take(first.id).unwrap().timeline_start, 0);
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TakeRemoved { id: third.id },
    });
    rig.send(EngineCommand::Locate {
        position: first.timeline_start + 3_000,
    });

    // An overlap is refused and nothing changes.
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TakesMoved {
            starts: vec![(second.id, first.timeline_start + 10)],
        },
    });
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("overlap"), "{alert:?}");

    // Swap the takes: the second to 0, the first 5000 frames after its end.
    let gap = 5_000;
    let first_start = second.frames + gap;
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TakesMoved {
            starts: vec![(second.id, 0), (first.id, first_start)],
        },
    });
    rig.sync();
    assert_eq!(rig.mirror().take(second.id).unwrap().timeline_start, 0);
    assert_eq!(
        rig.mirror().take(first.id).unwrap().timeline_start,
        first_start
    );
    let status = rig.status();
    assert_eq!(
        status.loop_range,
        Some((first_start + 1_000, first_start + 9_000)),
        "the loop went with its take"
    );
    assert_eq!(
        status.position,
        first_start + 3_000,
        "and so did the playhead"
    );
    let saved_loop = rig.mirror().regions[0].clone();
    assert_eq!(
        (saved_loop.start, saved_loop.end),
        status.loop_range.unwrap()
    );

    // Play everything: the audio comes from the new positions.
    rig.send(EngineCommand::SetLoop { range: None });
    rig.send(EngineCommand::Locate { position: 0 });
    rig.sim.set_capture_output(true);
    play(&mut rig);
    rig.wait_transport(TransportState::Stopped);
    rig.sync();
    assert_eq!(rig.status().position, first_start + first.frames);
    let frames = frames_of(&rig.sim.take_output());
    let runs = runs(&frames);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].1.len() as u64, second.frames);
    assert_run(&runs[0].1, &second_audio, 0, "second take, now first");
    assert_eq!(runs[1].1.len() as u64, first.frames);
    assert_run(&runs[1].1, &first_audio, 0, "first take, now second");
    let silence = runs[1].0 - (runs[0].0 + runs[0].1.len());
    assert_eq!(silence as u64, gap, "silence between the moved takes");

    // A loop over both takes belongs to neither: it stays where it is, and when the
    // takes leave it, it is cleared and the operator is told.
    rig.send(EngineCommand::SetLoop {
        range: Some((second.frames - 1_000, first_start + 1_000)),
    });
    rig.sync();
    assert_eq!(rig.mirror().regions.len(), 1);
    // Moving while playing stops playback first.
    rig.send(EngineCommand::Locate { position: 0 });
    play(&mut rig);
    rig.send(EngineCommand::Edit {
        event: SessionEvent::TakesMoved {
            starts: vec![(second.id, 1_000_000), (first.id, 2_000_000)],
        },
    });
    rig.wait_transport(TransportState::Stopped);
    let alert = rig.wait_alert(AlertKind::Other);
    assert!(alert.message.contains("loop was cleared"), "{alert:?}");
    assert_eq!(alert.severity, Severity::Info);
    rig.sync();
    assert_eq!(rig.status().loop_range, None);
    assert!(rig.mirror().regions.is_empty());
    assert_eq!(
        rig.mirror().take(first.id).unwrap().timeline_start,
        2_000_000
    );

    // What was saved is what the mirror shows.
    rig.send(EngineCommand::SaveSession);
    rig.sync();
    let saved = oldaw_core::journal::load_snapshot(&rig.session_file()).unwrap();
    assert_eq!(saved.take(first.id).unwrap().timeline_start, 2_000_000);
    assert_eq!(saved.take(second.id).unwrap().timeline_start, 1_000_000);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn recording_and_playback_exclude_each_other() {
    let mut rig = rig();
    let take = record_take(&mut rig, 40_000);

    // Play while recording is refused and the take goes on.
    rig.record();
    rig.send(EngineCommand::Play);
    let alert = rig.wait_alert(AlertKind::CommandRejected);
    assert!(alert.message.contains("recording"), "{alert:?}");
    assert_eq!(rig.status().transport, TransportState::Recording);
    // Locate is ignored while recording.
    rig.send(EngineCommand::Locate { position: 0 });
    rig.sync();
    assert!(rig.status().position > take.end());
    rig.stop();
    assert_eq!(rig.mirror().takes.len(), 2);

    // Record while playing: playback stops, then the take starts.
    rig.send(EngineCommand::SetLoop {
        range: Some((take.timeline_start, take.timeline_start + 30_000)),
    });
    rig.send(EngineCommand::Locate {
        position: take.timeline_start,
    });
    play(&mut rig);
    rig.send(EngineCommand::Record);
    rig.wait_transport(TransportState::Stopped);
    rig.wait_transport(TransportState::Recording);
    rig.sim.set_capture_output(true);
    rig.wait_status("take length", |s| s.take_frames >= 10_000);
    rig.stop();
    // Nothing was sent to the outputs while recording.
    assert!(rig.sim.take_output().iter().all(|&s| s == 0.0));
    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 3);
    let last = session.takes.last().unwrap();
    assert_eq!(last.status, TakeStatus::Complete);
    for file in &last.files {
        let channel = session.track(file.track).unwrap().input.unwrap() as usize;
        assert_ramp(
            &read_pcm24(&rig.audio_path(&file.path)),
            channel,
            &file.path,
        );
    }

    // Play needs a session and a device with outputs.
    rig.send(EngineCommand::CloseDevice);
    rig.send(EngineCommand::Play);
    rig.wait_alert(AlertKind::CommandRejected);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn a_lost_device_is_reopened_and_recording_resumes_by_itself() {
    let mut rig = rig();
    rig.engine
        .set_reconnect_interval_for_test(Some(Duration::from_millis(100)));
    rig.record_frames(20_000);
    rig.sim.fail("cable pulled");
    rig.wait_transport(TransportState::Stopped);
    let lost = rig.wait_alert(AlertKind::DeviceLost);
    assert_eq!(lost.severity, Severity::Critical);
    assert!(lost.message.contains("closed safely"), "{lost:?}");
    assert!(lost.message.contains("by itself"), "{lost:?}");

    // The device comes back: a new take starts without anybody pressing Record.
    rig.wait_transport(TransportState::Recording);
    let restored = rig.wait_alert(AlertKind::DeviceRestored);
    assert_eq!(restored.severity, Severity::Info);
    assert!(
        restored.message.contains("restarted automatically"),
        "{restored:?}"
    );
    let status = rig.wait_status("the new take to grow", |s| s.take_frames >= 10_000);
    assert_eq!(status.device, DeviceState::Running);
    assert!(status.dropouts >= 1, "the loss is counted: {status:?}");
    rig.stop();

    let session = rig.mirror().clone();
    assert_eq!(session.takes.len(), 2);
    for take in &session.takes {
        assert_eq!(take.status, TakeStatus::Complete);
        assert!(take.frames > 0);
        for file in &take.files {
            let channel = session.track(file.track).unwrap().input.unwrap() as usize;
            let samples = read_pcm24(&rig.audio_path(&file.path));
            assert_eq!(samples.len() as u64, take.frames, "{}", file.path);
            assert_ramp(&samples, channel, &file.path);
        }
    }
    assert!(session.takes[1].timeline_start >= session.takes[0].end());

    // Stop withdraws the intent to record: after another loss the device comes
    // back but nothing records.
    rig.sim.fail("again");
    rig.wait_alert(AlertKind::DeviceLost);
    let restored = rig.wait_alert(AlertKind::DeviceRestored);
    assert!(restored.message.contains("Press Record"), "{restored:?}");
    rig.sync();
    assert_eq!(rig.status().transport, TransportState::Stopped);
    assert_eq!(rig.mirror().takes.len(), 2);
    rig.assert_alerts_are_helpful();
    rig.shutdown();
}

#[test]
fn preflight_reports_every_check() {
    const NAMES: [&str; 7] = [
        "Session",
        "Audio device",
        "Channels",
        "Sample rate",
        "Disk space",
        "Open files",
        "Disk write speed",
    ];
    let preflight = |rig: &mut Rig| {
        rig.send(EngineCommand::RunPreflight);
        rig.wait_event("pre-flight result", |e| match e {
            EngineEvent::Preflight { checks } => Some(checks.clone()),
            _ => None,
        })
    };
    let status_of = |checks: &[oldaw_core::engine_api::PreflightCheck], name: &str| {
        checks.iter().find(|c| c.name == name).unwrap().status
    };

    // Nothing is open: the checks say so.
    let mut rig = Rig::new(config(0));
    let checks = preflight(&mut rig);
    assert_eq!(
        checks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        NAMES
    );
    assert_eq!(status_of(&checks, "Session"), CheckStatus::Fail);
    assert_eq!(status_of(&checks, "Audio device"), CheckStatus::Fail);
    assert!(
        checks.iter().all(|c| c.detail.ends_with('.')),
        "{checks:#?}"
    );

    // A session without a device: the device checks fail, the session passes.
    rig.new_session("Show", 4, SampleRate::SR_48000);
    let checks = preflight(&mut rig);
    assert_eq!(status_of(&checks, "Session"), CheckStatus::Pass);
    assert_eq!(status_of(&checks, "Audio device"), CheckStatus::Fail);
    assert_eq!(status_of(&checks, "Channels"), CheckStatus::Fail);
    assert_eq!(status_of(&checks, "Sample rate"), CheckStatus::Fail);

    // Everything in place.
    rig.open_device(4, SampleRate::SR_48000);
    let checks = preflight(&mut rig);
    assert_eq!(
        checks.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        NAMES
    );
    for name in [
        "Session",
        "Audio device",
        "Channels",
        "Sample rate",
        "Open files",
    ] {
        assert_eq!(status_of(&checks, name), CheckStatus::Pass, "{checks:#?}");
    }
    let speed = checks
        .iter()
        .find(|c| c.name == "Disk write speed")
        .unwrap();
    assert!(speed.detail.contains("MB/s"), "{speed:?}");
    // The probe cleaned up after itself.
    assert!(rig.audio_files().iter().all(|f| !f.contains("probe")));

    // Half of the armed tracks beyond the device's inputs is a warning.
    rig.open_device(2, SampleRate::SR_48000);
    let checks = preflight(&mut rig);
    assert_eq!(status_of(&checks, "Channels"), CheckStatus::Warn);
    rig.shutdown();
}
