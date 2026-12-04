//! `oldaw`: the OpenLiveDAW engine without a window. See README.md.

use oldaw_core::engine_api::{
    Alert, AlertKind, DeviceConfig, DeviceInfo, DeviceState, EngineCommand, EngineControl,
    EngineEvent, NewSession, Severity, TransportState,
};
use oldaw_core::journal::{OpenReport, SessionStore, load_snapshot, read_journal};
use oldaw_core::meter::linear_to_db;
use oldaw_core::session::{MarkerKind, Session, TakeStatus};
use oldaw_core::time::{SampleFormat, SampleRate, format_clock, format_duration_coarse};
use oldaw_engine::{AudioBackend, Engine, EngineConfig, default_backends};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str = "\
oldaw - headless OpenLiveDAW recorder and player

USAGE
  oldaw devices
  oldaw record --dir DIR --name NAME [--device NAME] [--backend NAME] [--rate HZ]
               [--tracks N] [--bits 16|24|32f] [--seconds N] [--pre-record N]
  oldaw play SESSION_FILE [--device NAME] [--backend NAME] [--from SECONDS]
  oldaw recover PATH...
  oldaw info SESSION_FILE

Ctrl-C stops recording or playback cleanly: files are finalized and the session is saved.
";

/// A failed command: the message for the operator and the exit status.
struct Failure {
    message: String,
    usage: bool,
}

impl Failure {
    fn usage(message: impl Into<String>) -> Self {
        Failure {
            message: message.into(),
            usage: true,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            message,
            usage: false,
        }
    }
}

type CmdResult = Result<(), Failure>;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    let rest: Vec<String> = args.collect();
    let result = match command.as_str() {
        "devices" => devices(&rest),
        "record" => record(&rest),
        "play" => play(&rest),
        "recover" => recover(&rest),
        "info" => info(&rest),
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(Failure::usage(format!("unknown command \"{other}\""))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("oldaw: {}", failure.message);
            if failure.usage {
                eprint!("\n{USAGE}");
                ExitCode::from(2)
            } else {
                ExitCode::from(1)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// arguments

struct Args {
    positional: Vec<String>,
    options: HashMap<String, String>,
}

impl Args {
    /// Splits `--key value` / `--key=value` options from positional arguments.
    fn parse(args: &[String], allowed: &[&str]) -> Result<Args, Failure> {
        let mut positional = Vec::new();
        let mut options = HashMap::new();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let Some(body) = arg.strip_prefix("--") else {
                positional.push(arg.clone());
                continue;
            };
            let (key, value) = match body.split_once('=') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => {
                    let value = it
                        .next()
                        .ok_or_else(|| Failure::usage(format!("--{body} needs a value")))?;
                    (body.to_string(), value.clone())
                }
            };
            if !allowed.contains(&key.as_str()) {
                return Err(Failure::usage(format!("unknown option --{key}")));
            }
            options.insert(key, value);
        }
        Ok(Args {
            positional,
            options,
        })
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }

    fn required(&self, key: &str) -> Result<&str, Failure> {
        self.get(key)
            .ok_or_else(|| Failure::usage(format!("--{key} is required")))
    }

    fn number<T: std::str::FromStr>(&self, key: &str) -> Result<Option<T>, Failure> {
        match self.get(key) {
            None => Ok(None),
            Some(text) => text
                .parse()
                .map(Some)
                .map_err(|_| Failure::usage(format!("--{key}: \"{text}\" is not a valid number"))),
        }
    }
}

// ---------------------------------------------------------------------------
// Ctrl-C

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    // Only an atomic store: everything else happens on the main thread.
    INTERRUPTED.store(true, Ordering::SeqCst);
    // Windows resets the handler after each delivery; re-arming is harmless elsewhere.
    #[cfg(windows)]
    unsafe {
        libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as usize);
    }
    #[cfg(not(windows))]
    let _ = signal;
}

fn install_signal_handlers() {
    let handler = on_signal as extern "C" fn(libc::c_int) as usize;
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGINT, handler as libc::sighandler_t);
        #[cfg(unix)]
        libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
    }
}

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// talking to the engine

fn print_alert(alert: &Alert) {
    let level = match alert.severity {
        Severity::Info => "info",
        Severity::Warning => "WARNING",
        Severity::Critical => "CRITICAL",
    };
    eprintln!("[{level}] {}", alert.message);
}

/// Alerts that mean "the step you are waiting for will not happen".
fn is_refusal(alert: &Alert) -> bool {
    alert.severity >= Severity::Warning
        && !matches!(
            alert.kind,
            AlertKind::SessionRecovered
                | AlertKind::DiskSpaceLow
                | AlertKind::DiskTooSlow
                | AlertKind::Dropout
        )
}

/// An engine plus the bookkeeping every command needs.
struct Runner {
    engine: Engine,
    events: Vec<EngineEvent>,
    /// Set when an alert reported that recording cannot go on (disk full, write error).
    fatal: bool,
}

impl Runner {
    fn new(config: EngineConfig, backends: Vec<Arc<dyn AudioBackend>>) -> Self {
        Runner {
            engine: Engine::spawn(config, backends),
            events: Vec::new(),
            fatal: false,
        }
    }

    /// Drains pending events, printing alerts, and hands each one to `on`.
    fn pump(&mut self, mut on: impl FnMut(&EngineEvent)) {
        self.engine.poll_events(&mut self.events);
        for event in self.events.drain(..) {
            if let EngineEvent::Alert { alert } = &event {
                print_alert(alert);
                if matches!(alert.kind, AlertKind::DiskFull | AlertKind::WriteError)
                    && alert.severity == Severity::Critical
                {
                    self.fatal = true;
                }
            }
            on(&event);
        }
    }

    /// Sends `command` and waits until `done` recognises its answer. A refusing
    /// alert ends the wait with its message.
    fn request<T>(
        &mut self,
        command: EngineCommand,
        what: &str,
        timeout: Duration,
        mut done: impl FnMut(&EngineEvent) -> Option<T>,
    ) -> Result<T, Failure> {
        self.engine.send(command);
        let deadline = Instant::now() + timeout;
        loop {
            let mut outcome: Option<Result<T, String>> = None;
            self.pump(|event| {
                if outcome.is_some() {
                    return;
                }
                if let Some(value) = done(event) {
                    outcome = Some(Ok(value));
                } else if let EngineEvent::Alert { alert } = event
                    && is_refusal(alert)
                {
                    outcome = Some(Err(format!("could not {what}")));
                }
            });
            match outcome {
                Some(Ok(value)) => return Ok(value),
                Some(Err(message)) => return Err(message.into()),
                None => {}
            }
            if Instant::now() >= deadline {
                return Err(format!("could not {what}: the engine did not answer in time").into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Stops the transport, shuts the engine down and waits for its threads, so that
    /// every file is finalized and the session is saved before the process exits.
    fn shutdown(&mut self) -> bool {
        self.engine.send(EngineCommand::Stop);
        self.engine.send(EngineCommand::Shutdown);
        let stopped = self.engine.wait_stopped(Duration::from_secs(60));
        self.pump(|_| {});
        if !stopped {
            eprintln!(
                "oldaw: the engine did not shut down within 60 s; files may not be finalized"
            );
        }
        stopped
    }
}

fn list_devices(backends: &[Arc<dyn AudioBackend>]) -> Vec<DeviceInfo> {
    let mut all = Vec::new();
    for backend in backends {
        match backend.devices() {
            Ok(devices) => all.extend(devices),
            Err(e) => eprintln!(
                "oldaw: backend {} could not list devices: {e}",
                backend.name()
            ),
        }
    }
    all
}

/// Picks the device for `--backend` / `--device`. `need_inputs` selects whether the
/// default input or the default output is preferred when nothing was named.
fn choose_device(
    devices: &[DeviceInfo],
    backend: Option<&str>,
    name: Option<&str>,
    need_inputs: bool,
) -> Result<DeviceInfo, Failure> {
    let usable = |d: &&DeviceInfo| {
        backend.is_none_or(|b| d.id.backend.eq_ignore_ascii_case(b))
            && if need_inputs {
                d.max_inputs > 0
            } else {
                d.max_outputs > 0
            }
    };
    let candidates: Vec<&DeviceInfo> = devices.iter().filter(usable).collect();
    let chosen = match name {
        Some(name) => candidates
            .iter()
            .find(|d| d.id.name == name)
            .or_else(|| {
                let lower = name.to_lowercase();
                candidates
                    .iter()
                    .find(|d| d.id.name.to_lowercase().contains(&lower))
            })
            .copied(),
        None => {
            let is_default = |d: &&&DeviceInfo| {
                if need_inputs {
                    d.is_default_input
                } else {
                    d.is_default_output
                }
            };
            let real = |d: &&&DeviceInfo| d.id.backend != "sim";
            candidates
                .iter()
                .filter(real)
                .find(is_default)
                .or_else(|| candidates.iter().find(real))
                .or_else(|| candidates.iter().find(is_default))
                .or_else(|| candidates.first())
                .copied()
        }
    };
    chosen.cloned().ok_or_else(|| {
        let kind = if need_inputs { "input" } else { "output" };
        let mut message = match (backend, name) {
            (_, Some(n)) => format!("no {kind} device matches \"{n}\""),
            (Some(b), None) => format!("backend \"{b}\" has no {kind} device"),
            (None, None) => format!("no {kind} device found"),
        };
        message.push_str(". Run `oldaw devices` to see what is available.");
        Failure::from(message)
    })
}

// ---------------------------------------------------------------------------
// devices

fn devices(args: &[String]) -> CmdResult {
    Args::parse(args, &[])?;
    let all = list_devices(&default_backends());
    if all.is_empty() {
        println!("no audio devices found");
        return Ok(());
    }
    println!(
        "{:<10} {:>4} {:>4}  {:<8} DEVICE",
        "BACKEND", "IN", "OUT", "RATE"
    );
    for d in &all {
        let rate = d
            .current_sample_rate
            .map_or_else(|| "-".to_string(), |r| r.to_string());
        let mut flags = Vec::new();
        if d.is_default_input {
            flags.push("default input");
        }
        if d.is_default_output {
            flags.push("default output");
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!("  [{}]", flags.join(", "))
        };
        println!(
            "{:<10} {:>4} {:>4}  {:<8} {}{}",
            d.id.backend, d.max_inputs, d.max_outputs, rate, d.id.name, flags
        );
        let rates: Vec<String> = d.sample_rates.iter().map(u32::to_string).collect();
        if !rates.is_empty() {
            println!("{:<30} supports {} Hz", "", rates.join(", "));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// record

fn record(args: &[String]) -> CmdResult {
    let args = Args::parse(
        args,
        &[
            "dir",
            "name",
            "device",
            "backend",
            "rate",
            "tracks",
            "bits",
            "seconds",
            "pre-record",
        ],
    )?;
    if let Some(extra) = args.positional.first() {
        return Err(Failure::usage(format!("unexpected argument \"{extra}\"")));
    }
    let dir = PathBuf::from(args.required("dir")?);
    let name = args.required("name")?.to_string();
    let tracks: u16 = args.number("tracks")?.unwrap_or(64);
    if tracks == 0 {
        return Err(Failure::usage("--tracks must be at least 1"));
    }
    let sample_format = match args.get("bits").unwrap_or("24") {
        "16" => SampleFormat::Pcm16,
        "24" => SampleFormat::Pcm24,
        "32f" | "32" => SampleFormat::Float32,
        other => {
            return Err(Failure::usage(format!(
                "--bits: \"{other}\" is not one of 16, 24, 32f"
            )));
        }
    };
    let seconds: Option<f64> = args.number("seconds")?;
    let pre_record_secs: u32 = args.number("pre-record")?.unwrap_or(0);

    let backends = default_backends();
    let device = choose_device(
        &list_devices(&backends),
        args.get("backend"),
        args.get("device"),
        true,
    )?;
    if tracks > device.max_inputs {
        return Err(format!(
            "{} has {} inputs but --tracks asks for {tracks}. Lower --tracks or choose another device.",
            device.id, device.max_inputs
        )
        .into());
    }
    let hz = match args.number::<u32>("rate")? {
        Some(hz) => hz,
        None => device.current_sample_rate.unwrap_or(48_000),
    };
    let sample_rate = SampleRate::new(hz).map_err(|e| Failure::usage(format!("--rate: {e}")))?;

    install_signal_handlers();
    let config = EngineConfig {
        pre_record_secs,
        ..EngineConfig::default()
    };
    let mut runner = Runner::new(config, backends);
    let outcome = record_run(
        &mut runner,
        NewSession {
            dir,
            name,
            sample_rate,
            sample_format,
            tracks,
        },
        DeviceConfig {
            device: device.id.clone(),
            sample_rate,
            inputs: tracks,
            outputs: 0,
            buffer_frames: None,
        },
        seconds,
    );
    let clean = runner.shutdown();
    let session_file = outcome?;
    if !clean {
        return Err("the engine did not shut down cleanly".to_string().into());
    }
    match load_snapshot(&session_file) {
        Ok(session) => {
            for take in &session.takes {
                println!(
                    "take {}: {} on {} tracks, {}{}",
                    take.number,
                    format_clock(take.frames, session.sample_rate, false),
                    take.files.len(),
                    status_name(take.status),
                    dropout_note(take.dropouts.len()),
                );
            }
            println!("session saved: {}", session_file.display());
        }
        Err(e) => {
            return Err(format!("the session was recorded but cannot be read back: {e}").into());
        }
    }
    if runner.fatal {
        return Err(
            "recording ended early because of a disk problem (see the alerts above)"
                .to_string()
                .into(),
        );
    }
    Ok(())
}

/// Everything between engine start and shutdown; returns the session file.
fn record_run(
    runner: &mut Runner,
    session: NewSession,
    device: DeviceConfig,
    seconds: Option<f64>,
) -> Result<PathBuf, Failure> {
    let sample_rate = session.sample_rate;
    let tracks = session.tracks;
    let (dir, name) = runner.request(
        EngineCommand::NewSession { session },
        "create the session",
        Duration::from_secs(30),
        |event| match event {
            EngineEvent::SessionOpened { session, dir, .. } => {
                Some((dir.clone(), session.name.clone()))
            }
            _ => None,
        },
    )?;
    let session_file = find_session_file(&dir, &name)?;
    let device_name = device.device.to_string();
    let buffer = runner.request(
        EngineCommand::OpenDevice { config: device },
        "open the audio device",
        Duration::from_secs(30),
        |event| match event {
            EngineEvent::DeviceOpened { buffer_frames, .. } => Some(*buffer_frames),
            _ => None,
        },
    )?;
    println!(
        "recording {tracks} tracks at {} Hz from {device_name} (buffer {buffer} frames) into {}",
        sample_rate.hz(),
        dir.display()
    );
    runner.request(
        EngineCommand::Record,
        "start recording",
        Duration::from_secs(30),
        |event| match event {
            EngineEvent::Transport {
                state: TransportState::Recording,
            } => Some(()),
            _ => None,
        },
    )?;

    let started = Instant::now();
    let mut next_line = Duration::from_secs(1);
    let mut peak = 0.0f32;
    loop {
        runner.pump(|_| {});
        let meters = runner.engine.input_meters();
        for channel in 0..meters.len() {
            peak = peak.max(meters.take(channel).peak);
        }
        let elapsed = started.elapsed();
        if elapsed >= next_line {
            next_line += Duration::from_secs(1);
            let status = runner.engine.status();
            let disk = status
                .disk_remaining_secs
                .map_or_else(|| "unknown".to_string(), format_duration_coarse);
            let state = match (status.device, status.transport) {
                (DeviceState::Reconnecting, _) => "DEVICE LOST, reconnecting",
                (_, TransportState::Recording) => "rec",
                _ => "NOT RECORDING",
            };
            println!(
                "{state} {}  take {}  peak {:6.1} dBFS  disk left {disk}  dropouts {}",
                format_clock(
                    sample_rate.secs_to_frames(elapsed.as_secs_f64()),
                    sample_rate,
                    true
                ),
                format_clock(status.take_frames, sample_rate, true),
                linear_to_db(peak, -120.0),
                status.dropouts,
            );
            peak = 0.0;
        }
        if interrupted() {
            eprintln!("interrupted: stopping and finalizing the files");
            break;
        }
        if seconds.is_some_and(|s| elapsed.as_secs_f64() >= s) {
            break;
        }
        if runner.fatal {
            break;
        }
        if runner.engine.status().device == DeviceState::Closed {
            return Err("the audio device was closed; recording stopped"
                .to_string()
                .into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    runner.engine.send(EngineCommand::Stop);
    Ok(session_file)
}

/// The session file the engine created in `dir` (its name is the sanitized session name).
fn find_session_file(dir: &Path, name: &str) -> Result<PathBuf, Failure> {
    let direct = dir.join(format!("{name}.oldaw"));
    if direct.is_file() {
        return Ok(direct);
    }
    let found = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|e| e == "oldaw"));
    found.ok_or_else(|| format!("no session file found in {}", dir.display()).into())
}

// ---------------------------------------------------------------------------
// play

fn play(args: &[String]) -> CmdResult {
    let args = Args::parse(args, &["device", "backend", "from"])?;
    let [file] = args.positional.as_slice() else {
        return Err(Failure::usage("play needs exactly one SESSION_FILE"));
    };
    let file = PathBuf::from(file);
    let from: f64 = args.number("from")?.unwrap_or(0.0);
    if !from.is_finite() || from < 0.0 {
        return Err(Failure::usage("--from must be zero or more seconds"));
    }

    let backends = default_backends();
    let device = choose_device(
        &list_devices(&backends),
        args.get("backend"),
        args.get("device"),
        false,
    )?;
    install_signal_handlers();
    let mut runner = Runner::new(EngineConfig::default(), backends);
    let outcome = play_run(&mut runner, file, &device, from);
    let clean = runner.shutdown();
    outcome?;
    if !clean {
        return Err("the engine did not shut down cleanly".to_string().into());
    }
    Ok(())
}

fn play_run(runner: &mut Runner, file: PathBuf, device: &DeviceInfo, from: f64) -> CmdResult {
    let session = runner.request(
        EngineCommand::OpenSession { file },
        "open the session",
        Duration::from_secs(120),
        |event| match event {
            EngineEvent::SessionOpened { session, .. } => Some(session.clone()),
            _ => None,
        },
    )?;
    let sample_rate = session.sample_rate;
    let wanted = session
        .tracks
        .iter()
        .filter_map(|t| t.output)
        .max()
        .map_or(0, |highest| highest.saturating_add(1));
    if wanted == 0 {
        return Err("no track of this session is routed to an output"
            .to_string()
            .into());
    }
    let outputs = wanted.min(device.max_outputs);
    if outputs < wanted {
        eprintln!(
            "oldaw: {} has {} outputs; tracks routed to outputs {}..{wanted} will not be heard",
            device.id,
            device.max_outputs,
            outputs + 1
        );
    }
    runner.request(
        EngineCommand::OpenDevice {
            config: DeviceConfig {
                device: device.id.clone(),
                sample_rate,
                inputs: 0,
                outputs,
                buffer_frames: None,
            },
        },
        "open the audio device",
        Duration::from_secs(30),
        |event| match event {
            EngineEvent::DeviceOpened { .. } => Some(()),
            _ => None,
        },
    )?;
    let end = session.end_frame();
    let start = sample_rate.secs_to_frames(from);
    if start >= end {
        return Err(format!(
            "--from {from} s is at or past the end of the session ({})",
            format_clock(end, sample_rate, false)
        )
        .into());
    }
    runner
        .engine
        .send(EngineCommand::Locate { position: start });
    runner.request(
        EngineCommand::Play,
        "start playback",
        Duration::from_secs(30),
        |event| match event {
            EngineEvent::Transport {
                state: TransportState::Playing,
            } => Some(()),
            _ => None,
        },
    )?;
    println!(
        "playing \"{}\" to {} outputs of {} from {} to {}",
        session.name,
        outputs,
        device.id,
        format_clock(start, sample_rate, true),
        format_clock(end, sample_rate, true)
    );

    let mut last_line = Instant::now();
    let mut finished = false;
    loop {
        runner.pump(|event| {
            if let EngineEvent::Transport {
                state: TransportState::Stopped,
            } = event
            {
                finished = true;
            }
        });
        let status = runner.engine.status();
        if finished {
            println!(
                "stopped at {}",
                format_clock(status.position, sample_rate, true)
            );
            return Ok(());
        }
        if status.device != DeviceState::Running {
            return Err("the audio device is gone; playback stopped"
                .to_string()
                .into());
        }
        if last_line.elapsed() >= Duration::from_secs(1) {
            last_line = Instant::now();
            println!(
                "play {}  read-ahead {:3.0} %  underruns {}",
                format_clock(status.position, sample_rate, true),
                status.playback_fill * 100.0,
                status.dropouts,
            );
        }
        if interrupted() {
            eprintln!("interrupted: stopping playback");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------
// recover

fn recover(args: &[String]) -> CmdResult {
    let args = Args::parse(args, &[])?;
    if args.positional.is_empty() {
        return Err(Failure::usage("recover needs at least one PATH"));
    }
    let mut failures = 0usize;
    for path in &args.positional {
        let path = Path::new(path);
        let result = if path.extension().is_some_and(|e| e == "oldaw") {
            recover_session(path)
        } else {
            recover_file(path)
        };
        if let Err(message) = result {
            eprintln!("{}: FAILED: {message}", path.display());
            failures += 1;
        }
    }
    if failures > 0 {
        return Err(format!("{failures} path(s) could not be recovered").into());
    }
    Ok(())
}

fn recover_file(path: &Path) -> Result<(), String> {
    let report = oldaw_bwf::recover(path).map_err(|e| e.to_string())?;
    if report.was_consistent {
        println!(
            "{}: ok, {} frames, nothing to repair",
            path.display(),
            report.frames_after
        );
        return Ok(());
    }
    let mut notes = vec![format!(
        "header said {} frames, file holds {} ({:+})",
        report.frames_before,
        report.frames_after,
        report.frames_delta()
    )];
    if report.trimmed_bytes > 0 {
        notes.push(format!(
            "{} bytes of an incomplete frame removed",
            report.trimmed_bytes
        ));
    }
    if report.promoted_to_rf64 {
        notes.push("converted to RF64 (larger than 4 GB)".to_string());
    }
    println!("{}: repaired: {}", path.display(), notes.join("; "));
    Ok(())
}

/// Opening a session through the engine repairs the files of every interrupted take
/// and records the result in the session.
fn recover_session(file: &Path) -> Result<(), String> {
    if !file.is_file() {
        return Err("no such session file".to_string());
    }
    let mut runner = Runner::new(EngineConfig::default(), Vec::new());
    let opened: Result<(Box<Session>, OpenReport), Failure> = runner.request(
        EngineCommand::OpenSession {
            file: file.to_path_buf(),
        },
        "open the session",
        Duration::from_secs(600),
        |event| match event {
            EngineEvent::SessionOpened {
                session, report, ..
            } => Some((session.clone(), report.clone())),
            _ => None,
        },
    );
    // Let the alert that summarises the recovery arrive before shutting down.
    std::thread::sleep(Duration::from_millis(100));
    runner.pump(|_| {});
    let clean = runner.shutdown();
    let (_, report) = opened.map_err(|f| f.message)?;
    // The session as saved, which includes the outcome of the take recovery.
    let session = load_snapshot(file).map_err(|e| e.to_string())?;
    println!("{}: session \"{}\"", file.display(), session.name);
    if report.needs_attention() || !report.interrupted_takes.is_empty() || report.replayed > 0 {
        println!(
            "  journal: {} event(s) replayed, {} skipped{}{}{}",
            report.replayed,
            report.skipped,
            if report.torn_tail {
                ", torn last line ignored"
            } else {
                ""
            },
            report
                .corrupt_line
                .map_or_else(String::new, |l| format!(", corrupt at line {l}")),
            if report.used_backup {
                ", snapshot unreadable: backup used"
            } else {
                ""
            },
        );
    } else {
        println!("  the session was closed cleanly; nothing to recover");
    }
    for id in &report.interrupted_takes {
        match session.take(*id) {
            Some(take) => println!(
                "  take {} was interrupted: {} kept on {} file(s), now {}",
                take.number,
                format_clock(take.frames, session.sample_rate, false),
                take.files.len(),
                status_name(take.status)
            ),
            None => println!("  an interrupted take is no longer part of the session"),
        }
    }
    if !clean {
        return Err("the engine did not shut down cleanly".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// info

fn status_name(status: TakeStatus) -> &'static str {
    match status {
        TakeStatus::Recording => "recording (interrupted?)",
        TakeStatus::Complete => "complete",
        TakeStatus::Recovered => "recovered",
        TakeStatus::Failed => "failed",
    }
}

fn dropout_note(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => ", 1 dropout".to_string(),
        n => format!(", {n} dropouts"),
    }
}

/// Reads a session without touching it: the snapshot plus whatever the journal holds
/// on top (a session that is being recorded right now is mostly in the journal).
fn read_session(file: &Path) -> Result<(Session, usize), String> {
    let mut session = load_snapshot(file).map_err(|e| e.to_string())?;
    let journal = read_journal(&SessionStore::journal_path(file)).map_err(|e| e.to_string())?;
    let mut pending = 0;
    for record in &journal.records {
        if record.seq > session.journal_seq && session.apply(&record.event).is_ok() {
            pending += 1;
        }
    }
    Ok((session, pending))
}

fn info(args: &[String]) -> CmdResult {
    let args = Args::parse(args, &[])?;
    let [file] = args.positional.as_slice() else {
        return Err(Failure::usage("info needs exactly one SESSION_FILE"));
    };
    let file = Path::new(file);
    let (session, pending) =
        read_session(file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    let sr = session.sample_rate;
    println!("session  {}", session.name);
    println!(
        "format   {} Hz, {:?}; length {}; recorded {}",
        sr.hz(),
        session.sample_format,
        format_clock(session.end_frame(), sr, true),
        format_clock(session.recorded_frames(), sr, true),
    );
    if pending > 0 {
        println!("note     {pending} change(s) are in the journal and not yet in the saved file");
    }

    println!("\ntracks ({})", session.tracks.len());
    let channel = |c: Option<u16>| c.map_or_else(|| "-".to_string(), |c| (c + 1).to_string());
    for (index, track) in session.tracks.iter().enumerate() {
        let mut flags = Vec::new();
        if track.armed {
            flags.push("armed");
        }
        if track.muted {
            flags.push("muted");
        }
        if track.soloed {
            flags.push("solo");
        }
        println!(
            "  {:>3}  {:<24} in {:>3}  out {:>3}  {}",
            index + 1,
            track.name,
            channel(track.input),
            channel(track.output),
            flags.join(" ")
        );
    }

    println!("\ntakes ({})", session.takes.len());
    for take in &session.takes {
        println!(
            "  {:>3}  start {}  length {}  {} files  {}  dropouts {}{}",
            take.number,
            format_clock(take.timeline_start, sr, true),
            format_clock(take.frames, sr, true),
            take.files.len(),
            status_name(take.status),
            take.dropouts.len(),
            if take.name.is_empty() {
                String::new()
            } else {
                format!("  \"{}\"", take.name)
            },
        );
        for dropout in &take.dropouts {
            println!(
                "         dropout at {} for {} frames ({:?})",
                format_clock(dropout.at, sr, true),
                dropout.frames,
                dropout.kind
            );
        }
    }

    println!("\nmarkers ({})", session.markers.len());
    for marker in &session.markers {
        let kind = match &marker.kind {
            MarkerKind::User => "marker".to_string(),
            MarkerKind::Scene { number } => format!("scene {number}"),
            MarkerKind::TakeStart { .. } => "take start".to_string(),
            MarkerKind::Dropout => "dropout".to_string(),
        };
        println!(
            "  {}  {:<10}  {}",
            format_clock(marker.position, sr, true),
            kind,
            marker.name
        );
    }
    Ok(())
}
