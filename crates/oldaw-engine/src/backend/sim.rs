//! A simulated audio device: the vehicle for tests and demos.
//!
//! A stream is a thread that, per block, synthesises the input, calls the input
//! callback, calls the output callback and then paces itself. A [`SimHandle`] lets
//! tests inject faults (a hung device, a lost device, irregular block sizes) and
//! inspect what the engine sent to the outputs.

use super::{AudioBackend, AudioStream, BackendError, StreamCallbacks, StreamError};
use oldaw_core::engine_api::{DeviceConfig, DeviceId, DeviceInfo};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Backend name of the simulated devices.
pub const SIM_BACKEND: &str = "sim";

/// The ramp signal repeats after this many frames.
pub const RAMP_PERIOD: u64 = 1 << 24;

/// Offset between the ramps of adjacent channels, in frames.
const RAMP_CHANNEL_STEP: u64 = 100_003;

const SAMPLE_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];
const BUFFER_RANGE: (u32, u32) = (16, 8192);

/// The 24-bit value of the ramp signal at an absolute frame index (frames since the
/// stream opened) on a channel. Consecutive frames differ by exactly one step, so a
/// recording of it shows every dropped, repeated or misplaced sample.
pub fn ramp_pcm24(frame: u64, channel: usize) -> i32 {
    let phase = (frame.wrapping_add(channel as u64 * RAMP_CHANNEL_STEP)) % RAMP_PERIOD;
    phase as i32 - (1 << 23)
}

/// The ramp signal as the device delivers it.
pub fn ramp_sample(frame: u64, channel: usize) -> f32 {
    oldaw_bwf::pcm24_to_f32(ramp_pcm24(frame, channel))
}

/// Inverse of [`ramp_pcm24`]: the absolute frame index (modulo [`RAMP_PERIOD`]) at
/// which `channel` carries `value`.
pub fn ramp_frame(value: i32, channel: usize) -> u64 {
    let phase = (value as i64 + (1 << 23)).rem_euclid(RAMP_PERIOD as i64) as u64;
    (phase + RAMP_PERIOD - (channel as u64 * RAMP_CHANNEL_STEP) % RAMP_PERIOD) % RAMP_PERIOD
}

/// How the simulated device keeps time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pacing {
    /// Sleep to the sample clock, like a real device.
    RealTime,
    /// Run as fast as the callbacks allow, sleeping `block_sleep` after each block
    /// (zero only yields). For tests: hours of "audio" in seconds.
    Fast { block_sleep: Duration },
}

/// What the simulated inputs carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// A sine per channel with a slowly varying level: looks alive on meters.
    Tone,
    /// [`ramp_sample`]: lets tests verify recordings sample by sample.
    Ramp,
}

/// Behaviour of a [`SimBackend`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimOptions {
    pub pacing: Pacing,
    pub signal: Signal,
    /// Block size used when the device is opened without an explicit buffer size.
    pub default_buffer_frames: u32,
}

impl SimOptions {
    /// Real-time pacing with the tone signal: the demo device.
    pub fn realtime_tone() -> Self {
        SimOptions {
            pacing: Pacing::RealTime,
            signal: Signal::Tone,
            default_buffer_frames: 512,
        }
    }

    /// Fast pacing with the ramp signal: the test device (roughly ten times faster
    /// than real time at 48 kHz).
    pub fn fast_ramp() -> Self {
        SimOptions {
            pacing: Pacing::Fast {
                block_sleep: Duration::from_millis(1),
            },
            signal: Signal::Ramp,
            default_buffer_frames: 512,
        }
    }
}

impl Default for SimOptions {
    fn default() -> Self {
        Self::realtime_tone()
    }
}

#[derive(Default)]
struct SimShared {
    frames_delivered: AtomicU64,
    streaming: AtomicBool,
    jitter: AtomicBool,
    capture_output: AtomicBool,
    xruns_requested: AtomicU64,
    stall_until: Mutex<Option<Instant>>,
    fail: Mutex<Option<String>>,
    output: Mutex<Vec<f32>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Fault injection and inspection for a [`SimBackend`], usable from any thread.
///
/// The handle addresses whichever stream the backend currently has open.
#[derive(Clone)]
pub struct SimHandle(Arc<SimShared>);

impl SimHandle {
    /// Stop calling the callbacks for `duration`, as a hung device would. The
    /// stream resumes by itself afterwards.
    pub fn stall(&self, duration: Duration) {
        *lock(&self.0.stall_until) = Some(Instant::now() + duration);
    }

    /// Report the device as lost through the error callback and stop the stream.
    pub fn fail(&self, reason: &str) {
        *lock(&self.0.fail) = Some(reason.to_string());
    }

    /// Report one driver overload through the error callback.
    pub fn xrun(&self) {
        self.0.xruns_requested.fetch_add(1, Ordering::Relaxed);
    }

    /// Vary the block size from callback to callback (between 1 frame and twice the
    /// nominal buffer size), as some drivers do.
    pub fn set_block_jitter(&self, on: bool) {
        self.0.jitter.store(on, Ordering::Relaxed);
    }

    /// Frames the current stream has delivered since it was opened: the absolute
    /// frame index of the next input sample.
    pub fn frames_delivered(&self) -> u64 {
        self.0.frames_delivered.load(Ordering::Acquire)
    }

    /// Whether a stream is open and its thread is running.
    pub fn is_streaming(&self) -> bool {
        self.0.streaming.load(Ordering::Acquire)
    }

    /// Keep everything the output callback produces (interleaved) for
    /// [`take_output`](Self::take_output). Off by default: it grows without bound.
    pub fn set_capture_output(&self, on: bool) {
        self.0.capture_output.store(on, Ordering::Relaxed);
    }

    /// Remove and return the captured output samples (interleaved).
    pub fn take_output(&self) -> Vec<f32> {
        std::mem::take(&mut *lock(&self.0.output))
    }

    /// Number of captured output samples currently held.
    pub fn output_len(&self) -> usize {
        lock(&self.0.output).len()
    }
}

/// The simulated backend: devices `"Sim 64"` and `"Sim 128"`.
pub struct SimBackend {
    options: SimOptions,
    shared: Arc<SimShared>,
}

impl SimBackend {
    pub fn new(options: SimOptions) -> Self {
        SimBackend {
            options,
            shared: Arc::new(SimShared::default()),
        }
    }

    /// The handle for fault injection and inspection.
    pub fn handle(&self) -> SimHandle {
        SimHandle(self.shared.clone())
    }

    /// The device id of the simulated device with `channels` inputs and outputs
    /// (64 or 128).
    pub fn device_id(channels: u16) -> DeviceId {
        DeviceId {
            backend: SIM_BACKEND.to_string(),
            name: format!("Sim {channels}"),
        }
    }

    fn channels_of(name: &str) -> Option<u16> {
        match name {
            "Sim 64" => Some(64),
            "Sim 128" => Some(128),
            _ => None,
        }
    }
}

impl AudioBackend for SimBackend {
    fn name(&self) -> &'static str {
        SIM_BACKEND
    }

    fn devices(&self) -> Result<Vec<DeviceInfo>, BackendError> {
        Ok([64u16, 128]
            .into_iter()
            .map(|n| DeviceInfo {
                id: Self::device_id(n),
                max_inputs: n,
                max_outputs: n,
                sample_rates: SAMPLE_RATES.to_vec(),
                // A simulated device follows whatever rate it is opened at.
                current_sample_rate: None,
                buffer_frames_range: Some(BUFFER_RANGE),
                is_default_input: n == 64,
                is_default_output: n == 64,
            })
            .collect())
    }

    fn open(
        &self,
        config: &DeviceConfig,
        callbacks: StreamCallbacks,
    ) -> Result<Box<dyn AudioStream>, BackendError> {
        let max = Self::channels_of(&config.device.name)
            .ok_or_else(|| BackendError::DeviceNotFound(config.device.to_string()))?;
        if config.inputs > max || config.outputs > max {
            return Err(BackendError::Unsupported(format!(
                "{} has {max} inputs and outputs; {} in / {} out requested",
                config.device.name, config.inputs, config.outputs
            )));
        }
        let sample_rate = config.sample_rate.hz();
        if !SAMPLE_RATES.contains(&sample_rate) {
            return Err(BackendError::Unsupported(format!(
                "sample rate {}",
                oldaw_core::khz(sample_rate)
            )));
        }
        let buffer_frames = config
            .buffer_frames
            .unwrap_or(self.options.default_buffer_frames);
        if buffer_frames < BUFFER_RANGE.0 || buffer_frames > BUFFER_RANGE.1 {
            return Err(BackendError::Unsupported(format!(
                "buffer size {buffer_frames} frames (supported: {}..={})",
                BUFFER_RANGE.0, BUFFER_RANGE.1
            )));
        }

        // A new stream starts from a clean slate.
        let shared = self.shared.clone();
        shared.frames_delivered.store(0, Ordering::Release);
        shared.xruns_requested.store(0, Ordering::Relaxed);
        *lock(&shared.stall_until) = None;
        *lock(&shared.fail) = None;

        let stop = Arc::new(AtomicBool::new(false));
        let worker = SimWorker {
            shared: shared.clone(),
            stop: stop.clone(),
            options: self.options,
            sample_rate,
            buffer_frames: buffer_frames as usize,
            inputs: config.inputs as usize,
            outputs: config.outputs as usize,
            callbacks,
        };
        shared.streaming.store(true, Ordering::Release);
        let thread = std::thread::Builder::new()
            .name("oldaw-sim-audio".into())
            .spawn(move || worker.run())
            .map_err(|e| {
                shared.streaming.store(false, Ordering::Release);
                BackendError::Other(format!("could not start the simulated device thread: {e}"))
            })?;
        Ok(Box::new(SimStream {
            stop,
            thread: Some(thread),
            sample_rate,
            buffer_frames,
        }))
    }
}

struct SimStream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    sample_rate: u32,
    buffer_frames: u32,
}

impl AudioStream for SimStream {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn buffer_frames(&self) -> u32 {
        self.buffer_frames
    }
}

impl Drop for SimStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One sine oscillator per channel, advanced by rotating a unit vector (no `sin`
/// call per sample).
struct ToneBank {
    state: Vec<[f32; 2]>,
    step: Vec<[f32; 2]>,
    sample_rate: f32,
}

impl ToneBank {
    fn new(channels: usize, sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let step = (0..channels)
            .map(|ch| {
                let hz = 110.0 * (1.0 + (ch % 24) as f32 * 0.25);
                let w = std::f32::consts::TAU * hz / sr;
                [w.cos(), w.sin()]
            })
            .collect();
        ToneBank {
            state: vec![[1.0, 0.0]; channels],
            step,
            sample_rate: sr,
        }
    }

    fn fill(&mut self, block: &mut [f32], channels: usize, first_frame: u64) {
        let t = first_frame as f32 / self.sample_rate;
        for (ch, (state, step)) in self.state.iter_mut().zip(&self.step).enumerate() {
            // Level wanders between about -32 and -12 dBFS, each channel in its own time.
            let lfo = (t * (0.11 + (ch % 7) as f32 * 0.03) + ch as f32 * 0.7).sin();
            let level = 0.025 + 0.225 * (0.5 + 0.5 * lfo);
            let [mut re, mut im] = *state;
            for s in block.iter_mut().skip(ch).step_by(channels) {
                *s = im * level;
                let r = re * step[0] - im * step[1];
                im = re * step[1] + im * step[0];
                re = r;
            }
            // Keep the vector on the unit circle despite rounding.
            let norm = (re * re + im * im).sqrt();
            if norm > 0.0 {
                re /= norm;
                im /= norm;
            }
            *state = [re, im];
        }
    }
}

struct SimWorker {
    shared: Arc<SimShared>,
    stop: Arc<AtomicBool>,
    options: SimOptions,
    sample_rate: u32,
    buffer_frames: usize,
    inputs: usize,
    outputs: usize,
    callbacks: StreamCallbacks,
}

impl SimWorker {
    fn run(mut self) {
        let max_frames = self.buffer_frames * 2;
        let mut input = vec![0f32; max_frames * self.inputs];
        let mut output = vec![0f32; max_frames * self.outputs];
        let mut tones = ToneBank::new(self.inputs, self.sample_rate);
        let mut frame: u64 = 0;
        let mut rng: u32 = 0x1234_5678;
        // Real-time pacing: frame `clock_frame` is due at `clock_origin`.
        let mut clock_origin = Instant::now();
        let mut clock_frame: u64 = 0;
        let mut xruns_reported: u64 = 0;

        while !self.stop.load(Ordering::Acquire) {
            if let Some(reason) = lock(&self.shared.fail).take() {
                (self.callbacks.error)(StreamError::DeviceLost(reason));
                break;
            }
            let requested = self.shared.xruns_requested.load(Ordering::Relaxed);
            while xruns_reported < requested {
                (self.callbacks.error)(StreamError::Xrun);
                xruns_reported += 1;
            }
            let stalled = {
                let mut until = lock(&self.shared.stall_until);
                match *until {
                    Some(t) if Instant::now() < t => true,
                    Some(_) => {
                        *until = None;
                        false
                    }
                    None => false,
                }
            };
            if stalled {
                std::thread::sleep(Duration::from_millis(1));
                // A device that hung does not catch up afterwards.
                clock_origin = Instant::now();
                clock_frame = frame;
                continue;
            }

            let frames = if self.shared.jitter.load(Ordering::Relaxed) {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                1 + (rng >> 8) as usize % max_frames
            } else {
                self.buffer_frames
            };

            if self.inputs > 0 {
                let block = &mut input[..frames * self.inputs];
                match self.options.signal {
                    Signal::Ramp => {
                        for (i, chunk) in block.chunks_exact_mut(self.inputs).enumerate() {
                            for (ch, s) in chunk.iter_mut().enumerate() {
                                *s = ramp_sample(frame + i as u64, ch);
                            }
                        }
                    }
                    Signal::Tone => tones.fill(block, self.inputs, frame),
                }
                if let Some(cb) = self.callbacks.input.as_mut() {
                    cb(block);
                }
            }
            if self.outputs > 0 {
                let block = &mut output[..frames * self.outputs];
                block.fill(0.0);
                if let Some(cb) = self.callbacks.output.as_mut() {
                    cb(block);
                }
                if self.shared.capture_output.load(Ordering::Relaxed) {
                    lock(&self.shared.output).extend_from_slice(block);
                }
            }
            frame += frames as u64;
            self.shared.frames_delivered.store(frame, Ordering::Release);

            match self.options.pacing {
                Pacing::RealTime => {
                    let due = clock_origin
                        + Duration::from_secs_f64(
                            (frame - clock_frame) as f64 / self.sample_rate as f64,
                        );
                    let now = Instant::now();
                    if due > now {
                        std::thread::sleep(due - now);
                    } else if now - due > Duration::from_millis(500) {
                        // We fell far behind (suspended machine): do not burst.
                        clock_origin = now;
                        clock_frame = frame;
                    }
                }
                Pacing::Fast { block_sleep } => {
                    if block_sleep.is_zero() {
                        std::thread::yield_now();
                    } else {
                        std::thread::sleep(block_sleep);
                    }
                }
            }
        }
        self.shared.streaming.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_core::SampleRate;
    use std::sync::mpsc;

    #[test]
    fn ramp_is_invertible_and_steps_by_one() {
        for ch in [0usize, 1, 7, 63, 127] {
            for frame in [0u64, 1, 2, 511, 48_000, RAMP_PERIOD - 1, RAMP_PERIOD + 5] {
                let v = ramp_pcm24(frame, ch);
                assert!((-(1 << 23)..(1 << 23)).contains(&v));
                assert_eq!(ramp_frame(v, ch), frame % RAMP_PERIOD);
                assert_eq!(oldaw_bwf::f32_to_pcm24(ramp_sample(frame, ch)), v);
            }
            assert_eq!(ramp_pcm24(11, ch) - ramp_pcm24(10, ch), 1);
        }
    }

    fn config(inputs: u16, outputs: u16) -> DeviceConfig {
        DeviceConfig {
            device: SimBackend::device_id(64),
            sample_rate: SampleRate::SR_48000,
            inputs,
            outputs,
            buffer_frames: Some(64),
        }
    }

    #[test]
    fn delivers_contiguous_ramp_with_jitter_and_reports_loss() {
        let backend = SimBackend::new(SimOptions {
            pacing: Pacing::Fast {
                block_sleep: Duration::ZERO,
            },
            signal: Signal::Ramp,
            default_buffer_frames: 64,
        });
        let handle = backend.handle();
        handle.set_block_jitter(true);
        handle.set_capture_output(true);
        let (tx, rx) = mpsc::channel::<Vec<f32>>();
        let (etx, erx) = mpsc::channel::<StreamError>();
        let stream = backend
            .open(
                &config(2, 2),
                StreamCallbacks {
                    input: Some(Box::new(move |b| {
                        let _ = tx.send(b.to_vec());
                    })),
                    output: Some(Box::new(|out| out.fill(0.25))),
                    error: Box::new(move |e| {
                        let _ = etx.send(e);
                    }),
                },
            )
            .unwrap();
        assert_eq!(stream.sample_rate(), 48_000);
        assert_eq!(stream.buffer_frames(), 64);
        let mut got = Vec::new();
        let mut sizes = std::collections::BTreeSet::new();
        while got.len() < 2 * 5_000 {
            let block = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            sizes.insert(block.len() / 2);
            got.extend(block);
        }
        assert!(sizes.len() > 3, "jitter should vary the block size");
        for (i, frame) in got.chunks_exact(2).enumerate() {
            assert_eq!(frame[0], ramp_sample(i as u64, 0));
            assert_eq!(frame[1], ramp_sample(i as u64, 1));
        }
        assert!(handle.frames_delivered() > 0);
        assert!(handle.take_output().iter().all(|&s| s == 0.25));

        handle.fail("cable pulled");
        assert_eq!(
            erx.recv_timeout(Duration::from_secs(2)).unwrap(),
            StreamError::DeviceLost("cable pulled".into())
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.is_streaming() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!handle.is_streaming());
        drop(stream);
    }

    #[test]
    fn stall_stops_callbacks_and_drop_returns_promptly() {
        let backend = SimBackend::new(SimOptions::fast_ramp());
        let handle = backend.handle();
        let stream = backend
            .open(
                &config(1, 0),
                StreamCallbacks {
                    input: Some(Box::new(|_| {})),
                    output: None,
                    error: Box::new(|_| {}),
                },
            )
            .unwrap();
        while handle.frames_delivered() == 0 {
            std::thread::yield_now();
        }
        handle.stall(Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
        let a = handle.frames_delivered();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(handle.frames_delivered(), a);
        let t = Instant::now();
        drop(stream);
        assert!(t.elapsed() < Duration::from_secs(1));
        assert!(!handle.is_streaming());
    }

    #[test]
    fn rejects_bad_configurations() {
        let backend = SimBackend::new(SimOptions::fast_ramp());
        let cb = || StreamCallbacks {
            input: None,
            output: None,
            error: Box::new(|_| {}),
        };
        let mut c = config(65, 0);
        assert!(matches!(
            backend.open(&c, cb()),
            Err(BackendError::Unsupported(_))
        ));
        c = config(2, 2);
        c.device.name = "Nope".into();
        assert!(matches!(
            backend.open(&c, cb()),
            Err(BackendError::DeviceNotFound(_))
        ));
        c = config(2, 2);
        c.buffer_frames = Some(4);
        assert!(matches!(
            backend.open(&c, cb()),
            Err(BackendError::Unsupported(_))
        ));
        assert_eq!(backend.devices().unwrap().len(), 2);
    }
}
