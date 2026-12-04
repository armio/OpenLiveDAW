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
    /// Move takes on the timeline: the new `timeline_start` of each listed take. Markers
    /// and regions inside a moved take's old range move with it. Refused while a take is
    /// recording and when two takes would overlap afterwards. Audio files are untouched.
    TakesMoved {
        starts: Vec<(TakeId, Frames)>,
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

            E::TakesMoved { starts } => {
                for (i, (id, _)) in starts.iter().enumerate() {
                    take(id)?;
                    if starts[..i].iter().any(|(other, _)| other == id) {
                        return Err(CoreError::InvalidEvent(format!("take {id} is moved twice")));
                    }
                }
                if let Some(active) = self.recording_take() {
                    return Err(CoreError::InvalidEvent(format!(
                        "take {} is recording, so takes cannot be moved",
                        active.id
                    )));
                }
                let mut ranges: Vec<(Frames, Frames, TakeId)> = self
                    .takes
                    .iter()
                    .filter(|t| t.frames > 0)
                    .map(|t| {
                        let start = starts
                            .iter()
                            .find(|(id, _)| *id == t.id)
                            .map_or(t.timeline_start, |(_, start)| *start);
                        (start, start.saturating_add(t.frames), t.id)
                    })
                    .collect();
                ranges.sort();
                for pair in ranges.windows(2) {
                    if pair[1].0 < pair[0].1 {
                        return Err(CoreError::InvalidEvent(format!(
                            "takes {} and {} would overlap",
                            pair[0].2, pair[1].2
                        )));
                    }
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
            E::TakesMoved { starts } => {
                // Everything is worked out against the old layout before anything moves.
                let marker_positions: Vec<Frames> = self
                    .markers
                    .iter()
                    .map(|m| {
                        let own = match &m.kind {
                            crate::session::MarkerKind::TakeStart { take } => self
                                .take(*take)
                                .filter(|t| t.timeline_start == m.position)
                                .and_then(|t| starts.iter().find(|(id, _)| *id == t.id))
                                .map(|(_, start)| *start),
                            _ => None,
                        };
                        own.unwrap_or_else(|| self.position_after_move(starts, m.position))
                    })
                    .collect();
                let region_ranges: Vec<(Frames, Frames)> = self
                    .regions
                    .iter()
                    .map(|r| self.range_after_move(starts, r.start, r.end))
                    .collect();
                for (m, position) in self.markers.iter_mut().zip(marker_positions) {
                    m.position = position;
                }
                for (r, (start, end)) in self.regions.iter_mut().zip(region_ranges) {
                    r.start = start;
                    r.end = end;
                }
                for (id, start) in starts {
                    self.take_mut(*id).expect("validated").timeline_start = *start;
                }
                self.sort_markers();
                self.sort_regions();
            }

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

    /// Where `position` ends up when the takes in `starts` move to their new starts
    /// (see [`SessionEvent::TakesMoved`]), judged against the layout as it is now: a
    /// position inside a moved take moves with it, and so does one exactly at its end
    /// unless another take begins there. Everything else stays.
    pub fn position_after_move(&self, starts: &[(TakeId, Frames)], position: Frames) -> Frames {
        let owner = self
            .takes
            .iter()
            .find(|t| t.contains(position))
            .or_else(|| self.takes.iter().find(|t| t.end() == position));
        match owner.and_then(|t| {
            starts
                .iter()
                .find(|(id, _)| *id == t.id)
                .map(|(_, start)| (t, *start))
        }) {
            Some((take, start)) => start + (position - take.timeline_start),
            None => position,
        }
    }

    /// Like [`Session::position_after_move`] for a range: it moves only when it lies
    /// completely inside one take (ends included), and then keeps its length.
    pub fn range_after_move(
        &self,
        starts: &[(TakeId, Frames)],
        start: Frames,
        end: Frames,
    ) -> (Frames, Frames) {
        let owner = self
            .takes
            .iter()
            .find(|t| t.timeline_start <= start && end <= t.end());
        match owner.and_then(|t| {
            starts
                .iter()
                .find(|(id, _)| *id == t.id)
                .map(|(_, new)| (t, *new))
        }) {
            Some((take, new)) => (
                new + (start - take.timeline_start),
                new + (end - take.timeline_start),
            ),
            None => (start, end),
        }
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

    /// A session with two finished takes: 10 s at 0 and 20 s at 12 s (sequential, 2 s gap),
    /// recorded at 20:00:00 and 20:30:00.
    fn two_takes() -> (Session, TakeId, TakeId) {
        const SEC: Frames = 48_000;
        let mut s = session_with_tracks(2);
        let mut ids = Vec::new();
        for (frames, tod) in [
            (10 * SEC, 20 * 3600 * SEC),
            (20 * SEC, (20 * 3600 + 1800) * SEC),
        ] {
            let id = start_take(&mut s);
            s.take_mut(id).unwrap().time_of_day_frames = tod;
            s.apply(&SessionEvent::TakeFinished {
                id,
                frames,
                status: TakeStatus::Complete,
                file_frames: vec![],
            })
            .unwrap();
            ids.push(id);
        }
        assert_eq!(s.take(ids[1]).unwrap().timeline_start, 12 * SEC);
        (s, ids[0], ids[1])
    }

    #[test]
    fn takes_moved_moves_takes_with_their_markers_and_regions() {
        const SEC: Frames = 48_000;
        let (mut s, a, b) = two_takes();
        let marker = |s: &mut Session, position, kind| {
            let ev = s.marker_added_event(position, None, kind);
            let SessionEvent::MarkerAdded { marker } = &ev else {
                unreachable!()
            };
            let id = marker.id;
            s.apply(&ev).unwrap();
            id
        };
        let start_a = marker(&mut s, 0, MarkerKind::TakeStart { take: a });
        let in_a = marker(&mut s, 4 * SEC, MarkerKind::User);
        let end_a = marker(&mut s, 10 * SEC, MarkerKind::Dropout);
        let in_gap = marker(&mut s, 11 * SEC, MarkerKind::User);
        let start_b = marker(&mut s, 12 * SEC, MarkerKind::TakeStart { take: b });
        let in_b = marker(&mut s, 30 * SEC, MarkerKind::User);
        let region = |s: &mut Session, start, end, kind| {
            let id = s.next_region_id();
            s.apply(&SessionEvent::RegionAdded {
                region: Region {
                    id,
                    start,
                    end,
                    name: "R".into(),
                    kind,
                },
            })
            .unwrap();
            id
        };
        let song_b = region(&mut s, 14 * SEC, 32 * SEC, RegionKind::Song);
        let loop_a = region(&mut s, 2 * SEC, 6 * SEC, RegionKind::Loop);
        let across = region(&mut s, 8 * SEC, 14 * SEC, RegionKind::Song);

        let (tod_a, tod_b) = (20 * 3600 * SEC, (20 * 3600 + 1800) * SEC);
        let layout = s.take_layout(TimelineMode::TimeOfDay);
        assert_eq!(layout.starts, vec![(a, tod_a), (b, tod_b)]);
        assert!(layout.collisions.is_empty());
        let event = SessionEvent::TakesMoved {
            starts: layout.starts,
        };
        s.apply(&event).unwrap();

        assert_eq!(s.take(a).unwrap().timeline_start, tod_a);
        assert_eq!(s.take(b).unwrap().timeline_start, tod_b);
        assert_eq!(
            s.take(a).unwrap().frames,
            10 * SEC,
            "only the position changes"
        );
        let at = |id| s.marker(id).unwrap().position;
        assert_eq!(at(start_a), tod_a);
        assert_eq!(at(in_a), tod_a + 4 * SEC);
        assert_eq!(
            at(end_a),
            tod_a + 10 * SEC,
            "a marker at the end belongs to the take"
        );
        assert_eq!(at(in_gap), 11 * SEC, "a marker between takes stays");
        assert_eq!(at(start_b), tod_b);
        assert_eq!(at(in_b), tod_b + 18 * SEC);
        assert!(
            s.markers.windows(2).all(|m| m[0].position <= m[1].position),
            "markers stay sorted"
        );
        let range = |id| {
            let r = s.region(id).unwrap();
            (r.start, r.end)
        };
        assert_eq!(range(song_b), (tod_b + 2 * SEC, tod_b + 20 * SEC));
        assert_eq!(range(loop_a), (tod_a + 2 * SEC, tod_a + 6 * SEC));
        assert_eq!(
            range(across),
            (8 * SEC, 14 * SEC),
            "a range over two takes stays"
        );
        assert!(s.regions.windows(2).all(|r| r[0].start <= r[1].start));

        // And back: sequential packs them in recording order with the gap.
        let back = s.take_layout(TimelineMode::Sequential { gap_secs: 2 });
        assert_eq!(back.starts, vec![(a, 0), (b, 12 * SEC)]);
        s.apply(&SessionEvent::TakesMoved {
            starts: back.starts,
        })
        .unwrap();
        assert_eq!(s.marker(in_b).unwrap().position, 30 * SEC);
        assert_eq!(s.marker(end_a).unwrap().position, 10 * SEC);
        assert_eq!(s.region(loop_a).unwrap().start, 2 * SEC);
        assert!(
            s.take_layout(TimelineMode::Sequential { gap_secs: 2 })
                .starts
                .is_empty(),
            "nothing left to move"
        );

        // The event survives its JSON form (the journal).
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<SessionEvent>(&json).unwrap(), event);
        assert!(event.is_durable());
    }

    #[test]
    fn takes_moved_refuses_overlaps_unknown_takes_and_recording() {
        const SEC: Frames = 48_000;
        let (mut s, a, b) = two_takes();
        let before = s.clone();
        let refused = |s: &mut Session, starts: Vec<(TakeId, Frames)>| {
            let result = s.apply(&SessionEvent::TakesMoved { starts });
            assert!(
                matches!(
                    result,
                    Err(CoreError::InvalidEvent(_) | CoreError::UnknownTake(_))
                ),
                "{result:?}"
            );
        };
        // B (20 s) would start inside A (0..10 s).
        refused(&mut s, vec![(b, 5 * SEC)]);
        // A would land inside B (12..32 s).
        refused(&mut s, vec![(a, 31 * SEC)]);
        // Both moved onto each other.
        refused(&mut s, vec![(a, 100 * SEC), (b, 105 * SEC)]);
        refused(&mut s, vec![(TakeId(99), 0)]);
        refused(&mut s, vec![(a, 50 * SEC), (a, 60 * SEC)]);
        assert_eq!(s, before, "a refused move changes nothing");
        // Touching is not overlapping; swapping places is fine.
        s.apply(&SessionEvent::TakesMoved {
            starts: vec![(b, 0), (a, 20 * SEC)],
        })
        .unwrap();
        assert_eq!(s.take(a).unwrap().timeline_start, 20 * SEC);
        // Not while a take is recording.
        let before = s.clone();
        let _recording = start_take(&mut s);
        let result = s.apply(&SessionEvent::TakesMoved {
            starts: vec![(a, 500 * SEC)],
        });
        assert!(
            matches!(result, Err(CoreError::InvalidEvent(_))),
            "{result:?}"
        );
        assert_eq!(s.take(a), before.take(a));
    }

    #[test]
    fn time_of_day_layout_puts_a_colliding_take_after_the_one_before() {
        const SEC: Frames = 48_000;
        let (mut s, a, b) = two_takes();
        // A third take from another day, recorded at 20:00:05: inside take A's 10 s.
        let c = start_take(&mut s);
        {
            let take = s.take_mut(c).unwrap();
            take.time_of_day_frames = (20 * 3600 + 5) * SEC;
            take.started_utc += chrono::Duration::days(1);
        }
        s.apply(&SessionEvent::TakeFinished {
            id: c,
            frames: 30 * SEC,
            status: TakeStatus::Complete,
            file_frames: vec![],
        })
        .unwrap();
        let tod_a = 20 * 3600 * SEC;
        let layout = s.take_layout(TimelineMode::TimeOfDay);
        assert_eq!(layout.collisions, vec![c]);
        assert_eq!(
            layout.starts,
            vec![
                (a, tod_a),
                (c, tod_a + 10 * SEC),
                (b, (20 * 3600 + 1800) * SEC)
            ]
        );
        s.apply(&SessionEvent::TakesMoved {
            starts: layout.starts,
        })
        .unwrap();
        // Sequential order is the order of recording: A, B, then C of the next day.
        let back = s.take_layout(TimelineMode::Sequential { gap_secs: 2 });
        assert_eq!(back.starts, vec![(a, 0), (b, 12 * SEC), (c, 34 * SEC)]);
        assert!(back.collisions.is_empty());
    }
}
