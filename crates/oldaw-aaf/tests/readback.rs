//! Round trips through pyaaf2: every file written here is read back with an
//! independent implementation (`tests/readback.py`) and compared field by
//! field with the input.
//!
//! Without python3 + aaf2 these tests print a SKIP notice and pass (the
//! pure-Rust checks inside `roundtrip` still run); with
//! `OLDAW_REQUIRE_AAF2=1` a missing oracle is a failure.

mod common;

use std::ffi::OsStr;

use common::*;
use oldaw_aaf::*;
use serde_json::{Value, json};

#[test]
fn one_track_one_clip() {
    let mut comp = composition("One Clip", 48_000);
    comp.sources.push(source(
        "Vox_T01",
        "/Volumes/Rec/Show/Vox_T01.wav",
        48_000,
        24,
        false,
        1_440_000,
    ));
    comp.tracks.push(AafTrack {
        name: "Vox".into(),
        clips: vec![clip("", 0, 1_440_000, 0, 0)],
    });
    roundtrip(&comp);
}

#[test]
fn many_tracks_with_gaps_and_several_clips() {
    let sr = 48_000u32;
    let mut comp = composition("Gaps & Clips", sr);
    comp.start_timecode_frames = 25 * (3600 * 9 + 60 * 59 + 59) + 24; // 09:59:59:24
    for i in 0..6 {
        let mut s = source(
            &format!("Src{i}"),
            &format!("/Volumes/Rec/Show/Audio Files/Src{i}.wav"),
            sr,
            24,
            false,
            500_000 + i as u64 * 1_000,
        );
        if i % 2 == 0 {
            s.time_reference = Some(u64::from(sr) * 3600 * 10 + i as u64 * 12_345);
        }
        comp.sources.push(s);
    }
    comp.tracks = vec![
        AafTrack {
            name: "Kick".into(),
            // starts late, adjacent clips, same source twice, a renamed clip
            clips: vec![
                clip("", 4_801, 100_000, 0, 0),
                clip("", 104_801, 50_000, 100_000, 0),
                clip("Kick fix", 200_000, 1, 499_999, 0),
                clip("Kick fix", 300_000, 77_777, 123, 0),
                clip("", 1_000_000, 501_000, 0, 1),
            ],
        },
        AafTrack {
            name: "Snare".into(),
            clips: vec![
                clip("", 0, 502_000, 0, 2),
                clip("Snare alt", 502_000, 503_000, 0, 3),
            ],
        },
        AafTrack {
            name: "Hat".into(),
            clips: vec![clip("", 2_000_000, 10, 5, 4)],
        },
        AafTrack {
            name: String::new(), // unnamed track
            clips: vec![clip("Src5", 7, 505_000, 0, 5)],
        },
    ];
    comp.markers.push(AafMarker {
        position: 3_000_000, // beyond the last clip: extends the timeline
        name: "End".into(),
        comment: "after the last clip".into(),
    });
    if roundtrip(&comp) {
        // positions are exact: spot-check the raw JSON as well
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gaps.aaf");
        write_aaf(&comp, &path).unwrap();
        let j = readback(&path);
        assert_eq!(
            j["tracks"][0]["component_classes"],
            json!([
                "Filler",
                "SourceClip",
                "SourceClip",
                "Filler",
                "SourceClip",
                "Filler",
                "SourceClip",
                "Filler",
                "SourceClip",
                "Filler"
            ])
        );
        assert_eq!(
            j["tracks"][1]["component_classes"],
            json!(["SourceClip", "SourceClip", "Filler"])
        );
        assert_eq!(j["tracks"][0]["length"], 3_000_001);
        assert_eq!(j["timecode"]["length"], 1563); // ceil(3_000_001 / 1920)
    }
}

#[test]
fn sixty_four_tracks_three_takes() {
    let comp = live_session(64, 3, 48_000);
    assert_eq!(comp.sources.len(), 192);
    roundtrip(&comp);
}

#[test]
fn non_ascii_names() {
    let mut comp = composition("Tournée d'été — 夏のツアー 🎤", 48_000);
    comp.sources.push(source(
        "Größe_Übung_01",
        "/Volumes/Aufnahmen/Tournée d'été/Größe Übung 01.wav",
        48_000,
        24,
        false,
        96_000,
    ));
    comp.sources.push(source(
        "ボーカル_01",
        "/Volumes/録音/夏のツアー/ボーカル 01.wav",
        48_000,
        24,
        false,
        96_000,
    ));
    comp.sources.push(source(
        "🎸 Gtr",
        "/tmp/emoji 🎸/gtr#1 100%?.wav",
        48_000,
        24,
        false,
        96_000,
    ));
    comp.tracks.push(AafTrack {
        name: "Größe Übung".into(),
        clips: vec![clip("", 0, 96_000, 0, 0)],
    });
    comp.tracks.push(AafTrack {
        name: "ボーカル".into(),
        clips: vec![clip("Señor Ñandú 𝄞", 1, 95_000, 1_000, 1)],
    });
    comp.tracks.push(AafTrack {
        name: "🎸".into(),
        clips: vec![clip("", 10, 96_000, 0, 2)],
    });
    comp.markers.push(AafMarker {
        position: 48_000,
        name: "Début — 開始".into(),
        comment: "naïve café ☕".into(),
    });
    comp.application.company = "Compañía Ünïcode".into();
    if roundtrip(&comp) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ünï cödé 夏.aaf");
        write_aaf(&comp, &path).unwrap();
        let j = readback(&path);
        assert_eq!(
            j["tracks"][0]["clips"][0]["url"],
            "file:///Volumes/Aufnahmen/Tourn%C3%A9e%20d%27%C3%A9t%C3%A9/Gr%C3%B6%C3%9Fe%20%C3%9Cbung%2001.wav"
        );
        assert_eq!(
            j["tracks"][2]["clips"][0]["url"],
            "file:///tmp/emoji%20%F0%9F%8E%B8/gtr%231%20100%25%3F.wav"
        );
        assert_eq!(
            j["tracks"][2]["clips"][0]["path"],
            "/tmp/emoji 🎸/gtr#1 100%?.wav"
        );
    }
}

#[test]
fn long_paths_with_spaces() {
    let mut comp = composition("Long Paths", 48_000);
    let mut dir = String::from("/Volumes/My Passport for Mac");
    for i in 0..40 {
        dir.push_str(&format!("/level {i:02} with spaces and (parens) & more"));
    }
    assert!(dir.len() > 1500);
    for i in 0..3 {
        let name = format!("A very long take name with spaces {i} {}", "x".repeat(150));
        comp.sources.push(source(
            &name,
            &format!("{dir}/{name}.wav"),
            48_000,
            24,
            false,
            48_000,
        ));
        comp.tracks.push(AafTrack {
            name: format!("Track with a long name {}", "y".repeat(200)),
            clips: vec![clip("", 100 * i as u64, 48_000, 0, i)],
        });
    }
    roundtrip(&comp);
}

#[test]
fn sample_rates_and_sample_formats() {
    for sr in [44_100u32, 48_000, 96_000] {
        for (bits, float) in [(16u16, false), (24, false), (32, true)] {
            let mut comp = composition(&format!("{sr} Hz {bits} bit"), sr);
            let len = u64::from(sr) * 10 + 1;
            comp.sources
                .push(source("Take", "/rec/Take.wav", sr, bits, float, len));
            comp.sources
                .push(source("Take2", "/rec/Take2.wav", sr, bits, float, len));
            comp.sources[1].time_reference = Some(u64::from(sr) * 86_399);
            comp.tracks.push(AafTrack {
                name: "A".into(),
                clips: vec![
                    clip("", u64::from(sr), len, 0, 0),
                    clip("", u64::from(sr) * 20, len - 7, 7, 1),
                ],
            });
            comp.markers.push(AafMarker {
                position: u64::from(sr) / 2,
                name: "M".into(),
                comment: String::new(),
            });
            roundtrip(&comp);
        }
    }
    // other accepted formats
    let mut comp = composition("formats", 48_000);
    for (i, (bits, float)) in [(8u16, false), (32, false), (64, true)]
        .into_iter()
        .enumerate()
    {
        comp.sources.push(source(
            &format!("f{i}"),
            &format!("/rec/f{i}.wav"),
            48_000,
            bits,
            float,
            1_000,
        ));
        comp.tracks.push(AafTrack {
            name: format!("t{i}"),
            clips: vec![clip("", 0, 1_000, 0, i)],
        });
    }
    roundtrip(&comp);
}

#[test]
fn timecode_variants() {
    for (fps, drop, start) in [
        (24u16, false, 0u64),
        (25, false, 25 * 3600),
        (30, false, 30 * 3600 * 23),
        (30, true, 107_892), // 01:00:00;00 drop-frame
        (60, true, 215_784),
        (50, false, 50 * 60),
    ] {
        let mut comp = composition("TC", 48_000);
        comp.timecode_fps = fps;
        comp.timecode_drop = drop;
        comp.start_timecode_frames = start;
        comp.sources
            .push(source("Take", "/rec/Take.wav", 48_000, 24, false, 480_001));
        comp.sources[0].time_reference = Some(48_000 * 60);
        comp.tracks.push(AafTrack {
            name: "A".into(),
            clips: vec![clip("", 0, 480_001, 0, 0)],
        });
        // markers are stored in timecode frames: exercise the NTSC conversions
        for position in [0u64, 1, 799, 800, 801, 1_601, 240_000, 480_000] {
            comp.markers.push(AafMarker {
                position,
                name: format!("M{position}"),
                comment: String::new(),
            });
        }
        roundtrip(&comp);
    }
}

#[test]
fn markers() {
    let mut comp = composition("Markers", 48_000);
    comp.sources.push(source(
        "Take",
        "/rec/Take.wav",
        48_000,
        24,
        false,
        4_800_000,
    ));
    comp.tracks.push(AafTrack {
        name: "A".into(),
        clips: vec![clip("", 0, 4_800_000, 0, 0)],
    });
    // unsorted on purpose, two at the same position, empty name / empty comment
    let m = |position: u64, name: &str, comment: &str| AafMarker {
        position,
        name: name.into(),
        comment: comment.into(),
    };
    comp.markers = vec![
        m(960_000, "Song 2", "louder"),
        m(0, "Intro", ""),
        m(480_000, "Song 1", ""),
        m(960_000, "Song 2b", ""),
        m(4_799_999, "", "only a comment"),
        m(2_000_000, "", ""),
    ];
    if roundtrip(&comp) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("markers.aaf");
        write_aaf(&comp, &path).unwrap();
        let j = readback(&path);
        let names: Vec<&str> = j["markers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Intro", "Song 1", "Song 2", "Song 2b", "", ""]);
        assert_eq!(j["markers"][2]["comment"], "Song 2 - louder");
        assert_eq!(j["markers"][5]["comment"], "only a comment");
    }
}

#[test]
fn empty_track_and_zero_tracks() {
    let mut comp = composition("Empty Track", 48_000);
    comp.sources
        .push(source("Take", "/rec/Take.wav", 48_000, 24, false, 1_000));
    comp.tracks.push(AafTrack {
        name: "Used".into(),
        clips: vec![clip("", 500, 1_000, 0, 0)],
    });
    comp.tracks.push(AafTrack {
        name: "Empty".into(),
        clips: vec![],
    });
    roundtrip(&comp);

    // only empty tracks: zero-length timeline
    let mut comp = composition("Only Empty", 48_000);
    comp.tracks.push(AafTrack {
        name: "Empty".into(),
        clips: vec![],
    });
    roundtrip(&comp);

    // zero tracks, with and without unused sources and markers
    let mut comp = composition("Zero Tracks", 44_100);
    roundtrip(&comp);
    comp.sources
        .push(source("Unused", "/rec/Unused.wav", 44_100, 16, false, 0));
    comp.markers.push(AafMarker {
        position: 10,
        name: "Lonely".into(),
        comment: String::new(),
    });
    roundtrip(&comp);
}

/// pyaaf2 opens the file read/write, edits it and saves it; the result must
/// still describe the same session (plus the edit).
#[test]
fn aaf2_can_modify_and_resave() {
    if !aaf2_available() {
        return;
    }
    let mut comp = live_session(8, 2, 48_000);
    comp.markers.push(AafMarker {
        position: 1_000,
        name: "Song 1".into(),
        comment: "note".into(),
    });
    let dir = tempfile::tempdir().unwrap();
    let ours = dir.path().join("ours.aaf");
    let resaved = dir.path().join("resaved.aaf");
    write_aaf(&comp, &ours).unwrap();
    let j = run_script(&[
        OsStr::new("--resave"),
        ours.as_os_str(),
        resaved.as_os_str(),
    ]);

    assert_eq!(j["composition"]["name"], "Live Session (resaved)");
    assert_eq!(j["mob_counts"]["MasterMob"], comp.sources.len() as u64 + 1);
    let tracks = j["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), comp.tracks.len() + 1);
    assert_eq!(tracks.last().unwrap()["name"], "added by aaf2");

    // Undo the edit in the description and compare everything else with the input.
    let mut j2 = j.clone();
    j2["composition"]["name"] = json!(comp.name);
    j2["tracks"].as_array_mut().unwrap().pop();
    j2["composition"]["slot_ids"].as_array_mut().unwrap().pop();
    *j2["mob_counts"].get_mut("MasterMob").unwrap() = json!(comp.sources.len());
    // pyaaf2 appended its slot after the marker slot
    let ids: Vec<u64> = j["composition"]["slot_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap())
        .collect();
    assert_eq!(ids.len(), comp.tracks.len() + 3);
    assert_matches(&comp, &j2);

    // and the re-saved file is still a well-formed compound file by our own reader
    libaaf_style_walk(&std::fs::read(&resaved).unwrap());
}

fn spec_for_reference(comp: &AafComposition, ours: &Value) -> Value {
    // URLs are taken from our own file (already verified by the round-trip
    // tests) so that the reference differs only in how pyaaf2 structures it.
    let mut urls = vec![Value::Null; comp.sources.len()];
    for (jt, t) in ours["tracks"].as_array().unwrap().iter().zip(&comp.tracks) {
        for (jc, c) in jt["clips"].as_array().unwrap().iter().zip(&t.clips) {
            urls[c.source] = jc["url"].clone();
        }
    }
    let (rate_num, rate_den) = timecode_rate(comp);
    let marker_rate = format!("{rate_num}/{rate_den}");
    json!({
        "name": comp.name,
        "sample_rate": comp.sample_rate,
        "timecode_fps": comp.timecode_fps,
        "timecode_drop": comp.timecode_drop,
        "start_timecode_frames": comp.start_timecode_frames,
        "total_length": total_length(comp),
        "timecode_length": timecode_length(comp),
        "sources": comp.sources.iter().enumerate().map(|(i, s)| json!({
            "name": s.name, "url": urls[i], "bits": s.bits, "float": s.float, "length": s.length,
            "time_reference": s.time_reference,
        })).collect::<Vec<_>>(),
        "tracks": comp.tracks.iter().map(|t| json!({
            "name": t.name,
            "clips": t.clips.iter().map(|c| json!({
                "timeline_start": c.timeline_start, "length": c.length, "source_offset": c.source_offset,
                "source": c.source,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "marker_rate": marker_rate,
        "markers": comp.markers.iter().map(|m| json!({
            "position": m.position, "frame": marker_frame(comp, m.position), "name": m.name,
            "text": expected_marker_text(m),
        })).collect::<Vec<_>>(),
    })
}

/// Structural comparison with a file pyaaf2 writes for the same session:
/// same classes, same property set per class, same stored forms, same
/// weak-reference targets.
#[test]
fn structure_matches_an_aaf2_written_reference() {
    if !aaf2_available() {
        return;
    }
    let mut comp = live_session(4, 2, 48_000);
    comp.markers.push(AafMarker {
        position: 1_000,
        name: "Song 1".into(),
        comment: "note".into(),
    });
    let dir = tempfile::tempdir().unwrap();
    let ours = dir.path().join("ours.aaf");
    let reference = dir.path().join("reference.aaf");
    let spec_path = dir.path().join("spec.json");
    write_aaf(&comp, &ours).unwrap();
    let described = readback(&ours);
    std::fs::write(
        &spec_path,
        serde_json::to_vec(&spec_for_reference(&comp, &described)).unwrap(),
    )
    .unwrap();
    run_script(&[
        OsStr::new("--reference"),
        spec_path.as_os_str(),
        reference.as_os_str(),
    ]);

    // the reference describes the same session
    let ref_described = readback(&reference);
    for key in ["tracks", "markers", "timecode", "mob_counts"] {
        let (mut a, mut b) = (described[key].clone(), ref_described[key].clone());
        strip_volatile(&mut a);
        strip_volatile(&mut b);
        if key == "markers" {
            // pyaaf2 gives every component it creates a Length (0 for a marker);
            // we follow Media Composer / Resolve and write none on point markers.
            for m in b.as_array_mut().unwrap() {
                assert_eq!(m["length"], 0);
                m["length"] = Value::Null;
            }
        }
        assert_eq!(
            a, b,
            "session content differs from the aaf2 reference in {key}"
        );
    }

    let a = run_script(&[OsStr::new("--structure"), ours.as_os_str()]);
    let b = run_script(&[OsStr::new("--structure"), reference.as_os_str()]);
    assert_eq!(a["root"], b["root"], "root object properties");
    assert_eq!(
        a["root_children"], b["root_children"],
        "entries of the root storage"
    );
    assert_eq!(a["root_clsid"], b["root_clsid"]);
    assert_eq!(
        a["weakref_table"], b["weakref_table"],
        "referenced properties table"
    );

    let (ca, cb) = (
        a["classes"].as_object().unwrap(),
        b["classes"].as_object().unwrap(),
    );
    let mut differences: Vec<String> = Vec::new();
    for name in ca
        .keys()
        .chain(cb.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        match (ca.get(name), cb.get(name)) {
            (Some(x), Some(y)) => {
                assert_eq!(x["class_id"], y["class_id"], "class id of {name}");
                let (px, py) = (
                    x["props"].as_object().unwrap(),
                    y["props"].as_object().unwrap(),
                );
                for prop in px
                    .keys()
                    .chain(py.keys())
                    .collect::<std::collections::BTreeSet<_>>()
                {
                    match (px.get(prop), py.get(prop)) {
                        (Some(p), Some(q)) => {
                            for field in ["pid", "sf", "type", "weakref_path", "key_pid"] {
                                assert_eq!(p[field], q[field], "{name}.{prop} {field}");
                            }
                        }
                        (Some(_), None) => {
                            differences.push(format!("{name}.{prop}: only in our file"))
                        }
                        (None, Some(_)) => {
                            differences.push(format!("{name}.{prop}: only in the aaf2 reference"))
                        }
                        (None, None) => unreachable!(),
                    }
                }
                if x["count"] != y["count"]
                    && !matches!(name.as_str(), "DataDefinition" | "ContainerDefinition")
                {
                    differences.push(format!(
                        "{name}: {} objects in ours, {} in the reference",
                        x["count"], y["count"]
                    ));
                }
            }
            (Some(_), None) => differences.push(format!("class {name}: only in our file")),
            (None, Some(_)) => {
                differences.push(format!("class {name}: only in the aaf2 reference"))
            }
            (None, None) => unreachable!(),
        }
    }
    // Known, deliberate differences (documented in the crate's report):
    //  * pyaaf2 fills its Dictionary with every definition it knows (codec,
    //    interpolation, operation, parameter, plugin, KLV, tagged-value
    //    definitions and 46 container definitions); we write the two sets our
    //    objects reference, like the SDK-based applications do.
    //  * pyaaf2 always writes Component::Length, also on markers (see above).
    //  * we add Identification::ProductVersion, which every SDK-written file has.
    let allowed = |d: &str| {
        d.starts_with("Dictionary.") && d.ends_with("only in the aaf2 reference")
            || (d.starts_with("class ")
                && d.ends_with("only in the aaf2 reference")
                && d.contains("Definition"))
            || d == "DescriptiveMarker.Length: only in the aaf2 reference"
            || d == "Identification.ProductVersion: only in our file"
    };
    let unexpected: Vec<&String> = differences.iter().filter(|d| !allowed(d)).collect();
    eprintln!(
        "structure differences vs aaf2 reference ({}):",
        differences.len()
    );
    for d in &differences {
        eprintln!("  {d}");
    }
    assert!(
        unexpected.is_empty(),
        "unexpected structural differences: {unexpected:#?}"
    );
}

/// Byte-level comparison with the pyaaf2-written reference: every storage is
/// matched by path, every property value and every index stream is compared
/// byte for byte. Only ids, timestamps and the deliberate differences listed
/// below may differ.
#[test]
fn values_are_byte_identical_to_the_aaf2_reference() {
    if !aaf2_available() {
        return;
    }
    let mut comp = live_session(4, 2, 48_000);
    comp.tracks[1].clips[0].source_offset = 1_234;
    comp.tracks[1].clips[0].length -= 5_000;
    comp.tracks.push(AafTrack {
        name: "Ünïcode — 空".into(),
        clips: vec![],
    });
    comp.markers.push(AafMarker {
        position: 1_000,
        name: "Song 1".into(),
        comment: "note".into(),
    });
    comp.markers.push(AafMarker {
        position: 77_777,
        name: "Sång 2".into(),
        comment: String::new(),
    });
    let dir = tempfile::tempdir().unwrap();
    let ours = dir.path().join("ours.aaf");
    let reference = dir.path().join("reference.aaf");
    let spec_path = dir.path().join("spec.json");
    write_aaf(&comp, &ours).unwrap();
    let described = readback(&ours);
    std::fs::write(
        &spec_path,
        serde_json::to_vec(&spec_for_reference(&comp, &described)).unwrap(),
    )
    .unwrap();
    run_script(&[
        OsStr::new("--reference"),
        spec_path.as_os_str(),
        reference.as_os_str(),
    ]);
    let diff = run_script(&[
        OsStr::new("--rawdiff"),
        ours.as_os_str(),
        reference.as_os_str(),
    ]);

    let mut unexpected = Vec::new();
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    for d in diff["diffs"].as_array().unwrap() {
        let path = d["path"].as_str().unwrap();
        let kind = d["kind"].as_str().unwrap();
        let pid = d["pid"].as_u64().unwrap_or(0);
        let reason = if path.starts_with("/MetaDictionary-1")
            || path == "/referenced properties"
            || path == "/properties"
        {
            None // must be identical
        } else if path.starts_with("/Header-2/Dictionary-3b04") {
            Some("Dictionary content (pyaaf2 registers every definition it knows)")
        } else if path.starts_with("/Header-2/Identifi-ionList-3b06{0}/") {
            Some("Identification (application name, ids, date)")
        } else if path == "/Header-2/properties"
            && kind == "prop-value"
            && matches!(pid, 0x3b02 | 0x3b05)
        {
            Some("Header::LastModified / Header::Version (1.1 like Pro Tools, pyaaf2 writes 1.2)")
        } else if path == "/Header-2/Content-3b03/Mobs-1901 index" && kind == "stream" {
            Some("Mobs index (keys are the random mob ids)")
        } else if kind == "prop-value" && matches!(pid, 0x4401 | 0x4404 | 0x4405 | 0x1101) {
            Some("mob ids and timestamps")
        } else if kind == "prop-only-in-reference"
            && pid == 0x0202
            && path.contains("/Components-1001{")
            && path.contains("Slots-4403{6}")
        {
            Some("Component::Length on point markers (pyaaf2 writes 0, we write none)")
        } else {
            None
        };
        match reason {
            Some(r) => *seen.entry(r.to_string()).or_default() += 1,
            None => unexpected.push(d.clone()),
        }
    }
    eprintln!("byte-level differences vs aaf2 reference, by cause:");
    for (r, n) in &seen {
        eprintln!("  {n:4} x {r}");
    }
    assert!(
        unexpected.is_empty(),
        "unexpected byte-level differences: {unexpected:#?}"
    );
    assert!(
        seen.len() >= 4,
        "the comparison should at least see ids and timestamps differ"
    );
}

/// Remove fields that legitimately differ between two writers (ids, names
/// pyaaf2 does not set identically).
fn strip_volatile(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.remove("mob_id");
            for (_, x) in m.iter_mut() {
                strip_volatile(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(strip_volatile),
        _ => {}
    }
}

/// A large session: sector/FAT arithmetic for multi-megabyte files, checked
/// by pyaaf2's compound-file reader (every stream is read completely).
#[test]
fn large_session_in_both_sector_sizes() {
    let comp = live_session(96, 32, 48_000);
    let dir = tempfile::tempdir().unwrap();
    let p4k = dir.path().join("big4k.aaf");
    let p512 = dir.path().join("big512.aaf");
    write_aaf(&comp, &p4k).unwrap();
    std::fs::write(&p512, aaf_to_vec_with(&comp, AafSectorSize::S512).unwrap()).unwrap();
    if !aaf2_available() {
        return;
    }
    let a = run_script(&[OsStr::new("--cfb"), p4k.as_os_str()]);
    let b = run_script(&[OsStr::new("--cfb"), p512.as_os_str()]);
    assert_eq!(a["major"], 4);
    assert_eq!(b["major"], 3);
    assert_eq!(a["sector_shift"], 12);
    assert_eq!(b["sector_shift"], 9);
    assert!(b["num_difat_sectors"].as_u64().unwrap() >= 1, "{b}");
    assert_eq!(a["mobs"], 96 * 32 * 2 + 2);
    assert_eq!(b["mobs"], 96 * 32 * 2 + 2);
    for key in ["streams", "storages", "stream_bytes", "biggest_stream"] {
        assert_eq!(a[key], b[key], "{key}");
    }
    assert!(
        a["biggest_stream"].as_u64().unwrap() > 4096 * 60,
        "Mobs index spans many sectors"
    );
}

/// The embedded definition table is exactly what `tools/gen_template.py`
/// produces with the pinned pyaaf2 version.
#[test]
fn embedded_metadictionary_matches_its_generator() {
    if !aaf2_available() {
        return;
    }
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tools")
        .join("gen_template.py");
    let python = std::env::var("OLDAW_PYTHON").unwrap_or_else(|_| "python3".to_string());
    let out = std::process::Command::new(python)
        .arg(&script)
        .arg("--check")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "gen_template.py --check failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
