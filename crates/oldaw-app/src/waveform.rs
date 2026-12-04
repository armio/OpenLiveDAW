//! Where the arrange view gets its waveforms from.
//!
//! A [`WaveformSource`] hands out one shared, growable [`Waveform`] (a peak pyramid) per
//! clip, a clip being the file of one track in one take. Two sources exist:
//!
//! - [`FileWaveforms`] reads the recorder's peak files (`<session>/Peaks/*.olpk`). Asking
//!   for a waveform never touches the disk: it registers the wish and returns what is in
//!   memory. The reading happens in [`WaveformSource::service`], which the view runs on the
//!   background executor about four times per second, so a take being recorded grows live.
//! - [`SyntheticWaveforms`] invents deterministic, programme-like envelopes for the demo
//!   engine, which writes no files.
//!
//! A missing or damaged peak file is never an error: the clip is drawn without a waveform.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use oldaw_core::peaks::{Peak, PeakPyramid, PeakReader, peak_path_for};
use oldaw_core::{Frames, TakeId, TrackId};

/// How many pyramids a source keeps in memory (least recently drawn go first).
pub const CACHE_CAPACITY: usize = 64;
/// How often the view runs [`WaveformSource::service`].
pub const SERVICE_INTERVAL: Duration = Duration::from_millis(250);
/// A peak file that could not be opened is tried again after this long while its take is
/// being recorded (the recorder may not have created it yet) ...
const RETRY_GROWING: Duration = Duration::from_millis(500);
/// ... and after this long otherwise.
const RETRY_IDLE: Duration = Duration::from_secs(5);
/// Frames per peak of the synthetic waveforms.
pub const SYNTHETIC_FRAMES_PER_PEAK: u32 = 2048;

/// The peaks of one clip, shared between the source (which extends it) and the painter.
#[derive(Debug)]
pub struct Waveform {
    pyramid: RwLock<PeakPyramid>,
}

impl Waveform {
    pub fn new(frames_per_peak: u32) -> Self {
        Waveform {
            pyramid: RwLock::new(PeakPyramid::new(frames_per_peak)),
        }
    }

    /// Read the pyramid.
    pub fn with<R>(&self, f: impl FnOnce(&PeakPyramid) -> R) -> R {
        match self.pyramid.read() {
            Ok(guard) => f(&guard),
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }

    /// Number of level-0 peaks. It changes whenever the waveform grew.
    pub fn len(&self) -> usize {
        self.with(|p| p.len())
    }

    /// Append peaks.
    pub fn extend(&self, peaks: &[Peak]) {
        if peaks.is_empty() {
            return;
        }
        match self.pyramid.write() {
            Ok(mut guard) => guard.extend(peaks),
            Err(poisoned) => poisoned.into_inner().extend(peaks),
        }
    }
}

/// The clip a waveform is wanted for.
#[derive(Clone, Copy, Debug)]
pub struct ClipRequest<'a> {
    pub take: TakeId,
    pub track: TrackId,
    /// Session-relative path of the audio file (`TakeFile::path`).
    pub audio_path: &'a str,
    /// Length of the clip so far.
    pub frames: Frames,
    /// The take is being recorded: the waveform keeps growing.
    pub recording: bool,
}

/// Hands out waveforms for clips on screen.
pub trait WaveformSource: Send + Sync {
    /// The session changed (or closed): forget everything.
    fn set_session_dir(&self, dir: Option<&Path>);

    /// The waveform of a clip, if it is in memory. Cheap and non-blocking: call it for
    /// every clip on screen, every frame.
    fn waveform(&self, clip: &ClipRequest) -> Option<Arc<Waveform>>;

    /// Do the blocking work (open files, read what a growing file gained). Runs off the UI
    /// thread. Returns whether anything changed, so the view knows to repaint.
    fn service(&self) -> bool;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

type ClipKey = (TakeId, TrackId);

/// Drop the least recently used entries beyond `capacity`.
fn evict<V>(map: &mut HashMap<ClipKey, V>, capacity: usize, last_used: impl Fn(&V) -> u64) {
    while map.len() > capacity {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| last_used(v))
            .map(|(k, _)| *k)
        else {
            break;
        };
        map.remove(&oldest);
    }
}

// ---------------------------------------------------------------------------- files

struct FileEntry {
    path: PathBuf,
    waveform: Option<Arc<Waveform>>,
    /// Kept open while the file may still grow.
    reader: Option<PeakReader>,
    growing: bool,
    last_used: u64,
    /// Do not try to open before this time.
    retry_at: Option<Instant>,
}

#[derive(Default)]
struct FileInner {
    dir: Option<PathBuf>,
    /// Bumped whenever the session changes, so late results of an old session are dropped.
    generation: u64,
    entries: HashMap<ClipKey, FileEntry>,
    clock: u64,
}

/// Waveforms read from the peak files the recorder writes beside the audio.
#[derive(Default)]
pub struct FileWaveforms {
    inner: Mutex<FileInner>,
}

impl FileWaveforms {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    fn cached(&self) -> usize {
        lock(&self.inner).entries.len()
    }
}

/// One piece of blocking work, taken out of the cache so the lock is not held meanwhile.
struct FileJob {
    key: ClipKey,
    path: PathBuf,
    reader: Option<PeakReader>,
    waveform: Option<Arc<Waveform>>,
    growing: bool,
}

impl WaveformSource for FileWaveforms {
    fn set_session_dir(&self, dir: Option<&Path>) {
        let mut inner = lock(&self.inner);
        if inner.dir.as_deref() != dir {
            inner.dir = dir.map(Path::to_path_buf);
            inner.generation += 1;
            inner.entries.clear();
        }
    }

    fn waveform(&self, clip: &ClipRequest) -> Option<Arc<Waveform>> {
        let mut inner = lock(&self.inner);
        let dir = inner.dir.clone()?;
        inner.clock += 1;
        let clock = inner.clock;
        let entry = inner
            .entries
            .entry((clip.take, clip.track))
            .or_insert_with(|| FileEntry {
                path: dir.join(peak_path_for(clip.audio_path)),
                waveform: None,
                reader: None,
                growing: clip.recording,
                last_used: clock,
                retry_at: None,
            });
        entry.growing = clip.recording;
        entry.last_used = clock;
        entry.waveform.clone()
    }

    fn service(&self) -> bool {
        let now = Instant::now();
        let (generation, mut jobs) = {
            let mut inner = lock(&self.inner);
            evict(&mut inner.entries, CACHE_CAPACITY, |e| e.last_used);
            let jobs: Vec<FileJob> = inner
                .entries
                .iter_mut()
                .filter(|(_, e)| match (&e.waveform, &e.reader) {
                    // Open: read to the end, once more after the take finished.
                    (_, Some(_)) => true,
                    // Not opened yet.
                    (None, None) => e.retry_at.is_none_or(|at| now >= at),
                    // Complete and read.
                    (Some(_), None) => false,
                })
                .map(|(key, e)| FileJob {
                    key: *key,
                    path: e.path.clone(),
                    reader: e.reader.take(),
                    waveform: e.waveform.clone(),
                    growing: e.growing,
                })
                .collect();
            (inner.generation, jobs)
        };
        if jobs.is_empty() {
            return false;
        }

        let mut changed = false;
        let mut buffer = Vec::new();
        for job in &mut jobs {
            if job.reader.is_none() {
                job.reader = PeakReader::open(&job.path).ok();
            }
            let Some(reader) = job.reader.as_mut() else {
                continue;
            };
            buffer.clear();
            match reader.read_new(&mut buffer) {
                Ok(_) => {
                    let waveform = job
                        .waveform
                        .get_or_insert_with(|| Arc::new(Waveform::new(reader.frames_per_peak())));
                    waveform.extend(&buffer);
                    changed |= !buffer.is_empty();
                }
                Err(_) => job.reader = None,
            }
        }

        let mut inner = lock(&self.inner);
        if inner.generation != generation {
            return false;
        }
        for job in jobs {
            let Some(entry) = inner.entries.get_mut(&job.key) else {
                continue;
            };
            if job.waveform.is_none() {
                let wait = if entry.growing {
                    RETRY_GROWING
                } else {
                    RETRY_IDLE
                };
                entry.retry_at = Some(now + wait);
                continue;
            }
            changed |= entry.waveform.is_none();
            entry.waveform = job.waveform;
            // `job.growing` is what was true BEFORE this read: when the take has finished
            // since, the reader stays for one more pass, which picks up the tail.
            entry.reader = if job.growing || entry.growing {
                job.reader
            } else {
                None
            };
            if entry.growing && entry.reader.is_none() {
                entry.retry_at = Some(now + RETRY_GROWING);
            }
        }
        changed
    }
}

// ------------------------------------------------------------------------ synthetic

struct SyntheticEntry {
    waveform: Arc<Waveform>,
    last_used: u64,
}

#[derive(Default)]
struct SyntheticInner {
    entries: HashMap<ClipKey, SyntheticEntry>,
    clock: u64,
}

/// Invented waveforms for the demo engine: the same clip always looks the same, and a clip
/// that grows keeps what it already showed.
#[derive(Default)]
pub struct SyntheticWaveforms {
    inner: Mutex<SyntheticInner>,
}

impl SyntheticWaveforms {
    pub fn new() -> Self {
        Self::default()
    }
}

impl WaveformSource for SyntheticWaveforms {
    fn set_session_dir(&self, _dir: Option<&Path>) {
        lock(&self.inner).entries.clear();
    }

    fn waveform(&self, clip: &ClipRequest) -> Option<Arc<Waveform>> {
        let mut inner = lock(&self.inner);
        inner.clock += 1;
        let clock = inner.clock;
        let entry = inner
            .entries
            .entry((clip.take, clip.track))
            .or_insert_with(|| SyntheticEntry {
                waveform: Arc::new(Waveform::new(SYNTHETIC_FRAMES_PER_PEAK)),
                last_used: clock,
            });
        entry.last_used = clock;
        let waveform = entry.waveform.clone();
        let want = clip.frames.div_ceil(SYNTHETIC_FRAMES_PER_PEAK as Frames) as usize;
        let have = waveform.len();
        if want > have {
            let fresh: Vec<Peak> = (have..want)
                .map(|index| synthetic_peak(clip.take, clip.track, index as u64))
                .collect();
            waveform.extend(&fresh);
        }
        evict(&mut inner.entries, CACHE_CAPACITY * 2, |e| e.last_used);
        Some(waveform)
    }

    fn service(&self) -> bool {
        false
    }
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// A number in `0.0..1.0` from a hash.
fn unit(hash: u64) -> f64 {
    (hash >> 11) as f64 / (1u64 << 53) as f64
}

/// Smooth noise in `0.0..1.0` along `x` (one random value per integer, eased in between).
fn smooth(seed: u64, x: f64) -> f64 {
    let cell = x.floor();
    let t = x - cell;
    let t = t * t * (3.0 - 2.0 * t);
    let a = unit(mix64(seed ^ (cell as i64 as u64)));
    let b = unit(mix64(seed ^ ((cell as i64 + 1) as u64)));
    a + (b - a) * t
}

/// Peak number `index` of the invented waveform of a clip. A pure function of its
/// arguments: that is what makes the demo waveforms stable while they grow.
pub fn synthetic_peak(take: TakeId, track: TrackId, index: u64) -> Peak {
    let take_seed = mix64(0x7A6B_0000 ^ take.0 as u64);
    let seed = mix64(take_seed ^ ((track.0 as u64) << 20));
    let secs = index as f64 * SYNTHETIC_FRAMES_PER_PEAK as f64 / 48_000.0;

    // Songs with a quiet gap between them, the same for every track of the take.
    let song_len = 150.0 + 120.0 * unit(mix64(take_seed ^ 1));
    let gap_len = 8.0 + 14.0 * unit(mix64(take_seed ^ 2));
    let in_cycle = secs % (song_len + gap_len);
    let song_gain = if in_cycle < song_len {
        // A short fade at both ends, and a level that drifts with the arrangement.
        let edge = (in_cycle.min(song_len - in_cycle) / 1.5).min(1.0);
        edge * (0.55 + 0.45 * smooth(take_seed ^ 3, secs / 23.0))
    } else {
        0.0
    };

    let tempo = 84.0 + 60.0 * unit(mix64(take_seed ^ 4));
    let beat = secs * tempo / 60.0;
    let level = 0.35 + 0.55 * unit(mix64(seed ^ 5));
    let shape = match seed % 4 {
        // Drum-like: a hit on every beat (or half beat) that dies away.
        0 => {
            let division = if seed & 16 == 0 { 1.0 } else { 2.0 };
            let phase = (beat * division).fract();
            let accent = 0.6 + 0.4 * unit(mix64(seed ^ (beat * division) as u64));
            accent * (-phase * (5.0 + 9.0 * unit(mix64(seed ^ 6)))).exp()
        }
        // Bass-like: sustained notes, re-struck every beat.
        1 => 0.55 + 0.45 * (-(beat.fract()) * 1.5).exp() * smooth(seed ^ 7, beat / 4.0),
        // Voice-like: phrases with pauses.
        2 => {
            let phrase = smooth(seed ^ 8, secs / 3.5);
            if phrase > 0.42 {
                (phrase - 0.42) / 0.58 * (0.5 + 0.5 * smooth(seed ^ 9, secs * 3.0))
            } else {
                0.0
            }
        }
        // Pad-like: slow swells.
        _ => 0.35 + 0.65 * smooth(seed ^ 10, secs / 6.0),
    };

    let floor = 0.004;
    let envelope = (floor + song_gain * level * shape).min(1.0);
    let n = mix64(seed ^ index.wrapping_mul(0x2545_F491_4F6C_DD1D));
    let up = envelope * (0.7 + 0.3 * unit(n));
    let down = envelope * (0.7 + 0.3 * unit(mix64(n)));
    Peak {
        min: -((down * 32_767.0) as i16),
        max: (up * 32_767.0) as i16,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_core::peaks::PeakWriter;

    fn request(take: u32, track: u32, frames: Frames, recording: bool) -> ClipRequest<'static> {
        ClipRequest {
            take: TakeId(take),
            track: TrackId(track),
            audio_path: "Audio/001_Kick_T001.wav",
            frames,
            recording,
        }
    }

    fn peaks_of(waveform: &Waveform) -> Vec<Option<Peak>> {
        waveform.with(|p| {
            let mut out = Vec::new();
            p.columns(0, p.frames_per_peak() as f64, p.len(), &mut out);
            out
        })
    }

    #[test]
    fn synthetic_waveforms_are_deterministic() {
        let (a, b) = (SyntheticWaveforms::new(), SyntheticWaveforms::new());
        let wa = a.waveform(&request(2, 7, 48_000 * 60, false)).unwrap();
        let wb = b.waveform(&request(2, 7, 48_000 * 60, false)).unwrap();
        assert_eq!(wa.len(), (48_000u64 * 60).div_ceil(2048) as usize);
        assert_eq!(peaks_of(&wa), peaks_of(&wb));
        // Another track of the same take, and the same track in another take, differ.
        let other_track = a.waveform(&request(2, 8, 48_000 * 60, false)).unwrap();
        let other_take = a.waveform(&request(3, 7, 48_000 * 60, false)).unwrap();
        assert_ne!(peaks_of(&wa), peaks_of(&other_track));
        assert_ne!(peaks_of(&wa), peaks_of(&other_take));
    }

    #[test]
    fn synthetic_waveforms_grow_without_changing_what_was_shown() {
        let growing = SyntheticWaveforms::new();
        let short = growing.waveform(&request(1, 1, 48_000 * 5, true)).unwrap();
        let before = peaks_of(&short);
        let long = growing.waveform(&request(1, 1, 48_000 * 20, true)).unwrap();
        assert!(Arc::ptr_eq(&short, &long), "the same shared pyramid grows");
        let after = peaks_of(&long);
        assert!(after.len() > before.len());
        assert_eq!(&after[..before.len()], &before[..]);
        // Grown in two steps or made in one go: the same picture.
        let direct = SyntheticWaveforms::new()
            .waveform(&request(1, 1, 48_000 * 20, false))
            .unwrap();
        assert_eq!(after, peaks_of(&direct));
        // A shorter request never shrinks it.
        let again = growing.waveform(&request(1, 1, 48_000, true)).unwrap();
        assert_eq!(again.len(), after.len());
    }

    #[test]
    fn synthetic_peaks_look_like_audio() {
        let mut loud = 0;
        for index in 0..4_000u64 {
            let p = synthetic_peak(TakeId(1), TrackId(3), index);
            assert!(p.min <= 0 && p.max >= 0, "the envelope straddles zero");
            assert!(p.max > 0, "never empty where there is audio");
            if p.max > 3_000 {
                loud += 1;
            }
        }
        assert!(loud > 200, "there is programme, not only the noise floor");
    }

    #[test]
    fn synthetic_cache_is_bounded_and_cleared_with_the_session() {
        let source = SyntheticWaveforms::new();
        for track in 0..(CACHE_CAPACITY as u32 * 3) {
            source.waveform(&request(1, track, 48_000, false));
        }
        assert_eq!(lock(&source.inner).entries.len(), CACHE_CAPACITY * 2);
        source.set_session_dir(None);
        assert_eq!(lock(&source.inner).entries.len(), 0);
    }

    fn write_peaks(dir: &Path, seconds: usize) -> PeakWriter {
        std::fs::create_dir_all(dir.join("Peaks")).unwrap();
        let mut writer =
            PeakWriter::create(&dir.join("Peaks/001_Kick_T001.olpk"), 48_000, 1024).unwrap();
        writer.write(&vec![0.5; 48_000 * seconds]);
        writer.flush().unwrap();
        writer
    }

    #[test]
    fn file_waveforms_load_in_service_not_in_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let _writer = write_peaks(dir.path(), 2);
        let source = FileWaveforms::new();
        assert!(
            source.waveform(&request(1, 1, 96_000, false)).is_none(),
            "no session directory yet"
        );
        source.set_session_dir(Some(dir.path()));
        assert!(
            source.waveform(&request(1, 1, 96_000, false)).is_none(),
            "asking never reads the disk"
        );
        assert!(source.service(), "the file was read");
        let waveform = source.waveform(&request(1, 1, 96_000, false)).unwrap();
        assert_eq!(waveform.len(), 96_000 / 1024);
        let top = waveform.with(|p| p.range(0, 48_000)).unwrap();
        assert!((top.max_f32() - 0.5).abs() < 0.01);
        assert!(!source.service(), "a finished take is read once");
    }

    #[test]
    fn a_take_being_recorded_grows_and_is_finished_with_one_last_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = write_peaks(dir.path(), 1);
        let source = FileWaveforms::new();
        source.set_session_dir(Some(dir.path()));
        source.waveform(&request(1, 1, 48_000, true));
        source.service();
        let waveform = source.waveform(&request(1, 1, 48_000, true)).unwrap();
        let first = waveform.len();
        assert_eq!(first, 48_000 / 1024);

        writer.write(&vec![0.25; 48_000]);
        writer.flush().unwrap();
        assert!(source.service());
        assert!(waveform.len() > first, "the shared pyramid grew in place");
        let second = waveform.len();

        // The take stops: what was written after the last poll is still picked up.
        writer.write(&vec![0.25; 48_000]);
        writer.finish().unwrap();
        source.waveform(&request(1, 1, 144_000, false));
        assert!(source.service());
        assert!(waveform.len() > second);
        assert!(!source.service(), "then the file is closed");
    }

    #[test]
    fn a_missing_or_damaged_peak_file_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let source = FileWaveforms::new();
        source.set_session_dir(Some(dir.path()));
        assert!(source.waveform(&request(1, 1, 48_000, false)).is_none());
        assert!(!source.service());
        assert!(source.waveform(&request(1, 1, 48_000, false)).is_none());
        // Not retried on every pass.
        let _writer = write_peaks(dir.path(), 1);
        assert!(!source.service());

        std::fs::write(
            dir.path().join("Peaks/002_Bad_T001.olpk"),
            b"not a peak file",
        )
        .unwrap();
        let bad = ClipRequest {
            audio_path: "Audio/002_Bad_T001.wav",
            ..request(1, 2, 48_000, false)
        };
        assert!(source.waveform(&bad).is_none());
        source.service();
        assert!(source.waveform(&bad).is_none());
    }

    #[test]
    fn file_cache_is_bounded_and_dropped_when_the_session_changes() {
        let dir = tempfile::tempdir().unwrap();
        let _writer = write_peaks(dir.path(), 1);
        let source = FileWaveforms::new();
        source.set_session_dir(Some(dir.path()));
        for track in 0..(CACHE_CAPACITY as u32 + 40) {
            source.waveform(&request(1, track, 48_000, false));
        }
        source.service();
        assert_eq!(source.cached(), CACHE_CAPACITY);
        // The most recently requested clip survived.
        assert!(
            source
                .waveform(&request(1, CACHE_CAPACITY as u32 + 39, 48_000, false))
                .is_some()
        );
        source.set_session_dir(Some(dir.path()));
        assert_eq!(source.cached(), CACHE_CAPACITY, "same session: kept");
        source.set_session_dir(None);
        assert_eq!(source.cached(), 0);
    }
}
