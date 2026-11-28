//! Application model: one `Entity<Session>` shared by every view and window.
//!
//! Views *observe* it (`cx.observe`) to re-render on `cx.notify()`, and
//! *subscribe* (`cx.subscribe`) for typed `SessionEvent`s.

use std::{sync::atomic::Ordering, time::Duration};

use gpui::{Context, EventEmitter, Hsla, SharedString, Task, hsla};

use crate::engine::Engine;

pub struct Track {
    pub name: SharedString,
    pub color: Hsla,
    pub armed: bool,
}

pub struct Marker {
    pub secs: f64,
    pub name: SharedString,
}

pub struct Region {
    pub lane: usize,
    pub start: f64,
    pub len: f64,
    pub color: Hsla,
    pub name: SharedString,
}

pub struct Session {
    pub recording: bool,
    pub playing: bool,
    pub playhead: f64,
    pub tracks: Vec<Track>,
    pub markers: Vec<Marker>,
    pub regions: Vec<Region>,
    pub selected_track: Option<usize>,
    engine: Engine,
    /// Dropping a `Task` cancels it, so the ticker lives exactly as long as the session.
    _ticker: Task<()>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    TransportChanged,
    MarkerAdded { index: usize },
    TrackSelected { index: usize },
    TrackRenamed { index: usize },
}

impl EventEmitter<SessionEvent> for Session {}

impl Session {
    pub fn new(engine: Engine, cx: &mut Context<Self>) -> Self {
        let tracks = (0..128)
            .map(|ix| Track {
                name: format!("Track {:03}", ix + 1).into(),
                color: hsla((ix as f32 * 0.071) % 1.0, 0.65, 0.55, 1.0),
                armed: ix < 4,
            })
            .collect();

        let regions = vec![
            Region {
                lane: 0,
                start: 2.0,
                len: 14.0,
                color: hsla(0.58, 0.6, 0.45, 1.0),
                name: "Soundcheck".into(),
            },
            Region {
                lane: 1,
                start: 20.0,
                len: 32.0,
                color: hsla(0.38, 0.55, 0.40, 1.0),
                name: "Set 1 / Song 1".into(),
            },
            Region {
                lane: 0,
                start: 56.0,
                len: 26.0,
                color: hsla(0.08, 0.65, 0.48, 1.0),
                name: "Set 1 / Song 2".into(),
            },
            Region {
                lane: 2,
                start: 90.0,
                len: 45.0,
                color: hsla(0.78, 0.45, 0.50, 1.0),
                name: "Encore".into(),
            },
        ];

        let markers = vec![
            Marker {
                secs: 2.0,
                name: "Doors".into(),
            },
            Marker {
                secs: 20.0,
                name: "Song 1".into(),
            },
            Marker {
                secs: 56.0,
                name: "Song 2".into(),
            },
        ];

        // Foreground task + timer: advances the playhead while the transport rolls.
        // `this` is a WeakEntity, so the loop ends by itself once the session is dropped.
        let ticker = cx.spawn(async move |this, cx| {
            const STEP: Duration = Duration::from_millis(33);
            loop {
                cx.background_executor().timer(STEP).await;
                let alive = this.update(cx, |session, cx| {
                    if session.playing || session.recording {
                        session.playhead += STEP.as_secs_f64();
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        Self {
            recording: false,
            playing: false,
            playhead: 8.0,
            tracks,
            markers,
            regions,
            selected_track: None,
            engine,
            _ticker: ticker,
        }
    }

    fn transport_changed(&mut self, cx: &mut Context<Self>) {
        self.engine
            .0
            .recording
            .store(self.recording, Ordering::Relaxed);
        self.engine.0.playing.store(self.playing, Ordering::Relaxed);
        cx.emit(SessionEvent::TransportChanged);
        cx.notify();
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        self.playing = !self.playing;
        self.transport_changed(cx);
    }

    pub fn start_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = true;
        self.transport_changed(cx);
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.recording = false;
        self.playing = false;
        self.transport_changed(cx);
    }

    pub fn add_marker(&mut self, cx: &mut Context<Self>) {
        let index = self.markers.len();
        self.markers.push(Marker {
            secs: self.playhead,
            name: format!("M{}", index + 1).into(),
        });
        cx.emit(SessionEvent::MarkerAdded { index });
        cx.notify();
    }

    pub fn set_playhead(&mut self, secs: f64, cx: &mut Context<Self>) {
        self.playhead = secs.max(0.0);
        cx.notify();
    }

    pub fn toggle_arm(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(track) = self.tracks.get_mut(index) {
            track.armed = !track.armed;
            cx.notify();
        }
    }

    pub fn select_track(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tracks.len() {
            self.selected_track = Some(index);
            cx.emit(SessionEvent::TrackSelected { index });
            cx.notify();
        }
    }

    pub fn rename_track(&mut self, index: usize, name: SharedString, cx: &mut Context<Self>) {
        if let Some(track) = self.tracks.get_mut(index) {
            track.name = name;
            cx.emit(SessionEvent::TrackRenamed { index });
            cx.notify();
        }
    }
}
