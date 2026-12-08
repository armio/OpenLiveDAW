//! OpenLiveDAW core domain model.
//!
//! This crate has no audio, file-format or UI dependencies. It defines:
//!
//! * the **session model** ([`session::Session`]): tracks, takes, markers, regions;
//! * the **event model** ([`event::SessionEvent`]): every mutation of a session is an
//!   event, which makes the session crash-safe (events are appended to a journal
//!   before they are considered applied) and lets the UI keep a mirror of the
//!   engine-owned session by applying the same events;
//! * the **journal** ([`journal`]): append-only JSON-lines log plus atomic snapshots;
//! * **time** helpers ([`time`]): sample positions, timecode, time-of-day stamps;
//! * the **engine contract** ([`engine_api`]): commands, events and status exchanged
//!   between a front end (GUI, CLI, remote) and the audio engine;
//! * lock-free **meters** ([`meter`]) shared between the real-time thread and the UI;
//! * waveform overview files ([`peaks`]) written while recording and read by the UI.

pub mod color;
pub mod engine_api;
pub mod error;
pub mod event;
pub mod ids;
pub mod journal;
pub mod meter;
pub mod naming;
pub mod peaks;
pub mod session;
pub mod time;

pub use color::Rgb;
pub use error::{CoreError, Result};
pub use event::SessionEvent;
pub use ids::{MarkerId, RegionId, TakeId, TrackId};
pub use session::{
    ConsoleChannelKind, ConsoleSource, Dropout, DropoutKind, Marker, MarkerKind, Region,
    RegionKind, Session, Take, TakeFile, TakeLayout, TakeStatus, TimelineMode, Track,
};
pub use time::{FrameRate, Frames, SampleFormat, SampleRate, Timecode, khz};
