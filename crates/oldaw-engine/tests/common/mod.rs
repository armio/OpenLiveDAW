//! Shared scaffolding for the engine's integration tests: an engine on the simulated
//! device (fast pacing, ramp signal) in its own temporary folder, driven only
//! through `EngineControl`, with a mirror session fed by the emitted events.

#![allow(dead_code)]

use oldaw_bwf::BwfReader;
use oldaw_core::engine_api::{
    Alert, AlertKind, DeviceConfig, EngineCommand, EngineControl, EngineEvent, EngineStatus,
    NewSession, TransportState,
};
use oldaw_core::{SampleFormat, SampleRate, Session};
use oldaw_engine::backend::sim::{ramp_frame, ramp_pcm24};
use oldaw_engine::{Durability, Engine, EngineConfig, SimBackend, SimHandle, SimOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a test waits for something before it fails. Never reached when the
/// engine works; no test depends on its value.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// Engine settings for tests: a long ring (the simulated device runs about ten
/// times faster than real time, so a short ring would overflow whenever the test
/// machine hiccups) and a checkpoint every second of audio.
pub fn config(pre_record_secs: u32) -> EngineConfig {
    EngineConfig {
        pre_record_secs,
        checkpoint_secs: 1,
        durability: Durability::Fast,
        ring_secs: 20.0,
        // Console searches never leave the test machine.
        console_search: oldaw_engine::ConsoleSearchConfig {
            discovery: oldaw_console::DiscoverOptions::only(Vec::new()),
            ..Default::default()
        },
    }
}

pub struct Rig {
    pub engine: Engine,
    pub sim: SimHandle,
    pub tmp: tempfile::TempDir,
    /// Every event seen so far.
    pub events: Vec<EngineEvent>,
    /// Events before this index have been consumed by `wait_event`.
    cursor: usize,
    /// The front end's copy of the session, kept current with the emitted events.
    pub mirror: Option<Session>,
    pub session_dir: Option<PathBuf>,
}

impl Rig {
    pub fn new(config: EngineConfig) -> Rig {
        Self::in_dir(config, tempfile::tempdir().unwrap())
    }

    pub fn in_dir(config: EngineConfig, tmp: tempfile::TempDir) -> Rig {
        let backend = SimBackend::new(SimOptions::fast_ramp());
        let sim = backend.handle();
        let engine = Engine::spawn(config, vec![Arc::new(backend)]);
        Rig {
            engine,
            sim,
            tmp,
            events: Vec::new(),
            cursor: 0,
            mirror: None,
            session_dir: None,
        }
    }

    pub fn send(&self, command: EngineCommand) {
        self.engine.send(command);
    }

    pub fn status(&self) -> EngineStatus {
        self.engine.status()
    }

    /// Drain the engine's events and keep the mirror current.
    pub fn pump(&mut self) {
        let mut fresh = Vec::new();
        self.engine.poll_events(&mut fresh);
        for event in fresh {
            match &event {
                EngineEvent::SessionOpened { session, dir, .. } => {
                    self.mirror = Some((**session).clone());
                    self.session_dir = Some(dir.clone());
                }
                EngineEvent::SessionClosed => {
                    self.mirror = None;
                    self.session_dir = None;
                }
                EngineEvent::Session { event, .. } => {
                    let mirror = self
                        .mirror
                        .as_mut()
                        .expect("session event without a session");
                    mirror
                        .apply(event)
                        .unwrap_or_else(|e| panic!("mirror rejected {event:?}: {e}"));
                }
                _ => {}
            }
            self.events.push(event);
        }
    }

    /// Wait for the next event (after the ones already consumed) that `pick`
    /// accepts.
    pub fn wait_event<T>(
        &mut self,
        what: &str,
        mut pick: impl FnMut(&EngineEvent) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.pump();
            while self.cursor < self.events.len() {
                let found = pick(&self.events[self.cursor]);
                self.cursor += 1;
                if let Some(found) = found {
                    return found;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; events: {:#?}",
                self.events
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn wait_status(
        &mut self,
        what: &str,
        done: impl Fn(&EngineStatus) -> bool,
    ) -> EngineStatus {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.pump();
            let status = self.engine.status();
            if done(&status) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; status: {status:#?}; events: {:#?}",
                self.events
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    pub fn wait_transport(&mut self, state: TransportState) {
        self.wait_event(&format!("transport {state:?}"), |e| {
            matches!(e, EngineEvent::Transport { state: s } if *s == state).then_some(())
        });
    }

    pub fn wait_alert(&mut self, kind: AlertKind) -> Alert {
        self.wait_event(&format!("alert {kind:?}"), |e| match e {
            EngineEvent::Alert { alert } if alert.kind == kind => Some(alert.clone()),
            _ => None,
        })
    }

    /// Commands are handled in order: when the answer to this one arrives, every
    /// command sent before it has been carried out.
    pub fn sync(&mut self) {
        self.send(EngineCommand::RefreshDevices);
        self.wait_event("device list", |e| {
            matches!(e, EngineEvent::Devices { .. }).then_some(())
        });
    }

    /// Alerts of one kind seen so far.
    pub fn alerts(&mut self, kind: AlertKind) -> Vec<Alert> {
        self.pump();
        self.events
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Alert { alert } if alert.kind == kind => Some(alert.clone()),
                _ => None,
            })
            .collect()
    }

    /// Every alert message must say what happened and what to do, in sentences.
    pub fn assert_alerts_are_helpful(&mut self) {
        self.pump();
        for event in &self.events {
            if let EngineEvent::Alert { alert } = event {
                assert!(
                    alert.message.len() > 40 && alert.message.contains(". ")
                        || alert.message.ends_with('.'),
                    "unhelpful alert: {alert:?}"
                );
            }
        }
    }

    pub fn new_session(&mut self, name: &str, tracks: u16, sample_rate: SampleRate) {
        let dir = self.tmp.path().join(name);
        self.send(EngineCommand::NewSession {
            session: NewSession {
                dir,
                name: name.to_string(),
                sample_rate,
                sample_format: SampleFormat::Pcm24,
                tracks,
            },
        });
        self.wait_event("session opened", |e| {
            matches!(e, EngineEvent::SessionOpened { .. }).then_some(())
        });
    }

    pub fn open_device(&mut self, inputs: u16, sample_rate: SampleRate) {
        self.send(EngineCommand::OpenDevice {
            config: DeviceConfig {
                device: SimBackend::device_id(64),
                sample_rate,
                inputs,
                outputs: 2,
                buffer_frames: None,
            },
        });
        self.wait_event("device opened", |e| {
            matches!(e, EngineEvent::DeviceOpened { .. }).then_some(())
        });
    }

    /// A 48 kHz session with `tracks` tracks and the simulated device opened with
    /// as many inputs.
    pub fn session_and_device(&mut self, tracks: u16) {
        self.new_session("Show", tracks, SampleRate::SR_48000);
        self.open_device(tracks, SampleRate::SR_48000);
    }

    pub fn record(&mut self) {
        self.send(EngineCommand::Record);
        self.wait_transport(TransportState::Recording);
    }

    /// Record until the take is at least `frames` long.
    pub fn record_frames(&mut self, frames: u64) {
        self.record();
        self.wait_status("take length", |s| s.take_frames >= frames);
    }

    pub fn stop(&mut self) {
        self.send(EngineCommand::Stop);
        self.wait_transport(TransportState::Stopped);
    }

    pub fn mirror(&mut self) -> &Session {
        self.pump();
        self.mirror.as_ref().expect("a session is open")
    }

    pub fn dir(&self) -> &Path {
        self.session_dir.as_deref().expect("a session is open")
    }

    pub fn session_file(&self) -> PathBuf {
        let dir = self.dir();
        dir.join(format!(
            "{}.oldaw",
            dir.file_name().unwrap().to_string_lossy()
        ))
    }

    /// Absolute path of a session-relative audio path.
    pub fn audio_path(&self, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(self.dir().to_path_buf(), |p, part| p.join(part))
    }

    /// Files in the session's `Audio` folder, sorted.
    pub fn audio_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir().join("Audio"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Shut the engine down and wait for it.
    pub fn shutdown(&mut self) {
        self.send(EngineCommand::Shutdown);
        assert!(self.engine.wait_stopped(PATIENCE), "engine did not stop");
        self.pump();
    }
}

/// The samples of a 24-bit mono file as integers.
pub fn read_pcm24(path: &Path) -> Vec<i32> {
    let mut reader = BwfReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(reader.spec().channels, 1);
    let mut samples = vec![0f32; reader.frames() as usize];
    let read = reader.read_f32(0, &mut samples).unwrap();
    assert_eq!(read, samples.len());
    samples
        .iter()
        .map(|&s| oldaw_bwf::f32_to_pcm24(s))
        .collect()
}

/// Assert that `samples` is the ramp of `channel` over a contiguous range of
/// absolute frames, sample for sample. Returns the absolute frame of the first
/// sample.
pub fn assert_ramp(samples: &[i32], channel: usize, context: &str) -> u64 {
    assert!(!samples.is_empty(), "{context}: no audio");
    let first = ramp_frame(samples[0], channel);
    for (i, &v) in samples.iter().enumerate() {
        assert_eq!(
            v,
            ramp_pcm24(first + i as u64, channel),
            "{context}: sample {i} (absolute frame {}) is wrong",
            first + i as u64
        );
    }
    first
}

/// Like [`assert_ramp`] for a recording with dropouts: every sample is either the
/// ramp at its absolute position or silence inside one of `gaps` (take offsets
/// `start..end`). Returns the absolute frame of the first sample and the number of
/// silent frames.
pub fn assert_ramp_with_gaps(
    samples: &[i32],
    channel: usize,
    gaps: &[(u64, u64)],
    context: &str,
) -> (u64, u64) {
    let first = ramp_frame(samples[0], channel);
    let mut silent = 0;
    for (i, &v) in samples.iter().enumerate() {
        let at = i as u64;
        if v == ramp_pcm24(first + at, channel) {
            continue;
        }
        assert!(
            v == 0 && gaps.iter().any(|&(start, end)| at >= start && at < end),
            "{context}: sample {i} is neither the ramp nor silence inside a dropout ({gaps:?})"
        );
        silent += 1;
    }
    (first, silent)
}

/// Assert that a session file holds exactly the session the front end built from
/// the engine's events. Only the journal position differs: it is bookkeeping of
/// the store and not part of what events describe.
pub fn assert_saved_matches(saved: &Session, mirror: &Session) {
    let mut saved = saved.clone();
    saved.journal_seq = mirror.journal_seq;
    assert_eq!(saved.tracks, mirror.tracks);
    assert_eq!(saved.takes, mirror.takes);
    assert_eq!(saved.markers, mirror.markers);
    assert_eq!(&saved, mirror, "the saved session differs from the mirror");
}
