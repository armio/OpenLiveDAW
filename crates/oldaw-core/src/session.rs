//! The session model: tracks, takes, markers and regions.
//!
//! A [`Session`] is a plain data structure. It is only ever mutated through
//! [`Session::apply`](crate::event) with a [`SessionEvent`](crate::event::SessionEvent),
//! so that every change can be journaled before it takes effect and replayed after a
//! crash, and so that a front end can mirror the engine-owned session exactly.
//!
//! # Timeline
//!
//! Recording is linear ("tape style"). Each record pass is a [`Take`]: every armed
//! track writes one mono file, all files of a take start at the same sample and the
//! take occupies `timeline_start .. timeline_start + frames` on the session timeline.
//! Clips are derived from takes; there is no separate edit list.

use crate::color::Rgb;
use crate::ids::{MarkerId, RegionId, TakeId, TrackId};
use crate::time::{FrameRate, Frames, SampleFormat, SampleRate};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Version of the session file format written by this build.
pub const SESSION_FORMAT_VERSION: u32 = 1;

/// File extension of session files (without the dot).
pub const SESSION_EXTENSION: &str = "oldaw";

/// Sub-directory of the session folder that holds recorded audio.
pub const AUDIO_DIR: &str = "Audio";

/// Sub-directory of the session folder that holds waveform peak caches.
pub const PEAKS_DIR: &str = "Peaks";

/// Sub-directory of the session folder that holds exports (AAF, RPP, ...).
pub const EXPORTS_DIR: &str = "Exports";

/// How new takes are placed on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TimelineMode {
    /// Each take starts `gap_secs` after the end of the previous one.
    Sequential { gap_secs: u32 },
    /// Each take starts at its time of day (samples since local midnight), or right
    /// after the previous take if that would overlap. The timeline then reads as a
    /// wall clock and matches the BWF time stamps.
    TimeOfDay,
}

impl Default for TimelineMode {
    fn default() -> Self {
        TimelineMode::Sequential { gap_secs: 2 }
    }
}

/// The kind of console channel a track mirrors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleChannelKind {
    Input,
    StereoInput,
    Mix,
    Matrix,
    Main,
    Dca,
    Other,
}

/// A reference to a channel on the mixing console, used for name/color sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConsoleSource {
    pub kind: ConsoleChannelKind,
    /// Zero-based channel index on the console.
    pub index: u16,
}

/// One mono track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    pub color: Rgb,
    /// Zero-based device input channel recorded by this track.
    pub input: Option<u16>,
    /// Zero-based device output channel this track plays back to (virtual soundcheck
    /// routing is 1:1 by default).
    pub output: Option<u16>,
    pub armed: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub soloed: bool,
    /// Console channel this track follows for name and color.
    #[serde(default)]
    pub source: Option<ConsoleSource>,
    /// Set when the user renamed the track by hand: console sync then leaves the
    /// name alone.
    #[serde(default)]
    pub name_locked: bool,
    /// Set when the user chose the color by hand.
    #[serde(default)]
    pub color_locked: bool,
    #[serde(default)]
    pub note: String,
}

/// Why audio is missing or discontinuous inside a take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropoutKind {
    /// The disk could not keep up and the capture buffer overflowed.
    BufferOverflow,
    /// The audio driver reported an overload / xrun.
    DeviceXrun,
    /// The audio device disappeared or stopped delivering audio.
    DeviceLost,
    /// A write to disk failed for the affected file(s).
    DiskError,
}

/// A discontinuity inside a take. The files stay sample-aligned: the gap is filled
/// with silence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dropout {
    /// Offset from the take start, in frames.
    pub at: Frames,
    /// Length of the affected span, in frames.
    pub frames: Frames,
    pub kind: DropoutKind,
}

/// Lifecycle of a take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeStatus {
    /// Being recorded right now (or the application died while recording).
    Recording,
    /// Finished normally.
    Complete,
    /// Interrupted (crash, power loss, device loss); the files were repaired and the
    /// audio up to the last checkpoint or end of file is usable.
    Recovered,
    /// Could not be recovered.
    Failed,
}

/// One audio file of a take.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TakeFile {
    pub track: TrackId,
    /// Path relative to the session folder, with forward slashes.
    pub path: String,
    /// Valid frames in the file (durable on disk as of the last checkpoint).
    pub frames: Frames,
}

/// One continuous record pass over all armed tracks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Take {
    pub id: TakeId,
    /// One-based take number shown to the user and used in file names.
    pub number: u32,
    #[serde(default)]
    pub name: String,
    /// Timeline position of the first frame.
    pub timeline_start: Frames,
    /// Committed length in frames.
    pub frames: Frames,
    /// Wall-clock time of the first frame.
    pub started_utc: DateTime<Utc>,
    /// Local UTC offset in seconds at the time of recording.
    pub utc_offset_secs: i32,
    /// Samples since local midnight at the first frame (BWF TimeReference).
    pub time_of_day_frames: Frames,
    pub status: TakeStatus,
    pub files: Vec<TakeFile>,
    #[serde(default)]
    pub dropouts: Vec<Dropout>,
    /// Shared id of the files of this take (iXML FAMILY_UID).
    pub family_uid: Uuid,
}

impl Take {
    /// Timeline position one past the last frame.
    pub fn end(&self) -> Frames {
        self.timeline_start + self.frames
    }

    /// The file recorded for `track`, if that track was armed.
    pub fn file_for(&self, track: TrackId) -> Option<&TakeFile> {
        self.files.iter().find(|f| f.track == track)
    }

    /// Whether `position` falls inside this take.
    pub fn contains(&self, position: Frames) -> bool {
        position >= self.timeline_start && position < self.end()
    }
}

/// What a marker represents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MarkerKind {
    /// Dropped by the operator.
    User,
    /// Created automatically when the console recalled a scene.
    Scene { number: String },
    /// Start of a take.
    TakeStart { take: TakeId },
    /// A dropout was detected here.
    Dropout,
}

/// A named position on the timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub id: MarkerId,
    pub position: Frames,
    pub name: String,
    #[serde(flatten)]
    pub kind: MarkerKind,
    #[serde(default)]
    pub note: String,
}

/// What a region is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    /// A song / set-list item: used for navigation and per-song export.
    Song,
    /// A playback loop range.
    Loop,
}

/// A named range on the timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub id: RegionId,
    pub start: Frames,
    pub end: Frames,
    pub name: String,
    pub kind: RegionKind,
}

/// How the session talks to the mixing console.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleConfig {
    /// Protocol family, e.g. `"yamaha-rcp"`.
    pub protocol: String,
    /// Host name or IP address.
    pub host: String,
    pub port: u16,
    /// Follow console channel names.
    pub sync_names: bool,
    /// Follow console channel colors.
    pub sync_colors: bool,
    /// Drop a marker whenever the console recalls a scene while recording.
    pub scene_markers: bool,
    /// Console channel index mirrored by the first track (tracks follow 1:1 after it).
    #[serde(default)]
    pub first_channel: u16,
    /// The console last connected at `host`, as it identified itself. Lets the engine
    /// find the same console again when its address changes. `None` until a link
    /// has connected, and after the host is changed by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ConsoleIdentity>,
}

/// Who a console is, as it reports itself over RCP.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleIdentity {
    /// The model as reported by `devinfo productname`, e.g. `"DM5C"`.
    pub product: String,
    /// The name set on the console (`devinfo devicename`), when it reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

impl ConsoleIdentity {
    /// Whether a console reporting `product` and `device_name` is this one: the same
    /// model, and the same name when both sides know one.
    pub fn matches(&self, product: &str, device_name: Option<&str>) -> bool {
        if !self.product.trim().eq_ignore_ascii_case(product.trim()) {
            return false;
        }
        match (self.device_name.as_deref(), device_name) {
            (Some(a), Some(b)) => a.trim() == b.trim(),
            _ => true,
        }
    }
}

/// A clip on the timeline, derived from a take file.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip<'a> {
    pub track: TrackId,
    pub take: &'a Take,
    pub file: &'a TakeFile,
    pub timeline_start: Frames,
    pub frames: Frames,
}

/// The result of [`Session::take_layout`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeLayout {
    /// New `timeline_start` of every take that is not already in place.
    pub starts: Vec<(TakeId, Frames)>,
    /// Takes that could not sit at their own time of day because an earlier take is
    /// there; they follow that take directly.
    pub collisions: Vec<TakeId>,
}

/// A recording session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub format_version: u32,
    pub id: Uuid,
    pub name: String,
    pub created_utc: DateTime<Utc>,
    pub sample_rate: SampleRate,
    pub sample_format: SampleFormat,
    pub frame_rate: FrameRate,
    #[serde(default)]
    pub timeline_mode: TimelineMode,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub console: Option<ConsoleConfig>,
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub takes: Vec<Take>,
    /// Sorted by position, then id.
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Sorted by start, then id.
    #[serde(default)]
    pub regions: Vec<Region>,
    /// Sequence number of the last journal record folded into this snapshot.
    #[serde(default)]
    pub journal_seq: u64,
    pub(crate) next_track_id: u32,
    pub(crate) next_take_id: u32,
    pub(crate) next_marker_id: u32,
    pub(crate) next_region_id: u32,
}

impl Session {
    /// Create an empty session.
    pub fn new(
        name: impl Into<String>,
        sample_rate: SampleRate,
        sample_format: SampleFormat,
    ) -> Self {
        Session {
            format_version: SESSION_FORMAT_VERSION,
            id: Uuid::new_v4(),
            name: name.into(),
            created_utc: Utc::now(),
            sample_rate,
            sample_format,
            frame_rate: FrameRate::Fps25,
            timeline_mode: TimelineMode::default(),
            notes: String::new(),
            console: None,
            tracks: Vec::new(),
            takes: Vec::new(),
            markers: Vec::new(),
            regions: Vec::new(),
            journal_seq: 0,
            next_track_id: 1,
            next_take_id: 1,
            next_marker_id: 1,
            next_region_id: 1,
        }
    }

    // ---- id allocation (ids are consumed when the creating event is applied) ----

    /// The id the next created track will get.
    pub fn next_track_id(&self) -> TrackId {
        TrackId(self.next_track_id)
    }

    /// The id the next created take will get.
    pub fn next_take_id(&self) -> TakeId {
        TakeId(self.next_take_id)
    }

    /// The id the next created marker will get.
    pub fn next_marker_id(&self) -> MarkerId {
        MarkerId(self.next_marker_id)
    }

    /// The id the next created region will get.
    pub fn next_region_id(&self) -> RegionId {
        RegionId(self.next_region_id)
    }

    /// The one-based number the next take will get.
    pub fn next_take_number(&self) -> u32 {
        self.takes.iter().map(|t| t.number).max().unwrap_or(0) + 1
    }

    // ---- lookups ----

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub(crate) fn track_mut(&mut self, id: TrackId) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }

    /// Position of a track in display order.
    pub fn track_index(&self, id: TrackId) -> Option<usize> {
        self.tracks.iter().position(|t| t.id == id)
    }

    pub fn take(&self, id: TakeId) -> Option<&Take> {
        self.takes.iter().find(|t| t.id == id)
    }

    pub(crate) fn take_mut(&mut self, id: TakeId) -> Option<&mut Take> {
        self.takes.iter_mut().find(|t| t.id == id)
    }

    pub fn marker(&self, id: MarkerId) -> Option<&Marker> {
        self.markers.iter().find(|m| m.id == id)
    }

    pub fn region(&self, id: RegionId) -> Option<&Region> {
        self.regions.iter().find(|r| r.id == id)
    }

    /// Tracks that will record on the next record pass (armed and with an input).
    pub fn armed_tracks(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(|t| t.armed && t.input.is_some())
    }

    /// The take currently being recorded, if any.
    pub fn recording_take(&self) -> Option<&Take> {
        self.takes
            .iter()
            .find(|t| t.status == TakeStatus::Recording)
    }

    // ---- timeline queries ----

    /// One past the last recorded frame on the timeline (0 for an empty session).
    pub fn end_frame(&self) -> Frames {
        self.takes.iter().map(Take::end).max().unwrap_or(0)
    }

    /// Total recorded time in frames, summed over takes.
    pub fn recorded_frames(&self) -> Frames {
        self.takes.iter().map(|t| t.frames).sum()
    }

    /// Timeline position at which a take that starts now should be placed.
    ///
    /// `time_of_day_frames` is the number of samples since local midnight.
    pub fn next_take_start(&self, time_of_day_frames: Frames) -> Frames {
        let end = self.end_frame();
        match self.timeline_mode {
            TimelineMode::Sequential { gap_secs } => {
                if self.takes.is_empty() {
                    0
                } else {
                    end + gap_secs as Frames * self.sample_rate.hz() as Frames
                }
            }
            TimelineMode::TimeOfDay => time_of_day_frames.max(end),
        }
    }

    /// Where the existing takes belong under `mode`, for moving them after the mode was
    /// changed (see [`crate::SessionEvent::TakesMoved`]).
    ///
    /// Sequential: in the order they were recorded, the first at 0, each next one
    /// `gap_secs` after the end of the one before. Time of day: each at the clock time it
    /// was recorded at; a take that would overlap an earlier one (takes of different
    /// days at the same hour) is placed right after it and reported as a collision.
    pub fn take_layout(&self, mode: TimelineMode) -> TakeLayout {
        let mut order: Vec<&Take> = self.takes.iter().collect();
        let mut layout = TakeLayout::default();
        let mut place = |take: &Take, start: Frames| {
            if start != take.timeline_start {
                layout.starts.push((take.id, start));
            }
        };
        match mode {
            TimelineMode::Sequential { gap_secs } => {
                order.sort_by_key(|t| (t.started_utc, t.number));
                let gap = gap_secs as Frames * self.sample_rate.hz() as Frames;
                let mut next = 0;
                for take in order {
                    place(take, next);
                    next = next + take.frames + gap;
                }
            }
            TimelineMode::TimeOfDay => {
                order.sort_by_key(|t| (t.time_of_day_frames, t.started_utc, t.number));
                let mut free_from = 0;
                let mut collisions = Vec::new();
                for take in order {
                    let start = take.time_of_day_frames.max(free_from);
                    if start != take.time_of_day_frames {
                        collisions.push(take.id);
                    }
                    place(take, start);
                    free_from = start + take.frames;
                }
                layout.collisions = collisions;
            }
        }
        layout
    }

    /// The take that contains `position`, if any.
    pub fn take_at(&self, position: Frames) -> Option<&Take> {
        self.takes.iter().find(|t| t.contains(position))
    }

    /// All clips of the session in take order.
    pub fn clips(&self) -> impl Iterator<Item = Clip<'_>> {
        self.takes.iter().flat_map(|take| {
            take.files.iter().map(move |file| Clip {
                track: file.track,
                take,
                file,
                timeline_start: take.timeline_start,
                frames: file.frames,
            })
        })
    }

    /// Clips of one track, ordered by timeline position.
    pub fn clips_for_track(&self, track: TrackId) -> Vec<Clip<'_>> {
        let mut clips: Vec<Clip<'_>> = self.clips().filter(|c| c.track == track).collect();
        clips.sort_by_key(|c| c.timeline_start);
        clips
    }

    /// The last marker strictly before `position`.
    pub fn prev_marker(&self, position: Frames) -> Option<&Marker> {
        self.markers.iter().rev().find(|m| m.position < position)
    }

    /// The first marker strictly after `position`.
    pub fn next_marker(&self, position: Frames) -> Option<&Marker> {
        self.markers.iter().find(|m| m.position > position)
    }

    /// The song region that contains `position`, if any.
    pub fn song_at(&self, position: Frames) -> Option<&Region> {
        self.regions
            .iter()
            .find(|r| r.kind == RegionKind::Song && position >= r.start && position < r.end)
    }

    /// A default name for the next user marker, e.g. `"Marker 4"`.
    pub fn default_marker_name(&self) -> String {
        let n = self
            .markers
            .iter()
            .filter(|m| matches!(m.kind, MarkerKind::User))
            .count()
            + 1;
        format!("Marker {n}")
    }

    // ---- ordering invariants (used by `apply`) ----

    pub(crate) fn sort_markers(&mut self) {
        self.markers.sort_by_key(|m| (m.position, m.id));
    }

    pub(crate) fn sort_regions(&mut self) {
        self.regions.sort_by_key(|r| (r.start, r.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::SessionEvent;

    fn session() -> Session {
        Session::new("Test", SampleRate::SR_48000, SampleFormat::Pcm24)
    }

    fn take(s: &Session, start: Frames, frames: Frames) -> Take {
        Take {
            id: s.next_take_id(),
            number: s.next_take_number(),
            name: String::new(),
            timeline_start: start,
            frames,
            started_utc: Utc::now(),
            utc_offset_secs: 0,
            time_of_day_frames: 0,
            status: TakeStatus::Complete,
            files: vec![],
            dropouts: vec![],
            family_uid: Uuid::new_v4(),
        }
    }

    #[test]
    fn sequential_placement_leaves_a_gap() {
        let mut s = session();
        assert_eq!(s.next_take_start(123), 0);
        let t = take(&s, 0, 48_000 * 10);
        s.apply(&SessionEvent::TakeStarted { take: t }).unwrap();
        assert_eq!(s.end_frame(), 480_000);
        assert_eq!(s.next_take_start(123), 480_000 + 2 * 48_000);
    }

    #[test]
    fn time_of_day_placement_never_overlaps() {
        let mut s = session();
        s.timeline_mode = TimelineMode::TimeOfDay;
        let noon = 12 * 3600 * 48_000u64;
        assert_eq!(s.next_take_start(noon), noon);
        let t = take(&s, noon, 48_000 * 60);
        s.apply(&SessionEvent::TakeStarted { take: t }).unwrap();
        // A clock that jumped backwards must not place a take over an existing one.
        assert_eq!(s.next_take_start(noon + 10), noon + 48_000 * 60);
        assert_eq!(s.next_take_start(noon + 48_000 * 600), noon + 48_000 * 600);
    }

    #[test]
    fn take_numbers_and_lookup() {
        let mut s = session();
        let t1 = take(&s, 0, 100);
        s.apply(&SessionEvent::TakeStarted { take: t1 }).unwrap();
        let t2 = take(&s, 200, 100);
        assert_eq!(t2.number, 2);
        s.apply(&SessionEvent::TakeStarted { take: t2 }).unwrap();
        assert_eq!(s.take_at(50).unwrap().number, 1);
        assert!(s.take_at(150).is_none());
        assert_eq!(s.take_at(299).unwrap().number, 2);
        assert_eq!(s.recorded_frames(), 200);
    }

    #[test]
    fn json_round_trip_is_lossless() {
        let mut s = session();
        s.console = Some(ConsoleConfig {
            protocol: "yamaha-rcp".into(),
            host: "192.168.0.128".into(),
            port: 49280,
            sync_names: true,
            sync_colors: true,
            scene_markers: true,
            first_channel: 0,
            identity: None,
        });
        let json = serde_json::to_string_pretty(&s).unwrap();
        let back: Session = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
        assert!(!json.contains("identity"), "absent identity is not written");
        s.console.as_mut().unwrap().identity = Some(ConsoleIdentity {
            product: "DM5C".into(),
            device_name: Some("FOH".into()),
        });
        let back: Session = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn console_identity_matches_model_and_name() {
        let id = ConsoleIdentity {
            product: "DM5C".into(),
            device_name: Some("FOH".into()),
        };
        assert!(id.matches("DM5C", Some("FOH")));
        assert!(id.matches(" dm5c ", None));
        assert!(!id.matches("DM5C", Some("Monitor")));
        assert!(!id.matches("DM7", Some("FOH")));
        let no_name = ConsoleIdentity {
            device_name: None,
            ..id
        };
        assert!(no_name.matches("DM5C", Some("Monitor")));
    }
}
