//! Session events: the only way a [`Session`] changes.
//!
//! The engine is the single writer. For every change it builds a [`SessionEvent`],
//! appends it to the journal (see [`crate::journal`]) and then applies it. Front ends
//! receive the same events and apply them to their mirror of the session.
//!
//! `apply` validates before mutating: an event either applies completely or leaves
//! the session untouched.

use crate::color::Rgb;
use crate::error::{CoreError, Result};
use crate::ids::{MarkerId, RegionId, TakeId, TrackId};
use crate::session::{
    ConsoleConfig, ConsoleSource, Dropout, Marker, Region, Session, Take, TakeStatus, TimelineMode,
    Track,
};
use crate::time::{FrameRate, Frames};
use serde::{Deserialize, Serialize};

/// A single atomic change to a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    // ---- session ----
    SessionRenamed {
        name: String,
    },
    NotesChanged {
        notes: String,
    },
    FrameRateChanged {
        frame_rate: FrameRate,
    },
    TimelineModeChanged {
        timeline_mode: TimelineMode,
    },
    ConsoleConfigChanged {
        console: Option<ConsoleConfig>,
    },

    // ---- tracks ----
    /// Append tracks (ids must be fresh).
    TracksAdded {
        tracks: Vec<Track>,
    },
    TrackRemoved {
        id: TrackId,
    },
    /// New display order; must be a permutation of the existing track ids.
    TracksReordered {
        order: Vec<TrackId>,
    },
    /// `locked` records whether the name came from the user (true) or console sync.
    TrackRenamed {
        id: TrackId,
        name: String,
        locked: bool,
    },
    TrackColorChanged {
        id: TrackId,
        color: Rgb,
        locked: bool,
    },
    TrackArmChanged {
        id: TrackId,
        armed: bool,
    },
    /// Arm or disarm every track at once.
    AllTracksArmChanged {
        armed: bool,
    },
    TrackInputChanged {
        id: TrackId,
        input: Option<u16>,
    },
    TrackOutputChanged {
        id: TrackId,
        output: Option<u16>,
    },
    TrackMuteChanged {
        id: TrackId,
        muted: bool,
    },
    TrackSoloChanged {
        id: TrackId,
        soloed: bool,
    },
    /// Clear every solo.
    SolosCleared,
    TrackSourceChanged {
        id: TrackId,
        source: Option<ConsoleSource>,
    },
    TrackNoteChanged {
        id: TrackId,
        note: String,
    },

    // ---- takes ----
    /// A record pass began. The take carries its files and status `Recording`.
    TakeStarted {
        take: Take,
    },
    /// Audio up to `frames` is durable on disk (header checkpoint done).
    TakeProgress {
        id: TakeId,
        frames: Frames,
    },
    TakeDropout {
        id: TakeId,
        dropout: Dropout,
    },
    /// The record pass ended. `file_frames` lists the final length of each file when
    /// it differs from `frames` (for example after a write error on one disk).
    TakeFinished {
        id: TakeId,
        frames: Frames,
        status: TakeStatus,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        file_frames: Vec<(TrackId, Frames)>,
    },
    TakeRenamed {
        id: TakeId,
        name: String,
    },
    /// Remove a take from the session. Audio files are not deleted by this event.
    TakeRemoved {
        id: TakeId,
    },

    // ---- markers ----
    MarkerAdded {
        marker: Marker,
    },
    MarkerMoved {
        id: MarkerId,
        position: Frames,
    },
    MarkerRenamed {
        id: MarkerId,
        name: String,
    },
    MarkerNoteChanged {
        id: MarkerId,
        note: String,
    },
    MarkerRemoved {
        id: MarkerId,
    },

    // ---- regions ----
    RegionAdded {
        region: Region,
    },
    RegionChanged {
        id: RegionId,
        start: Frames,
        end: Frames,
        name: String,
    },
    RegionRemoved {
        id: RegionId,
    },
}

impl SessionEvent {
    /// Whether losing this event in a crash would lose user work or recorded audio
    /// references. Durable events are synced to disk immediately; the others
    /// (progress checkpoints, mute/solo, ...) are flushed lazily.
    pub fn is_durable(&self) -> bool {
        !matches!(
            self,
            SessionEvent::TrackMuteChanged { .. }
                | SessionEvent::TrackSoloChanged { .. }
                | SessionEvent::SolosCleared
        )
    }
}

impl Session {
    /// Check that `event` can be applied, without changing anything.
    pub fn validate(&self, event: &SessionEvent) -> Result<()> {
        use SessionEvent as E;
        let track = |id: &TrackId| {
            self.track(*id)
                .map(|_| ())
                .ok_or(CoreError::UnknownTrack(*id))
        };
        let take = |id: &TakeId| {
            self.take(*id)
                .map(|_| ())
                .ok_or(CoreError::UnknownTake(*id))
        };
        let marker = |id: &MarkerId| {
            self.marker(*id)
                .map(|_| ())
                .ok_or(CoreError::UnknownMarker(*id))
        };
        let region = |id: &RegionId| {
            self.region(*id)
                .map(|_| ())
                .ok_or(CoreError::UnknownRegion(*id))
        };

        match event {
            E::SessionRenamed { name } => {
                if name.trim().is_empty() {
                    return Err(CoreError::InvalidEvent("session name is empty".into()));
                }
                Ok(())
            }
            E::NotesChanged { .. }
            | E::FrameRateChanged { .. }
            | E::TimelineModeChanged { .. }
            | E::ConsoleConfigChanged { .. }
            | E::AllTracksArmChanged { .. }
            | E::SolosCleared => Ok(()),

            E::TracksAdded { tracks } => {
                for (i, t) in tracks.iter().enumerate() {
                    if self.track(t.id).is_some() || tracks[..i].iter().any(|o| o.id == t.id) {
                        return Err(CoreError::DuplicateId(t.id.to_string()));
                    }
                }
                Ok(())
            }
            E::TrackRemoved { id } => {
                track(id)?;
                if self
                    .recording_take()
                    .is_some_and(|t| t.file_for(*id).is_some())
                {
                    return Err(CoreError::InvalidEvent(format!(
                        "track {id} is being recorded and cannot be removed"
                    )));
                }
                Ok(())
            }
            E::TracksReordered { order } => {
                let mut want: Vec<TrackId> = self.tracks.iter().map(|t| t.id).collect();
                let mut got = order.clone();
                want.sort();
                got.sort();
                if want != got {
                    return Err(CoreError::InvalidEvent(
                        "track order is not a permutation of the session's tracks".into(),
                    ));
                }
                Ok(())
            }
            E::TrackRenamed { id, .. }
            | E::TrackColorChanged { id, .. }
            | E::TrackArmChanged { id, .. }
            | E::TrackInputChanged { id, .. }
            | E::TrackOutputChanged { id, .. }
            | E::TrackMuteChanged { id, .. }
            | E::TrackSoloChanged { id, .. }
            | E::TrackSourceChanged { id, .. }
            | E::TrackNoteChanged { id, .. } => track(id),

            E::TakeStarted { take: t } => {
                if self.take(t.id).is_some() {
                    return Err(CoreError::DuplicateId(t.id.to_string()));
                }
                if let Some(active) = self.recording_take() {
                    return Err(CoreError::InvalidEvent(format!(
                        "take {} is still recording",
                        active.id
                    )));
                }
                for f in &t.files {
                    track(&f.track)?;
                }
                Ok(())
            }
            E::TakeProgress { id, .. }
            | E::TakeDropout { id, .. }
            | E::TakeFinished { id, .. }
            | E::TakeRenamed { id, .. } => take(id),
            E::TakeRemoved { id } => {
                take(id)?;
                if self
                    .take(*id)
                    .is_some_and(|t| t.status == TakeStatus::Recording)
                {
                    return Err(CoreError::InvalidEvent(format!(
                        "take {id} is recording and cannot be removed"
                    )));
                }
                Ok(())
            }

            E::MarkerAdded { marker: m } => {
                if self.marker(m.id).is_some() {
                    return Err(CoreError::DuplicateId(m.id.to_string()));
                }
                Ok(())
            }
            E::MarkerMoved { id, .. }
            | E::MarkerRenamed { id, .. }
            | E::MarkerNoteChanged { id, .. }
            | E::MarkerRemoved { id } => marker(id),

            E::RegionAdded { region: r } => {
                if self.region(r.id).is_some() {
                    return Err(CoreError::DuplicateId(r.id.to_string()));
                }
                if r.end <= r.start {
                    return Err(CoreError::InvalidEvent("region is empty".into()));
                }
                Ok(())
            }
            E::RegionChanged { id, start, end, .. } => {
                region(id)?;
                if end <= start {
                    return Err(CoreError::InvalidEvent("region is empty".into()));
                }
                Ok(())
            }
            E::RegionRemoved { id } => region(id),
        }
    }

    /// Apply an event. On error the session is unchanged.
    pub fn apply(&mut self, event: &SessionEvent) -> Result<()> {
        use SessionEvent as E;
        self.validate(event)?;
        // Validation passed: the lookups below cannot fail.
        match event {
            E::SessionRenamed { name } => self.name = name.trim().to_string(),
            E::NotesChanged { notes } => self.notes = notes.clone(),
            E::FrameRateChanged { frame_rate } => self.frame_rate = *frame_rate,
            E::TimelineModeChanged { timeline_mode } => self.timeline_mode = *timeline_mode,
            E::ConsoleConfigChanged { console } => self.console = console.clone(),

            E::TracksAdded { tracks } => {
                for t in tracks {
                    self.next_track_id = self.next_track_id.max(t.id.0.saturating_add(1));
                    self.tracks.push(t.clone());
                }
            }
            E::TrackRemoved { id } => self.tracks.retain(|t| t.id != *id),
            E::TracksReordered { order } => {
                let mut old = std::mem::take(&mut self.tracks);
                for id in order {
                    if let Some(i) = old.iter().position(|t| t.id == *id) {
                        self.tracks.push(old.swap_remove(i));
                    }
                }
            }
            E::TrackRenamed { id, name, locked } => {
                let t = self.track_mut(*id).expect("validated");
                t.name = name.clone();
                t.name_locked = *locked;
            }
            E::TrackColorChanged { id, color, locked } => {
                let t = self.track_mut(*id).expect("validated");
                t.color = *color;
                t.color_locked = *locked;
            }
            E::TrackArmChanged { id, armed } => {
                self.track_mut(*id).expect("validated").armed = *armed
            }
            E::AllTracksArmChanged { armed } => {
                for t in &mut self.tracks {
                    t.armed = *armed;
                }
            }
            E::TrackInputChanged { id, input } => {
                self.track_mut(*id).expect("validated").input = *input
            }
            E::TrackOutputChanged { id, output } => {
                self.track_mut(*id).expect("validated").output = *output
            }
            E::TrackMuteChanged { id, muted } => {
                self.track_mut(*id).expect("validated").muted = *muted
            }
            E::TrackSoloChanged { id, soloed } => {
                self.track_mut(*id).expect("validated").soloed = *soloed
            }
            E::SolosCleared => {
                for t in &mut self.tracks {
                    t.soloed = false;
                }
            }
            E::TrackSourceChanged { id, source } => {
                self.track_mut(*id).expect("validated").source = *source
            }
            E::TrackNoteChanged { id, note } => {
                self.track_mut(*id).expect("validated").note = note.clone()
            }

            E::TakeStarted { take } => {
                self.next_take_id = self.next_take_id.max(take.id.0.saturating_add(1));
                self.takes.push(take.clone());
            }
            E::TakeProgress { id, frames } => {
                let t = self.take_mut(*id).expect("validated");
                // Progress never moves backwards: journal replay may see a stale record.
                t.frames = t.frames.max(*frames);
                for f in &mut t.files {
                    f.frames = f.frames.max(*frames);
                }
            }
            E::TakeDropout { id, dropout } => self
                .take_mut(*id)
                .expect("validated")
                .dropouts
                .push(*dropout),
            E::TakeFinished {
                id,
                frames,
                status,
                file_frames,
            } => {
                let t = self.take_mut(*id).expect("validated");
                t.frames = *frames;
                t.status = *status;
                for f in &mut t.files {
                    f.frames = file_frames
                        .iter()
                        .find(|(track, _)| *track == f.track)
                        .map(|(_, n)| *n)
                        .unwrap_or(*frames);
                }
            }
            E::TakeRenamed { id, name } => {
                self.take_mut(*id).expect("validated").name = name.clone()
            }
            E::TakeRemoved { id } => self.takes.retain(|t| t.id != *id),

            E::MarkerAdded { marker } => {
                self.next_marker_id = self.next_marker_id.max(marker.id.0.saturating_add(1));
                self.markers.push(marker.clone());
                self.sort_markers();
            }
            E::MarkerMoved { id, position } => {
                self.markers
                    .iter_mut()
                    .find(|m| m.id == *id)
                    .expect("validated")
                    .position = *position;
                self.sort_markers();
            }
            E::MarkerRenamed { id, name } => {
                self.markers
                    .iter_mut()
                    .find(|m| m.id == *id)
                    .expect("validated")
                    .name = name.clone()
            }
            E::MarkerNoteChanged { id, note } => {
                self.markers
                    .iter_mut()
                    .find(|m| m.id == *id)
                    .expect("validated")
                    .note = note.clone()
            }
            E::MarkerRemoved { id } => self.markers.retain(|m| m.id != *id),

            E::RegionAdded { region } => {
                self.next_region_id = self.next_region_id.max(region.id.0.saturating_add(1));
                self.regions.push(region.clone());
                self.sort_regions();
            }
            E::RegionChanged {
                id,
                start,
                end,
                name,
            } => {
                let r = self
                    .regions
                    .iter_mut()
                    .find(|r| r.id == *id)
                    .expect("validated");
                r.start = *start;
                r.end = *end;
                r.name = name.clone();
                self.sort_regions();
            }
            E::RegionRemoved { id } => self.regions.retain(|r| r.id != *id),
        }
        Ok(())
    }

    /// Build the event that appends `count` tracks named `"<prefix> N"`, mapped 1:1 to
    /// device inputs/outputs starting at `first_channel`, armed, with palette colors.
    pub fn tracks_added_event(&self, count: u16, first_channel: u16, prefix: &str) -> SessionEvent {
        let base = self.next_track_id().0;
        let existing = self.tracks.len();
        let tracks = (0..count)
            .map(|i| {
                let ch = first_channel + i;
                let n = existing + i as usize;
                Track {
                    id: TrackId(base + i as u32),
                    name: format!("{prefix} {}", ch + 1),
                    color: crate::color::DEFAULT_TRACK_PALETTE
                        [n % crate::color::DEFAULT_TRACK_PALETTE.len()],
                    input: Some(ch),
                    output: Some(ch),
                    armed: true,
                    muted: false,
                    soloed: false,
                    source: Some(ConsoleSource {
                        kind: crate::session::ConsoleChannelKind::Input,
                        index: ch,
                    }),
                    name_locked: false,
                    color_locked: false,
                    note: String::new(),
                }
            })
            .collect();
        SessionEvent::TracksAdded { tracks }
    }

    /// Build the event that adds a marker at `position`.
    pub fn marker_added_event(
        &self,
        position: Frames,
        name: Option<String>,
        kind: crate::session::MarkerKind,
    ) -> SessionEvent {
        SessionEvent::MarkerAdded {
            marker: Marker {
                id: self.next_marker_id(),
                position,
                name: name.unwrap_or_else(|| self.default_marker_name()),
                kind,
                note: String::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{DropoutKind, MarkerKind, RegionKind, TakeFile};
    use crate::time::{SampleFormat, SampleRate};
    use chrono::Utc;
    use uuid::Uuid;

    fn session_with_tracks(n: u16) -> Session {
        let mut s = Session::new("Gig", SampleRate::SR_48000, SampleFormat::Pcm24);
        let ev = s.tracks_added_event(n, 0, "Ch");
        s.apply(&ev).unwrap();
        s
    }

    fn start_take(s: &mut Session) -> TakeId {
        let id = s.next_take_id();
        let take = Take {
            id,
            number: s.next_take_number(),
            name: String::new(),
            timeline_start: s.next_take_start(0),
            frames: 0,
            started_utc: Utc::now(),
            utc_offset_secs: 3600,
            time_of_day_frames: 0,
            status: TakeStatus::Recording,
            files: s
                .armed_tracks()
                .map(|t| TakeFile {
                    track: t.id,
                    path: format!("Audio/{}.wav", t.id),
                    frames: 0,
                })
                .collect(),
            dropouts: vec![],
            family_uid: Uuid::new_v4(),
        };
        s.apply(&SessionEvent::TakeStarted { take }).unwrap();
        id
    }

    #[test]
    fn add_tracks_allocates_ids_and_maps_channels() {
        let mut s = session_with_tracks(4);
        assert_eq!(s.tracks.len(), 4);
        assert_eq!(s.tracks[0].id, TrackId(1));
        assert_eq!(s.tracks[3].name, "Ch 4");
        assert_eq!(s.tracks[3].input, Some(3));
        assert_eq!(s.next_track_id(), TrackId(5));
        let more = s.tracks_added_event(2, 4, "Ch");
        s.apply(&more).unwrap();
        assert_eq!(s.tracks[5].id, TrackId(6));
        assert_eq!(s.tracks[5].name, "Ch 6");
        // Re-applying the same event must fail and change nothing.
        let before = s.clone();
        assert!(matches!(s.apply(&more), Err(CoreError::DuplicateId(_))));
        assert_eq!(s, before);
    }

    #[test]
    fn rename_and_lock() {
        let mut s = session_with_tracks(2);
        s.apply(&SessionEvent::TrackRenamed {
            id: TrackId(1),
            name: "Kick".into(),
            locked: true,
        })
        .unwrap();
        assert_eq!(s.tracks[0].name, "Kick");
        assert!(s.tracks[0].name_locked);
        assert!(matches!(
            s.apply(&SessionEvent::TrackRenamed {
                id: TrackId(99),
                name: "x".into(),
                locked: false
            }),
            Err(CoreError::UnknownTrack(TrackId(99)))
        ));
    }

    #[test]
    fn reorder_requires_permutation() {
        let mut s = session_with_tracks(3);
        let bad = SessionEvent::TracksReordered {
            order: vec![TrackId(1), TrackId(2)],
        };
        assert!(s.apply(&bad).is_err());
        let good = SessionEvent::TracksReordered {
            order: vec![TrackId(3), TrackId(1), TrackId(2)],
        };
        s.apply(&good).unwrap();
        assert_eq!(
            s.tracks.iter().map(|t| t.id.0).collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
    }

    #[test]
    fn take_lifecycle() {
        let mut s = session_with_tracks(2);
        s.apply(&SessionEvent::TrackArmChanged {
            id: TrackId(2),
            armed: false,
        })
        .unwrap();
        let id = start_take(&mut s);
        assert_eq!(s.recording_take().unwrap().files.len(), 1);

        // Only one take may record at a time.
        let mut dup = s.take(id).unwrap().clone();
        dup.id = s.next_take_id();
        assert!(s.apply(&SessionEvent::TakeStarted { take: dup }).is_err());

        // A track that is being recorded cannot be removed; an unarmed one can.
        assert!(
            s.apply(&SessionEvent::TrackRemoved { id: TrackId(1) })
                .is_err()
        );

        s.apply(&SessionEvent::TakeProgress { id, frames: 48_000 })
            .unwrap();
        s.apply(&SessionEvent::TakeProgress { id, frames: 24_000 })
            .unwrap(); // stale
        assert_eq!(s.take(id).unwrap().frames, 48_000);
        assert_eq!(s.take(id).unwrap().files[0].frames, 48_000);

        s.apply(&SessionEvent::TakeDropout {
            id,
            dropout: Dropout {
                at: 1000,
                frames: 256,
                kind: DropoutKind::BufferOverflow,
            },
        })
        .unwrap();
        assert!(s.apply(&SessionEvent::TakeRemoved { id }).is_err());

        s.apply(&SessionEvent::TakeFinished {
            id,
            frames: 96_000,
            status: TakeStatus::Complete,
            file_frames: vec![],
        })
        .unwrap();
        let t = s.take(id).unwrap();
        assert_eq!(
            (t.frames, t.status, t.files[0].frames),
            (96_000, TakeStatus::Complete, 96_000)
        );
        assert!(s.recording_take().is_none());
        assert_eq!(s.clips_for_track(TrackId(1)).len(), 1);
        assert!(s.clips_for_track(TrackId(2)).is_empty());

        s.apply(&SessionEvent::TakeRemoved { id }).unwrap();
        assert!(s.takes.is_empty());
    }

    #[test]
    fn finished_take_can_record_per_file_lengths() {
        let mut s = session_with_tracks(2);
        let id = start_take(&mut s);
        s.apply(&SessionEvent::TakeFinished {
            id,
            frames: 1000,
            status: TakeStatus::Complete,
            file_frames: vec![(TrackId(2), 400)],
        })
        .unwrap();
        let t = s.take(id).unwrap();
        assert_eq!(t.file_for(TrackId(1)).unwrap().frames, 1000);
        assert_eq!(t.file_for(TrackId(2)).unwrap().frames, 400);
    }

    #[test]
    fn markers_stay_sorted_and_navigable() {
        let mut s = session_with_tracks(1);
        for pos in [300u64, 100, 200] {
            let ev = s.marker_added_event(pos, None, MarkerKind::User);
            s.apply(&ev).unwrap();
        }
        assert_eq!(
            s.markers.iter().map(|m| m.position).collect::<Vec<_>>(),
            vec![100, 200, 300]
        );
        assert_eq!(s.markers[0].name, "Marker 2");
        assert_eq!(s.prev_marker(200).unwrap().position, 100);
        assert_eq!(s.next_marker(200).unwrap().position, 300);
        assert!(s.next_marker(300).is_none());
        let first = s.markers[0].id;
        s.apply(&SessionEvent::MarkerMoved {
            id: first,
            position: 999,
        })
        .unwrap();
        assert_eq!(s.markers.last().unwrap().id, first);
        let scene = s.marker_added_event(
            50,
            Some("Scene 12 - Encore".into()),
            MarkerKind::Scene {
                number: "12".into(),
            },
        );
        s.apply(&scene).unwrap();
        // Scene markers do not consume "Marker N" numbers.
        assert_eq!(s.default_marker_name(), "Marker 4");
        s.apply(&SessionEvent::MarkerRemoved { id: first }).unwrap();
        assert!(s.marker(first).is_none());
    }

    #[test]
    fn regions_validate_ranges() {
        let mut s = session_with_tracks(1);
        let id = s.next_region_id();
        let empty = Region {
            id,
            start: 10,
            end: 10,
            name: "x".into(),
            kind: RegionKind::Song,
        };
        assert!(
            s.apply(&SessionEvent::RegionAdded { region: empty })
                .is_err()
        );
        let song = Region {
            id,
            start: 10,
            end: 500,
            name: "Opener".into(),
            kind: RegionKind::Song,
        };
        s.apply(&SessionEvent::RegionAdded { region: song })
            .unwrap();
        assert_eq!(s.song_at(10).unwrap().name, "Opener");
        assert!(s.song_at(500).is_none());
        assert!(
            s.apply(&SessionEvent::RegionChanged {
                id,
                start: 5,
                end: 5,
                name: "x".into()
            })
            .is_err()
        );
    }

    #[test]
    fn events_serialize_with_a_type_tag() {
        let ev = SessionEvent::TrackArmChanged {
            id: TrackId(3),
            armed: true,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(json, r#"{"type":"track_arm_changed","id":3,"armed":true}"#);
        let back: SessionEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ev);

        let s = session_with_tracks(1);
        let marker = s.marker_added_event(42, Some("Song 1".into()), MarkerKind::User);
        let json = serde_json::to_string(&marker).unwrap();
        assert!(json.contains(r#""kind":"user""#), "{json}");
        assert_eq!(serde_json::from_str::<SessionEvent>(&json).unwrap(), marker);
    }

    #[test]
    fn replaying_events_reproduces_the_session() {
        let mut a = Session::new("A", SampleRate::SR_96000, SampleFormat::Float32);
        let mut b = a.clone();
        let mut log = Vec::new();
        let mut emit = |s: &mut Session, ev: SessionEvent| {
            s.apply(&ev).unwrap();
            log.push(serde_json::to_string(&ev).unwrap());
        };
        let ev = a.tracks_added_event(8, 0, "Ch");
        emit(&mut a, ev);
        emit(&mut a, SessionEvent::AllTracksArmChanged { armed: false });
        emit(
            &mut a,
            SessionEvent::TrackArmChanged {
                id: TrackId(2),
                armed: true,
            },
        );
        let ev = a.marker_added_event(1234, None, MarkerKind::User);
        emit(&mut a, ev);
        emit(
            &mut a,
            SessionEvent::SessionRenamed {
                name: "  Festival  ".into(),
            },
        );
        for line in &log {
            b.apply(&serde_json::from_str(line).unwrap()).unwrap();
        }
        assert_eq!(a, b);
        assert_eq!(a.name, "Festival");
    }
}
