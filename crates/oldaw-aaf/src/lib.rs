//! Pure-Rust writer for AAF (Advanced Authoring Format) session files that
//! reference external Broadcast WAV / RF64 media.
//!
//! The crate turns an [`AafComposition`] (mono tracks, clips, sources,
//! markers, start timecode) into an `.aaf` file that DAWs import as a
//! multitrack session linked to the WAV files. It has no runtime dependency
//! beyond `thiserror` and does not depend on the rest of OpenLiveDAW.
//!
//! ```no_run
//! use oldaw_aaf::*;
//! let comp = AafComposition {
//!     name: "Soundcheck".into(),
//!     sample_rate: 48_000,
//!     timecode_fps: 25,
//!     timecode_drop: false,
//!     start_timecode_frames: 25 * 3600, // 01:00:00:00
//!     sources: vec![AafSource {
//!         name: "Kick_T01".into(),
//!         path: "/Volumes/Rec/Show/Kick_T01.wav".into(),
//!         sample_rate: 48_000,
//!         bits: 24,
//!         float: false,
//!         length: 480_000,
//!         time_reference: None,
//!     }],
//!     tracks: vec![AafTrack {
//!         name: "Kick".into(),
//!         clips: vec![AafClip {
//!             name: String::new(),
//!             timeline_start: 0,
//!             length: 480_000,
//!             source_offset: 0,
//!             source: 0,
//!         }],
//!     }],
//!     markers: vec![],
//!     created: AafTimestamp::now(),
//!     application: AafApplication::default(),
//!     id_seed: None,
//! };
//! write_aaf(&comp, std::path::Path::new("/Volumes/Rec/Show/Soundcheck.aaf"))?;
//! # Ok::<(), AafError>(())
//! ```
//!
//! # What is written
//!
//! ```text
//! Root Entry                      compound file root, CLSID = AAF Root class
//! ├─ properties                   Root: MetaDictionary (0x0001), Header (0x0002)
//! ├─ referenced properties        table of weak-reference target paths
//! ├─ MetaDictionary-1             118 class + 188 type definitions (embedded asset)
//! └─ Header-2                     ByteOrder, LastModified, Version 1.1, OperationalPattern
//!    ├─ Dictionary-3b04           DataDefinitions (sound, timecode, ...), ContainerDefinitions
//!    ├─ Identifi-ionList-3b06{0}  Identification of the exporting application
//!    └─ Content-3b03
//!       └─ Mobs-1901{n}           set keyed by MobID
//!          SourceMob   per source: WAVEDescriptor(Summary = 44-byte WAV header,
//!                      SampleRate, Length, ContainerFormat) + NetworkLocator(file:// URL);
//!                      one TimelineMobSlot with a SourceClip that ends the chain
//!                      (or points into the "tape" mob at the BWF time reference)
//!          MasterMob   per source (plus one per differently named clip):
//!                      slot 1 -> SourceClip -> the file SourceMob, slot 1
//!          SourceMob   optional "tape" (TapeDescriptor) with a 24 h timecode
//!                      track, only when a source has a time reference
//!          CompositionMob  UsageCode = Usage_TopLevel
//!                      slot 1      Timecode (start, fps, drop), edit rate = fps
//!                      slot 2..N+1 one per track: Sequence of Filler / SourceClip,
//!                                  edit rate = sample rate, SlotName = track name,
//!                                  PhysicalTrackNumber = 1..N, padded to a common length
//!                      slot N+2    EventMobSlot with DescriptiveMarkers (if any),
//!                                  edit rate = fps
//! ```
//!
//! # Format notes
//!
//! * **Container**: Microsoft compound file, version 4 with 4096-byte
//!   sectors (as written by Media Composer, Resolve and pyaaf2). The header
//!   CLSID is the AAF "4K binary" file kind
//!   `0d010201-0200-0000-060e-2b3403020101`; the root entry's CLSID is the
//!   AAF Root class `b3b398a5-1c90-11d4-8053-080036210804`. The layout
//!   rules readers depend on are documented in `src/cfb.rs`.
//! * **Objects** are storages whose CLSID is the class id, each with a
//!   `properties` stream (`'L'`, `0x20`, count, `(pid, stored form, length)`
//!   entries, values). Strong references name child storages
//!   (`<Property>-<hexpid>`, collections add `{<hex key>}` and an ` index`
//!   stream); weak references are `(table index, key pid, key size, key)`.
//! * **Positions** are sample-accurate: audio slots use edit rate
//!   `sample_rate/1`; a clip's timeline position is the sum of the component
//!   lengths before it, its `StartTime` is the offset into the source.
//! * **Timecode**: the composition's first slot holds a `Timecode` segment
//!   whose `Start` is the frame count of timeline sample 0. Drop-frame uses
//!   edit rate `fps*1000/1001`.
//! * **Media**: `WAVEDescriptor` + `NetworkLocator` with an RFC 8089
//!   `file://` URL (UTF-8, percent-encoded), the combination Pro Tools,
//!   Resolve and Premiere use for linked WAV files. Float files are flagged
//!   by format tag 3 in the summary.
//! * **Markers**: `DescriptiveMarker` events on an `EventMobSlot` whose edit
//!   rate is the timecode frame rate (as Media Composer and Resolve write
//!   them; positions are rounded to the nearest frame), without `Length`
//!   (point markers), with `Comment`, and with the Avid extension properties
//!   `CommentMarkerUser` (the marker *name* in Resolve and Ardour) and
//!   `CommentMarkerColor`. `Comment` carries `name`, or `name - comment`.
//! * **MetaDictionary**: a fixed table, embedded from
//!   `assets/metadict.bin` (generated by `tools/gen_template.py` from an
//!   empty pyaaf2 file) and copied verbatim. Everything else is produced by
//!   this crate.
//!
//! # What readers rely on
//!
//! Established by reading LibAAF (the reader Ardour uses), pyaaf2 and the AAF
//! SDK, and enforced by the tests:
//!
//! * Every strong reference is resolved by *name lookup* in the compound
//!   file directory tree; LibAAF compares names case-sensitively while the
//!   container orders them case-insensitively, so sibling names must sort
//!   the same way under both rules (checked for every file written).
//! * Index streams are never empty and a `Sequence` always has at least one
//!   component; chains never link to sector 0.
//! * The top-level composition carries `UsageCode = Usage_TopLevel` and its
//!   timecode slot comes first, so the first `Timecode` a reader meets is
//!   the session start (LibAAF keeps the first one it parses).
//! * Each file descriptor has exactly one `NetworkLocator`.
//! * Objects only carry properties their class defines in the embedded
//!   MetaDictionary (the SDK looks every property up by id).
//! * LibAAF keeps only the properties it has a definition for: a built-in
//!   table plus what it accepts from the file's MetaDictionary; anything else
//!   is skipped together with the objects below it. Extension properties
//!   (the marker name and colour) are found by their *name* in the
//!   MetaDictionary. `PropertyDefinition::Type` is a plain AUID on disk (AAF
//!   SDK and pyaaf2 agree), which LibAAF reads through a weak-reference
//!   overlay: the lookup fails for the six properties with a legacy type id,
//!   which costs the rest of that class for one visit only, because the
//!   class is visited again for every subclass. `tests/container.rs`
//!   emulates this; `tools/libaaf_sim.py` replays it against a LibAAF
//!   checkout and lists any property LibAAF would skip (none).
//! * LibAAF takes channel count, sample size and sample count from the
//!   `WAVEDescriptor` summary, so the summary is a complete 44-byte header
//!   including the `data` chunk size (clamped to 4 GiB for RF64 files).
//!
//! # Guarantees
//!
//! * Input is validated first ([`AafComposition::validate`]); nothing is
//!   written for an invalid composition.
//! * [`write_aaf`] writes to a temporary file in the destination directory,
//!   syncs it and renames it into place, so a crash never leaves a partial
//!   `.aaf` under the final name.
//! * With [`AafComposition::id_seed`] set the output is byte-for-byte
//!   deterministic.
//!
//! # Limits
//!
//! Mono sources only; all sources must have the composition's sample rate;
//! a single string property is limited to 32766 UTF-16 units; no fades,
//! gain, pan or embedded media.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

mod cfb;
mod defs;
mod error;
mod model;
mod om;
mod template;
mod url;
mod write;

use std::fs::{self, File};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub use error::AafError;
pub use model::{
    AafApplication, AafClip, AafComposition, AafMarker, AafSource, AafTimestamp, AafTrack,
};

/// Sector size of the compound-file container an AAF is stored in.
///
/// Both variants are regular AAF files. [`write_aaf`] and [`aaf_to_vec`] use
/// [`AafSectorSize::S4096`]; the other one exists as a fallback for an
/// importer that should turn out to reject 4096-byte-sector files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AafSectorSize {
    /// Version 4 compound file with 4096-byte sectors, as written by Media
    /// Composer, DaVinci Resolve and pyaaf2.
    #[default]
    S4096,
    /// Version 3 compound file with 512-byte sectors, as written by Pro Tools
    /// and Premiere Pro. Limited to 2 GiB.
    S512,
}

/// Serialise a composition into the bytes of an AAF file.
pub fn aaf_to_vec(comp: &AafComposition) -> Result<Vec<u8>, AafError> {
    aaf_to_vec_with(comp, AafSectorSize::default())
}

/// Like [`aaf_to_vec`], with an explicit container sector size.
pub fn aaf_to_vec_with(
    comp: &AafComposition,
    sector_size: AafSectorSize,
) -> Result<Vec<u8>, AafError> {
    write::encode(
        comp,
        match sector_size {
            AafSectorSize::S4096 => cfb::SectorSize::S4096,
            AafSectorSize::S512 => cfb::SectorSize::S512,
        },
    )
}

/// Write a composition as an AAF file to `out`.
///
/// The file is validated and built in memory first, then written
/// sequentially from the stream's current position (nothing is written if
/// the composition is invalid).
pub fn write_aaf_to<W: Write + Seek>(comp: &AafComposition, mut out: W) -> Result<(), AafError> {
    let bytes = aaf_to_vec(comp)?;
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

/// Write a composition as an AAF file at `path`, atomically.
///
/// The data goes to a temporary file next to `path`, is synced to disk and
/// then renamed over `path`; an existing file is replaced only by a complete
/// new one.
pub fn write_aaf(comp: &AafComposition, path: &Path) -> Result<(), AafError> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let bytes = aaf_to_vec(comp)?;

    if path.file_name().is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "AAF destination has no file name",
        )
        .into());
    }
    // Short fixed-pattern name: independent of the length of the target name.
    let tmp: PathBuf = path.with_file_name(format!(
        ".oldaw-aaf-{}-{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    // Make the rename itself durable where the platform allows it.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}
