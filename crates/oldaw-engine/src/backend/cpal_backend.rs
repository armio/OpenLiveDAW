//! Real audio devices through cpal (CoreAudio on macOS, WASAPI on Windows, ALSA on
//! Linux).
//!
//! This module only translates between cpal and the [backend](super) interface: it
//! enumerates the devices of the default host and opens one `f32` input stream and
//! one `f32` output stream on the named device. Every decision (which rate to run
//! at, what to do when the device disappears) is taken by the engine.

use super::{AudioBackend, AudioStream, BackendError, ErrorCallback, StreamCallbacks, StreamError};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, ErrorKind, SampleFormat, StreamConfig, SupportedBufferSize,
    SupportedStreamConfigRange,
};
use oldaw_core::engine_api::{DeviceConfig, DeviceId, DeviceInfo};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The rates a session can have; a device is offered those of them it supports.
const STANDARD_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

/// How long a backend may take to bring a stream up before the open fails (not
/// every cpal host honours it).
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// The devices of cpal's default host.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpalBackend;

impl CpalBackend {
    pub fn new() -> Self {
        CpalBackend
    }
}

/// The default host's name in lower case (`"coreaudio"`, `"alsa"`, `"wasapi"`).
fn host_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| cpal::default_host().id().name().to_ascii_lowercase())
        .as_str()
}

fn other(context: &str, error: cpal::Error) -> BackendError {
    BackendError::Other(format!("{context}: {error}"))
}

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

fn find_device(host: &cpal::Host, name: &str) -> Result<cpal::Device, BackendError> {
    host.devices()
        .map_err(|e| other("could not list the audio devices", e))?
        .find(|d| device_name(d).as_deref() == Some(name))
        .ok_or_else(|| BackendError::DeviceNotFound(name.to_string()))
}

/// What one direction of a device offers.
#[derive(Default)]
struct Direction {
    ranges: Vec<SupportedStreamConfigRange>,
    current_rate: Option<u32>,
}

impl Direction {
    fn max_channels(&self) -> u16 {
        self.ranges.iter().map(|r| r.channels()).max().unwrap_or(0)
    }

    fn supports_rate(&self, rate: u32) -> bool {
        self.ranges.iter().any(|r| r.contains_rate(rate))
    }

    /// Whether an `f32` stream of `channels` channels at `rate` can be asked for.
    fn supports(&self, channels: u16, rate: u32) -> bool {
        self.ranges.iter().any(|r| {
            r.sample_format() == SampleFormat::F32
                && r.channels() >= channels
                && r.contains_rate(rate)
        })
    }

    /// The buffer sizes every configuration accepts, if the host reports them.
    fn buffer_range(&self) -> Option<(u32, u32)> {
        let mut range: Option<(u32, u32)> = None;
        for r in &self.ranges {
            if let SupportedBufferSize::Range { min, max } = *r.buffer_size() {
                range = Some(match range {
                    Some((lo, hi)) => (lo.max(min), hi.min(max)),
                    None => (min, max),
                });
            }
        }
        range.filter(|(lo, hi)| lo <= hi)
    }
}

fn input_side(device: &cpal::Device) -> Direction {
    Direction {
        ranges: device
            .supported_input_configs()
            .map(|configs| configs.collect())
            .unwrap_or_default(),
        current_rate: device.default_input_config().ok().map(|c| c.sample_rate()),
    }
}

fn output_side(device: &cpal::Device) -> Direction {
    Direction {
        ranges: device
            .supported_output_configs()
            .map(|configs| configs.collect())
            .unwrap_or_default(),
        current_rate: device.default_output_config().ok().map(|c| c.sample_rate()),
    }
}

fn describe(
    device: &cpal::Device,
    default_input: Option<&cpal::Device>,
    default_output: Option<&cpal::Device>,
) -> Option<DeviceInfo> {
    let name = device_name(device)?;
    let input = input_side(device);
    let output = output_side(device);
    let (max_inputs, max_outputs) = (input.max_channels(), output.max_channels());
    if max_inputs == 0 && max_outputs == 0 {
        return None;
    }
    // A duplex device must run both directions at the same rate.
    let sample_rates = STANDARD_RATES
        .into_iter()
        .filter(|&rate| {
            (max_inputs == 0 || input.supports_rate(rate))
                && (max_outputs == 0 || output.supports_rate(rate))
        })
        .collect();
    let buffer_frames_range = match (input.buffer_range(), output.buffer_range()) {
        (Some((a, b)), Some((c, d))) => Some((a.max(c), b.min(d))).filter(|(lo, hi)| lo <= hi),
        (Some(range), None) if max_outputs == 0 => Some(range),
        (None, Some(range)) if max_inputs == 0 => Some(range),
        _ => None,
    };
    Some(DeviceInfo {
        id: DeviceId {
            backend: host_name().to_string(),
            name,
        },
        max_inputs,
        max_outputs,
        sample_rates,
        current_sample_rate: input.current_rate.or(output.current_rate),
        buffer_frames_range,
        is_default_input: default_input == Some(device),
        is_default_output: default_output == Some(device),
    })
}

/// Translate a cpal stream error.
fn stream_error(error: &cpal::Error) -> StreamError {
    match error.kind() {
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => {
            StreamError::DeviceLost(error.to_string())
        }
        ErrorKind::Xrun => StreamError::Xrun,
        _ => StreamError::Other(error.to_string()),
    }
}

/// The engine's error callback, shared by the input and the output stream. cpal
/// reports errors outside the data callbacks' critical path, so a lock is fine here.
fn error_sink(shared: &Arc<Mutex<ErrorCallback>>) -> impl FnMut(cpal::Error) + Send + 'static {
    let shared = shared.clone();
    move |error: cpal::Error| {
        let mut callback = shared.lock().unwrap_or_else(|e| e.into_inner());
        (*callback)(stream_error(&error));
    }
}

impl AudioBackend for CpalBackend {
    fn name(&self) -> &'static str {
        host_name()
    }

    fn devices(&self) -> Result<Vec<DeviceInfo>, BackendError> {
        let host = cpal::default_host();
        let default_input = host.default_input_device();
        let default_output = host.default_output_device();
        Ok(host
            .devices()
            .map_err(|e| other("could not list the audio devices", e))?
            .filter_map(|d| describe(&d, default_input.as_ref(), default_output.as_ref()))
            .collect())
    }

    fn open(
        &self,
        config: &DeviceConfig,
        callbacks: StreamCallbacks,
    ) -> Result<Box<dyn AudioStream>, BackendError> {
        let host = cpal::default_host();
        let device = find_device(&host, &config.device.name)?;
        let rate = config.sample_rate.hz();
        let name = &config.device.name;

        // Never ask a device for something its supported ranges do not include: a
        // host may otherwise reconfigure the hardware or fail in obscure ways.
        if config.inputs > 0 && !input_side(&device).supports(config.inputs, rate) {
            return Err(BackendError::Unsupported(format!(
                "{name} cannot deliver {} input channels at {}",
                config.inputs,
                oldaw_core::khz(rate)
            )));
        }
        if config.outputs > 0 && !output_side(&device).supports(config.outputs, rate) {
            return Err(BackendError::Unsupported(format!(
                "{name} cannot play {} output channels at {}",
                config.outputs,
                oldaw_core::khz(rate)
            )));
        }

        let buffer_size = match config.buffer_frames {
            Some(frames) => BufferSize::Fixed(frames),
            None => BufferSize::Default,
        };
        let stream_config = |channels: u16| StreamConfig {
            channels,
            sample_rate: rate,
            buffer_size,
        };
        let StreamCallbacks {
            input,
            output,
            error,
        } = callbacks;
        let error = Arc::new(Mutex::new(error));

        let input_stream = match input {
            Some(mut callback) if config.inputs > 0 => Some(
                device
                    .build_input_stream(
                        stream_config(config.inputs),
                        move |data: &[f32], _: &cpal::InputCallbackInfo| callback(data),
                        error_sink(&error),
                        Some(OPEN_TIMEOUT),
                    )
                    .map_err(|e| other("could not open the input stream", e))?,
            ),
            _ => None,
        };
        let output_stream = match output {
            Some(mut callback) if config.outputs > 0 => Some(
                device
                    .build_output_stream(
                        stream_config(config.outputs),
                        move |data: &mut [f32], _: &cpal::OutputCallbackInfo| callback(data),
                        error_sink(&error),
                        Some(OPEN_TIMEOUT),
                    )
                    .map_err(|e| other("could not open the output stream", e))?,
            ),
            _ => None,
        };

        for stream in input_stream.iter().chain(output_stream.iter()) {
            stream
                .play()
                .map_err(|e| other("could not start the stream", e))?;
        }
        let buffer_frames = input_stream
            .as_ref()
            .or(output_stream.as_ref())
            .and_then(|s| s.buffer_size().ok())
            .or(config.buffer_frames)
            .unwrap_or(0);
        Ok(Box::new(CpalStream {
            _input: input_stream,
            _output: output_stream,
            sample_rate: rate,
            buffer_frames,
        }))
    }
}

/// The running streams. Dropping a cpal stream stops it and joins or silences its
/// callbacks.
struct CpalStream {
    _input: Option<cpal::Stream>,
    _output: Option<cpal::Stream>,
    sample_rate: u32,
    buffer_frames: u32,
}

impl AudioStream for CpalStream {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn buffer_frames(&self) -> u32 {
        self.buffer_frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_errors_are_translated() {
        let lost = cpal::Error::with_message(ErrorKind::DeviceNotAvailable, "unplugged");
        assert_eq!(
            stream_error(&lost),
            StreamError::DeviceLost("unplugged".into())
        );
        assert!(matches!(
            stream_error(&cpal::Error::new(ErrorKind::StreamInvalidated)),
            StreamError::DeviceLost(_)
        ));
        assert_eq!(
            stream_error(&cpal::Error::new(ErrorKind::Xrun)),
            StreamError::Xrun
        );
        assert!(matches!(
            stream_error(&cpal::Error::new(ErrorKind::BackendError)),
            StreamError::Other(_)
        ));
    }

    #[test]
    fn enumerating_never_panics_and_names_the_host() {
        // A headless machine has no devices (or no sound server at all): either
        // way the backend must answer, not panic.
        let backend = CpalBackend::new();
        assert_eq!(backend.name(), backend.name().to_ascii_lowercase());
        assert!(!backend.name().is_empty());
        if let Ok(devices) = backend.devices() {
            for device in devices {
                assert_eq!(device.id.backend, backend.name());
                assert!(device.max_inputs > 0 || device.max_outputs > 0);
            }
        }
    }

    #[test]
    fn opening_an_unknown_device_is_refused() {
        let backend = CpalBackend::new();
        let config = DeviceConfig {
            device: DeviceId {
                backend: backend.name().to_string(),
                name: "no such device \u{1F3B5}".into(),
            },
            sample_rate: oldaw_core::time::SampleRate::SR_48000,
            inputs: 2,
            outputs: 2,
            buffer_frames: None,
        };
        let callbacks = StreamCallbacks {
            input: Some(Box::new(|_: &[f32]| {})),
            output: Some(Box::new(|out: &mut [f32]| out.fill(0.0))),
            error: Box::new(|_| {}),
        };
        assert!(backend.open(&config, callbacks).is_err());
    }
}
