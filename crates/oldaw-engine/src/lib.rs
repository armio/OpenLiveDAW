//! The OpenLiveDAW audio engine.
//!
//! The engine owns the audio device, the disk threads and the session. A front end
//! talks to it only through [`oldaw_core::engine_api::EngineControl`], which the
//! cheaply cloneable [`Engine`] handle implements.
//!
//! # Threads
//!
//! 1. **Audio I/O thread(s)**, owned by the [backend](backend). They run our
//!    callbacks, which never allocate, lock, log or make system calls: they copy
//!    bounded amounts of audio and update atomics (see `capture`).
//! 2. **Writer thread**: drains the capture ring, keeps the pre-record buffer and
//!    writes the files of the take (see `writer`).
//! 3. **Sync thread**: pushes written audio to stable storage so that a slow
//!    `fsync` can never back up the capture ring (see `sync`).
//! 4. **Reader thread** for playback (not part of the record path).
//! 6. **Peak thread**: a background thread that regenerates missing or stale
//!    waveform peak files from the audio (see `peaks`); it pauses while recording.
//! 5. **Control thread**: owns the stream, the [`SessionStore`] and every state
//!    machine; it is the only thread that commits session events (see `service`).
//!
//! The capture half and the playback half of a device share nothing but atomics,
//! because backends may run the input and output callbacks on different threads
//! with different block sizes.
//!
//! [`SessionStore`]: oldaw_core::journal::SessionStore

pub mod backend;
mod capture;
mod disk;
mod engine;
mod peaks;
mod playback;
mod prerecord;
mod service;
mod sync;
#[doc(hidden)]
pub mod testing;
mod writer;

#[cfg(feature = "cpal-backend")]
pub use backend::cpal_backend::CpalBackend;
pub use backend::sim::{Pacing, Signal, SimBackend, SimHandle, SimOptions};
pub use backend::{
    AudioBackend, AudioStream, BackendError, ErrorCallback, InputCallback, OutputCallback,
    StreamCallbacks, StreamError,
};
pub use engine::{ConsoleSearchConfig, Durability, Engine, EngineConfig};

use std::sync::Arc;

/// The backends a normal build offers: real devices through cpal (when the
/// `cpal-backend` feature is enabled) plus the simulated device in real-time tone
/// mode, which is useful for demos and for trying the application without hardware.
pub fn default_backends() -> Vec<Arc<dyn AudioBackend>> {
    let sim: Arc<dyn AudioBackend> = Arc::new(SimBackend::new(SimOptions::realtime_tone()));
    #[cfg(feature = "cpal-backend")]
    let backends = {
        let real: Arc<dyn AudioBackend> = Arc::new(CpalBackend::new());
        vec![real, sim]
    };
    #[cfg(not(feature = "cpal-backend"))]
    let backends = vec![sim];
    backends
}
