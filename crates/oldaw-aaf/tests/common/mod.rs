//! Shared helpers for the integration tests: composition builders, the
//! bridge to `readback.py` (pyaaf2) and a small independent compound-file
//! reader that looks entries up the way LibAAF does.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use oldaw_aaf::*;
use serde_json::Value;

pub fn timestamp() -> AafTimestamp {
    AafTimestamp {
        year: 2026,
        month: 11,
        day: 28,
        hour: 20,
        minute: 15,
        second: 42,
        hundredths: 7,
    }
}

pub fn application() -> AafApplication {
    AafApplication {
        company: "OpenLiveDAW".into(),
        product: "OpenLiveDAW".into(),
        version: "0.1.0-test".into(),
        product_id: [
            0x5f, 0x0c, 0x1f, 0x6e, 0x0d, 0x1a, 0x4c, 0x57, 0x9b, 0x1e, 0x4f, 0x4c, 0x44, 0x41,
            0x57, 0x21,
        ],
        platform: "test-platform".into(),
    }
}

pub fn composition(name: &str, sample_rate: u32) -> AafComposition {
    AafComposition {
        name: name.into(),
        sample_rate,
        timecode_fps: 25,
        timecode_drop: false,
        start_timecode_frames: 25 * 3600,
        tracks: vec![],
        sources: vec![],
        markers: vec![],
        created: timestamp(),
        application: application(),
        id_seed: Some(0x0123_4567_89AB_CDEF),
    }
}

pub fn source(
    name: &str,
    path: &str,
    sample_rate: u32,
    bits: u16,
    float: bool,
    length: u64,
) -> AafSource {
    AafSource {
        name: name.into(),
        path: PathBuf::from(path),
        sample_rate,
        bits,
        float,
        length,
        time_reference: None,
    }
}

pub fn clip(
    name: &str,
    timeline_start: u64,
    length: u64,
    source_offset: u64,
    source: usize,
) -> AafClip {
    AafClip {
        name: name.into(),
        timeline_start,
        length,
        source_offset,
        source,
    }
}

/// A session shaped like a live recording: `tracks` tracks, `takes` takes,
/// every take one file per track, with gaps between takes.
pub fn live_session(tracks: usize, takes: usize, sample_rate: u32) -> AafComposition {
    let mut comp = composition("Live Session", sample_rate);
    let sr = u64::from(sample_rate);
    for t in 0..tracks {
        let mut track = AafTrack {
            name: format!("Ch {:02}", t + 1),
            clips: vec![],
        };
        let mut start = 0u64;
        for k in 0..takes {
            // every take a little longer, every track a sample longer than the one before
            let length = sr * (30 + (k as u64 % 13) * 7) + t as u64;
            let idx = comp.sources.len();
            let name = format!("Ch{:02}_T{:02}", t + 1, k + 1);
            let mut src = source(
                &name,
                &format!("/Volumes/Rec/Live Session/Audio/{name}.wav"),
                sample_rate,
                24,
                false,
                length,
            );
            src.time_reference = Some(sr * 3600 * 20 + start);
            comp.sources.push(src);
            track.clips.push(clip("", start, length, 0, idx));
            start += sr * 200 + 1000; // gap until the next take
        }
        comp.tracks.push(track);
    }
    comp
}

// ---------------------------------------------------------------------------
// pyaaf2 bridge
// ---------------------------------------------------------------------------

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("readback.py")
}

fn python_exe() -> String {
    std::env::var("OLDAW_PYTHON").unwrap_or_else(|_| "python3".to_string())
}

/// `Some(version)` when python3 and aaf2 are usable. When they are not, prints
/// a SKIP notice (or panics if `OLDAW_REQUIRE_AAF2=1`).
pub fn aaf2_available() -> bool {
    static PROBE: OnceLock<Result<String, String>> = OnceLock::new();
    let probe = PROBE.get_or_init(|| {
        match Command::new(python_exe())
            .arg(script())
            .arg("--probe")
            .output()
        {
            Ok(out) if out.status.success() => {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            }
            Ok(out) => Err(format!(
                "python3 could not import aaf2: {} {}",
                String::from_utf8_lossy(&out.stdout).trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(e) => Err(format!("could not run {}: {e}", python_exe())),
        }
    });
    match probe {
        Ok(_) => true,
        Err(why) => {
            if std::env::var("OLDAW_REQUIRE_AAF2").as_deref() == Ok("1") {
                panic!("OLDAW_REQUIRE_AAF2=1 but the pyaaf2 oracle is unavailable: {why}");
            }
            eprintln!(
                "SKIP: pyaaf2 read-back test not run ({why}). Install with `pip install pyaaf2==1.7.1`; \
                 set OLDAW_REQUIRE_AAF2=1 to turn this into a failure."
            );
            false
        }
    }
}

pub fn run_script(args: &[&std::ffi::OsStr]) -> Value {
    let out = Command::new(python_exe())
        .arg(script())
        .args(args)
        .output()
        .expect("run python3");
    assert!(
        out.status.success(),
        "readback.py {:?} failed:\n{}\n{}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("readback.py printed JSON")
}

pub fn readback(path: &Path) -> Value {
    run_script(&[path.as_os_str()])
}

pub fn expected_marker_text(m: &AafMarker) -> String {
    match (m.name.is_empty(), m.comment.is_empty()) {
        (_, true) => m.name.clone(),
        (true, false) => m.comment.clone(),
        (false, false) => format!("{} - {}", m.name, m.comment),
    }
}

pub fn total_length(comp: &AafComposition) -> u64 {
    let clips = comp
        .tracks
        .iter()
        .flat_map(|t| t.clips.iter())
        .map(|c| c.timeline_start + c.length)
        .max()
        .unwrap_or(0);
    let markers = comp
        .markers
        .iter()
        .map(|m| m.position + 1)
        .max()
        .unwrap_or(0);
    clips.max(markers)
}

pub fn timecode_rate(comp: &AafComposition) -> (u64, u64) {
    if comp.timecode_drop {
        (u64::from(comp.timecode_fps) * 1000, 1001)
    } else {
        (u64::from(comp.timecode_fps), 1)
    }
}

pub fn timecode_length(comp: &AafComposition) -> u64 {
    let (n, d) = timecode_rate(comp);
    (total_length(comp) * n).div_ceil(u64::from(comp.sample_rate) * d)
}

/// Marker positions are stored in timecode frames, rounded to the nearest frame.
pub fn marker_frame(comp: &AafComposition, position: u64) -> u64 {
    let (n, d) = timecode_rate(comp);
    let den = u64::from(comp.sample_rate) * d;
    (position * n + den / 2) / den
}

/// Compare what pyaaf2 read with what was asked for. Every field of the
/// input model is checked.
pub fn assert_matches(comp: &AafComposition, j: &Value) {
    let sr = u64::from(comp.sample_rate);
    let total = total_length(comp);
    let u = |v: &Value| {
        v.as_u64()
            .unwrap_or_else(|| panic!("not an unsigned integer: {v}"))
    };
    let rate = |v: &Value| (u(&v[0]), u(&v[1]));

    assert_eq!(j["toplevel_count"], 1);
    assert_eq!(j["composition"]["name"], comp.name.as_str());
    assert_eq!(j["composition"]["class"], "CompositionMob");
    assert_eq!(j["composition"]["usage"], "Usage_TopLevel");
    // pyaaf2 maps the hundredths byte to microseconds; only compare to the second
    let created = j["composition"]["created"].as_str().unwrap();
    assert!(created.starts_with("2026-11-28T20:15:42"), "{created}");
    assert!(
        j["header"]["last_modified"]
            .as_str()
            .unwrap()
            .starts_with("2026-11-28T20:15:42")
    );
    assert!(
        j["identification"]["date"]
            .as_str()
            .unwrap()
            .starts_with("2026-11-28T20:15:42")
    );
    assert_eq!(j["header"]["version"], serde_json::json!([1, 1]));
    assert_eq!(j["header"]["byte_order"], 0x4949);
    assert_eq!(
        j["header"]["operational_pattern"],
        "0d011201-0100-0000-060e-2b3404010105"
    );
    assert_eq!(
        j["identification"]["product"],
        comp.application.product.as_str()
    );
    assert_eq!(
        j["identification"]["company"],
        comp.application.company.as_str()
    );
    assert_eq!(
        j["identification"]["version"],
        comp.application.version.as_str()
    );
    assert_eq!(
        j["identification"]["platform"],
        comp.application.platform.as_str()
    );
    if comp.application.version == "0.1.0-test" {
        assert_eq!(
            j["identification"]["product_version"],
            serde_json::json!({"major": 0, "minor": 1, "tertiary": 0, "patchLevel": 0, "type": "VersionReleased"})
        );
    }
    assert_eq!(
        j["identification"]["product_id"],
        "5f0c1f6e-0d1a-4c57-9b1e-4f4c44415721"
    );
    assert_eq!(j["sector_size"], 4096);
    assert_eq!(j["metadict"], serde_json::json!([118, 188]));

    // timecode
    let tc = &j["timecode"];
    assert_eq!(u(&tc["start"]), comp.start_timecode_frames);
    assert_eq!(u(&tc["fps"]), u64::from(comp.timecode_fps));
    assert_eq!(tc["drop"], comp.timecode_drop);
    assert_eq!(rate(&tc["edit_rate"]), timecode_rate(comp));
    assert_eq!(u(&tc["length"]), timecode_length(comp));
    assert_eq!(tc["slot_class"], "TimelineMobSlot");
    assert_eq!(tc["datadef"], "DataDef_Timecode");
    assert_eq!(u(&tc["slot_id"]), 1);

    // slot ids are unique and ascending
    let slot_ids: Vec<u64> = j["composition"]["slot_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(u)
        .collect();
    let expect_ids: Vec<u64> =
        (1..=(1 + comp.tracks.len() + usize::from(!comp.markers.is_empty())) as u64).collect();
    assert_eq!(slot_ids, expect_ids);

    // tracks
    let tracks = j["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), comp.tracks.len(), "track count");
    let mut used_time_refs = false;
    for (ti, (jt, t)) in tracks.iter().zip(&comp.tracks).enumerate() {
        assert_eq!(jt["name"], t.name.as_str(), "track {ti} name");
        assert_eq!(u(&jt["slot_id"]), ti as u64 + 2);
        assert_eq!(u(&jt["physical_track"]), ti as u64 + 1);
        assert_eq!(jt["slot_class"], "TimelineMobSlot");
        assert_eq!(rate(&jt["edit_rate"]), (sr, 1));
        assert_eq!(u(&jt["origin"]), 0);
        assert_eq!(jt["segment"], "Sequence");
        assert_eq!(jt["datadef"], "DataDef_Sound");
        assert_eq!(u(&jt["length"]), total, "track {ti} sequence length");
        assert_eq!(
            u(&jt["components_total"]),
            total,
            "track {ti} component lengths"
        );
        assert!(
            jt.get("unexpected").is_none(),
            "unexpected components: {}",
            jt["unexpected"]
        );
        assert!(
            !jt["component_classes"].as_array().unwrap().is_empty(),
            "empty sequence"
        );
        let clips = jt["clips"].as_array().unwrap();
        assert_eq!(clips.len(), t.clips.len(), "track {ti} clip count");
        for (ci, (jc, c)) in clips.iter().zip(&t.clips).enumerate() {
            let s = &comp.sources[c.source];
            let ctx = format!("track {ti} clip {ci}");
            assert_eq!(u(&jc["timeline_start"]), c.timeline_start, "{ctx} start");
            assert_eq!(u(&jc["length"]), c.length, "{ctx} length");
            assert_eq!(u(&jc["source_offset"]), c.source_offset, "{ctx} offset");
            assert_eq!(jc["datadef"], "DataDef_Sound");
            let clip_name = if c.name.is_empty() { &s.name } else { &c.name };
            assert_eq!(jc["master_name"], clip_name.as_str(), "{ctx} name");
            assert_eq!(jc["master_class"], "MasterMob");
            assert_eq!(u(&jc["master_slot_ref"]), u(&jc["master_slot_id"]));
            assert_eq!(rate(&jc["master_edit_rate"]), (sr, 1));
            assert_eq!(jc["master_clip_class"], "SourceClip");
            assert_eq!(u(&jc["master_clip_length"]), s.length);
            assert_eq!(u(&jc["master_clip_start"]), 0);
            assert_eq!(jc["source_name"], s.name.as_str(), "{ctx} source name");
            assert_eq!(jc["source_class"], "SourceMob");
            assert_eq!(jc["descriptor"], "WAVEDescriptor");
            assert_eq!(jc["container"], "ContainerDef_AAF");
            assert_eq!(
                rate(&jc["descriptor_sample_rate"]),
                (u64::from(s.sample_rate), 1)
            );
            assert_eq!(rate(&jc["source_edit_rate"]), (u64::from(s.sample_rate), 1));
            assert_eq!(u(&jc["source_length"]), s.length, "{ctx} source length");
            assert_eq!(u(&jc["source_clip_length"]), s.length);
            assert_eq!(u(&jc["locator_count"]), 1);
            assert_eq!(jc["locator_class"], "NetworkLocator");
            assert_eq!(jc["url_scheme"], "file");
            assert_eq!(jc["url_host"], "");
            assert_eq!(
                jc["path"],
                s.path.to_str().unwrap(),
                "{ctx} path decoded from URL"
            );
            assert!(
                jc["url"].as_str().unwrap().is_ascii(),
                "URL must be plain ASCII"
            );
            // the WAV header in the descriptor
            assert_eq!(u(&jc["summary_len"]), 44);
            assert_eq!(u(&jc["sample_rate"]), u64::from(s.sample_rate));
            assert_eq!(u(&jc["bits"]), u64::from(s.bits));
            assert_eq!(u(&jc["channels"]), 1);
            assert_eq!(u(&jc["format_tag"]), if s.float { 3 } else { 1 });
            assert_eq!(u(&jc["block_align"]), u64::from(s.bits / 8));
            assert_eq!(u(&jc["data_size"]), s.length * u64::from(s.bits / 8));
            match s.time_reference {
                None => {
                    assert!(jc["time_reference"].is_null());
                    assert_eq!(jc["chain_end_is_null"], true);
                }
                Some(t) => {
                    used_time_refs = true;
                    assert_eq!(u(&jc["time_reference"]), t, "{ctx} time reference");
                    assert_eq!(jc["tape_class"], "SourceMob");
                    assert_eq!(jc["tape_descriptor"], "TapeDescriptor");
                    assert_eq!(rate(&jc["tape_slot_edit_rate"]), (sr, 1));
                    assert!(u(&jc["tape_slot_length"]) >= t + s.length);
                    let ttc = &jc["tape_timecode"][0];
                    assert_eq!(u(&ttc["start"]), 0);
                    assert_eq!(u(&ttc["fps"]), u64::from(comp.timecode_fps));
                    assert_eq!(ttc["drop"], comp.timecode_drop);
                }
            }
        }
    }

    // markers, sorted by position (stable)
    let mut expected: Vec<&AafMarker> = comp.markers.iter().collect();
    expected.sort_by_key(|m| m.position);
    let markers = j["markers"].as_array().unwrap();
    assert_eq!(markers.len(), expected.len(), "marker count");
    for (jm, m) in markers.iter().zip(expected) {
        assert_eq!(jm["class"], "DescriptiveMarker");
        assert_eq!(u(&jm["position"]), marker_frame(comp, m.position));
        assert_eq!(jm["name"], m.name.as_str());
        assert_eq!(jm["comment"], expected_marker_text(m).as_str());
        assert_eq!(rate(&jm["edit_rate"]), timecode_rate(comp));
        assert!(jm["length"].is_null(), "point markers carry no Length");
        assert_eq!(jm["color"], serde_json::json!([41471, 12134, 6564]));
        assert_eq!(jm["datadef"], "DataDef_DescriptiveMetadata");
        assert_eq!(u(&jm["slot_id"]), comp.tracks.len() as u64 + 2);
    }

    // mob inventory
    let mut extra: BTreeMap<(usize, &str), ()> = BTreeMap::new();
    for c in comp.tracks.iter().flat_map(|t| t.clips.iter()) {
        if !c.name.is_empty() && c.name != comp.sources[c.source].name {
            extra.insert((c.source, c.name.as_str()), ());
        }
    }
    let any_ref = comp.sources.iter().any(|s| s.time_reference.is_some());
    let count = |k: &str| j["mob_counts"].get(k).map_or(0, u);
    assert_eq!(count("CompositionMob"), 1);
    assert_eq!(
        count("MasterMob"),
        (comp.sources.len() + extra.len()) as u64
    );
    assert_eq!(
        count("SourceMob"),
        comp.sources.len() as u64 + u64::from(any_ref)
    );
    let _ = used_time_refs;
}

/// Write `comp` to a temp dir, read it back with pyaaf2 and compare.
/// Returns `false` (after printing a SKIP notice) when pyaaf2 is unavailable.
pub fn roundtrip(comp: &AafComposition) -> bool {
    // The writer must succeed regardless of the oracle.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.aaf");
    write_aaf(comp, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        bytes,
        aaf_to_vec(comp).unwrap(),
        "write_aaf and aaf_to_vec agree (seeded)"
    );
    libaaf_style_walk(&bytes);
    if !aaf2_available() {
        return false;
    }
    let j = readback(&path);
    assert_matches(comp, &j);
    true
}

// ---------------------------------------------------------------------------
// Independent compound-file reader with LibAAF's lookup rules
// ---------------------------------------------------------------------------

pub struct DirEnt {
    pub name: String,
    pub kind: u8,
    pub color: u8,
    pub left: u32,
    pub right: u32,
    pub child: u32,
    pub clsid: [u8; 16],
    pub start: u32,
    pub size: u64,
}

pub struct Cfb {
    pub data: Vec<u8>,
    pub sector_size: usize,
    pub major: u16,
    pub header_clsid: [u8; 16],
    pub num_fat: u32,
    pub num_difat: u32,
    pub num_dir: u32,
    pub fat: Vec<u32>,
    pub minifat: Vec<u32>,
    pub dir: Vec<DirEnt>,
    pub ministream: Vec<u8>,
}

fn rd16(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([d[o], d[o + 1]])
}
fn rd32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}
fn rd64(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const NOSTREAM: u32 = 0xFFFF_FFFF;

impl Cfb {
    pub fn parse(data: &[u8]) -> Cfb {
        assert_eq!(
            &data[..8],
            &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]
        );
        let major = rd16(data, 26);
        assert_eq!(rd16(data, 24), 0x3E, "minor version");
        assert_eq!(rd16(data, 28), 0xFFFE, "byte order");
        let shift = rd16(data, 30);
        assert_eq!(rd16(data, 32), 6, "mini sector shift");
        assert_eq!(&data[34..40], &[0; 6], "reserved");
        let ss = 1usize << shift;
        assert_eq!(data.len() % ss, 0, "file is a whole number of sectors");
        let num_dir = rd32(data, 40);
        let num_fat = rd32(data, 44);
        let dir_start = rd32(data, 48);
        assert_eq!(rd32(data, 52), 0, "transaction signature");
        assert_eq!(rd32(data, 56), 4096, "mini stream cutoff");
        let minifat_start = rd32(data, 60);
        let num_minifat = rd32(data, 64);
        let difat_start = rd32(data, 68);
        let num_difat = rd32(data, 72);
        let sector = |id: u32| -> &[u8] {
            let o = (id as usize + 1) * ss;
            &data[o..o + ss]
        };
        // DIFAT
        let mut fat_sectors: Vec<u32> = (0..109).map(|i| rd32(data, 76 + 4 * i)).collect();
        let mut next = difat_start;
        let mut seen = 0;
        while next != ENDOFCHAIN {
            let s = sector(next);
            for i in 0..ss / 4 - 1 {
                fat_sectors.push(rd32(s, 4 * i));
            }
            next = rd32(s, ss - 4);
            seen += 1;
        }
        assert_eq!(seen, num_difat, "DIFAT sector count");
        let used: Vec<u32> = fat_sectors
            .iter()
            .copied()
            .take_while(|&s| s != NOSTREAM)
            .collect();
        assert!(
            fat_sectors[used.len()..].iter().all(|&s| s == NOSTREAM),
            "DIFAT entries contiguous"
        );
        assert_eq!(used.len() as u32, num_fat, "FAT sector count");
        let mut fat = Vec::with_capacity(used.len() * ss / 4);
        for &fs in &used {
            let s = sector(fs);
            fat.extend((0..ss / 4).map(|i| rd32(s, 4 * i)));
        }
        assert!(fat.len() + 1 >= data.len() / ss, "FAT covers the file");
        for &fs in &used {
            assert_eq!(fat[fs as usize], 0xFFFF_FFFD, "FAT sector marked FATSECT");
        }
        let chain = |start: u32| -> Vec<u32> {
            let mut v = vec![];
            let mut s = start;
            while s != ENDOFCHAIN {
                assert!((s as usize) < fat.len(), "sector id in range");
                v.push(s);
                assert!(v.len() <= fat.len(), "FAT loop");
                let n = fat[s as usize];
                assert_ne!(n, 0, "LibAAF rejects a zero link in a chain");
                s = n;
            }
            v
        };
        let read_chain = |start: u32| -> Vec<u8> {
            let mut out = vec![];
            for s in chain(start) {
                out.extend_from_slice(sector(s));
            }
            out
        };
        // directory
        let dir_bytes = read_chain(dir_start);
        if major == 4 {
            assert_eq!(
                num_dir as usize,
                dir_bytes.len() / ss,
                "v4 header carries the directory sector count"
            );
        } else {
            assert_eq!(
                num_dir, 0,
                "v3 header must not carry a directory sector count"
            );
        }
        let mut dir = vec![];
        for e in dir_bytes.chunks_exact(128) {
            let nlen = rd16(e, 64) as usize;
            let name = if nlen >= 2 {
                let units: Vec<u16> = (0..nlen / 2 - 1).map(|i| rd16(e, 2 * i)).collect();
                String::from_utf16(&units).unwrap()
            } else {
                String::new()
            };
            dir.push(DirEnt {
                name,
                kind: e[66],
                color: e[67],
                left: rd32(e, 68),
                right: rd32(e, 72),
                child: rd32(e, 76),
                clsid: e[80..96].try_into().unwrap(),
                start: rd32(e, 116),
                size: rd64(e, 120),
            });
        }
        assert_eq!(dir[0].kind, 5);
        assert_eq!(dir[0].name, "Root Entry");
        let minifat_bytes = if num_minifat > 0 {
            read_chain(minifat_start)
        } else {
            vec![]
        };
        assert_eq!(minifat_bytes.len(), num_minifat as usize * ss);
        let minifat: Vec<u32> = minifat_bytes.chunks_exact(4).map(|c| rd32(c, 0)).collect();
        let mut ministream = if dir[0].size > 0 {
            read_chain(dir[0].start)
        } else {
            vec![]
        };
        assert!(ministream.len() as u64 >= dir[0].size);
        ministream.truncate(dir[0].size as usize);
        Cfb {
            data: data.to_vec(),
            sector_size: ss,
            major,
            header_clsid: data[8..24].try_into().unwrap(),
            num_fat,
            num_difat,
            num_dir,
            fat,
            minifat,
            dir,
            ministream,
        }
    }

    pub fn stream(&self, sid: usize) -> Vec<u8> {
        let e = &self.dir[sid];
        assert_eq!(e.kind, 2, "{} is a stream", e.name);
        let mut out = Vec::with_capacity(e.size as usize);
        if e.size == 0 {
            return out;
        }
        if e.size < 4096 {
            let mut s = e.start;
            while s != ENDOFCHAIN {
                let o = s as usize * 64;
                out.extend_from_slice(&self.ministream[o..o + 64]);
                s = self.minifat[s as usize];
            }
        } else {
            let mut s = e.start;
            while s != ENDOFCHAIN {
                let o = (s as usize + 1) * self.sector_size;
                out.extend_from_slice(&self.data[o..o + self.sector_size]);
                s = self.fat[s as usize];
            }
        }
        assert!(out.len() as u64 >= e.size);
        out.truncate(e.size as usize);
        out
    }

    /// `cfb_getChildNode()` of LibAAF: binary search by name length, then by
    /// a *case-sensitive* string comparison.
    pub fn child(&self, parent: usize, name: &str) -> Option<usize> {
        let mut id = self.dir[parent].child;
        let want_len = (name.len() + 1) * 2;
        loop {
            if id == NOSTREAM {
                return None;
            }
            let e = &self.dir[id as usize];
            let have_len = (e.name.encode_utf16().count() + 1) * 2;
            let ord = if have_len == want_len {
                name.cmp(e.name.as_str())
            } else {
                want_len.cmp(&have_len)
            };
            match ord {
                std::cmp::Ordering::Equal => return Some(id as usize),
                std::cmp::Ordering::Greater => id = e.right,
                std::cmp::Ordering::Less => id = e.left,
            }
        }
    }

    /// All children of a storage (in-order walk).
    pub fn children(&self, parent: usize) -> Vec<usize> {
        let mut out = vec![];
        let mut stack = vec![];
        let mut cur = self.dir[parent].child;
        while cur != NOSTREAM || !stack.is_empty() {
            while cur != NOSTREAM {
                stack.push(cur);
                cur = self.dir[cur as usize].left;
            }
            let n = stack.pop().unwrap();
            out.push(n as usize);
            cur = self.dir[n as usize].right;
        }
        out
    }

    /// Parse an object's `properties` stream: (pid, stored form, value).
    pub fn properties(&self, storage: usize) -> Vec<(u16, u16, Vec<u8>)> {
        let p = self
            .child(storage, "properties")
            .unwrap_or_else(|| panic!("no properties stream in {}", self.dir[storage].name));
        let s = self.stream(p);
        assert_eq!(s[0], 0x4C);
        assert_eq!(s[1], 0x20);
        let n = rd16(&s, 2) as usize;
        let mut off = 4 + 6 * n;
        let mut out = vec![];
        for i in 0..n {
            let pid = rd16(&s, 4 + 6 * i);
            let sf = rd16(&s, 6 + 6 * i);
            let len = rd16(&s, 8 + 6 * i) as usize;
            out.push((pid, sf, s[off..off + len].to_vec()));
            off += len;
        }
        assert_eq!(
            off,
            s.len(),
            "properties stream length matches its index (LibAAF warns otherwise)"
        );
        out
    }
}

fn utf16z_to_string(v: &[u8]) -> String {
    let units: Vec<u16> = v
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(units.last(), Some(&0), "string is NUL terminated");
    String::from_utf16(&units[..units.len() - 1]).unwrap()
}

/// Result of [`libaaf_style_walk`].
pub struct Walk {
    pub cfb: Cfb,
    /// Number of objects per class id (CLSID bytes).
    pub objects: BTreeMap<[u8; 16], usize>,
    pub object_count: usize,
    /// Storage ids of the mobs.
    pub mobs: Vec<usize>,
}

/// Traverse the whole object tree the way LibAAF's `retrieveObjectTree()`
/// does: every strong reference is resolved by *name lookup* through the
/// directory tree with LibAAF's comparison, index streams are read, and every
/// object needs a `properties` stream. Panics on anything LibAAF would fail on.
pub fn libaaf_style_walk(bytes: &[u8]) -> Walk {
    let cfb = Cfb::parse(bytes);
    let mut objects = BTreeMap::new();
    let mut count = 0usize;
    let mut reached = vec![false; cfb.dir.len()];
    reached[0] = true;

    fn visit(
        cfb: &Cfb,
        sid: usize,
        objects: &mut BTreeMap<[u8; 16], usize>,
        count: &mut usize,
        reached: &mut [bool],
    ) {
        assert!(matches!(cfb.dir[sid].kind, 1 | 5), "object is a storage");
        reached[sid] = true;
        *objects.entry(cfb.dir[sid].clsid).or_default() += 1;
        *count += 1;
        reached[cfb.child(sid, "properties").unwrap()] = true;
        for (pid, sf, value) in cfb.properties(sid) {
            match sf {
                0x22 => {
                    let name = utf16z_to_string(&value);
                    let c = cfb
                        .child(sid, &name)
                        .unwrap_or_else(|| panic!("strong ref {name} (pid {pid:#x}) not found"));
                    visit(cfb, c, objects, count, reached);
                }
                0x32 | 0x3A => {
                    let base = utf16z_to_string(&value);
                    let idx = cfb
                        .child(sid, &format!("{base} index"))
                        .unwrap_or_else(|| panic!("index stream of {base} not found"));
                    reached[idx] = true;
                    let s = cfb.stream(idx);
                    assert!(!s.is_empty(), "LibAAF cannot read an empty index stream");
                    let n = rd32(&s, 0) as usize;
                    let (mut off, entry) = if sf == 0x32 {
                        (12, 4)
                    } else {
                        let key_size = s[14] as usize;
                        (15, 8 + key_size)
                    };
                    assert_eq!(s.len(), off + n * entry, "index stream size of {base}");
                    for _ in 0..n {
                        let key = rd32(&s, off);
                        off += entry;
                        let name = format!("{base}{{{key:x}}}");
                        let c = cfb
                            .child(sid, &name)
                            .unwrap_or_else(|| panic!("element {name} not found"));
                        visit(cfb, c, objects, count, reached);
                    }
                }
                0x12 | 0x1A => {
                    let base = utf16z_to_string(&value);
                    let idx = cfb
                        .child(sid, &format!("{base} index"))
                        .unwrap_or_else(|| panic!("weak index {base} not found"));
                    reached[idx] = true;
                }
                0x42 => {
                    let name = utf16z_to_string(&value[1..]);
                    reached[cfb.child(sid, &name).unwrap()] = true;
                }
                0x82 | 0x02 => {}
                other => panic!("unexpected stored form {other:#x}"),
            }
        }
    }
    visit(&cfb, 0, &mut objects, &mut count, &mut reached);
    let refprops = cfb
        .child(0, "referenced properties")
        .expect("referenced properties stream");
    reached[refprops] = true;
    for (sid, e) in cfb.dir.iter().enumerate() {
        if e.kind != 0 {
            assert!(
                reached[sid],
                "directory entry {sid} ({}) is not reachable through the object tree",
                e.name
            );
        }
    }

    // Root -> Header -> Content -> Mobs
    let header = cfb.child(0, "Header-2").unwrap();
    let content = cfb.child(header, "Content-3b03").unwrap();
    let mobs: Vec<usize> = cfb
        .children(content)
        .into_iter()
        .filter(|&c| cfb.dir[c].name.starts_with("Mobs-1901{"))
        .collect();
    Walk {
        cfb,
        objects,
        object_count: count,
        mobs,
    }
}
