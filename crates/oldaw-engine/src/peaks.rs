//! Rebuilding waveform peak files in the background.
//!
//! Peak files (see [`oldaw_core::peaks`]) are written by the writer thread while a
//! take is recorded. They are only a cache, so they can be missing (deleted, a
//! session copied without them), stale (the audio was repaired after a crash) or
//! unreadable. This module regenerates such files from the audio on a thread of its
//! own, at low priority, so that it never competes with recording:
//!
//! * the control thread hands over lists of [`RebuildJob`]s for takes that are
//!   closed, never for the take being recorded;
//! * the thread pauses while a take is being recorded and stops within a fraction
//!   of a second when the session is closed or the engine shuts down;
//! * a file is built under a temporary name and renamed into place, so a reader
//!   never takes a half-built file for a complete one.

use crossbeam_channel::{Receiver, Sender};
use oldaw_bwf::BwfReader;
use oldaw_core::peaks::{DEFAULT_FRAMES_PER_PEAK, PeakReader, PeakWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Frames read from the audio file between two looks at the stop flag.
const CHUNK_FRAMES: usize = 32_768;
/// How often a paused job looks whether it may go on.
const PAUSE_POLL: Duration = Duration::from_millis(20);
/// Bytes before the first pair of a peak file (see [`oldaw_core::peaks`]).
const PEAK_HEADER_LEN: u64 = 16;
/// Bytes per min/max pair of a peak file.
const PEAK_PAIR_LEN: u64 = 4;

/// One peak file to check and, if needed, regenerate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RebuildJob {
    /// Absolute path of the audio file.
    pub audio: PathBuf,
    /// Absolute path of its peak file.
    pub peaks: PathBuf,
    /// Frames of the audio file the session refers to.
    pub frames: u64,
}

/// What happened to one job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The peak file was already complete.
    UpToDate,
    Rebuilt,
    /// Stopped before the file was complete; nothing was put in place.
    Cancelled,
}

struct Control {
    /// Jobs of an older generation are dropped: bumped by `cancel` and at exit.
    generation: AtomicU64,
    /// Set while a take is being recorded.
    paused: AtomicBool,
}

/// Handle of the rebuild thread. Dropping it stops the thread and waits for it.
pub(crate) struct PeakRebuilder {
    tx: Option<Sender<(u64, Vec<RebuildJob>)>>,
    control: Arc<Control>,
    join: Option<JoinHandle<()>>,
}

impl PeakRebuilder {
    pub fn spawn() -> std::io::Result<PeakRebuilder> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let control = Arc::new(Control {
            generation: AtomicU64::new(0),
            paused: AtomicBool::new(false),
        });
        let thread_control = control.clone();
        let join = std::thread::Builder::new()
            .name("oldaw-peaks".into())
            .spawn(move || run(rx, thread_control))?;
        Ok(PeakRebuilder {
            tx: Some(tx),
            control,
            join: Some(join),
        })
    }

    /// Queue peak files to be checked. Returns at once.
    pub fn submit(&self, jobs: Vec<RebuildJob>) {
        if jobs.is_empty() {
            return;
        }
        if let Some(tx) = &self.tx {
            let generation = self.control.generation.load(Ordering::Acquire);
            let _ = tx.send((generation, jobs));
        }
    }

    /// Forget everything queued and stop the file being rebuilt (the session is
    /// being closed). Returns at once; the thread lets go of its files within one
    /// chunk of audio.
    pub fn cancel(&self) {
        self.control.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Hold the work back while a take is being recorded.
    pub fn set_paused(&self, paused: bool) {
        self.control.paused.store(paused, Ordering::Release);
    }
}

impl Drop for PeakRebuilder {
    fn drop(&mut self) {
        self.cancel();
        self.tx = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run(rx: Receiver<(u64, Vec<RebuildJob>)>, control: Arc<Control>) {
    lower_thread_priority();
    // Ends when the handle is dropped.
    while let Ok((generation, jobs)) = rx.recv() {
        let current = || control.generation.load(Ordering::Acquire) == generation;
        let mut rebuilt = 0usize;
        let mut failed = 0usize;
        for job in &jobs {
            // Wait out a recording; give up when the session goes away meanwhile.
            let keep_going = || {
                while current() && control.paused.load(Ordering::Acquire) {
                    std::thread::sleep(PAUSE_POLL);
                }
                current()
            };
            if !keep_going() {
                break;
            }
            match rebuild_if_needed(job, &keep_going) {
                Ok(Outcome::Rebuilt) => rebuilt += 1,
                Ok(Outcome::UpToDate) => {}
                Ok(Outcome::Cancelled) => break,
                Err(e) => {
                    // One line per batch: a read-only folder fails for every file.
                    if failed == 0 {
                        log::warn!(
                            "could not rebuild the waveform peaks {}: {e} (the audio is not \
                             affected)",
                            job.peaks.display()
                        );
                    }
                    failed += 1;
                }
            }
        }
        if rebuilt > 0 || failed > 0 {
            log::info!("waveform peaks: {rebuilt} file(s) rebuilt, {failed} could not be written");
        }
    }
}

/// Number of peaks that describe `frames` frames.
fn pairs_for(frames: u64, frames_per_peak: u32) -> u64 {
    frames.div_ceil(frames_per_peak.max(1) as u64)
}

/// Whether `path` is a readable peak file made for `sample_rate` that covers exactly
/// `frames` frames.
fn is_complete(path: &Path, sample_rate: u32, frames: u64) -> bool {
    let Ok(reader) = PeakReader::open(path) else {
        return false;
    };
    if reader.sample_rate() != sample_rate || reader.frames_per_peak() != DEFAULT_FRAMES_PER_PEAK {
        return false;
    }
    let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else {
        return false;
    };
    // The pair count comes from the file length; a torn tail does not count.
    let pairs = len.saturating_sub(PEAK_HEADER_LEN) / PEAK_PAIR_LEN;
    pairs == pairs_for(frames, DEFAULT_FRAMES_PER_PEAK)
}

fn temporary_path(peaks: &Path) -> PathBuf {
    let mut name = peaks.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    peaks.with_file_name(name)
}

/// Check one peak file and regenerate it from the audio when it is missing,
/// unreadable or does not cover the audio. `keep_going` is asked between chunks; when
/// it says no, the half-built file is removed and the existing one is left alone.
pub(crate) fn rebuild_if_needed(
    job: &RebuildJob,
    keep_going: &dyn Fn() -> bool,
) -> Result<Outcome, String> {
    let mut audio = BwfReader::open(&job.audio).map_err(|e| e.to_string())?;
    let spec = audio.spec();
    // Never describe more than the file holds, nor more than the session uses.
    let frames = job.frames.min(audio.frames());
    if is_complete(&job.peaks, spec.sample_rate, frames) {
        return Ok(Outcome::UpToDate);
    }

    if let Some(dir) = job.peaks.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = temporary_path(&job.peaks);
    let result = build(&mut audio, frames, &tmp, keep_going);
    match result {
        Ok(true) => match std::fs::rename(&tmp, &job.peaks) {
            Ok(()) => Ok(Outcome::Rebuilt),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e.to_string())
            }
        },
        Ok(false) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(Outcome::Cancelled)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Write the peaks of the first `frames` frames of `audio` to `path`. Returns
/// `false` when stopped early.
fn build(
    audio: &mut BwfReader,
    frames: u64,
    path: &Path,
    keep_going: &dyn Fn() -> bool,
) -> Result<bool, String> {
    let spec = audio.spec();
    let channels = (spec.channels as usize).max(1);
    let mut writer = PeakWriter::create(path, spec.sample_rate, DEFAULT_FRAMES_PER_PEAK)
        .map_err(|e| e.to_string())?;
    let mut interleaved = vec![0.0f32; CHUNK_FRAMES * channels];
    let mut mono = Vec::with_capacity(CHUNK_FRAMES);
    let mut done = 0u64;
    while done < frames {
        if !keep_going() {
            return Ok(false);
        }
        let want = (frames - done).min(CHUNK_FRAMES as u64) as usize;
        let got = audio
            .read_f32(done, &mut interleaved[..want * channels])
            .map_err(|e| e.to_string())?;
        if got == 0 {
            // The file is shorter than its header says: the rest is silence, so
            // that the peaks still line up with the take.
            interleaved[..want * channels].fill(0.0);
        }
        let got = if got == 0 { want } else { got };
        if channels == 1 {
            writer.write(&interleaved[..got]);
        } else {
            // The engine records mono files; of anything else, show the first channel.
            mono.clear();
            mono.extend(interleaved[..got * channels].iter().step_by(channels));
            writer.write(&mono);
        }
        writer.flush().map_err(|e| e.to_string())?;
        done += got as u64;
    }
    writer.finish().map_err(|e| e.to_string())?;
    Ok(true)
}

/// Make the calling thread a background thread: rebuilding peaks must never take
/// processor time or disk bandwidth from recording.
fn lower_thread_priority() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: plain system call without pointers. On Linux `who == 0` with
        // `PRIO_PROCESS` addresses the calling thread only.
        let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS as _, 0, 10) };
        if rc != 0 {
            log::debug!("the peak thread keeps normal priority");
        }
    }
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: plain system call without pointers. `PRIO_DARWIN_THREAD` with
        // `who == 0` puts the calling thread into the background band (low CPU
        // priority and throttled disk I/O).
        let rc = unsafe { libc::setpriority(libc::PRIO_DARWIN_THREAD, 0, libc::PRIO_DARWIN_BG) };
        if rc != 0 {
            log::debug!("the peak thread keeps normal priority");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_bwf::{BwfWriter, SampleFormat, SyncMode, WavSpec, WriterOptions};
    use oldaw_core::peaks::{Peak, PeakAccumulator};
    use std::cell::Cell;

    fn sample(i: u64) -> f32 {
        ((i % 2000) as f32 / 1000.0 - 1.0) * 0.9
    }

    /// A mono 24-bit file of `frames` frames; returns the samples as stored.
    fn audio_file(path: &Path, frames: u64) -> Vec<f32> {
        let mut w = BwfWriter::create(
            path,
            WavSpec::mono(48_000, SampleFormat::Pcm24),
            WriterOptions::default(),
        )
        .unwrap();
        let samples: Vec<f32> = (0..frames).map(sample).collect();
        w.write_f32(&samples).unwrap();
        w.finalize(SyncMode::None).unwrap();
        let mut reader = BwfReader::open(path).unwrap();
        let mut stored = vec![0.0; frames as usize];
        assert_eq!(reader.read_f32(0, &mut stored).unwrap(), frames as usize);
        stored
    }

    fn expected(samples: &[f32]) -> Vec<Peak> {
        let mut acc = PeakAccumulator::new(DEFAULT_FRAMES_PER_PEAK);
        let mut out = Vec::new();
        acc.push(samples, &mut out);
        acc.flush(&mut out);
        out
    }

    fn read_peaks(path: &Path) -> Vec<Peak> {
        let mut out = Vec::new();
        PeakReader::open(path).unwrap().read_new(&mut out).unwrap();
        out
    }

    fn job(dir: &Path, frames: u64) -> RebuildJob {
        RebuildJob {
            audio: dir.join("a.wav"),
            peaks: dir.join("Peaks").join("a.olpk"),
            frames,
        }
    }

    #[test]
    fn a_missing_short_or_damaged_peak_file_is_rebuilt_and_a_complete_one_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let frames = 100_000;
        let stored = audio_file(&tmp.path().join("a.wav"), frames);
        let job = job(tmp.path(), frames);
        let want = expected(&stored);
        assert_eq!(want.len() as u64, frames.div_ceil(1024));

        // Missing (and so is the folder).
        assert_eq!(rebuild_if_needed(&job, &|| true), Ok(Outcome::Rebuilt));
        assert_eq!(read_peaks(&job.peaks), want);
        assert!(!temporary_path(&job.peaks).exists());
        // Complete: left alone.
        assert_eq!(rebuild_if_needed(&job, &|| true), Ok(Outcome::UpToDate));

        // Shorter than the audio, as after a crash.
        let bytes = std::fs::read(&job.peaks).unwrap();
        std::fs::write(&job.peaks, &bytes[..16 + 4 * 10 + 3]).unwrap();
        assert_eq!(rebuild_if_needed(&job, &|| true), Ok(Outcome::Rebuilt));
        assert_eq!(read_peaks(&job.peaks), want);

        // Not a peak file at all.
        std::fs::write(&job.peaks, b"garbage").unwrap();
        assert_eq!(rebuild_if_needed(&job, &|| true), Ok(Outcome::Rebuilt));
        assert_eq!(std::fs::read(&job.peaks).unwrap(), bytes);

        // Longer than the audio the session refers to.
        let shorter = RebuildJob {
            frames: 5_000,
            ..job.clone()
        };
        assert_eq!(rebuild_if_needed(&shorter, &|| true), Ok(Outcome::Rebuilt));
        assert_eq!(read_peaks(&job.peaks), expected(&stored[..5_000]));
    }

    #[test]
    fn a_cancelled_rebuild_leaves_no_file_and_keeps_the_old_one() {
        let tmp = tempfile::tempdir().unwrap();
        let frames = 5 * CHUNK_FRAMES as u64;
        audio_file(&tmp.path().join("a.wav"), frames);
        let job = job(tmp.path(), frames);

        let calls = Cell::new(0);
        let two_chunks = || {
            calls.set(calls.get() + 1);
            calls.get() <= 2
        };
        assert_eq!(rebuild_if_needed(&job, &two_chunks), Ok(Outcome::Cancelled));
        assert!(!job.peaks.exists());
        assert!(!temporary_path(&job.peaks).exists());

        // An existing (stale) file survives a cancelled rebuild untouched.
        std::fs::write(&job.peaks, b"stale").unwrap();
        calls.set(0);
        assert_eq!(rebuild_if_needed(&job, &two_chunks), Ok(Outcome::Cancelled));
        assert_eq!(std::fs::read(&job.peaks).unwrap(), b"stale");
        assert!(!temporary_path(&job.peaks).exists());
    }

    #[test]
    fn problems_are_errors_for_the_log_only() {
        let tmp = tempfile::tempdir().unwrap();
        // No audio file.
        assert!(rebuild_if_needed(&job(tmp.path(), 10), &|| true).is_err());
        // The Peaks folder cannot be created: a file is in its place.
        audio_file(&tmp.path().join("a.wav"), 3_000);
        std::fs::write(tmp.path().join("Peaks"), b"").unwrap();
        assert!(rebuild_if_needed(&job(tmp.path(), 3_000), &|| true).is_err());
    }

    #[test]
    fn the_thread_rebuilds_pauses_and_stops_promptly() {
        let tmp = tempfile::tempdir().unwrap();
        let frames = 200_000;
        let stored = audio_file(&tmp.path().join("a.wav"), frames);
        let job = job(tmp.path(), frames);
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let start = std::time::Instant::now();
            while !done() {
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "waited for {what}"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        let rebuilder = PeakRebuilder::spawn().unwrap();
        // Paused (recording): nothing is touched.
        rebuilder.set_paused(true);
        rebuilder.submit(vec![job.clone()]);
        std::thread::sleep(Duration::from_millis(60));
        assert!(!job.peaks.exists());
        // Cancelled while paused (session closed): the job is forgotten.
        rebuilder.cancel();
        rebuilder.set_paused(false);
        std::thread::sleep(Duration::from_millis(60));
        assert!(!job.peaks.exists());

        rebuilder.submit(vec![job.clone()]);
        wait("the peak file", &|| job.peaks.exists());
        assert_eq!(read_peaks(&job.peaks), expected(&stored));

        // Dropping the handle with work queued returns promptly.
        rebuilder.set_paused(true);
        std::fs::remove_file(&job.peaks).unwrap();
        rebuilder.submit(vec![job.clone(); 50]);
        let start = std::time::Instant::now();
        drop(rebuilder);
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!job.peaks.exists());
    }
}
