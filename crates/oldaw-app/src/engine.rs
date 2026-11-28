//! Stand-in for the audio engine: a plain OS thread that produces 64 channel
//! peak levels and occasional discrete events.
//!
//! It demonstrates the two engine -> UI paths the real application needs:
//!
//! 1. **Continuous data (meters, playhead)**: lock-free atomics written by the
//!    engine and *polled by the UI once per frame*. No wake-ups, no allocation,
//!    no back-pressure. The UI decides how often it looks.
//! 2. **Discrete events (state changes, errors, xruns)**: a bounded
//!    `async_channel` drained by a foreground task (`cx.spawn`), which then
//!    calls `entity.update(..)` + `cx.notify()`.
//!
//! A real-time audio callback must not use path 2 directly (waking a receiver
//! can take a lock and allocate); it should write into an SPSC ring / atomics
//! and let a non-real-time helper thread forward to the channel.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui::Global;

pub const CHANNELS: usize = 64;

pub struct EngineShared {
    /// Peak level per channel, linear 0.0..=1.0, stored as `f32::to_bits`.
    levels: Vec<AtomicU32>,
    pub recording: AtomicBool,
    pub playing: AtomicBool,
    /// Frames captured while recording (48 kHz).
    pub frames_recorded: AtomicU64,
    shutdown: AtomicBool,
}

impl EngineShared {
    pub fn level(&self, channel: usize) -> f32 {
        f32::from_bits(self.levels[channel].load(Ordering::Relaxed))
    }
}

/// Cheap, clonable handle. Registered as a GPUI `Global` so any view can reach it.
#[derive(Clone)]
pub struct Engine(pub Arc<EngineShared>);

impl Global for Engine {}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// Sent about once a second.
    Heartbeat { uptime_secs: u64, frames_recorded: u64 },
}

pub fn spawn() -> (Engine, async_channel::Receiver<EngineEvent>) {
    let shared = Arc::new(EngineShared {
        levels: (0..CHANNELS).map(|_| AtomicU32::new(0)).collect(),
        recording: AtomicBool::new(false),
        playing: AtomicBool::new(false),
        frames_recorded: AtomicU64::new(0),
        shutdown: AtomicBool::new(false),
    });
    // Bounded: if the UI stalls, the engine drops events instead of growing memory.
    let (tx, rx) = async_channel::bounded::<EngineEvent>(64);

    let engine = Engine(shared.clone());
    thread::Builder::new()
        .name("oldaw-sim-engine".into())
        .spawn(move || run(shared, tx))
        .expect("spawn engine thread");
    (engine, rx)
}

impl Engine {
    pub fn shutdown(&self) {
        self.0.shutdown.store(true, Ordering::Relaxed);
    }
}

fn run(shared: Arc<EngineShared>, tx: async_channel::Sender<EngineEvent>) {
    const PERIOD: Duration = Duration::from_millis(10);
    let start = Instant::now();
    let mut last_heartbeat = 0u64;
    let mut rng = 0x2545_f491_4f6c_dd1du64;

    while !shared.shutdown.load(Ordering::Relaxed) {
        let t = start.elapsed().as_secs_f32();
        for (ch, slot) in shared.levels.iter().enumerate() {
            // xorshift noise
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let noise = (rng >> 40) as f32 / (1u64 << 24) as f32;

            let rate = 0.35 + (ch % 7) as f32 * 0.11;
            let phase = ch as f32 * 0.61;
            let envelope = (t * rate + phase).sin().abs().powf(2.5);
            let ceiling = 0.25 + ((ch * 37) % 64) as f32 / 64.0 * 0.75;
            let level = (envelope * ceiling * (0.7 + 0.3 * noise)).clamp(0.0, 1.0);
            slot.store(level.to_bits(), Ordering::Relaxed);
        }

        if shared.recording.load(Ordering::Relaxed) {
            shared.frames_recorded.fetch_add(480, Ordering::Relaxed);
        }

        let uptime = start.elapsed().as_secs();
        if uptime != last_heartbeat {
            last_heartbeat = uptime;
            // try_send never blocks; a full or closed channel is not an engine error.
            let _ = tx.try_send(EngineEvent::Heartbeat {
                uptime_secs: uptime,
                frames_recorded: shared.frames_recorded.load(Ordering::Relaxed),
            });
        }
        thread::sleep(PERIOD);
    }
}
