//! Builds the AAF object tree for a composition and serialises it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cfb::{self, Node, SectorSize, Storage};
use crate::defs::*;
use crate::error::AafError;
use crate::model::{AafComposition, AafSource, timecode_rate};
use crate::om::{Auid, Obj};
use crate::template::Template;
use crate::url::file_url;

type MobId = [u8; 32];
const NULL_MOB_ID: MobId = [0u8; 32];

/// splitmix64: tiny, well-distributed generator for ids.
struct IdGen(u64);

impl IdGen {
    fn new(seed: Option<u64>) -> Self {
        IdGen(seed.unwrap_or_else(entropy))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A version-4 UUID in the on-disk AUID layout.
    fn uuid(&mut self) -> Auid {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&self.next_u64().to_le_bytes());
        b[8..].copy_from_slice(&self.next_u64().to_le_bytes());
        b[7] = (b[7] & 0x0F) | 0x40; // version nibble (high byte of Data3)
        b[8] = (b[8] & 0x3F) | 0x80; // RFC 4122 variant
        b
    }

    fn mob_id(&mut self) -> MobId {
        let mut id = [0u8; 32];
        id[..16].copy_from_slice(&UMID_PREFIX);
        id[16..].copy_from_slice(&self.uuid());
        id
    }
}

/// Seed for unseeded writes: OS-seeded hasher state, clock, pid and a counter.
fn entropy() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    h.write_u128(now.as_nanos());
    h.finish()
}

/// Canonical 44-byte RIFF/WAVE header (`fmt ` + `data` chunk header, no
/// samples) describing the file; stored as `WAVEDescriptor::Summary`.
/// Sizes saturate at 4 GiB (RF64 media); `FileDescriptor::Length` is exact.
fn wav_summary(src: &AafSource) -> Vec<u8> {
    let block = u64::from(src.bits / 8);
    let data = src.length.saturating_mul(block).min(u64::from(u32::MAX)) as u32;
    let riff = (u64::from(data) + 36).min(u64::from(u32::MAX)) as u32;
    let byte_rate = (u64::from(src.sample_rate) * block).min(u64::from(u32::MAX)) as u32;
    let mut s = Vec::with_capacity(44);
    s.extend_from_slice(b"RIFF");
    s.extend_from_slice(&riff.to_le_bytes());
    s.extend_from_slice(b"WAVEfmt ");
    s.extend_from_slice(&16u32.to_le_bytes());
    s.extend_from_slice(&(if src.float { 3u16 } else { 1u16 }).to_le_bytes());
    s.extend_from_slice(&1u16.to_le_bytes()); // channels
    s.extend_from_slice(&src.sample_rate.to_le_bytes());
    s.extend_from_slice(&byte_rate.to_le_bytes());
    s.extend_from_slice(&(block as u16).to_le_bytes());
    s.extend_from_slice(&src.bits.to_le_bytes());
    s.extend_from_slice(b"data");
    s.extend_from_slice(&data.to_le_bytes());
    s
}

/// Text stored in `Event::Comment` for a marker.
fn marker_text(name: &str, comment: &str) -> String {
    match (name.is_empty(), comment.is_empty()) {
        (_, true) => name.to_string(),
        (true, false) => comment.to_string(),
        (false, false) => format!("{name} - {comment}"),
    }
}

/// `ProductVersion` record parsed from a free-text version: `u16` major,
/// minor, tertiary, patch level and a `u8` release type (1 = released).
/// Every SDK-written file carries one, so it is written although optional.
fn product_version(text: &str) -> [u8; 9] {
    let mut numbers = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u16>().unwrap_or(u16::MAX));
    let mut out = [0u8; 9];
    for field in out.chunks_exact_mut(2).take(4) {
        field.copy_from_slice(&numbers.next().unwrap_or(0).to_le_bytes());
    }
    out[8] = 1;
    out
}

/// Canonical UUID bytes (big-endian groups) to the on-disk AUID layout.
fn uuid_to_auid(u: &[u8; 16]) -> Auid {
    [
        u[3], u[2], u[1], u[0], u[5], u[4], u[7], u[6], u[8], u[9], u[10], u[11], u[12], u[13],
        u[14], u[15],
    ]
}

/// Shared context while building objects.
struct Ctx {
    datadef_tag: u16,
    containerdef_tag: u16,
    pid_marker_user: u16,
    pid_marker_color: u16,
    timestamp: [u8; 8],
    rate: i32,
}

impl Ctx {
    /// A `Component` subclass with its data definition and length.
    fn component(&self, class: Auid, datadef: &Auid, length: u64) -> Obj {
        let mut o = Obj::new(class);
        o.weak_ref(
            PID_COMPONENT_DATADEFINITION,
            self.datadef_tag,
            PID_DEF_IDENTIFICATION,
            datadef,
        )
        .i64(PID_COMPONENT_LENGTH, length as i64);
        o
    }

    fn filler(&self, length: u64) -> Obj {
        self.component(CLASS_FILLER, &DATADEF_SOUND, length)
    }

    fn source_clip(&self, length: u64, mob: &MobId, slot: u32, start: u64) -> Obj {
        let mut o = self.component(CLASS_SOURCE_CLIP, &DATADEF_SOUND, length);
        o.i64(PID_SOURCECLIP_STARTTIME, start as i64)
            .data(PID_SOURCEREF_SOURCEID, mob)
            .u32(PID_SOURCEREF_SOURCEMOBSLOTID, slot);
        o
    }

    fn timecode(&self, length: u64, start: u64, fps: u16, drop: bool) -> Obj {
        let mut o = self.component(CLASS_TIMECODE, &DATADEF_TIMECODE, length);
        o.i64(PID_TIMECODE_START, start as i64)
            .u16(PID_TIMECODE_FPS, fps)
            .bool(PID_TIMECODE_DROP, drop);
        o
    }

    fn timeline_slot(
        &self,
        slot_id: u32,
        name: &str,
        track_number: u32,
        rate: (i32, i32),
        segment: Obj,
    ) -> Obj {
        let mut o = Obj::new(CLASS_TIMELINE_MOB_SLOT);
        o.u32(PID_MOBSLOT_SLOTID, slot_id)
            .string(PID_MOBSLOT_SLOTNAME, name)
            .u32(PID_MOBSLOT_PHYSICALTRACKNUMBER, track_number)
            .rational(PID_TIMELINEMOBSLOT_EDITRATE, rate.0, rate.1)
            .i64(PID_TIMELINEMOBSLOT_ORIGIN, 0)
            .strong_ref(PID_MOBSLOT_SEGMENT, "Segment", segment);
        o
    }

    /// Common part of every mob; the caller adds slots (and descriptor).
    fn mob(&self, class: Auid, name: &str, id: &MobId) -> Obj {
        let mut o = Obj::new(class);
        o.string(PID_MOB_NAME, name)
            .data(PID_MOB_MOBID, id)
            .data(PID_MOB_CREATIONTIME, &self.timestamp)
            .data(PID_MOB_LASTMODIFIED, &self.timestamp);
        o
    }
}

fn definition(class: Auid, id: &Auid, name: &str, description: &str) -> (Vec<u8>, Obj) {
    let mut o = Obj::new(class);
    o.string(PID_DEF_NAME, name)
        .string(PID_DEF_DESCRIPTION, description)
        .data(PID_DEF_IDENTIFICATION, id);
    (id.to_vec(), o)
}

/// Build the complete storage tree of the AAF file.
pub(crate) fn build_tree(comp: &AafComposition) -> Result<Storage, AafError> {
    let validated = comp.validated()?;
    let total = validated.total_length;
    let template = Template::load()?;
    let mut ids = IdGen::new(comp.id_seed);

    let ctx = Ctx {
        datadef_tag: template.weak_ref_tag(&PATH_DATADEFINITIONS)?,
        containerdef_tag: template.weak_ref_tag(&PATH_CONTAINERDEFINITIONS)?,
        pid_marker_user: template.constant("pid.CommentMarker.CommentMarkerUser")? as u16,
        pid_marker_color: template.constant("pid.CommentMarker.CommentMarkerColor")? as u16,
        timestamp: comp.created.to_bytes(),
        rate: comp.sample_rate as i32,
    };
    let audio_rate = (ctx.rate, 1);
    let tc_rate = timecode_rate(comp.timecode_fps, comp.timecode_drop);
    let frames = |samples: u64| -> u64 {
        (u128::from(samples) * tc_rate.0 as u128)
            .div_ceil(u128::from(comp.sample_rate) * tc_rate.1 as u128) as u64
    };

    // ---- ids, in a fixed order so that a seed reproduces the file ----------
    let generation = ids.uuid();
    let comp_id = ids.mob_id();
    let needs_tape = comp.sources.iter().any(|s| s.time_reference.is_some());
    let tape_id = needs_tape.then(|| ids.mob_id());
    let source_ids: Vec<(MobId, MobId)> = comp
        .sources
        .iter()
        .map(|_| (ids.mob_id(), ids.mob_id()))
        .collect();
    // Clips whose name differs from their source get a master mob of their own.
    let mut extra_masters: BTreeMap<(usize, &str), MobId> = BTreeMap::new();
    let mut extra_order: Vec<(usize, &str)> = Vec::new();
    for clip in comp.tracks.iter().flat_map(|t| t.clips.iter()) {
        let name = clip.name.as_str();
        if name.is_empty() || name == comp.sources[clip.source].name {
            continue;
        }
        if let Entry::Vacant(slot) = extra_masters.entry((clip.source, name)) {
            slot.insert(ids.mob_id());
            extra_order.push((clip.source, name));
        }
    }

    let mut mobs: Vec<(Vec<u8>, Obj)> = Vec::new();

    // ---- one file source mob + master mob per source -------------------------
    let master_mob = |name: &str, id: &MobId, src: &AafSource, file_id: &MobId| -> Obj {
        let mut m = ctx.mob(CLASS_MASTER_MOB, name, id);
        let clip = ctx.source_clip(src.length, file_id, 1, 0);
        m.strong_vec(
            PID_MOB_SLOTS,
            "Slots",
            vec![ctx.timeline_slot(1, name, 1, audio_rate, clip)],
        );
        m
    };
    for (i, src) in comp.sources.iter().enumerate() {
        let (file_id, master_id) = &source_ids[i];
        let url = file_url(&src.path).ok_or_else(|| AafError::SourcePathNotAbsolute {
            source_index: i,
            path: src.path.to_string_lossy().into_owned(),
        })?;

        let mut locator = Obj::new(CLASS_NETWORK_LOCATOR);
        locator.string(PID_NETLOC_URLSTRING, &url);
        let mut desc = Obj::new(CLASS_WAVE_DESCRIPTOR);
        desc.strong_vec(PID_ESSENCEDESC_LOCATOR, "Locator", vec![locator])
            .rational(PID_FILEDESC_SAMPLERATE, ctx.rate, 1)
            .i64(PID_FILEDESC_LENGTH, src.length as i64)
            .weak_ref(
                PID_FILEDESC_CONTAINERFORMAT,
                ctx.containerdef_tag,
                PID_DEF_IDENTIFICATION,
                &CONTAINERDEF_AAF,
            )
            .data(PID_WAVEDESC_SUMMARY, &wav_summary(src));

        // The file mob's clip either ends the derivation chain (null source id)
        // or points into the timecode "tape" at the file's time reference.
        let chain = match (src.time_reference, &tape_id) {
            (Some(t), Some(tape)) => ctx.source_clip(src.length, tape, 1, t),
            _ => ctx.source_clip(src.length, &NULL_MOB_ID, 0, 0),
        };
        let mut file_mob = ctx.mob(CLASS_SOURCE_MOB, &src.name, file_id);
        file_mob
            .strong_vec(
                PID_MOB_SLOTS,
                "Slots",
                vec![ctx.timeline_slot(1, "", 1, audio_rate, chain)],
            )
            .strong_ref(PID_SOURCEMOB_ESSENCEDESCRIPTION, "EssenceDescription", desc);
        mobs.push((file_id.to_vec(), file_mob));
        mobs.push((
            master_id.to_vec(),
            master_mob(&src.name, master_id, src, file_id),
        ));
    }
    for (source, name) in &extra_order {
        let id = &extra_masters[&(*source, *name)];
        mobs.push((
            id.to_vec(),
            master_mob(name, id, &comp.sources[*source], &source_ids[*source].0),
        ));
    }

    // ---- optional "tape" source mob carrying the media's source timecode -------
    if let Some(tape) = &tape_id {
        let day = u64::from(comp.sample_rate) * 86_400;
        let span = comp
            .sources
            .iter()
            .filter_map(|s| s.time_reference.map(|t| t.saturating_add(s.length)))
            .fold(day, u64::max)
            .min(i64::MAX as u64);
        let mut m = ctx.mob(CLASS_SOURCE_MOB, &comp.name, tape);
        m.strong_vec(
            PID_MOB_SLOTS,
            "Slots",
            vec![
                ctx.timeline_slot(
                    1,
                    "A1",
                    1,
                    audio_rate,
                    ctx.source_clip(span, &NULL_MOB_ID, 0, 0),
                ),
                ctx.timeline_slot(
                    2,
                    "TC1",
                    1,
                    tc_rate,
                    ctx.timecode(frames(span), 0, comp.timecode_fps, comp.timecode_drop),
                ),
            ],
        )
        .strong_ref(
            PID_SOURCEMOB_ESSENCEDESCRIPTION,
            "EssenceDescription",
            Obj::new(CLASS_TAPE_DESCRIPTOR),
        );
        mobs.push((tape.to_vec(), m));
    }

    // ---- the composition ----------------------------------------------------------
    let mut slots: Vec<Obj> = Vec::with_capacity(comp.tracks.len() + 2);
    slots.push(ctx.timeline_slot(
        1,
        "TC1",
        1,
        tc_rate,
        ctx.timecode(
            frames(total),
            comp.start_timecode_frames,
            comp.timecode_fps,
            comp.timecode_drop,
        ),
    ));
    for (ti, track) in comp.tracks.iter().enumerate() {
        let mut components: Vec<Obj> = Vec::with_capacity(track.clips.len() * 2 + 1);
        let mut pos = 0u64;
        for clip in &track.clips {
            if clip.timeline_start > pos {
                components.push(ctx.filler(clip.timeline_start - pos));
            }
            let name = clip.name.as_str();
            let master = extra_masters
                .get(&(clip.source, name))
                .unwrap_or(&source_ids[clip.source].1);
            components.push(ctx.source_clip(clip.length, master, 1, clip.source_offset));
            pos = clip.timeline_start + clip.length;
        }
        // Pad to the common length: every slot of the composition spans the
        // same time, and a Sequence is never empty.
        if total > pos || components.is_empty() {
            components.push(ctx.filler(total - pos));
        }
        let mut seq = ctx.component(CLASS_SEQUENCE, &DATADEF_SOUND, total);
        seq.strong_vec(PID_SEQUENCE_COMPONENTS, "Components", components);
        slots.push(ctx.timeline_slot(ti as u32 + 2, &track.name, ti as u32 + 1, audio_rate, seq));
    }
    // Markers live on an event slot counted in timecode frames, exactly like
    // the marker tracks Media Composer and Resolve export: importers written
    // against those files may not honour a different edit rate. Positions
    // are rounded to the nearest frame.
    if !comp.markers.is_empty() {
        let nearest_frame = |samples: u64| -> u64 {
            let den = u128::from(comp.sample_rate) * tc_rate.1 as u128;
            ((u128::from(samples) * tc_rate.0 as u128 + den / 2) / den) as u64
        };
        let mut sorted: Vec<&crate::model::AafMarker> = comp.markers.iter().collect();
        sorted.sort_by_key(|m| m.position); // stable: equal positions keep input order
        let markers: Vec<Obj> = sorted
            .into_iter()
            .map(|m| {
                // No Length: an event without a length is instantaneous (a
                // point marker); Media Composer and Resolve write it this way.
                let mut o = Obj::new(CLASS_DESCRIPTIVE_MARKER);
                o.weak_ref(
                    PID_COMPONENT_DATADEFINITION,
                    ctx.datadef_tag,
                    PID_DEF_IDENTIFICATION,
                    &DATADEF_DESCRIPTIVE_METADATA,
                )
                .i64(PID_EVENT_POSITION, nearest_frame(m.position) as i64)
                .string(PID_EVENT_COMMENT, &marker_text(&m.name, &m.comment))
                .string(ctx.pid_marker_user, &m.name)
                .data(ctx.pid_marker_color, &MARKER_COLOR);
                o
            })
            .collect();
        let mut seq = ctx.component(CLASS_SEQUENCE, &DATADEF_DESCRIPTIVE_METADATA, frames(total));
        seq.strong_vec(PID_SEQUENCE_COMPONENTS, "Components", markers);
        let mut slot = Obj::new(CLASS_EVENT_MOB_SLOT);
        slot.u32(PID_MOBSLOT_SLOTID, comp.tracks.len() as u32 + 2)
            .string(PID_MOBSLOT_SLOTNAME, "Markers")
            .u32(PID_MOBSLOT_PHYSICALTRACKNUMBER, 1)
            .rational(PID_EVENTMOBSLOT_EDITRATE, tc_rate.0, tc_rate.1)
            .strong_ref(PID_MOBSLOT_SEGMENT, "Segment", seq);
        slots.push(slot);
    }
    let mut comp_mob = ctx.mob(CLASS_COMPOSITION_MOB, &comp.name, &comp_id);
    comp_mob
        .strong_vec(PID_MOB_SLOTS, "Slots", slots)
        .data(PID_MOB_USAGECODE, &USAGE_TOP_LEVEL);
    mobs.push((comp_id.to_vec(), comp_mob));

    // ---- Header, Dictionary, ContentStorage -----------------------------------------
    let mut content = Obj::new(CLASS_CONTENT_STORAGE);
    content.strong_set(PID_CONTENT_MOBS, "Mobs", PID_MOB_MOBID, 32, mobs);

    let mut dictionary = Obj::new(CLASS_DICTIONARY);
    dictionary
        .strong_set(
            PID_DICT_DATADEFINITIONS,
            "DataDefinitions",
            PID_DEF_IDENTIFICATION,
            16,
            DATA_DEFINITIONS
                .iter()
                .map(|(id, name, desc)| definition(CLASS_DATA_DEFINITION, id, name, desc))
                .collect(),
        )
        .strong_set(
            PID_DICT_CONTAINERDEFINITIONS,
            "ContainerDefinitions",
            PID_DEF_IDENTIFICATION,
            16,
            CONTAINER_DEFINITIONS
                .iter()
                .map(|(id, name, desc)| definition(CLASS_CONTAINER_DEFINITION, id, name, desc))
                .collect(),
        );

    let app = &comp.application;
    let mut ident = Obj::new(CLASS_IDENTIFICATION);
    ident
        .string(PID_IDENT_COMPANYNAME, &app.company)
        .string(PID_IDENT_PRODUCTNAME, &app.product)
        .data(PID_IDENT_PRODUCTVERSION, &product_version(&app.version))
        .string(PID_IDENT_PRODUCTVERSIONSTRING, &app.version)
        .data(PID_IDENT_PRODUCTID, &uuid_to_auid(&app.product_id))
        .data(PID_IDENT_DATE, &ctx.timestamp)
        .string(PID_IDENT_PLATFORM, &app.platform)
        .data(PID_IDENT_GENERATIONAUID, &generation);

    let mut header = Obj::new(CLASS_HEADER);
    header
        .data(PID_HEADER_BYTEORDER, b"II")
        .data(PID_HEADER_LASTMODIFIED, &ctx.timestamp)
        .strong_ref(PID_HEADER_CONTENT, "Content", content)
        .strong_ref(PID_HEADER_DICTIONARY, "Dictionary", dictionary)
        .data(PID_HEADER_VERSION, &[1, 1])
        .strong_vec(
            PID_HEADER_IDENTIFICATIONLIST,
            "IdentificationList",
            vec![ident],
        )
        .u32(PID_HEADER_OBJECTMODELVERSION, 1)
        .data(PID_HEADER_OPERATIONALPATTERN, &OPDEF_EDIT_PROTOCOL);

    let mut root = Obj::new(CLASS_ROOT);
    root.strong_ref_named(PID_ROOT_METADICTIONARY, "MetaDictionary-1")
        .raw_child("MetaDictionary-1", Node::Storage(template.metadict))
        .strong_ref(PID_ROOT_HEADER, "Header", header)
        .raw_child(
            "referenced properties",
            Node::Stream(template.referenced_properties),
        );
    root.finish()
}

/// Serialise a composition into the bytes of an AAF file.
pub(crate) fn encode(comp: &AafComposition, sector_size: SectorSize) -> Result<Vec<u8>, AafError> {
    let root = build_tree(comp)?;
    if !cfb::sibling_orders_agree(&root) {
        // Would make LibAAF (Ardour) miss directory entries; cannot happen
        // with the fixed set of names this writer generates.
        return Err(AafError::Internal(
            "directory entry names sort ambiguously".into(),
        ));
    }
    let kind = match sector_size {
        SectorSize::S512 => FILE_KIND_512,
        SectorSize::S4096 => FILE_KIND_4K,
    };
    Ok(cfb::encode_compound_file(&root, kind, sector_size)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_generator_is_deterministic_and_well_formed() {
        let mut a = IdGen::new(Some(42));
        let mut b = IdGen::new(Some(42));
        let (x, y) = (a.mob_id(), b.mob_id());
        assert_eq!(x, y);
        assert_eq!(&x[..16], &UMID_PREFIX);
        assert_eq!(x[16 + 7] & 0xF0, 0x40);
        assert_eq!(x[16 + 8] & 0xC0, 0x80);
        assert_ne!(a.mob_id(), x);
        assert_ne!(IdGen::new(None).mob_id(), IdGen::new(None).mob_id());
    }

    #[test]
    fn summary_is_a_canonical_wav_header() {
        let src = AafSource {
            name: "x".into(),
            path: "/x.wav".into(),
            sample_rate: 48_000,
            bits: 24,
            float: false,
            length: 48_000,
            time_reference: None,
        };
        let s = wav_summary(&src);
        assert_eq!(s.len(), 44);
        assert_eq!(&s[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(s[4..8].try_into().unwrap()),
            36 + 144_000
        );
        assert_eq!(&s[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes(s[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(s[32..34].try_into().unwrap()), 3);
        assert_eq!(u16::from_le_bytes(s[34..36].try_into().unwrap()), 24);
        assert_eq!(&s[36..40], b"data");
        assert_eq!(u32::from_le_bytes(s[40..44].try_into().unwrap()), 144_000);
        let float = AafSource {
            bits: 32,
            float: true,
            length: u64::MAX / 16,
            ..src
        };
        let s = wav_summary(&float);
        assert_eq!(u16::from_le_bytes(s[20..22].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(s[40..44].try_into().unwrap()), u32::MAX);
        assert_eq!(u32::from_le_bytes(s[4..8].try_into().unwrap()), u32::MAX);
    }

    #[test]
    fn marker_text_combines_name_and_comment() {
        assert_eq!(marker_text("Song 1", ""), "Song 1");
        assert_eq!(marker_text("", "note"), "note");
        assert_eq!(marker_text("Song 1", "note"), "Song 1 - note");
        assert_eq!(marker_text("", ""), "");
    }

    #[test]
    fn product_version_is_parsed_from_text() {
        assert_eq!(product_version("1.2.3"), [1, 0, 2, 0, 3, 0, 0, 0, 1]);
        assert_eq!(product_version("0.1.0-test"), [0, 0, 1, 0, 0, 0, 0, 0, 1]);
        assert_eq!(
            product_version("v23.12.0.136 beta"),
            [23, 0, 12, 0, 0, 0, 136, 0, 1]
        );
        assert_eq!(product_version("nightly"), [0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(
            product_version("99999.1"),
            [0xff, 0xff, 1, 0, 0, 0, 0, 0, 1]
        );
    }

    #[test]
    fn product_id_layout() {
        let u = [
            0x97, 0xe0, 0x4c, 0x67, 0xdb, 0xe6, 0x4d, 0x11, 0xbc, 0xd7, 0x3a, 0x3a, 0x42, 0x53,
            0xa2, 0xef,
        ];
        // pyaaf2 stores 97e04c67-dbe6-4d11-bcd7-3a3a4253a2ef as 674ce097e6db114dbcd7...
        assert_eq!(
            uuid_to_auid(&u),
            [
                0x67, 0x4c, 0xe0, 0x97, 0xe6, 0xdb, 0x11, 0x4d, 0xbc, 0xd7, 0x3a, 0x3a, 0x42, 0x53,
                0xa2, 0xef
            ]
        );
    }
}
