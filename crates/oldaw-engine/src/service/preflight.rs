//! The pre-flight check: everything that can be verified before the show.

use super::Service;
use oldaw_core::engine_api::{CheckStatus, EngineEvent, PreflightCheck};
use oldaw_core::session::AUDIO_DIR;
use oldaw_core::time::{bytes_per_second, format_duration_coarse};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

/// The write-speed probe stops after this long...
const PROBE_TIME: Duration = Duration::from_secs(2);
/// ...or after this much data, whichever comes first (at least).
const PROBE_MIN_BYTES: u64 = 32 << 20;
const PROBE_MAX_BYTES: u64 = 512 << 20;
const PROBE_CHUNK: usize = 1 << 20;
/// The drive must be this many times faster than the audio needs.
const SPEED_MARGIN: f64 = 4.0;

fn check(name: &str, status: CheckStatus, detail: impl Into<String>) -> PreflightCheck {
    PreflightCheck {
        name: name.to_string(),
        status,
        detail: detail.into(),
    }
}

/// Write, sync and delete a temporary file in `dir`; returns bytes per second.
fn write_speed(dir: &Path, bytes: u64) -> std::io::Result<f64> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!(".oldaw-speed-probe-{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&path)?;
        // Not all zeros: some drives and file systems shortcut those.
        let chunk: Vec<u8> = (0..PROBE_CHUNK)
            .map(|i| (i as u32).wrapping_mul(2_654_435_761) as u8)
            .collect();
        let started = Instant::now();
        let mut written = 0u64;
        while written < bytes && started.elapsed() < PROBE_TIME {
            file.write_all(&chunk)?;
            written += chunk.len() as u64;
        }
        file.sync_all()?;
        let secs = started.elapsed().as_secs_f64().max(1e-6);
        Ok(written as f64 / secs)
    })();
    let _ = std::fs::remove_file(&path);
    result
}

impl Service {
    pub(super) fn run_preflight(&mut self) {
        let mut checks = Vec::new();
        let session = self.store.as_ref().map(|s| s.session());
        let device = self.device.as_ref();
        let armed = session.map_or(0, |s| s.armed_tracks().count());
        let needed_bps = session
            .map(|s| bytes_per_second(s.sample_rate, s.sample_format, armed.max(1) as u32))
            .unwrap_or(0);

        // 1. Session open and writable.
        checks.push(match &self.store {
            None => check(
                "Session",
                CheckStatus::Fail,
                "No session is open. Create or open a session before the show.",
            ),
            Some(store) => {
                let probe = store
                    .dir()
                    .join(format!(".oldaw-write-test-{}", std::process::id()));
                let outcome = std::fs::write(&probe, b"ok");
                let _ = std::fs::remove_file(&probe);
                match outcome {
                    Ok(()) => check(
                        "Session",
                        CheckStatus::Pass,
                        format!(
                            "\"{}\" in {} is writable.",
                            store.session().name,
                            store.dir().display()
                        ),
                    ),
                    Err(e) => check(
                        "Session",
                        CheckStatus::Fail,
                        format!(
                            "The session folder {} cannot be written ({e}). Check the drive \
                             and its permissions, or move the session.",
                            store.dir().display()
                        ),
                    ),
                }
            }
        });

        // 2. Device open and running.
        checks.push(match device {
            None => check(
                "Audio device",
                CheckStatus::Fail,
                "No audio device is open. Open the console's audio device.",
            ),
            Some(dev) if dev.lost || dev.stalled || dev.stream.is_none() => check(
                "Audio device",
                CheckStatus::Fail,
                format!(
                    "{} is not delivering audio. Check the cable, the network and Dante \
                     Virtual Soundcard.",
                    dev.config.device
                ),
            ),
            Some(dev) => check(
                "Audio device",
                CheckStatus::Pass,
                format!(
                    "{} is running with {} inputs and {} outputs.",
                    dev.config.device, dev.config.inputs, dev.config.outputs
                ),
            ),
        });

        // 3. Channel counts against the armed tracks.
        checks.push(match (session, device) {
            (Some(session), Some(dev)) => {
                let inputs = dev.config.inputs;
                let beyond = session
                    .armed_tracks()
                    .filter(|t| t.input.is_none_or(|i| i >= inputs))
                    .count();
                if armed == 0 {
                    check(
                        "Channels",
                        CheckStatus::Fail,
                        "No track is armed, so nothing would be recorded. Arm the tracks to \
                         record.",
                    )
                } else if beyond == armed {
                    check(
                        "Channels",
                        CheckStatus::Fail,
                        format!(
                            "None of the {armed} armed tracks has an input within the {inputs} \
                             input channels of the device. Reassign the inputs or open the \
                             device with more channels."
                        ),
                    )
                } else if beyond > 0 {
                    check(
                        "Channels",
                        CheckStatus::Warn,
                        format!(
                            "{beyond} of {armed} armed tracks use inputs beyond the {inputs} \
                             input channels of the device and will not be recorded. Reassign \
                             them or open the device with more channels."
                        ),
                    )
                } else {
                    check(
                        "Channels",
                        CheckStatus::Pass,
                        format!("{armed} armed tracks fit the {inputs} input channels."),
                    )
                }
            }
            _ => check(
                "Channels",
                CheckStatus::Fail,
                "Cannot be checked without a session and an open audio device.",
            ),
        });

        // 4. Sample rate.
        checks.push(match (session, device) {
            (Some(session), Some(dev)) if session.sample_rate.hz() == dev.sample_rate => check(
                "Sample rate",
                CheckStatus::Pass,
                format!(
                    "Session and device both run at {}.",
                    oldaw_core::khz(dev.sample_rate)
                ),
            ),
            (Some(session), Some(dev)) => check(
                "Sample rate",
                CheckStatus::Fail,
                format!(
                    "The session is {} but the device runs at {}. Reopen the device at \
                     the session's rate or use a session at the device's rate.",
                    session.sample_rate,
                    oldaw_core::khz(dev.sample_rate)
                ),
            ),
            _ => check(
                "Sample rate",
                CheckStatus::Fail,
                "Cannot be checked without a session and an open audio device.",
            ),
        });

        // 5. Free space as recording time.
        checks.push(match &self.store {
            None => check(
                "Disk space",
                CheckStatus::Fail,
                "Cannot be checked without a session.",
            ),
            Some(store) => match crate::disk::free_bytes(store.dir()) {
                None => check(
                    "Disk space",
                    CheckStatus::Warn,
                    "The free space of the recording drive could not be read. Check it by hand.",
                ),
                Some(free) => {
                    let secs = free / needed_bps.max(1);
                    let text = format!(
                        "{} of recording time at {} tracks ({} GB free)",
                        format_duration_coarse(secs),
                        armed.max(1),
                        free >> 30
                    );
                    if secs < 600 {
                        check(
                            "Disk space",
                            CheckStatus::Fail,
                            format!("Only {text}. Free space or use another drive."),
                        )
                    } else if secs < 4 * 3600 {
                        check(
                            "Disk space",
                            CheckStatus::Warn,
                            format!("{text}. Make sure that covers the show."),
                        )
                    } else {
                        check("Disk space", CheckStatus::Pass, format!("{text}."))
                    }
                }
            },
        });

        // 6. Open-file limit: per track the audio file, its sync handle and its
        // peak file, plus what the process needs anyway.
        let files_needed = armed as u64 * 3 + 64;
        checks.push(match oldaw_bwf::sys::raise_open_file_limit(files_needed) {
            Ok(limit) if limit >= files_needed => check(
                "Open files",
                CheckStatus::Pass,
                format!("The system allows {limit} open files; {files_needed} are needed."),
            ),
            Ok(limit) => check(
                "Open files",
                CheckStatus::Fail,
                format!(
                    "The system allows only {limit} open files but {files_needed} are needed \
                     for {armed} tracks. Raise the limit (ulimit -n) or record fewer tracks."
                ),
            ),
            Err(e) => check(
                "Open files",
                CheckStatus::Warn,
                format!(
                    "The open-file limit could not be read ({e}); {files_needed} files are \
                     needed for {armed} tracks."
                ),
            ),
        });

        // 7. Disk write speed, measured in the session's Audio folder.
        checks.push(match &self.store {
            None => check(
                "Disk write speed",
                CheckStatus::Fail,
                "Cannot be measured without a session.",
            ),
            Some(_) if self.rec.is_some() || self.starting.is_some() => check(
                "Disk write speed",
                CheckStatus::Warn,
                "Not measured while recording, so the take is not disturbed. Run the check \
                 again when stopped.",
            ),
            Some(store) => {
                let bytes = (needed_bps * 8).clamp(PROBE_MIN_BYTES, PROBE_MAX_BYTES);
                let free = crate::disk::free_bytes(store.dir()).unwrap_or(u64::MAX);
                if free < bytes * 2 {
                    check(
                        "Disk write speed",
                        CheckStatus::Warn,
                        "Not measured: the recording drive is too full for the test file.",
                    )
                } else {
                    match write_speed(&store.dir().join(AUDIO_DIR), bytes) {
                        Ok(speed) => {
                            let mb = |v: f64| v / 1_000_000.0;
                            let need = needed_bps as f64;
                            let text = format!(
                                "{:.0} MB/s measured, {:.1} MB/s needed for {} tracks",
                                mb(speed),
                                mb(need),
                                armed.max(1)
                            );
                            if speed >= need * SPEED_MARGIN {
                                check("Disk write speed", CheckStatus::Pass, format!("{text}."))
                            } else if speed >= need * 1.5 {
                                check(
                                    "Disk write speed",
                                    CheckStatus::Warn,
                                    format!(
                                        "{text}: less than the 4x margin. Use a faster drive \
                                         or record fewer tracks."
                                    ),
                                )
                            } else {
                                check(
                                    "Disk write speed",
                                    CheckStatus::Fail,
                                    format!(
                                        "{text}: the drive is too slow. Use a faster drive or \
                                         record fewer tracks."
                                    ),
                                )
                            }
                        }
                        Err(e) => check(
                            "Disk write speed",
                            CheckStatus::Fail,
                            format!(
                                "The test file could not be written ({e}). Check the recording \
                                 drive."
                            ),
                        ),
                    }
                }
            }
        });

        self.emit(EngineEvent::Preflight { checks });
    }
}
