//! Tests that need no Python: container layout, determinism, validation.

mod common;

use std::io::Cursor;
use std::path::PathBuf;

use common::*;
use oldaw_aaf::*;

fn two_track_session() -> AafComposition {
    let mut comp = composition("Container Test", 48_000);
    comp.sources.push(source(
        "Kick_T01",
        "/Volumes/Rec/Show/Kick_T01.wav",
        48_000,
        24,
        false,
        96_000,
    ));
    comp.sources.push(source(
        "Snare_T01",
        "/Volumes/Rec/Show/Snare_T01.wav",
        48_000,
        24,
        false,
        48_000,
    ));
    comp.sources[1].time_reference = Some(48_000 * 3600);
    comp.tracks.push(AafTrack {
        name: "Kick".into(),
        clips: vec![
            clip("", 4_800, 48_000, 0, 0),
            clip("Kick punch-in", 60_000, 10_000, 500, 0),
        ],
    });
    comp.tracks.push(AafTrack {
        name: "Snare".into(),
        clips: vec![clip("", 0, 48_000, 0, 1)],
    });
    comp.markers.push(AafMarker {
        position: 24_000,
        name: "Song 1".into(),
        comment: String::new(),
    });
    comp
}

const CLSID_FILE_4K: [u8; 16] = [
    0x01, 0x02, 0x01, 0x0d, 0x00, 0x02, 0x00, 0x00, 0x06, 0x0e, 0x2b, 0x34, 0x03, 0x02, 0x01, 0x01,
];
const CLSID_FILE_512: [u8; 16] = [
    0x41, 0x41, 0x46, 0x42, 0x0d, 0x00, 0x4f, 0x4d, 0x06, 0x0e, 0x2b, 0x34, 0x01, 0x01, 0x01, 0xff,
];
// b3b398a5-1c90-11d4-8053-080036210804
const CLSID_ROOT: [u8; 16] = [
    0xa5, 0x98, 0xb3, 0xb3, 0x90, 0x1c, 0xd4, 0x11, 0x80, 0x53, 0x08, 0x00, 0x36, 0x21, 0x08, 0x04,
];

fn class(n: u8) -> [u8; 16] {
    [
        0x01, 0x01, 0x01, 0x0d, 0x01, 0x01, 0x00, n, 0x06, 0x0e, 0x2b, 0x34, 0x02, 0x06, 0x01, 0x01,
    ]
}

#[test]
fn container_header_is_an_aaf_4k_compound_file() {
    let bytes = aaf_to_vec(&two_track_session()).unwrap();
    assert_eq!(
        &bytes[..8],
        &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
        "compound file magic"
    );
    assert_eq!(&bytes[8..24], &CLSID_FILE_4K, "AAF 4K file kind CLSID");
    assert_eq!(
        u16::from_le_bytes([bytes[24], bytes[25]]),
        0x3E,
        "minor version"
    );
    assert_eq!(
        u16::from_le_bytes([bytes[26], bytes[27]]),
        4,
        "major version"
    );
    assert_eq!(
        u16::from_le_bytes([bytes[30], bytes[31]]),
        12,
        "4096-byte sectors"
    );
    assert_eq!(bytes.len() % 4096, 0);
    assert!(
        bytes[512..4096].iter().all(|&b| b == 0),
        "rest of the header sector is zero"
    );

    let cfb = Cfb::parse(&bytes);
    assert_eq!(cfb.major, 4);
    assert_eq!(cfb.sector_size, 4096);
    assert_eq!(
        cfb.dir[0].clsid, CLSID_ROOT,
        "root entry CLSID is the AAF Root class"
    );
    let names: Vec<&str> = cfb
        .children(0)
        .iter()
        .map(|&c| cfb.dir[c].name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "Header-2",
            "properties",
            "MetaDictionary-1",
            "referenced properties"
        ]
    );
}

#[test]
fn object_tree_is_reachable_with_libaaf_lookup_rules() {
    let comp = two_track_session();
    let walk = libaaf_style_walk(&aaf_to_vec(&comp).unwrap());
    let n = |c: u8| walk.objects.get(&class(c)).copied().unwrap_or(0);
    assert_eq!(n(0x2f), 1, "Header");
    assert_eq!(n(0x22), 1, "Dictionary");
    assert_eq!(n(0x18), 1, "ContentStorage");
    assert_eq!(n(0x30), 1, "Identification");
    assert_eq!(n(0x35), 1, "CompositionMob");
    assert_eq!(n(0x36), 3, "MasterMob (2 sources + 1 renamed clip)");
    assert_eq!(n(0x37), 3, "SourceMob (2 files + tape)");
    assert_eq!(n(0x2c), 2, "WAVEDescriptor");
    assert_eq!(n(0x2e), 1, "TapeDescriptor");
    assert_eq!(n(0x32), 2, "NetworkLocator");
    assert_eq!(n(0x41), 1, "DescriptiveMarker");
    assert_eq!(n(0x39), 1, "EventMobSlot");
    assert_eq!(n(0x14), 2, "Timecode (composition + tape)");
    // TC + 2 tracks in the composition, 2 on the tape mob, 1 per file and master mob
    assert_eq!(n(0x3b), 3 + 2 + 2 + 3, "TimelineMobSlot");
    assert_eq!(n(0x1b), 7, "DataDefinition");
    assert_eq!(n(0x20), 2, "ContainerDefinition");
    assert_eq!(walk.mobs.len(), 7);

    // Mob storages carry the MobID that keys them in the set index.
    let cfb = &walk.cfb;
    let header = cfb.child(0, "Header-2").unwrap();
    let content = cfb.child(header, "Content-3b03").unwrap();
    let index = cfb.stream(cfb.child(content, "Mobs-1901 index").unwrap());
    assert_eq!(u32::from_le_bytes(index[0..4].try_into().unwrap()), 7);
    assert_eq!(
        u16::from_le_bytes(index[12..14].try_into().unwrap()),
        0x4401,
        "key is Mob::MobID"
    );
    assert_eq!(index[14], 32);
    for i in 0..7usize {
        let entry = &index[15 + i * 40..15 + (i + 1) * 40];
        let local = u32::from_le_bytes(entry[0..4].try_into().unwrap());
        let mob = cfb
            .child(content, &format!("Mobs-1901{{{local:x}}}"))
            .unwrap();
        let props = cfb.properties(mob);
        let mob_id = &props.iter().find(|p| p.0 == 0x4401).unwrap().2;
        assert_eq!(mob_id.as_slice(), &entry[8..40]);
        assert_eq!(
            &mob_id[..12],
            &[
                0x06, 0x0a, 0x2b, 0x34, 0x01, 0x01, 0x01, 0x05, 0x01, 0x01, 0x0f, 0x20
            ]
        );
    }
}

#[test]
fn small_streams_live_in_the_mini_stream_and_large_ones_in_sectors() {
    let comp = live_session(16, 8, 48_000); // 128 sources -> a Mobs index well over 4096 bytes
    let bytes = aaf_to_vec(&comp).unwrap();
    let walk = libaaf_style_walk(&bytes);
    let cfb = &walk.cfb;
    let header = cfb.child(0, "Header-2").unwrap();
    let content = cfb.child(header, "Content-3b03").unwrap();
    let idx = cfb.child(content, "Mobs-1901 index").unwrap();
    assert!(cfb.dir[idx].size >= 4096);
    assert_eq!(cfb.stream(idx).len() as u64, cfb.dir[idx].size);
    assert_eq!(walk.mobs.len(), 128 * 2 + 2);
    let mut mini = 0u64;
    for e in cfb.dir.iter().filter(|e| e.kind == 2 && e.size < 4096) {
        mini += e.size.div_ceil(64) * 64;
    }
    assert_eq!(
        mini, cfb.dir[0].size,
        "root entry size is the mini stream size"
    );
}

#[test]
fn sector_512_variant_with_difat_chain_is_consistent() {
    // > 7 MB with 512-byte sectors needs more than the 109 FAT sectors the
    // header can list, which exercises the DIFAT chain.
    let comp = live_session(96, 32, 48_000);
    let bytes = aaf_to_vec_with(&comp, AafSectorSize::S512).unwrap();
    assert_eq!(&bytes[8..24], &CLSID_FILE_512);
    let walk = libaaf_style_walk(&bytes);
    assert_eq!(walk.cfb.major, 3);
    assert_eq!(walk.cfb.sector_size, 512);
    assert!(
        walk.cfb.num_fat > 109,
        "only {} FAT sectors",
        walk.cfb.num_fat
    );
    assert!(walk.cfb.num_difat >= 1);
    assert_eq!(walk.mobs.len(), 96 * 32 * 2 + 2);
    // and the same session in the default container
    let walk = libaaf_style_walk(&aaf_to_vec(&comp).unwrap());
    assert_eq!(walk.mobs.len(), 96 * 32 * 2 + 2);
}

#[test]
fn output_is_deterministic_with_a_seed() {
    let comp = two_track_session();
    let a = aaf_to_vec(&comp).unwrap();
    let b = aaf_to_vec(&comp.clone()).unwrap();
    assert_eq!(a, b, "same input and seed -> identical bytes");

    let mut other_seed = comp.clone();
    other_seed.id_seed = Some(1);
    let c = aaf_to_vec(&other_seed).unwrap();
    assert_eq!(a.len(), c.len());
    assert_ne!(a, c, "a different seed changes the ids");

    let mut unseeded = comp.clone();
    unseeded.id_seed = None;
    let d = aaf_to_vec(&unseeded).unwrap();
    let e = aaf_to_vec(&unseeded).unwrap();
    assert_ne!(d, e, "unseeded writes get fresh ids");

    let big = live_session(64, 3, 48_000);
    assert_eq!(aaf_to_vec(&big).unwrap(), aaf_to_vec(&big).unwrap());
}

#[test]
fn write_aaf_to_and_write_aaf_produce_the_same_file() {
    let comp = two_track_session();
    let expected = aaf_to_vec(&comp).unwrap();

    let mut cur = Cursor::new(Vec::new());
    write_aaf_to(&comp, &mut cur).unwrap();
    assert_eq!(cur.into_inner(), expected);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.aaf");
    std::fs::write(&path, b"old contents").unwrap();
    write_aaf(&comp, &path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != "out.aaf")
        .collect();
    assert!(
        leftovers.is_empty(),
        "temporary files left behind: {leftovers:?}"
    );
}

#[test]
fn invalid_input_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.aaf");
    let mut comp = two_track_session();
    comp.tracks[0].clips[1].timeline_start = 10; // overlaps the first clip
    assert!(matches!(
        write_aaf(&comp, &path),
        Err(AafError::ClipsOverlapOrUnsorted { .. })
    ));
    assert!(!path.exists());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let mut cur = Cursor::new(Vec::new());
    assert!(write_aaf_to(&comp, &mut cur).is_err());
    assert!(cur.into_inner().is_empty());

    // unwritable destination is an I/O error, not a panic
    let good = two_track_session();
    let missing = dir.path().join("no-such-dir").join("x.aaf");
    assert!(matches!(write_aaf(&good, &missing), Err(AafError::Io(_))));
}

#[test]
fn validation_errors() {
    let ok = two_track_session();
    assert!(ok.validate().is_ok());

    let mut c = ok.clone();
    c.sample_rate = 0;
    assert!(matches!(c.validate(), Err(AafError::InvalidSampleRate(0))));

    let mut c = ok.clone();
    c.sample_rate = 44_100; // sources are 48 kHz
    assert!(matches!(
        c.validate(),
        Err(AafError::SourceSampleRateMismatch {
            source_index: 0,
            found: 48_000,
            expected: 44_100
        })
    ));

    let mut c = ok.clone();
    c.sources[1].sample_rate = 0;
    assert!(matches!(
        c.validate(),
        Err(AafError::SourceSampleRateMismatch {
            source_index: 1,
            ..
        })
    ));

    let mut c = ok.clone();
    c.timecode_fps = 0;
    assert!(matches!(
        c.validate(),
        Err(AafError::InvalidTimecode { fps: 0, .. })
    ));
    let mut c = ok.clone();
    c.timecode_drop = true; // 25 fps drop-frame does not exist
    assert!(matches!(
        c.validate(),
        Err(AafError::InvalidTimecode {
            fps: 25,
            drop: true
        })
    ));
    let mut c = ok.clone();
    c.timecode_fps = 30;
    c.timecode_drop = true;
    assert!(c.validate().is_ok());

    let mut c = ok.clone();
    c.tracks[1].clips[0].source = 2;
    assert!(matches!(
        c.validate(),
        Err(AafError::BadSourceIndex {
            track: 1,
            clip: 0,
            source_index: 2,
            sources: 2
        })
    ));

    // unsorted
    let mut c = ok.clone();
    c.tracks[0].clips.swap(0, 1);
    assert!(matches!(
        c.validate(),
        Err(AafError::ClipsOverlapOrUnsorted {
            track: 0,
            clip: 1,
            ..
        })
    ));
    // overlapping by one sample
    let mut c = ok.clone();
    c.tracks[0].clips[1].timeline_start = 4_800 + 48_000 - 1;
    assert!(matches!(
        c.validate(),
        Err(AafError::ClipsOverlapOrUnsorted {
            track: 0,
            clip: 1,
            start: 52_799,
            previous_end: 52_800
        })
    ));
    // exactly adjacent is fine
    let mut c = ok.clone();
    c.tracks[0].clips[1].timeline_start = 4_800 + 48_000;
    assert!(c.validate().is_ok());

    let mut c = ok.clone();
    c.tracks[0].clips[0].length = 0;
    assert!(matches!(
        c.validate(),
        Err(AafError::EmptyClip { track: 0, clip: 0 })
    ));

    let mut c = ok.clone();
    c.tracks[0].clips[0].source_offset = 48_001; // 48_001 + 48_000 > 96_000
    assert!(matches!(
        c.validate(),
        Err(AafError::ClipOutsideSource {
            track: 0,
            clip: 0,
            ..
        })
    ));

    let mut c = ok.clone();
    c.sources[0].path = PathBuf::from("relative/Kick_T01.wav");
    assert!(matches!(
        c.validate(),
        Err(AafError::SourcePathNotAbsolute {
            source_index: 0,
            ..
        })
    ));

    for (bits, float) in [
        (12u16, false),
        (0, false),
        (64, false),
        (24, true),
        (16, true),
    ] {
        let mut c = ok.clone();
        c.sources[0].bits = bits;
        c.sources[0].float = float;
        assert!(
            matches!(
                c.validate(),
                Err(AafError::UnsupportedSampleFormat {
                    source_index: 0,
                    ..
                })
            ),
            "{bits} bit float={float} must be rejected"
        );
    }

    let mut c = ok.clone();
    c.created.month = 13;
    assert!(matches!(c.validate(), Err(AafError::InvalidTimestamp)));

    let mut c = ok.clone();
    c.tracks[0].clips[1].timeline_start = u64::MAX - 5;
    assert!(matches!(c.validate(), Err(AafError::OutOfRange(_))));
    let mut c = ok.clone();
    c.markers[0].position = u64::MAX;
    assert!(matches!(c.validate(), Err(AafError::OutOfRange(_))));
    let mut c = ok.clone();
    c.sources[0].length = u64::MAX;
    assert!(matches!(c.validate(), Err(AafError::OutOfRange(_))));

    // a name too long for one property is an error, not a corrupt file
    let mut c = ok.clone();
    c.tracks[0].name = "x".repeat(40_000);
    assert!(matches!(
        aaf_to_vec(&c),
        Err(AafError::ValueTooLong { pid: 0x4802 })
    ));

    // errors render as readable text
    let mut c = ok.clone();
    c.tracks[0].clips.swap(0, 1);
    let msg = c.validate().unwrap_err().to_string();
    assert!(msg.contains("track 0") && msg.contains("sorted"), "{msg}");
}

#[test]
fn empty_and_minimal_compositions_encode() {
    // zero tracks, zero sources
    let comp = composition("Empty", 48_000);
    let walk = libaaf_style_walk(&aaf_to_vec(&comp).unwrap());
    assert_eq!(walk.mobs.len(), 1);
    // an empty track still has a one-component sequence
    let mut comp = composition("Empty track", 96_000);
    comp.tracks.push(AafTrack {
        name: "Nothing".into(),
        clips: vec![],
    });
    let walk = libaaf_style_walk(&aaf_to_vec(&comp).unwrap());
    assert_eq!(
        walk.objects.get(&class(0x09)).copied(),
        Some(1),
        "one Filler"
    );
    assert_eq!(
        walk.objects.get(&class(0x0f)).copied(),
        Some(1),
        "one Sequence"
    );
}

#[test]
fn default_application_and_now_are_usable() {
    let mut comp = two_track_session();
    comp.application = AafApplication::default();
    comp.created = AafTimestamp::now();
    comp.id_seed = None;
    libaaf_style_walk(&aaf_to_vec(&comp).unwrap());
}

/// The `cfb` crate is an independent compound-file implementation; its
/// strict mode validates the header, the FAT/DIFAT/mini-FAT chains and the
/// directory tree (ordering, colours, entry fields).
#[test]
fn independent_strict_cfb_reader_accepts_the_container() {
    use std::io::Read;
    let small = two_track_session();
    let big = live_session(96, 32, 48_000);
    let files = [
        ("small 4k", aaf_to_vec(&small).unwrap(), cfb::Version::V4),
        (
            "empty 4k",
            aaf_to_vec(&composition("Empty", 48_000)).unwrap(),
            cfb::Version::V4,
        ),
        ("big 4k", aaf_to_vec(&big).unwrap(), cfb::Version::V4),
        (
            "small 512",
            aaf_to_vec_with(&small, AafSectorSize::S512).unwrap(),
            cfb::Version::V3,
        ),
        (
            "big 512",
            aaf_to_vec_with(&big, AafSectorSize::S512).unwrap(),
            cfb::Version::V3,
        ),
    ];
    for (what, bytes, version) in files {
        let ours = Cfb::parse(&bytes);
        let mut c = cfb::CompoundFile::open_strict(Cursor::new(&bytes))
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(c.version(), version, "{what}");
        assert_eq!(
            c.root_entry().clsid().to_string(),
            "b3b398a5-1c90-11d4-8053-080036210804",
            "{what}"
        );
        let entries: Vec<_> = c
            .walk()
            .map(|e| (e.path().to_path_buf(), e.is_stream(), e.len()))
            .collect();
        let (mut streams, mut storages) = (0usize, 0usize);
        for (path, is_stream, len) in &entries {
            if *is_stream {
                let mut data = Vec::new();
                c.open_stream(path).unwrap().read_to_end(&mut data).unwrap();
                assert_eq!(data.len() as u64, *len, "{what}: {}", path.display());
                streams += 1;
            } else {
                storages += 1;
            }
        }
        assert_eq!(
            streams,
            ours.dir.iter().filter(|e| e.kind == 2).count(),
            "{what}: stream count"
        );
        assert_eq!(
            storages,
            ours.dir
                .iter()
                .filter(|e| e.kind == 1 || e.kind == 5)
                .count(),
            "{what}: storage count"
        );
        // spot-check content through the other implementation
        let mut props = Vec::new();
        c.open_stream("/Header-2/properties")
            .unwrap()
            .read_to_end(&mut props)
            .unwrap();
        assert_eq!(&props[..2], &[0x4c, 0x20]);
        let header = c.entry("/Header-2").unwrap();
        assert_eq!(
            header.clsid().to_string(),
            "0d010101-0101-2f00-060e-2b3402060101"
        );
    }
}

/// Not run by default: `cargo test -p oldaw-aaf --release --test container -- --ignored --nocapture`.
/// 128 tracks x 100 takes = 12 800 sources (25 602 mobs).
#[test]
#[ignore = "stress test, prints timing"]
fn stress_128_tracks_100_takes() {
    let comp = live_session(128, 100, 48_000);
    let t = std::time::Instant::now();
    let bytes = aaf_to_vec(&comp).unwrap();
    let encode = t.elapsed();
    let t = std::time::Instant::now();
    let walk = libaaf_style_walk(&bytes);
    eprintln!(
        "128x100: {} bytes, {} directory entries, {} objects, encode {:?}, verify walk {:?}",
        bytes.len(),
        walk.cfb.dir.len(),
        walk.object_count,
        encode,
        t.elapsed()
    );
    assert_eq!(walk.mobs.len(), 128 * 100 * 2 + 2);
    cfb::CompoundFile::open_strict(Cursor::new(&bytes)).unwrap();
}

/// Emulates LibAAF's `retrieveMetaDictionaryClass()` on the embedded
/// MetaDictionary: every class definition needs a resolvable parent, an
/// `IsConcrete` flag and property definitions with a local id, an optional
/// flag and a type that resolves in the TypeDefinitions set. LibAAF finds
/// the marker name through the *name* of the extension property.
#[test]
fn metadictionary_satisfies_libaaf_class_retrieval() {
    use std::collections::BTreeMap;
    let mut comp = two_track_session();
    comp.markers[0].name = "Find me".into();
    let bytes = aaf_to_vec(&comp).unwrap();
    let cfb = Cfb::parse(&bytes);
    let md = cfb.child(0, "MetaDictionary-1").unwrap();
    let md_props = cfb.properties(md);
    let set_name = |pid: u16| -> String {
        let (_, sf, v) = md_props.iter().find(|p| p.0 == pid).unwrap();
        assert_eq!(*sf, 0x3A);
        String::from_utf16(
            &v.chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };
    // set index -> [(key, storage id)]
    let members = |parent: usize, base: &str, key_pid: u16| -> Vec<(Vec<u8>, usize)> {
        let s = cfb.stream(cfb.child(parent, &format!("{base} index")).unwrap());
        let n = u32::from_le_bytes(s[0..4].try_into().unwrap()) as usize;
        assert_eq!(
            u16::from_le_bytes([s[12], s[13]]),
            key_pid,
            "{base} key pid"
        );
        let ks = s[14] as usize;
        (0..n)
            .map(|i| {
                let e = &s[15 + i * (8 + ks)..15 + (i + 1) * (8 + ks)];
                let local = u32::from_le_bytes(e[0..4].try_into().unwrap());
                (
                    e[8..].to_vec(),
                    cfb.child(parent, &format!("{base}{{{local:x}}}")).unwrap(),
                )
            })
            .collect()
    };
    let classes = members(md, &set_name(0x0003), 0x0005);
    let types = members(md, &set_name(0x0004), 0x0005);
    assert_eq!(classes.len(), 118);
    assert_eq!(types.len(), 188);
    let type_ids: std::collections::BTreeSet<Vec<u8>> = types.iter().map(|t| t.0.clone()).collect();
    let class_ids: BTreeMap<Vec<u8>, usize> = classes.iter().cloned().collect();
    for (key, sid) in &types {
        let p = cfb.properties(*sid);
        assert_eq!(
            &p.iter().find(|p| p.0 == 0x0005).unwrap().2,
            key,
            "type Identification equals its set key"
        );
    }

    let utf16 = |v: &[u8]| {
        String::from_utf16(
            &v.chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect::<Vec<_>>(),
        )
        .unwrap()
    };
    let mut parent_of: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut named_props: BTreeMap<String, (u16, Vec<u8>)> = BTreeMap::new(); // name -> (pid, class)
    let mut all_pids: BTreeMap<u16, String> = BTreeMap::new();
    for (key, sid) in &classes {
        let p = cfb.properties(*sid);
        let get = |pid: u16| p.iter().find(|x| x.0 == pid);
        assert_eq!(&get(0x0005).expect("Identification").2, key);
        assert!(get(0x0006).is_some(), "class Name");
        assert_eq!(get(0x000a).expect("IsConcrete").2.len(), 1);
        let (_, sf, parent) = get(0x0008).expect("ParentClass");
        assert_eq!(*sf, 0x02);
        assert_eq!(
            &parent[..5],
            &[0, 0, 0x05, 0x00, 16],
            "weak ref: tag 0 (ClassDefinitions), key pid 5, 16-byte key"
        );
        assert!(
            class_ids.contains_key(&parent[5..]),
            "parent class is defined"
        );
        parent_of.insert(key.clone(), parent[5..].to_vec());
        if let Some((_, sf, v)) = get(0x0009) {
            assert_eq!(*sf, 0x3A);
            for (pkey, psid) in members(*sid, &utf16(v), 0x0005) {
                let pp = cfb.properties(psid);
                let pget = |pid: u16| {
                    &pp.iter()
                        .find(|x| x.0 == pid)
                        .unwrap_or_else(|| panic!("property definition lacks {pid:#x}"))
                        .2
                };
                assert_eq!(pget(0x0005), &pkey);
                let local = u16::from_le_bytes(pget(0x000d)[..].try_into().unwrap());
                assert_eq!(pget(0x000c).len(), 1, "IsOptional");
                let ty = pget(0x000b);
                assert_eq!(
                    &ty[..5],
                    &[1, 0, 0x05, 0x00, 16],
                    "weak ref: tag 1 (TypeDefinitions)"
                );
                assert!(type_ids.contains(&ty[5..]), "property type is defined");
                let name = utf16(pget(0x0006));
                assert!(
                    all_pids.insert(local, name.clone()).is_none(),
                    "local id {local:#x} defined twice"
                );
                named_props.insert(name, (local, key.clone()));
            }
        }
    }
    // every chain of parents ends at a class that is its own parent
    for start in parent_of.keys() {
        let (mut cur, mut steps) = (start, 0);
        while parent_of[cur] != *cur {
            cur = &parent_of[cur];
            steps += 1;
            assert!(steps < 32, "parent chain loops");
        }
    }

    // the marker name: property "CommentMarkerUser" on an ancestor of DescriptiveMarker
    let (pid, owner) = named_props
        .get("CommentMarkerUser")
        .expect("CommentMarkerUser is defined");
    assert!(*pid >= 0x8000, "extension properties use dynamic local ids");
    let mut cur = class(0x41).to_vec(); // DescriptiveMarker
    while cur != *owner {
        let next = parent_of[&cur].clone();
        assert_ne!(
            next, cur,
            "CommentMarkerUser is not defined on an ancestor of DescriptiveMarker"
        );
        cur = next;
    }
    // ... and the marker object in the file carries exactly that property id
    let walk = libaaf_style_walk(&bytes);
    let marker = (0..walk.cfb.dir.len())
        .find(|&i| walk.cfb.dir[i].kind == 1 && walk.cfb.dir[i].clsid == class(0x41))
        .unwrap();
    let props = walk.cfb.properties(marker);
    assert_eq!(
        utf16(&props.iter().find(|p| p.0 == *pid).unwrap().2),
        "Find me"
    );
    // every property written anywhere below Header is defined for its pid
    let header = walk.cfb.child(0, "Header-2").unwrap();
    let mut stack = vec![header];
    while let Some(sid) = stack.pop() {
        for (pid, _, _) in walk.cfb.properties(sid) {
            assert!(
                all_pids.contains_key(&pid),
                "property {pid:#06x} of {} is not in the MetaDictionary",
                walk.cfb.dir[sid].name
            );
        }
        stack.extend(
            walk.cfb
                .children(sid)
                .into_iter()
                .filter(|&c| walk.cfb.dir[c].kind == 1),
        );
    }
}
