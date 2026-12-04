//! End-to-end tests of the recording file lifecycle: write, checkpoint, crash,
//! recover, read back.

use oldaw_bwf::{
    BextInfo, BwfError, BwfReader, BwfWriter, Rf64Mode, SampleFormat, SyncMode, WavSpec,
    WriterOptions, f32_to_pcm24, ixml, pcm24_to_f32, recover, recover_with_threshold,
};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Deterministic test signal: a 24-bit ramp with a per-channel offset, so every
/// sample is distinct and exactly representable.
fn ramp(frames: usize, start_frame: usize, channels: usize) -> Vec<f32> {
    let mut v = Vec::with_capacity(frames * channels);
    for f in 0..frames {
        for c in 0..channels {
            let n = ((start_frame + f) * 37 + c * 1_000_003) % 16_000_000;
            v.push(pcm24_to_f32(n as i32 - 8_000_000));
        }
    }
    v
}

fn read_all(path: &Path) -> (WavSpec, Vec<f32>) {
    let mut r = BwfReader::open(path).unwrap();
    let spec = r.spec();
    let mut out = vec![0f32; r.frames() as usize * spec.channels as usize];
    let mut done = 0usize;
    // Read in uneven pieces to exercise positioned reads.
    for step in [7usize, 1000, 4096, 123_456].into_iter().cycle() {
        if done >= r.frames() as usize {
            break;
        }
        let ch = spec.channels as usize;
        let want = (step * ch).min(out.len() - done * ch);
        let n = r
            .read_f32(done as u64, &mut out[done * ch..done * ch + want])
            .unwrap();
        assert!(n > 0);
        done += n;
    }
    (spec, out)
}

fn bext() -> BextInfo {
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm24);
    BextInfo {
        description: "Snare Top".into(),
        originator: "OpenLiveDAW".into(),
        originator_reference: "OLD-0001".into(),
        origination_date: "2026-11-28".into(),
        origination_time: "20:30:15".into(),
        time_reference: 3_542_400_000, // 20:30:00 at 48 kHz
        coding_history: BextInfo::coding_history_for(&spec, "OpenLiveDAW"),
    }
}

#[test]
fn pcm24_mono_round_trip_is_bit_exact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("012_Snare Top_T001.wav");
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm24);
    let doc = ixml::build(&ixml::IxmlInfo {
        project: "Test".into(),
        sample_rate: 48_000,
        bit_depth: 24,
        timecode_rate: (25, 1),
        total_files: 1,
        file_index: 1,
        tracks: vec![ixml::IxmlTrack {
            channel_index: 12,
            interleave_index: 1,
            name: "Snare Top".into(),
            function: String::new(),
        }],
        ..Default::default()
    });
    let mut w = BwfWriter::create(
        &path,
        spec,
        WriterOptions {
            bext: Some(bext()),
            ixml: Some(doc),
            ..Default::default()
        },
    )
    .unwrap();
    let src = ramp(100_001, 0, 1);
    for block in src.chunks(4_800) {
        w.write_f32(block).unwrap();
    }
    assert_eq!(w.frames(), 100_001);
    assert_eq!(w.finalize(SyncMode::Full).unwrap(), 100_001);

    let (got_spec, got) = read_all(&path);
    assert_eq!(got_spec, spec);
    assert_eq!(got.len(), src.len());
    assert!(
        got.iter()
            .zip(&src)
            .all(|(a, b)| f32_to_pcm24(*a) == f32_to_pcm24(*b))
    );

    let r = BwfReader::open(&path).unwrap();
    assert!(!r.is_rf64());
    assert!(!r.length_inferred());
    assert_eq!(r.data_offset() % 4096, 0);
    let b = r.bext().unwrap();
    assert_eq!(b.description, "Snare Top");
    assert_eq!(b.time_reference, 3_542_400_000);
    assert_eq!(b.origination_date, "2026-11-28");
    assert_eq!(
        ixml::first_track_name(r.ixml().unwrap()).unwrap(),
        "Snare Top"
    );

    // An odd number of 3-byte frames needs a RIFF pad byte: the file length is even
    // and the RIFF size covers the whole file.
    let bytes = fs::read(&path).unwrap();
    assert_eq!(bytes.len() % 2, 0);
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize,
        bytes.len() - 8
    );
    assert_eq!(&bytes[12..16], b"JUNK");
}

#[test]
fn all_formats_and_channel_counts_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    for (i, (format, channels, rate)) in [
        (SampleFormat::Pcm16, 1u16, 44_100u32),
        (SampleFormat::Pcm24, 2, 96_000),
        (SampleFormat::Float32, 1, 48_000),
        (SampleFormat::Float32, 6, 48_000),
        (SampleFormat::Pcm24, 8, 88_200),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.path().join(format!("f{i}.wav"));
        let spec = WavSpec {
            sample_rate: rate,
            channels,
            format,
        };
        let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
        let src = ramp(5_000, 0, channels as usize);
        w.write_f32(&src).unwrap();
        w.finalize(SyncMode::None).unwrap();
        let (got_spec, got) = read_all(&path);
        assert_eq!(got_spec, spec);
        let tolerance = if format == SampleFormat::Pcm16 {
            1.0 / 32_768.0
        } else {
            0.0
        };
        assert_eq!(got.len(), src.len());
        for (a, b) in got.iter().zip(&src) {
            assert!((a - b).abs() <= tolerance, "{spec:?}: {a} vs {b}");
        }
    }
}

#[test]
fn existing_files_are_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("take.wav");
    fs::write(&path, b"precious").unwrap();
    let err = BwfWriter::create(
        &path,
        WavSpec::mono(48_000, SampleFormat::Pcm24),
        WriterOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(err, BwfError::Io { .. }), "{err}");
    assert_eq!(fs::read(&path).unwrap(), b"precious");
}

#[test]
fn partial_frames_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.wav");
    let spec = WavSpec {
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Pcm24,
    };
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    assert!(matches!(
        w.write_f32(&[0.0; 3]),
        Err(BwfError::InvalidArgument(_))
    ));
    assert!(matches!(
        w.write_bytes(&[0u8; 5]),
        Err(BwfError::InvalidArgument(_))
    ));
    assert!(!w.is_poisoned());
    w.write_bytes(&[0u8; 12]).unwrap();
    assert_eq!(w.finalize(SyncMode::None).unwrap(), 2);
}

#[test]
fn a_crash_loses_nothing_that_reached_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crash.wav");
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm24);
    let mut w = BwfWriter::create(
        &path,
        spec,
        WriterOptions {
            bext: Some(bext()),
            ..Default::default()
        },
    )
    .unwrap();
    w.write_f32(&ramp(48_000, 0, 1)).unwrap();
    w.checkpoint(SyncMode::Full).unwrap();
    assert_eq!(w.checkpointed_frames(), 48_000);
    w.write_f32(&ramp(30_000, 48_000, 1)).unwrap();
    assert_eq!(w.checkpointed_frames(), 48_000);
    w.abandon(); // power cut: header still describes the checkpoint

    // Software that trusts the header sees a valid file up to the checkpoint.
    let r = BwfReader::open(&path).unwrap();
    assert_eq!(r.frames(), 48_000);
    drop(r);

    let report = recover(&path).unwrap();
    assert!(!report.was_consistent);
    assert_eq!(report.frames_before, 48_000);
    assert_eq!(report.frames_after, 78_000);
    assert_eq!(report.frames_delta(), 30_000);
    assert_eq!(report.trimmed_bytes, 0);
    assert!(!report.promoted_to_rf64);

    let (_, got) = read_all(&path);
    assert_eq!(got, ramp(78_000, 0, 1));
    assert_eq!(
        BwfReader::open(&path).unwrap().bext().unwrap().description,
        "Snare Top"
    );

    // Recovery is idempotent.
    let again = recover(&path).unwrap();
    assert!(again.was_consistent);
    assert_eq!(again.frames_after, 78_000);
}

#[test]
fn a_crash_before_the_first_checkpoint_is_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("early.wav");
    let spec = WavSpec {
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Float32,
    };
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    let src = ramp(10_000, 0, 2);
    w.write_f32(&src).unwrap();
    w.abandon();
    // The header says "no audio", but a tolerant reader infers the length.
    let r = BwfReader::open(&path).unwrap();
    assert!(r.length_inferred());
    assert_eq!(r.frames(), 10_000);
    drop(r);
    let report = recover(&path).unwrap();
    assert_eq!((report.frames_before, report.frames_after), (0, 10_000));
    let r = BwfReader::open(&path).unwrap();
    assert!(!r.length_inferred());
    assert_eq!(read_all(&path).1, src);
}

#[test]
fn a_torn_final_frame_is_trimmed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("torn.wav");
    let spec = WavSpec {
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Pcm24,
    };
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    w.write_f32(&ramp(1_000, 0, 2)).unwrap();
    w.abandon();
    // The last write was cut off in the middle of a frame.
    let len = fs::metadata(&path).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 4)
        .unwrap();
    let report = recover(&path).unwrap();
    assert_eq!(report.frames_after, 999);
    assert_eq!(report.trimmed_bytes, 2);
    assert_eq!(read_all(&path).1, ramp(999, 0, 2));
}

#[test]
fn a_truncated_file_is_shrunk_to_what_exists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("short.wav");
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm16);
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    w.write_f32(&vec![0.25; 2_000]).unwrap();
    w.finalize(SyncMode::None).unwrap();
    let offset = BwfReader::open(&path).unwrap().data_offset();
    // A copy that was interrupted: the header promises more than the file holds.
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(offset + 1_000)
        .unwrap();
    assert_eq!(BwfReader::open(&path).unwrap().frames(), 500);
    let report = recover(&path).unwrap();
    assert!(!report.was_consistent);
    assert_eq!((report.frames_before, report.frames_after), (500, 500));
    let r = BwfReader::open(&path).unwrap();
    assert_eq!(r.frames(), 500);
    assert!(!r.length_inferred());
}

#[test]
fn damaged_headers_are_reported_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.wav");
    fs::write(&empty, b"").unwrap();
    assert!(matches!(recover(&empty), Err(BwfError::NotWave { .. })));
    let junk = dir.path().join("junk.wav");
    fs::write(&junk, vec![0xAAu8; 5_000]).unwrap();
    assert!(matches!(
        BwfReader::open(&junk),
        Err(BwfError::NotWave { .. })
    ));
    let headless = dir.path().join("headless.wav");
    fs::write(&headless, b"RIFF\0\0\0\0WAVEfmt ").unwrap();
    assert!(matches!(
        recover(&headless),
        Err(BwfError::Malformed { .. })
    ));
}

#[test]
fn files_grow_into_rf64_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.wav");
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm24);
    // Pretend the 4 GB limit is at 64 KiB.
    let options = WriterOptions {
        bext: Some(bext()),
        rf64_threshold: 64 * 1024,
        ..Default::default()
    };
    let mut w = BwfWriter::create(&path, spec, options).unwrap();
    w.write_f32(&ramp(10_000, 0, 1)).unwrap();
    w.checkpoint(SyncMode::None).unwrap();
    assert!(!w.is_rf64(), "still a plain WAV while small");
    assert_eq!(&fs::read(&path).unwrap()[0..4], b"RIFF");
    w.write_f32(&ramp(40_000, 10_000, 1)).unwrap();
    w.checkpoint(SyncMode::None).unwrap();
    assert!(w.is_rf64());
    w.write_f32(&ramp(5_000, 50_000, 1)).unwrap();
    assert_eq!(w.finalize(SyncMode::None).unwrap(), 55_000);

    let bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[0..4], b"RF64");
    assert_eq!(
        u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        u32::MAX
    );
    assert_eq!(&bytes[12..16], b"ds64");
    assert_eq!(u32::from_le_bytes(bytes[16..20].try_into().unwrap()), 28);
    let riff = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
    let data = u64::from_le_bytes(bytes[28..36].try_into().unwrap());
    let count = u64::from_le_bytes(bytes[36..44].try_into().unwrap());
    assert_eq!(riff as usize, bytes.len() - 8);
    assert_eq!(data, 55_000 * 3);
    assert_eq!(count, 55_000);

    let r = BwfReader::open(&path).unwrap();
    assert!(r.is_rf64());
    assert_eq!(r.frames(), 55_000);
    assert_eq!(r.bext().unwrap().time_reference, 3_542_400_000);
    drop(r);
    assert_eq!(read_all(&path).1, ramp(55_000, 0, 1));
    assert!(recover(&path).unwrap().was_consistent);
}

#[test]
fn recovery_promotes_an_oversized_crashed_file_to_rf64() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big-crash.wav");
    let spec = WavSpec::mono(96_000, SampleFormat::Float32);
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    let src = ramp(30_000, 0, 1);
    w.write_f32(&src).unwrap();
    w.abandon();
    let report = recover_with_threshold(&path, 64 * 1024).unwrap();
    assert!(report.promoted_to_rf64);
    assert_eq!(report.frames_after, 30_000);
    let r = BwfReader::open(&path).unwrap();
    assert!(r.is_rf64());
    drop(r);
    assert_eq!(read_all(&path).1, src);
}

#[test]
fn rf64_can_be_forced_or_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm24);

    let always = dir.path().join("always.wav");
    let mut w = BwfWriter::create(
        &always,
        spec,
        WriterOptions {
            rf64: Rf64Mode::Always,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(w.is_rf64());
    w.write_f32(&ramp(100, 0, 1)).unwrap();
    w.finalize(SyncMode::None).unwrap();
    let r = BwfReader::open(&always).unwrap();
    assert!(r.is_rf64());
    assert_eq!(r.frames(), 100);

    let never = dir.path().join("never.wav");
    let mut w = BwfWriter::create(
        &never,
        spec,
        WriterOptions {
            rf64: Rf64Mode::Never,
            rf64_threshold: 16 * 1024,
            ..Default::default()
        },
    )
    .unwrap();
    w.write_f32(&ramp(3_000, 0, 1)).unwrap();
    let err = w.write_f32(&ramp(3_000, 3_000, 1)).unwrap_err();
    assert!(matches!(err, BwfError::SizeLimit { .. }));
    // The refused block was not written and the file stays a valid plain WAV.
    assert!(!w.is_poisoned());
    assert_eq!(w.finalize(SyncMode::None).unwrap(), 3_000);
    let r = BwfReader::open(&never).unwrap();
    assert!(!r.is_rf64());
    assert_eq!(r.frames(), 3_000);
}

#[test]
fn dropping_a_writer_still_leaves_a_complete_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dropped.wav");
    {
        let mut w = BwfWriter::create(
            &path,
            WavSpec::mono(48_000, SampleFormat::Pcm24),
            WriterOptions::default(),
        )
        .unwrap();
        w.write_f32(&ramp(1_234, 0, 1)).unwrap();
        // no finalize: e.g. an early return or a panic unwinding
    }
    assert!(recover(&path).unwrap().was_consistent);
    assert_eq!(BwfReader::open(&path).unwrap().frames(), 1_234);
}

#[test]
fn foreign_files_with_unusual_chunks_are_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foreign.wav");
    // RIFF with an odd-sized unknown chunk, an 18-byte fmt chunk, an unfinalized
    // data size (0xFFFFFFFF) and no reserved ds64 slot.
    let mut f = Vec::new();
    f.extend_from_slice(b"RIFF\xFF\xFF\xFF\xFFWAVE");
    f.extend_from_slice(b"odd!\x03\x00\x00\x00abc\x00");
    f.extend_from_slice(b"fmt \x12\x00\x00\x00");
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&44_100u32.to_le_bytes());
    f.extend_from_slice(&88_200u32.to_le_bytes());
    f.extend_from_slice(&2u16.to_le_bytes());
    f.extend_from_slice(&16u16.to_le_bytes());
    f.extend_from_slice(&0u16.to_le_bytes());
    f.extend_from_slice(b"data\xFF\xFF\xFF\xFF");
    for v in [0i16, 16_384, -16_384, 32_767] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    fs::write(&path, &f).unwrap();

    let mut r = BwfReader::open(&path).unwrap();
    assert_eq!(r.spec(), WavSpec::mono(44_100, SampleFormat::Pcm16));
    assert!(r.length_inferred());
    assert_eq!(r.frames(), 4);
    let mut out = [0f32; 8];
    assert_eq!(r.read_f32(1, &mut out).unwrap(), 3);
    assert_eq!(&out[..3], &[0.5, -0.5, 32_767.0 / 32_768.0]);
    assert_eq!(r.read_f32(4, &mut out).unwrap(), 0);
    drop(r);

    // Recovery fixes the sizes of a foreign unfinalized file too.
    let report = recover(&path).unwrap();
    assert_eq!(report.frames_after, 4);
    let r = BwfReader::open(&path).unwrap();
    assert!(!r.length_inferred());
    assert_eq!(r.frames(), 4);
}

#[test]
fn finalized_foreign_files_with_trailing_chunks_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("list.wav");
    let mut f = Vec::new();
    f.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt \x10\x00\x00\x00");
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&48_000u32.to_le_bytes());
    f.extend_from_slice(&96_000u32.to_le_bytes());
    f.extend_from_slice(&2u16.to_le_bytes());
    f.extend_from_slice(&16u16.to_le_bytes());
    f.extend_from_slice(b"data\x04\x00\x00\x00\x01\x00\x02\x00");
    f.extend_from_slice(b"LIST\x04\x00\x00\x00INFO");
    let riff = (f.len() - 8) as u32;
    f[4..8].copy_from_slice(&riff.to_le_bytes());
    fs::write(&path, &f).unwrap();
    let report = recover(&path).unwrap();
    assert!(
        report.was_consistent,
        "trailing metadata must not be mistaken for audio"
    );
    assert_eq!(fs::read(&path).unwrap(), f);
    assert_eq!(BwfReader::open(&path).unwrap().frames(), 2);
}

#[test]
fn raw_reads_return_whole_frames() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("raw.wav");
    let spec = WavSpec {
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Pcm24,
    };
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    w.write_f32(&ramp(100, 0, 2)).unwrap();
    w.finalize(SyncMode::None).unwrap();
    let mut r = BwfReader::open(&path).unwrap();
    let mut raw = Vec::new();
    assert_eq!(r.read_raw(90, 50, &mut raw).unwrap(), 10);
    assert_eq!(raw.len(), 10 * 6);
    assert_eq!(r.read_raw(100, 50, &mut raw).unwrap(), 0);
    assert!(raw.is_empty());
}

#[test]
fn preallocation_keeps_the_file_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prealloc.wav");
    let spec = WavSpec::mono(48_000, SampleFormat::Pcm24);
    let mut w = BwfWriter::create(&path, spec, WriterOptions::default()).unwrap();
    let _supported = w.preallocate(48_000 * 60).unwrap();
    w.write_f32(&ramp(4_800, 0, 1)).unwrap();
    w.abandon();
    // Reserved-but-unwritten space must not count as audio.
    assert_eq!(recover(&path).unwrap().frames_after, 4_800);
}

/// Cross-check against an independent implementation: Python's standard `wave`
/// module must read our PCM files and see the same samples.
#[test]
fn python_wave_module_reads_our_files() {
    let probe = Command::new("python3")
        .args(["-I", "-c", "import wave"])
        .output();
    if !probe.map(|o| o.status.success()).unwrap_or(false) {
        eprintln!("SKIP: python3 with the wave module is not available");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("py.wav");
    let spec = WavSpec {
        sample_rate: 96_000,
        channels: 2,
        format: SampleFormat::Pcm24,
    };
    let mut w = BwfWriter::create(
        &path,
        spec,
        WriterOptions {
            bext: Some(bext()),
            ..Default::default()
        },
    )
    .unwrap();
    let src = ramp(777, 0, 2);
    w.write_f32(&src).unwrap();
    w.finalize(SyncMode::None).unwrap();
    let script = r#"
import sys, wave
w = wave.open(sys.argv[1], 'rb')
print(w.getnchannels(), w.getsampwidth(), w.getframerate(), w.getnframes())
data = w.readframes(w.getnframes())
total = 0
for i in range(0, len(data), 3):
    total = (total * 31 + int.from_bytes(data[i:i+3], 'little', signed=True)) % 1000000007
print(total)
"#;
    let out = Command::new("python3")
        .args(["-I", "-c", script])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    assert_eq!(lines.next().unwrap(), "2 3 96000 777");
    let mut expected: i64 = 0;
    for s in &src {
        expected = (expected * 31 + f32_to_pcm24(*s) as i64).rem_euclid(1_000_000_007);
    }
    assert_eq!(lines.next().unwrap().parse::<i64>().unwrap(), expected);
}
