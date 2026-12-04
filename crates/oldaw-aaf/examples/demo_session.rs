//! Writes a small but complete demo session for manual import tests in DAWs:
//!
//! ```text
//! cargo run -p oldaw-aaf --example demo_session -- /path/to/outdir [sample_rate]
//! ```
//!
//! creates `outdir/Audio Files/*.wav` (mono 24-bit Broadcast WAV, a different
//! tone per file) and `outdir/OpenLiveDAW Demo.aaf` with 8 tracks x 3 takes,
//! gaps between the takes, markers at the take starts and a start timecode of
//! 10:00:00:00 at 25 fps. Expected result after import: 8 mono tracks named
//! "Ch 01 Kick" ..., three clips per track at 0:00, 0:12 and 0:25 (plus a
//! short punch-in on track 1 at 0:08), every clip linked to its WAV.

use std::f64::consts::TAU;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use oldaw_aaf::*;

/// Mono 24-bit BWF: `bext` (time reference), `fmt `, `data`.
fn write_bwf(
    path: &Path,
    sample_rate: u32,
    samples: u64,
    freq: f64,
    time_reference: u64,
) -> std::io::Result<()> {
    let data_len = samples * 3;
    let mut bext = vec![0u8; 602];
    let desc = b"OpenLiveDAW AAF demo tone";
    bext[..desc.len()].copy_from_slice(desc);
    bext[256..256 + 11].copy_from_slice(b"OpenLiveDAW");
    bext[320..330].copy_from_slice(b"2026-11-28");
    bext[330..338].copy_from_slice(b"20:00:00");
    bext[338..342].copy_from_slice(&(time_reference as u32).to_le_bytes());
    bext[342..346].copy_from_slice(&((time_reference >> 32) as u32).to_le_bytes());
    bext[346..348].copy_from_slice(&1u16.to_le_bytes());

    let mut out = Vec::with_capacity(700 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + 8 + 602 + 8 + 16 + 8 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEbext");
    out.extend_from_slice(&602u32.to_le_bytes());
    out.extend_from_slice(&bext);
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 3).to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    let fade = f64::from(sample_rate) * 0.02;
    for i in 0..samples {
        let t = i as f64 / f64::from(sample_rate);
        let env = (i as f64 / fade).min((samples - i) as f64 / fade).min(1.0);
        let v = (0.25 * env * (TAU * freq * t).sin() * 8_388_607.0) as i32;
        out.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    fs::File::create(path)?.write_all(&out)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let outdir = PathBuf::from(
        args.next()
            .ok_or("usage: demo_session OUTDIR [SAMPLE_RATE]")?,
    );
    let sample_rate: u32 = args.next().map_or(Ok(48_000), |s| s.parse())?;
    let sr = u64::from(sample_rate);
    let audio = outdir.join("Audio Files");
    fs::create_dir_all(&audio)?;
    let outdir = fs::canonicalize(&outdir)?;
    let audio = outdir.join("Audio Files");

    let names = [
        "Kick", "Snare", "Hat", "Bass", "Gtr L", "Gtr R", "Keys", "Vox",
    ];
    let midnight_offset = sr * 3600 * 10; // 10:00:00:00
    let take_starts = [0u64, sr * 12, sr * 25];
    let take_lengths = [sr * 10, sr * 11, sr * 6];

    let mut comp = AafComposition {
        name: "OpenLiveDAW Demo".into(),
        sample_rate,
        timecode_fps: 25,
        timecode_drop: false,
        start_timecode_frames: 25 * 3600 * 10,
        tracks: vec![],
        sources: vec![],
        markers: vec![],
        created: AafTimestamp::now(),
        application: AafApplication::default(),
        id_seed: None,
    };
    for (ti, name) in names.iter().enumerate() {
        let mut track = AafTrack {
            name: format!("Ch {:02} {name}", ti + 1),
            clips: vec![],
        };
        for take in 0..3 {
            let file = format!("{:02}_{}_T{:02}", ti + 1, name.replace(' ', ""), take + 1);
            let path = audio.join(format!("{file}.wav"));
            let time_reference = midnight_offset + take_starts[take];
            let freq = 110.0 * (ti as f64 + 2.0) * (1.0 + take as f64 * 0.25);
            write_bwf(&path, sample_rate, take_lengths[take], freq, time_reference)?;
            comp.sources.push(AafSource {
                name: file,
                path,
                sample_rate,
                bits: 24,
                float: false,
                length: take_lengths[take],
                time_reference: Some(time_reference),
            });
            let source = comp.sources.len() - 1;
            if ti == 0 && take == 0 {
                // track 1: first take cut in two, the second part named differently
                track.clips.push(AafClip {
                    name: String::new(),
                    timeline_start: 0,
                    length: sr * 8,
                    source_offset: 0,
                    source,
                });
                track.clips.push(AafClip {
                    name: "Kick punch-in".into(),
                    timeline_start: sr * 8,
                    length: sr * 2,
                    source_offset: sr * 8,
                    source,
                });
            } else {
                track.clips.push(AafClip {
                    name: String::new(),
                    timeline_start: take_starts[take],
                    length: take_lengths[take],
                    source_offset: 0,
                    source,
                });
            }
        }
        comp.tracks.push(track);
    }
    for (i, start) in take_starts.iter().enumerate() {
        comp.markers.push(AafMarker {
            position: *start,
            name: format!("Song {}", i + 1),
            comment: if i == 1 {
                "second take".into()
            } else {
                String::new()
            },
        });
    }

    let aaf = outdir.join("OpenLiveDAW Demo.aaf");
    write_aaf(&comp, &aaf)?;
    println!(
        "wrote {} ({} bytes) and {} WAV files in {}",
        aaf.display(),
        fs::metadata(&aaf)?.len(),
        comp.sources.len(),
        audio.display()
    );
    Ok(())
}
