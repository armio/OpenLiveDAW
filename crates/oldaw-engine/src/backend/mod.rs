//! Audio device backends.
//!
//! A backend enumerates devices and opens a duplex stream that calls back into the
//! engine with interleaved `f32` audio. The engine only ever sees this small
//! interface, so the same record and playback code runs on CoreAudio (through cpal),
//! on the simulated device used by the tests, and on anything added later.

use oldaw_core::engine_api::{DeviceConfig, DeviceInfo};

#[cfg(feature = "cpal-backend")]
pub mod cpal_backend;
pub mod sim;

/// Why a backend could not enumerate or open a device.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),
    #[error("unsupported device configuration: {0}")]
    Unsupported(String),
    #[error("audio backend error: {0}")]
    Other(String),
}

/// Something went wrong on a running stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    /// The device disappeared or the stream can no longer run; no further callbacks
    /// will arrive.
    DeviceLost(String),
    /// The driver reported an overload: audio was lost outside our control.
    Xrun,
    /// Anything else; the stream keeps running.
    Other(String),
}

/// Receives `frames * inputs` interleaved samples per call.
pub type InputCallback = Box<dyn FnMut(&[f32]) + Send>;
/// Fills `frames * outputs` interleaved samples per call.
pub type OutputCallback = Box<dyn FnMut(&mut [f32]) + Send>;
/// Receives stream errors. Not called from the audio callbacks themselves.
pub type ErrorCallback = Box<dyn FnMut(StreamError) + Send>;

/// The engine's side of a stream.
///
/// The input and output callbacks may run on different threads and with different
/// block sizes (cpal on CoreAudio opens two independent streams), so they must not
/// share anything but atomics.
pub struct StreamCallbacks {
    /// Called with `config.inputs` interleaved channels.
    pub input: Option<InputCallback>,
    /// Called to fill `config.outputs` interleaved channels.
    pub output: Option<OutputCallback>,
    pub error: ErrorCallback,
}

/// A running stream. Dropping it stops the stream; no callback runs afterwards.
///
/// Not required to be `Send`: the control thread creates, holds and drops it.
pub trait AudioStream {
    /// The rate the stream actually runs at.
    fn sample_rate(&self) -> u32;
    /// The nominal callback block size in frames (0 if unknown).
    fn buffer_frames(&self) -> u32;
}

/// A family of audio devices.
pub trait AudioBackend: Send + Sync {
    /// Short lower-case name used in [`DeviceId::backend`], e.g. `"coreaudio"`.
    ///
    /// [`DeviceId::backend`]: oldaw_core::engine_api::DeviceId
    fn name(&self) -> &'static str;

    /// Enumerate the devices currently present.
    fn devices(&self) -> Result<Vec<DeviceInfo>, BackendError>;

    /// Open a stream on `config.device` and start it.
    fn open(
        &self,
        config: &DeviceConfig,
        callbacks: StreamCallbacks,
    ) -> Result<Box<dyn AudioStream>, BackendError>;
}
