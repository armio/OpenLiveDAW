//! Waveform overviews ("peaks") for drawing tracks on a timeline.
//!
//! Drawing a three-hour, 64-track show from the audio itself is far too slow, so
//! the recorder writes a small sidecar next to every audio file: one min/max pair
//! per [`DEFAULT_FRAMES_PER_PEAK`] frames. The user interface reads these files
//! (they are append-only, so a take that is still being recorded simply grows) and
//! reduces them further for the zoom level on screen with a [`PeakPyramid`].
//!
//! Peak files are a cache: they can always be rebuilt from the audio, so they are
//! written without syncing and a damaged or missing one is never an error for the
//! recording.
//!
//! # File layout (little-endian)
//!
//! ```text
//! 0   4  magic "OLPK"
//! 4   2  version (1)
//! 6   2  reserved (0)
//! 8   4  sample rate of the audio
//! 12  4  frames per peak
//! 16  ..  pairs: i16 min, i16 max
//! ```
//!
//! The number of pairs is `(file length - 16) / 4`; a torn tail of 1-3 bytes is
//! ignored. The last pair of a finished file may cover fewer frames than the others.

use crate::time::Frames;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Frames summarised by one min/max pair (about 21 ms at 48 kHz).
pub const DEFAULT_FRAMES_PER_PEAK: u32 = 1024;

/// File extension of peak files (without the dot).
pub const PEAK_EXTENSION: &str = "olpk";

const MAGIC: &[u8; 4] = b"OLPK";
const VERSION: u16 = 1;
const HEADER_LEN: u64 = 16;
const PAIR_LEN: usize = 4;

/// The lowest and highest sample value in a span of audio, on a 16-bit scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Peak {
    pub min: i16,
    pub max: i16,
}

impl Peak {
    /// A span of digital silence.
    pub const SILENCE: Peak = Peak { min: 0, max: 0 };

    /// The envelope covering both spans.
    #[inline]
    pub fn merge(self, other: Peak) -> Peak {
        Peak {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    /// Lowest value as a fraction of full scale (`-1.0..=0.0` for normal audio).
    #[inline]
    pub fn min_f32(self) -> f32 {
        self.min as f32 / 32_767.0
    }

    /// Highest value as a fraction of full scale.
    #[inline]
    pub fn max_f32(self) -> f32 {
        self.max as f32 / 32_767.0
    }
}

#[inline]
fn to_i16(sample: f32) -> i16 {
    // `as i32` saturates and maps NaN to 0.
    ((sample * 32_767.0).round() as i32).clamp(-32_767, 32_767) as i16
}

/// Session-relative path of the peak file that belongs to a session-relative audio
/// path: `Audio/012_Snare Top_T001.wav` -> `Peaks/012_Snare Top_T001.olpk`.
pub fn peak_path_for(audio_relative_path: &str) -> String {
    let file = audio_relative_path
        .rsplit('/')
        .next()
        .unwrap_or(audio_relative_path);
    let stem = file.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(file);
    format!("{}/{stem}.{PEAK_EXTENSION}", crate::session::PEAKS_DIR)
}

/// Turns a stream of mono samples into peaks.
#[derive(Clone, Debug)]
pub struct PeakAccumulator {
    frames_per_peak: u32,
    filled: u32,
    min: f32,
    max: f32,
}

impl PeakAccumulator {
    /// `frames_per_peak` is clamped to at least 1.
    pub fn new(frames_per_peak: u32) -> Self {
        PeakAccumulator {
            frames_per_peak: frames_per_peak.max(1),
            filled: 0,
            min: 0.0,
            max: 0.0,
        }
    }

    /// Feed samples; every completed peak is appended to `out`.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<Peak>) {
        for &s in samples {
            // A NaN sample counts as silence, so it can never poison a peak.
            let s = if s.is_nan() { 0.0 } else { s };
            if self.filled == 0 {
                self.min = s;
                self.max = s;
            } else {
                self.min = self.min.min(s);
                self.max = self.max.max(s);
            }
            self.filled += 1;
            if self.filled == self.frames_per_peak {
                out.push(Peak {
                    min: to_i16(self.min),
                    max: to_i16(self.max),
                });
                self.filled = 0;
            }
        }
    }

    /// Emit the partially filled peak, if any (end of a take).
    pub fn flush(&mut self, out: &mut Vec<Peak>) {
        if self.filled > 0 {
            out.push(Peak {
                min: to_i16(self.min),
                max: to_i16(self.max),
            });
            self.filled = 0;
        }
    }
}

/// Writes a peak file while a take is being recorded.
#[derive(Debug)]
pub struct PeakWriter {
    file: File,
    acc: PeakAccumulator,
    scratch: Vec<Peak>,
    pending: Vec<u8>,
}

impl PeakWriter {
    /// Create (or replace) a peak file. Replacing is fine: peaks are a rebuildable
    /// cache, unlike audio.
    pub fn create(path: &Path, sample_rate: u32, frames_per_peak: u32) -> io::Result<Self> {
        let frames_per_peak = frames_per_peak.max(1);
        let mut file = File::create(path)?;
        let mut header = [0u8; HEADER_LEN as usize];
        header[0..4].copy_from_slice(MAGIC);
        header[4..6].copy_from_slice(&VERSION.to_le_bytes());
        header[8..12].copy_from_slice(&sample_rate.to_le_bytes());
        header[12..16].copy_from_slice(&frames_per_peak.to_le_bytes());
        file.write_all(&header)?;
        Ok(PeakWriter {
            file,
            acc: PeakAccumulator::new(frames_per_peak),
            scratch: Vec::new(),
            pending: Vec::new(),
        })
    }

    fn encode_scratch(&mut self) {
        for p in self.scratch.drain(..) {
            self.pending.extend_from_slice(&p.min.to_le_bytes());
            self.pending.extend_from_slice(&p.max.to_le_bytes());
        }
    }

    /// Feed mono samples. Completed peaks are buffered; call [`flush`](Self::flush)
    /// regularly so readers see the take grow.
    pub fn write(&mut self, samples: &[f32]) {
        self.acc.push(samples, &mut self.scratch);
        self.encode_scratch();
    }

    /// Write buffered peaks to the file (no sync: the file is a cache).
    pub fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.file.write_all(&self.pending)?;
            self.pending.clear();
        }
        Ok(())
    }

    /// Write everything, including the final partial peak.
    pub fn finish(mut self) -> io::Result<()> {
        self.acc.flush(&mut self.scratch);
        self.encode_scratch();
        self.flush()
    }
}

/// Reads a peak file, including one that is still being written.
#[derive(Debug)]
pub struct PeakReader {
    file: File,
    sample_rate: u32,
    frames_per_peak: u32,
    /// File offset of the next unread pair.
    offset: u64,
}

impl PeakReader {
    /// Open a peak file and validate its header.
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = OpenOptions::new().read(true).open(path)?;
        let mut header = [0u8; HEADER_LEN as usize];
        file.read_exact(&mut header)?;
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_string());
        if &header[0..4] != MAGIC {
            return Err(bad("not a peak file"));
        }
        if u16::from_le_bytes([header[4], header[5]]) != VERSION {
            return Err(bad("unsupported peak file version"));
        }
        let sample_rate = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
        let frames_per_peak = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
        if frames_per_peak == 0 {
            return Err(bad("peak file with zero frames per peak"));
        }
        Ok(PeakReader {
            file,
            sample_rate,
            frames_per_peak,
            offset: HEADER_LEN,
        })
    }

    /// Sample rate of the audio the peaks describe.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Frames summarised by each pair.
    pub fn frames_per_peak(&self) -> u32 {
        self.frames_per_peak
    }

    /// Append every complete pair written since the last call to `out`; returns how
    /// many were added. Call this periodically to follow a take being recorded.
    pub fn read_new(&mut self, out: &mut Vec<Peak>) -> io::Result<usize> {
        let len = self.file.metadata()?.len();
        if len < self.offset {
            // The file was replaced by a shorter one (peaks rebuilt): start over.
            self.offset = HEADER_LEN.min(len);
        }
        let pairs = ((len - self.offset) / PAIR_LEN as u64) as usize;
        if pairs == 0 {
            return Ok(0);
        }
        let mut bytes = vec![0u8; pairs * PAIR_LEN];
        self.file.seek(SeekFrom::Start(self.offset))?;
        self.file.read_exact(&mut bytes)?;
        self.offset += bytes.len() as u64;
        out.reserve(pairs);
        for b in bytes.chunks_exact(PAIR_LEN) {
            out.push(Peak {
                min: i16::from_le_bytes([b[0], b[1]]),
                max: i16::from_le_bytes([b[2], b[3]]),
            });
        }
        Ok(pairs)
    }
}

/// Peaks at several resolutions, for drawing at any zoom level in time proportional
/// to the number of pixel columns rather than the length of the recording.
///
/// Level 0 holds the peaks as read from the file; each further level merges
/// [`PeakPyramid::FACTOR`] entries of the level below. The pyramid can be extended
/// as a take grows.
#[derive(Clone, Debug)]
pub struct PeakPyramid {
    frames_per_peak: u32,
    levels: Vec<Vec<Peak>>,
}

impl PeakPyramid {
    /// How many entries of one level make one entry of the next.
    pub const FACTOR: usize = 8;

    /// An empty pyramid for peaks that each cover `frames_per_peak` frames.
    pub fn new(frames_per_peak: u32) -> Self {
        PeakPyramid {
            frames_per_peak: frames_per_peak.max(1),
            levels: vec![Vec::new()],
        }
    }

    /// Build from a complete set of peaks.
    pub fn from_peaks(frames_per_peak: u32, peaks: &[Peak]) -> Self {
        let mut p = Self::new(frames_per_peak);
        p.extend(peaks);
        p
    }

    /// Frames covered by one level-0 entry.
    pub fn frames_per_peak(&self) -> u32 {
        self.frames_per_peak
    }

    /// Number of level-0 peaks.
    pub fn len(&self) -> usize {
        self.levels[0].len()
    }

    /// Whether there are no peaks yet.
    pub fn is_empty(&self) -> bool {
        self.levels[0].is_empty()
    }

    /// Frames of audio described (rounded up to whole peaks).
    pub fn frames(&self) -> Frames {
        self.len() as Frames * self.frames_per_peak as Frames
    }

    /// Append newly read peaks and update the coarser levels.
    pub fn extend(&mut self, peaks: &[Peak]) {
        self.levels[0].extend_from_slice(peaks);
        let mut level = 0;
        loop {
            // A coarser entry exists for every FULL group of FACTOR entries below it.
            let complete = self.levels[level].len() / Self::FACTOR;
            if complete == 0 {
                break;
            }
            if self.levels.len() == level + 1 {
                self.levels.push(Vec::new());
            }
            let have = self.levels[level + 1].len();
            if have >= complete {
                break;
            }
            let (below, above) = self.levels.split_at_mut(level + 1);
            let src = &below[level];
            let dst = &mut above[0];
            for group in have..complete {
                let chunk = &src[group * Self::FACTOR..(group + 1) * Self::FACTOR];
                dst.push(
                    chunk
                        .iter()
                        .copied()
                        .reduce(Peak::merge)
                        .unwrap_or(Peak::SILENCE),
                );
            }
            level += 1;
        }
    }

    /// The envelope of the frames `start .. start + frames` (relative to the start of
    /// the audio), or `None` when the range holds no recorded audio.
    pub fn range(&self, start: Frames, frames: Frames) -> Option<Peak> {
        if frames == 0 || self.is_empty() {
            return None;
        }
        let fpp = self.frames_per_peak as Frames;
        let first = (start / fpp) as usize;
        let last = ((start + frames - 1) / fpp) as usize; // inclusive
        let end = (last + 1).min(self.len()); // exclusive
        if first >= end {
            return None;
        }
        let mut acc: Option<Peak> = None;
        let mut add = |p: Peak| acc = Some(acc.map_or(p, |a| a.merge(p)));
        // Walk the range using the coarsest aligned blocks available.
        let mut i = first;
        while i < end {
            let mut level = 0usize;
            let mut span = 1usize;
            while level + 1 < self.levels.len() {
                let next_span = span * Self::FACTOR;
                if i.is_multiple_of(next_span)
                    && i + next_span <= end
                    && i / next_span < self.levels[level + 1].len()
                {
                    level += 1;
                    span = next_span;
                } else {
                    break;
                }
            }
            add(self.levels[level][i / span]);
            i += span;
        }
        acc
    }

    /// Fill `out` with one entry per pixel column for a view that starts at frame
    /// `start` (may be negative: before the audio begins) and shows `frames_per_column`
    /// frames per column. Columns without audio are `None`.
    pub fn columns(
        &self,
        start: i64,
        frames_per_column: f64,
        columns: usize,
        out: &mut Vec<Option<Peak>>,
    ) {
        out.clear();
        out.reserve(columns);
        let fpc = frames_per_column.max(f64::MIN_POSITIVE);
        for c in 0..columns {
            let a = start as f64 + c as f64 * fpc;
            let b = start as f64 + (c + 1) as f64 * fpc;
            if b <= 0.0 {
                out.push(None);
                continue;
            }
            let from = a.max(0.0).floor() as Frames;
            let to = (b.ceil() as Frames).max(from + 1);
            out.push(self.range(from, to - from));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peaks_of(samples: &[f32], fpp: u32) -> Vec<Peak> {
        let mut acc = PeakAccumulator::new(fpp);
        let mut out = Vec::new();
        acc.push(samples, &mut out);
        acc.flush(&mut out);
        out
    }

    #[test]
    fn peak_path_follows_the_audio_name() {
        assert_eq!(
            peak_path_for("Audio/012_Snare Top_T001.wav"),
            "Peaks/012_Snare Top_T001.olpk"
        );
        assert_eq!(peak_path_for("noext"), "Peaks/noext.olpk");
        assert_eq!(peak_path_for("Audio/a.b.wav"), "Peaks/a.b.olpk");
    }

    #[test]
    fn accumulator_tracks_min_and_max_per_block() {
        let p = peaks_of(&[0.5, -0.25, 0.0, 1.0, -1.0, 0.1, 0.2], 3);
        assert_eq!(p.len(), 3);
        assert_eq!(
            p[0],
            Peak {
                min: to_i16(-0.25),
                max: to_i16(0.5)
            }
        );
        assert_eq!(
            p[1],
            Peak {
                min: -32_767,
                max: 32_767
            }
        );
        // The final partial block is flushed too.
        assert_eq!(
            p[2],
            Peak {
                min: to_i16(0.2),
                max: to_i16(0.2)
            }
        );
    }

    #[test]
    fn blocks_do_not_leak_into_each_other_and_bad_samples_are_harmless() {
        // An all-positive block must not report min 0; a NaN sample counts as silence;
        // out-of-range input saturates instead of overflowing.
        let p = peaks_of(&[0.5, 0.6, f32::NAN, 0.25, 3.0, -9.0], 2);
        assert_eq!(
            p[0],
            Peak {
                min: to_i16(0.5),
                max: to_i16(0.6)
            }
        );
        assert_eq!(
            p[1],
            Peak {
                min: 0,
                max: to_i16(0.25)
            }
        );
        assert_eq!(
            p[2],
            Peak {
                min: -32_767,
                max: 32_767
            }
        );
    }

    #[test]
    fn file_round_trip_and_live_growth() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.olpk");
        let mut w = PeakWriter::create(&path, 48_000, 4).unwrap();
        w.write(&[0.1; 10]); // two full peaks, two frames pending
        w.flush().unwrap();

        let mut r = PeakReader::open(&path).unwrap();
        assert_eq!((r.sample_rate(), r.frames_per_peak()), (48_000, 4));
        let mut got = Vec::new();
        assert_eq!(r.read_new(&mut got).unwrap(), 2);
        assert_eq!(r.read_new(&mut got).unwrap(), 0);

        w.write(&[-0.5; 6]); // completes the third peak and a fourth
        w.flush().unwrap();
        assert_eq!(r.read_new(&mut got).unwrap(), 2);
        assert_eq!(
            got[2],
            Peak {
                min: to_i16(-0.5),
                max: to_i16(0.1)
            }
        );

        w.write(&[0.9; 1]);
        w.finish().unwrap(); // partial final peak
        assert_eq!(r.read_new(&mut got).unwrap(), 1);
        assert_eq!(got.len(), 5);
        assert_eq!(
            got[4],
            Peak {
                min: to_i16(0.9),
                max: to_i16(0.9)
            }
        );
    }

    #[test]
    fn torn_tail_and_bad_files_are_tolerated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.olpk");
        let mut w = PeakWriter::create(&path, 48_000, 2).unwrap();
        w.write(&[0.5; 4]);
        w.finish().unwrap();
        // A crash in the middle of a pair leaves 1-3 stray bytes.
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&[1, 2, 3])
            .unwrap();
        let mut got = Vec::new();
        assert_eq!(
            PeakReader::open(&path).unwrap().read_new(&mut got).unwrap(),
            2
        );

        let bad = dir.path().join("bad.olpk");
        std::fs::write(&bad, b"RIFFxxxxWAVEfmt 0000").unwrap();
        assert!(PeakReader::open(&bad).is_err());
        std::fs::write(&bad, b"OL").unwrap();
        assert!(PeakReader::open(&bad).is_err());
    }

    #[test]
    fn a_rebuilt_shorter_file_restarts_the_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.olpk");
        let mut w = PeakWriter::create(&path, 48_000, 1).unwrap();
        w.write(&[0.5; 8]);
        w.finish().unwrap();
        let mut r = PeakReader::open(&path).unwrap();
        let mut got = Vec::new();
        assert_eq!(r.read_new(&mut got).unwrap(), 8);
        let mut w = PeakWriter::create(&path, 48_000, 1).unwrap();
        w.write(&[0.25; 3]);
        w.finish().unwrap();
        got.clear();
        assert_eq!(r.read_new(&mut got).unwrap(), 3);
    }

    /// Reference implementation: scan level 0 only.
    fn brute(peaks: &[Peak], fpp: u64, start: u64, frames: u64) -> Option<Peak> {
        if frames == 0 {
            return None;
        }
        let first = (start / fpp) as usize;
        let last = ((start + frames - 1) / fpp) as usize;
        peaks
            .iter()
            .skip(first)
            .take(last + 1 - first)
            .copied()
            .reduce(Peak::merge)
    }

    #[test]
    fn pyramid_matches_a_brute_force_scan() {
        // Deterministic pseudo-random peaks.
        let mut x = 12_345u32;
        let mut peaks = Vec::new();
        for _ in 0..5_000 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let a = (x >> 16) as i16;
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let b = (x >> 16) as i16;
            peaks.push(Peak {
                min: a.min(b),
                max: a.max(b),
            });
        }
        let fpp = 16u64;
        // Extending in uneven pieces must give the same pyramid as building at once.
        let mut grown = PeakPyramid::new(fpp as u32);
        for chunk in peaks.chunks(37) {
            grown.extend(chunk);
        }
        let whole = PeakPyramid::from_peaks(fpp as u32, &peaks);
        assert_eq!(grown.len(), 5_000);
        assert_eq!(grown.frames(), 80_000);
        for (start, frames) in [
            (0u64, 1u64),
            (0, 16),
            (0, 80_000),
            (15, 2),
            (16 * 8, 16 * 64),
            (16 * 7, 16 * 500 + 3),
            (33_333, 12_345),
            (79_999, 1),
            (79_000, 50_000), // runs past the end
        ] {
            let want = brute(&peaks, fpp, start, frames);
            assert_eq!(whole.range(start, frames), want, "whole {start}+{frames}");
            assert_eq!(grown.range(start, frames), want, "grown {start}+{frames}");
        }
        assert_eq!(whole.range(80_000, 10), None);
        assert_eq!(whole.range(5, 0), None);
        assert_eq!(PeakPyramid::new(16).range(0, 100), None);
    }

    #[test]
    fn columns_cover_before_inside_and_after_the_audio() {
        let peaks: Vec<Peak> = (0..10)
            .map(|i| Peak {
                min: -(i as i16) - 1,
                max: i as i16 + 1,
            })
            .collect();
        let p = PeakPyramid::from_peaks(10, &peaks); // 100 frames of audio
        let mut cols = Vec::new();
        // 20 frames per column, starting 40 frames before the audio.
        p.columns(-40, 20.0, 9, &mut cols);
        assert_eq!(cols.len(), 9);
        assert_eq!(cols[0], None);
        assert_eq!(cols[1], None);
        assert_eq!(cols[2], Some(Peak { min: -2, max: 2 })); // frames 0..20 = peaks 0,1
        assert_eq!(cols[6], Some(Peak { min: -10, max: 10 })); // frames 80..100
        assert_eq!(cols[7], None); // past the end
        // Zoomed in: several columns per peak repeat that peak.
        p.columns(0, 2.5, 4, &mut cols);
        assert!(cols.iter().all(|c| *c == Some(Peak { min: -1, max: 1 })));
    }
}
