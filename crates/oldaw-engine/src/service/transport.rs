//! Playback transport, output gains and automatic device reconnection: the parts
//! of the control thread that belong to the engine's second half.

use super::{PlaybackLink, Reconnect, Service};
use crate::playback::{ClipSource, MIN_LOOP_DIVISOR, ReaderCmd, ReaderEvent};
use oldaw_core::SessionEvent;
use oldaw_core::engine_api::{AlertKind, DeviceState, EngineEvent, Severity, TransportState};
use oldaw_core::ids::RegionId;
use oldaw_core::session::{Region, RegionKind, TakeStatus};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How long the control thread waits for the reader thread to carry out a command
/// (the reader in turn waits for the output callback to acknowledge a flush).
const READER_TIMEOUT: Duration = Duration::from_millis(1000);

impl Service {
    pub(super) fn playback(&self) -> Option<&PlaybackLink> {
        self.device.as_ref().and_then(|d| d.playback.as_ref())
    }

    /// Ask a reader thread to finish and wait for it.
    pub(super) fn stop_reader(mut link: PlaybackLink) {
        let _ = link.tx.send(ReaderCmd::Shutdown);
        if let Some(join) = link.join.take() {
            let _ = join.join();
        }
    }

    /// Send a command to the reader thread and wait until it has taken effect.
    fn reader_call(&mut self, make: impl FnOnce(u64) -> ReaderCmd) -> bool {
        self.reader_token += 1;
        let token = self.reader_token;
        let Some(link) = self.playback() else {
            return false;
        };
        if link.tx.send(make(token)).is_err() {
            return false;
        }
        let events = link.events.clone();
        let deadline = Instant::now() + READER_TIMEOUT;
        loop {
            match events.recv_deadline(deadline) {
                Ok(ReaderEvent::Done { token: done }) if done == token => return true,
                Ok(ReaderEvent::Done { .. }) => {}
                Ok(ReaderEvent::ReadError { path, message }) => {
                    self.playback_read_error(&path, &message)
                }
                Err(_) => return false,
            }
        }
    }

    fn playback_read_error(&self, path: &Path, message: &str) {
        self.alert(
            Severity::Warning,
            AlertKind::Other,
            format!(
                "The file {} cannot be played ({message}); its track is silent in this take. \
                 Check that the session's Audio folder is complete and the drive is connected.",
                path.display()
            ),
        );
    }

    /// The session's files as the reader needs them: one clip per take file whose
    /// track is routed to an output of the open device.
    fn playback_clips(&self) -> Vec<ClipSource> {
        let (Some(store), Some(dev)) = (&self.store, &self.device) else {
            return Vec::new();
        };
        let session = store.session();
        let outputs = dev.config.outputs;
        session
            .clips()
            .filter(|clip| clip.take.status != TakeStatus::Recording && clip.frames > 0)
            .filter_map(|clip| {
                let channel = session.track(clip.track)?.output?;
                (channel < outputs).then(|| ClipSource {
                    path: store.resolve(&clip.file.path),
                    start: clip.timeline_start,
                    frames: clip.frames,
                    channel: channel as usize,
                })
            })
            .collect()
    }

    /// Recompute the gain of every output channel from mute, solo and routing: a
    /// channel sounds if any track routed to it is audible, and when any track is
    /// soloed only soloed tracks are audible.
    pub(super) fn update_gains(&self) {
        let (Some(link), Some(store)) = (self.playback(), &self.store) else {
            return;
        };
        let tracks = &store.session().tracks;
        let any_solo = tracks.iter().any(|t| t.soloed);
        for channel in 0..link.shared.channels {
            let mut routed = tracks
                .iter()
                .filter(|t| t.output == Some(channel as u16))
                .peekable();
            let silent = routed.peek().is_some()
                && !routed.any(|t| if any_solo { t.soloed } else { !t.muted });
            link.shared
                .set_gain(channel, if silent { 0.0 } else { 1.0 });
        }
    }

    /// Keep the playback half in step with a committed session event.
    pub(super) fn after_commit(&mut self, event: &SessionEvent) {
        if matches!(
            event,
            SessionEvent::TakeProgress { .. } | SessionEvent::TakeDropout { .. }
        ) {
            return;
        }
        self.update_gains();
        if self.playing
            && matches!(
                event,
                SessionEvent::TrackOutputChanged { .. }
                    | SessionEvent::TrackRemoved { .. }
                    | SessionEvent::TakeRemoved { .. }
            )
        {
            let clips = self.playback_clips();
            if let Some(link) = self.playback() {
                let _ = link.tx.send(ReaderCmd::SetClips(clips));
            }
        }
    }

    pub(super) fn play(&mut self) {
        if self.playing {
            return;
        }
        if self.rec.is_some() || self.starting.is_some() {
            self.reject("Cannot play while recording. Press Stop to end the take first.");
            return;
        }
        let Some(store) = &self.store else {
            self.reject("Cannot play: no session is open. Create or open a session first.");
            return;
        };
        let Some(dev) = &self.device else {
            self.reject(
                "Cannot play: no audio device is open. Open the console's audio device first.",
            );
            return;
        };
        let name = dev.config.device.to_string();
        if dev.lost || dev.stalled || dev.stream.is_none() {
            self.reject(format!(
                "Cannot play: the audio device {name} is not running. Check the connection; \
                 playback is possible again when the device is back."
            ));
            return;
        }
        if dev.playback.is_none() {
            self.reject(format!(
                "Cannot play: {name} was opened without outputs. Reopen it with output channels."
            ));
            return;
        }
        let session_rate = store.session().sample_rate.hz();
        if session_rate != dev.sample_rate {
            self.alert(
                Severity::Warning,
                AlertKind::SampleRateMismatch,
                format!(
                    "Cannot play: the session is {} but {name} runs at {}. \
                     Reopen the device at the session's rate.",
                    oldaw_core::khz(session_rate),
                    oldaw_core::khz(dev.sample_rate)
                ),
            );
            return;
        }
        let position = self.shared.playhead.load(Ordering::Relaxed);
        let clips = self.playback_clips();
        let loop_range = self.loop_range;
        self.update_gains();
        if !self.reader_call(|token| ReaderCmd::Play {
            position,
            clips,
            loop_range,
            token,
        }) {
            // Nothing was started; make sure nothing starts later either.
            self.reader_token += 1;
            let token = self.reader_token;
            if let Some(link) = self.playback() {
                let _ = link.tx.send(ReaderCmd::Stop { token });
            }
            self.reject(format!(
                "Playback did not start: {name} is not asking for audio. Check that the device \
                 is running, then press Play again."
            ));
            return;
        }
        self.playing = true;
        self.shared.set_transport(TransportState::Playing);
        self.emit(EngineEvent::Transport {
            state: TransportState::Playing,
        });
    }

    /// Stop playback (if running) and wait until the device plays silence.
    pub(super) fn stop_playback(&mut self) {
        if !self.playing {
            return;
        }
        if !self.reader_call(|token| ReaderCmd::Stop { token }) {
            log::warn!("the output stream did not acknowledge the stop in time");
        }
        self.playback_stopped();
    }

    /// The device is gone: playback is over without anybody to acknowledge it.
    pub(super) fn abandon_playback(&mut self) {
        if !self.playing {
            return;
        }
        self.reader_token += 1;
        let token = self.reader_token;
        if let Some(link) = self.playback() {
            let _ = link.tx.send(ReaderCmd::Stop { token });
        }
        self.playback_stopped();
    }

    fn playback_stopped(&mut self) {
        self.playing = false;
        if let Some(link) = self.playback() {
            let position = link.shared.playhead.load(Ordering::Acquire);
            self.shared.playhead.store(position, Ordering::Relaxed);
        }
        self.shared.set_transport(TransportState::Stopped);
        self.emit(EngineEvent::Transport {
            state: TransportState::Stopped,
        });
    }

    /// Timer work of the playback half: the reader's reports and the end of the
    /// session.
    pub(super) fn playback_tick(&mut self) {
        let Some(link) = self.playback() else {
            return;
        };
        let reports: Vec<ReaderEvent> = link.events.try_iter().collect();
        let ended = self.playing && link.shared.ended();
        for report in reports {
            if let ReaderEvent::ReadError { path, message } = report {
                self.playback_read_error(&path, &message);
            }
        }
        if ended {
            // Everything up to the end has been played; the playhead stays there.
            self.stop_playback();
        }
    }

    pub(super) fn locate(&mut self, position: u64) {
        // The record head cannot be moved.
        if self.rec.is_some() || self.starting.is_some() {
            return;
        }
        if self.playing && !self.reader_call(|token| ReaderCmd::Seek { position, token }) {
            log::warn!("the output stream did not acknowledge the seek in time");
        }
        self.shared.playhead.store(position, Ordering::Relaxed);
    }

    /// Move takes on the timeline (`SessionEvent::TakesMoved`). Playback stops first, so
    /// that nothing is read from the old positions; the playhead and the loop follow
    /// the take they were in, and a loop that is left without any audio is cleared.
    pub(super) fn move_takes(&mut self, starts: Vec<(oldaw_core::TakeId, u64)>) {
        if self.rec.is_some() || self.starting.is_some() {
            self.reject(
                "The takes were not moved: a take is being recorded. Press Stop first, then \
                 change the timeline again.",
            );
            return;
        }
        self.stop_playback();
        let Some(store) = &self.store else {
            return;
        };
        let session = store.session();
        let on_audio = |session: &oldaw_core::Session, (start, end): (u64, u64)| {
            session
                .takes
                .iter()
                .any(|t| t.timeline_start < end && start < t.end())
        };
        let playhead = self.shared.playhead.load(Ordering::Relaxed);
        let new_playhead = session.position_after_move(&starts, playhead);
        let old_loop = self.loop_range;
        let had_audio = old_loop.is_some_and(|range| on_audio(session, range));
        let new_loop = old_loop.map(|(start, end)| session.range_after_move(&starts, start, end));

        if let Err(e) = self.commit(SessionEvent::TakesMoved { starts }) {
            self.reject(format!("The takes were not moved: {e}."));
            return;
        }
        self.shared.playhead.store(new_playhead, Ordering::Relaxed);
        if new_loop != old_loop {
            // The saved loop region moved with its take inside the event.
            self.loop_range = new_loop;
            self.shared.set_loop(new_loop);
        }
        let lost = had_audio
            && self
                .store
                .as_ref()
                .is_some_and(|store| new_loop.is_some_and(|r| !on_audio(store.session(), r)));
        if lost {
            self.set_loop(None);
            self.alert(
                Severity::Info,
                AlertKind::Other,
                "The loop was cleared: after moving the takes there is no audio left inside \
                 it. Set the loop again where you need it.",
            );
        }
    }

    pub(super) fn set_loop(&mut self, range: Option<(u64, u64)>) {
        if let Some((start, end)) = range {
            let rate = self
                .store
                .as_ref()
                .map(|s| s.session().sample_rate.hz())
                .or(self.device.as_ref().map(|d| d.sample_rate))
                .unwrap_or(48_000);
            let shortest = (rate / MIN_LOOP_DIVISOR).max(1) as u64;
            if end <= start || end - start < shortest {
                self.reject(format!(
                    "The loop was not set: it must be at least 10 ms long ({shortest} samples) \
                     and end after it starts. Choose a longer range."
                ));
                return;
            }
        }
        self.loop_range = range;
        self.shared.set_loop(range);
        if self.playing && !self.reader_call(|token| ReaderCmd::SetLoop { range, token }) {
            log::warn!("the output stream did not acknowledge the loop change in time");
        }
        self.persist_loop(range);
    }

    /// Keep the loop in the session (one region of kind `Loop`), so that it comes back
    /// when the session is opened again. The loop itself already works when this fails.
    fn persist_loop(&mut self, range: Option<(u64, u64)>) {
        let Some(store) = &self.store else {
            return;
        };
        let regions = &store.session().regions;
        let saved = regions.iter().find(|r| r.kind == RegionKind::Loop);
        let event = match (range, saved) {
            (Some((start, end)), Some(r)) if (r.start, r.end) == (start, end) => return,
            (Some((start, end)), Some(r)) => SessionEvent::RegionChanged {
                id: r.id,
                start,
                end,
                name: r.name.clone(),
            },
            (Some((start, end)), None) => SessionEvent::RegionAdded {
                region: Region {
                    id: RegionId(regions.iter().map(|r| r.id.0).max().unwrap_or(0) + 1),
                    start,
                    end,
                    name: "Loop".into(),
                    kind: RegionKind::Loop,
                },
            },
            (None, Some(r)) => SessionEvent::RegionRemoved { id: r.id },
            (None, None) => return,
        };
        if let Err(e) = self.commit(event) {
            log::warn!("the loop range could not be saved with the session: {e}");
        }
    }

    /// Take over the loop saved with the session that was just opened.
    pub(super) fn restore_loop(&mut self) {
        let range = self.store.as_ref().and_then(|store| {
            let regions = &store.session().regions;
            let saved = regions.iter().find(|r| r.kind == RegionKind::Loop)?;
            Some((saved.start, saved.end))
        });
        self.loop_range = range;
        self.shared.set_loop(range);
    }

    // ------------------------------------------------------------------
    // Automatic reconnection
    // ------------------------------------------------------------------

    /// Start looking for the device that just failed. Returns the sentence that
    /// tells the operator what happens next.
    pub(super) fn begin_reconnect(&mut self, take_interrupted: bool) -> &'static str {
        let Some(dev) = &self.device else {
            return "";
        };
        let Some(interval) = self.reconnect_interval else {
            return "Reopen the device and press Record again.";
        };
        let resume = take_interrupted || self.reconnect.as_ref().is_some_and(|r| r.resume);
        self.reconnect = Some(Reconnect {
            config: dev.config.clone(),
            next_try: Instant::now() + interval,
            resume,
        });
        if resume {
            "OpenLiveDAW keeps trying to reopen the device and will start a new take by itself \
             as soon as it is back; press Stop to cancel that."
        } else {
            "OpenLiveDAW keeps trying to reopen the device; nothing needs to be done here."
        }
    }

    /// Called on every tick: reopen the lost device with its old configuration
    /// when it is present again.
    pub(super) fn try_reconnect(&mut self) {
        let Some(interval) = self.reconnect_interval else {
            return;
        };
        let Some(reconnect) = self.reconnect.as_mut() else {
            return;
        };
        let now = Instant::now();
        if now < reconnect.next_try || self.rec.is_some() || self.starting.is_some() {
            return;
        }
        reconnect.next_try = now + interval;
        let config = reconnect.config.clone();
        let resume = reconnect.resume;
        let rate = config.sample_rate.hz();
        // Look before touching anything: is the device listed, at the right rate?
        let present = self
            .backends
            .iter()
            .find(|b| b.name() == config.device.backend)
            .and_then(|b| b.devices().ok())
            .is_some_and(|list| {
                list.iter().any(|d| {
                    d.id == config.device && d.current_sample_rate.is_none_or(|r| r == rate)
                })
            });
        if !present {
            return;
        }
        let name = config.device.to_string();
        let losses = self.shared.device_losses.load(Ordering::Relaxed);
        // Let go of what is left of the old stream, without telling anybody: for
        // the front end the device stays "reconnecting" until it is open again.
        if let Some(mut dev) = self.device.take() {
            dev.stream = None;
            if let Some(link) = dev.capture.take() {
                Self::stop_writer(link);
            }
            if let Some(link) = dev.playback.take() {
                Self::stop_reader(link);
            }
        }
        self.quiet = true;
        self.open_device(config);
        self.quiet = false;
        self.shared.device_losses.store(losses, Ordering::Relaxed);
        if self.device.is_some() {
            self.reconnect = None;
            self.device_restored(&name, resume);
        } else {
            self.shared.set_device(DeviceState::Reconnecting);
        }
    }

    /// The device delivers audio again: tell the operator and, when a take was cut
    /// short by the loss, record again (the intent to record persists).
    pub(super) fn device_restored(&mut self, name: &str, resume: bool) {
        let next = if resume {
            self.record();
            match &self.rec {
                Some(rec) => format!(
                    "Recording was restarted automatically as take {}; check the meters.",
                    rec.number
                ),
                None => "Recording could NOT be restarted automatically: press Record to start \
                         a new take."
                    .to_string(),
            }
        } else {
            "Press Record when you want to start a new take.".to_string()
        };
        self.alert(
            if resume && self.rec.is_none() {
                Severity::Critical
            } else {
                Severity::Info
            },
            AlertKind::DeviceRestored,
            format!("The audio device {name} is delivering audio again. {next}"),
        );
    }
}
