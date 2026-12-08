//! OpenLiveDAW desktop application: a touch-first live multitrack recorder front end.
//!
//! The UI talks to the engine only through `oldaw_core::engine_api::EngineControl`. Normally
//! that is the real audio engine (`oldaw_engine::Engine`: real devices plus the simulated
//! ones); `--demo` selects the in-memory [`demo_engine::DemoEngine`], which needs no audio
//! hardware and no disk. Both are constructed in [`create_engine`] and nowhere else.

mod arrange_layout;
mod assets;
mod chrome;
mod components;
mod demo_engine;
#[cfg(test)]
mod engine_tests;
mod file_dialog;
mod format;
mod gesture;
mod meter_layout;
mod model;
mod prefs;
mod shell;
mod text_input;
mod theme;
mod timeline_layout;
mod views;
mod waveform;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px,
    size,
};
use oldaw_core::engine_api::{EngineCommand, EngineControl};

use crate::demo_engine::{DemoConfig, DemoEngine};
use crate::model::{AppModel, ViewId};
use crate::shell::Shell;

const USAGE: &str = "\
OpenLiveDAW - live multitrack recorder

Usage: openlivedaw [OPTIONS]

Without --demo the real audio engine runs: open the console's audio device in SETUP, create
or open a session in SESSION, then RECORD. The simulated devices \"Sim 64\" and \"Sim 128\"
are always listed, so the whole flow can be tried without hardware.

Options:
  --demo                Use the in-memory demo engine (no audio device, nothing on disk)
  --session FILE        Open this session file (*.oldaw) at start-up
  --session-dir DIR     Folder the New session dialog starts in (default: the folder of
                        the open session, else ~/OpenLiveDAW Sessions)
  --tracks N            Demo: number of tracks, 1-512 (default 48)
  --empty               Demo: start without the two example takes and their markers
  --demo-alerts         Demo: raise one toast, one warning and one dropout after start
  --no-session          Demo: start without a session (shows the empty state)
  --no-device           Demo: start without an open audio device
  --view NAME           Start on a view: meters, tracks, session, setup
  --window-size WxH     Initial window size in logical pixels (default 1440x900)
  --sim-console PORT    Also run a simulated Yamaha DM5 Compact (RCP) on 127.0.0.1:PORT;
                        point SETUP > Console at 127.0.0.1:PORT (or tap Find console)
                        to try the console link
  -h, --help            Show this help

Environment:
  OLDAW_LOG=LEVEL       Log to stderr (error, warn, info, debug, trace)
  OLDAW_SESSION_DIR=DIR Same as --session-dir (the option wins)
";

/// Parsed command line.
#[derive(Clone, Debug, PartialEq)]
struct Options {
    demo: bool,
    tracks: u16,
    prepopulate: bool,
    demo_alerts: bool,
    open_session: bool,
    open_device: bool,
    view: ViewId,
    window_size: (f32, f32),
    /// Folder the New session dialog starts in, when given.
    session_dir: Option<PathBuf>,
    /// Session file to open at start-up.
    session: Option<PathBuf>,
    /// Port of the simulated console to run on localhost.
    sim_console: Option<u16>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            demo: false,
            tracks: 48,
            prepopulate: true,
            demo_alerts: false,
            open_session: true,
            open_device: true,
            view: ViewId::Meters,
            window_size: (theme::size::WINDOW_W, theme::size::WINDOW_H),
            session_dir: None,
            session: None,
            sim_console: None,
        }
    }
}

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq)]
enum Invocation {
    Run(Options),
    Help,
}

fn parse_size(text: &str) -> Option<(f32, f32)> {
    let (w, h) = text.split_once(['x', 'X'])?;
    let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
    (w >= 320 && h >= 240 && w <= 16_384 && h <= 16_384).then_some((w as f32, h as f32))
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Invocation, String> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(Invocation::Help),
            "--demo" => options.demo = true,
            "--empty" => options.prepopulate = false,
            "--demo-alerts" => options.demo_alerts = true,
            "--no-session" => options.open_session = false,
            "--no-device" => options.open_device = false,
            "--tracks" => {
                let text = value("--tracks")?;
                options.tracks = text
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=512).contains(n))
                    .ok_or_else(|| format!("--tracks: expected 1-512, got {text:?}"))?;
            }
            "--view" => {
                let text = value("--view")?;
                options.view =
                    ViewId::parse(&text).ok_or_else(|| format!("--view: unknown view {text:?}"))?;
            }
            "--window-size" => {
                let text = value("--window-size")?;
                options.window_size = parse_size(&text)
                    .ok_or_else(|| format!("--window-size: expected WxH, got {text:?}"))?;
            }
            "--session" => {
                let text = value("--session")?;
                if text.is_empty() {
                    return Err("--session: expected a session file".into());
                }
                options.session = Some(PathBuf::from(text));
            }
            "--session-dir" => {
                let text = value("--session-dir")?;
                if text.is_empty() {
                    return Err("--session-dir: expected a folder".into());
                }
                options.session_dir = Some(PathBuf::from(text));
            }
            "--sim-console" => {
                let text = value("--sim-console")?;
                options.sim_console = Some(
                    text.parse::<u16>()
                        .ok()
                        .filter(|p| *p != 0)
                        .ok_or_else(|| format!("--sim-console: expected a port, got {text:?}"))?,
                );
            }
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    Ok(Invocation::Run(options))
}

struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        eprintln!(
            "[{}] {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
    }

    fn flush(&self) {}
}

static LOGGER: StderrLog = StderrLog;

fn init_logging() {
    let level = match std::env::var("OLDAW_LOG")
        .ok()
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("trace") => log::LevelFilter::Trace,
        Some("debug") => log::LevelFilter::Debug,
        Some("info") => log::LevelFilter::Info,
        Some("warn") => log::LevelFilter::Warn,
        Some(_) | None => log::LevelFilter::Error,
    };
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(level);
    }
}

/// How long quitting waits for the real engine to close its files.
const ENGINE_STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// The engine the UI talks to, and whether it is the in-memory demo (the UI then stubs the
/// platform file dialogs, because the demo has no disk).
struct EngineChoice {
    engine: Arc<dyn EngineControl>,
    is_demo: bool,
    /// The real engine's own handle, kept to wait for its shutdown when the application
    /// quits. `None` for the demo engine.
    real: Option<oldaw_engine::Engine>,
}

/// Create the engine. This is the ONLY place an engine is constructed. `--demo` selects the
/// in-memory demo engine; otherwise the real audio engine runs with every backend the build
/// offers (real devices through cpal, plus the simulated devices).
fn create_engine(options: &Options) -> EngineChoice {
    if options.demo {
        let engine = DemoEngine::start(DemoConfig {
            tracks: options.tracks,
            prepopulate: options.prepopulate,
            script: if options.demo_alerts {
                DemoConfig::sample_alert_script()
            } else {
                Vec::new()
            },
            open_session: options.open_session,
            open_device: options.open_device,
        });
        return EngineChoice {
            engine,
            is_demo: true,
            real: None,
        };
    }
    let backends = oldaw_engine::default_backends();
    log::info!(
        "starting the audio engine with backends: {}",
        backends
            .iter()
            .map(|b| b.name())
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut config = oldaw_engine::EngineConfig {
        // The Setup view shows this length until the operator changes it.
        pre_record_secs: model::actions::PRE_RECORD_DEFAULT_SECS,
        ..oldaw_engine::EngineConfig::default()
    };
    if let Some(port) = options.sim_console {
        // "Find console" also asks the simulated console (loopback is never swept).
        config
            .console_search
            .discovery
            .extra
            .push(std::net::SocketAddr::from(([127, 0, 0, 1], port)));
    }
    let engine = oldaw_engine::Engine::spawn(config, backends);
    EngineChoice {
        engine: Arc::new(engine.clone()),
        is_demo: false,
        real: Some(engine),
    }
}

/// The folder new sessions start in when the command line or the environment names one.
fn session_dir_override(options: &Options) -> Option<PathBuf> {
    options.session_dir.clone().or_else(|| {
        std::env::var_os("OLDAW_SESSION_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
    })
}

fn main() {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(Invocation::Run(options)) => options,
        Ok(Invocation::Help) => {
            print!("{USAGE}");
            return;
        }
        Err(message) => {
            eprintln!("openlivedaw: {message}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    init_logging();
    // Kept alive for as long as the application runs.
    let _sim_console = options.sim_console.and_then(|port| {
        match oldaw_console::mock::MockConsole::bind(
            &format!("127.0.0.1:{port}"),
            oldaw_console::mock::MockConfig::demo(),
        ) {
            Ok(mock) => {
                eprintln!("openlivedaw: simulated DM5 Compact listening on 127.0.0.1:{port}");
                Some(mock)
            }
            Err(e) => {
                eprintln!("openlivedaw: --sim-console: cannot listen on port {port}: {e}");
                None
            }
        }
    });
    let EngineChoice {
        engine,
        is_demo,
        real,
    } = create_engine(&options);
    let session_dir = session_dir_override(&options);
    let session_file = options.session.clone();

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            // Without the bundled fonts the text falls back to a system font: still usable.
            if let Err(err) = cx.text_system().add_fonts(assets::fonts()) {
                eprintln!("openlivedaw: could not load the bundled fonts: {err}");
            }
            shell::bind_keys(cx);
            text_input::bind_keys(cx);
            // The window is the application: closing it quits.
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            // Quitting must not cut the engine off while it closes the files of a take: ask
            // it to shut down (a no-op when the UI already did) and wait until it has.
            if let Some(real) = real.clone() {
                cx.on_app_quit(move |_| {
                    real.send(EngineCommand::Shutdown);
                    if !real.wait_stopped(ENGINE_STOP_TIMEOUT) {
                        eprintln!(
                            "openlivedaw: the audio engine did not stop within {} s; a take \
                             that was still recording is repaired when its session is opened \
                             again",
                            ENGINE_STOP_TIMEOUT.as_secs()
                        );
                    }
                    async {}
                })
                .detach();
            }

            let (width, height) = options.window_size;
            let window_size = size(px(width), px(height));
            // Centre on the primary display, but never above or left of its origin.
            let mut bounds = Bounds::centered(None, window_size, cx);
            bounds.origin = point(bounds.origin.x.max(px(0.0)), bounds.origin.y.max(px(0.0)));
            let window_options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("OpenLiveDAW".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(
                    px(theme::size::WINDOW_MIN_W),
                    px(theme::size::WINDOW_MIN_H),
                )),
                app_id: Some("openlivedaw".into()),
                ..Default::default()
            };
            let start_view = options.view;
            let opened = cx.open_window(window_options, move |window, cx| {
                let model = cx.new(|_| {
                    let mut model = AppModel::new(engine);
                    model.demo_mode = is_demo;
                    // The demo keeps its layout fixed (screenshots) unless a preferences
                    // directory is named explicitly.
                    if (!is_demo || prefs::has_override())
                        && let Some(path) = prefs::default_path()
                    {
                        model.load_prefs(path);
                    }
                    model.session_parent_override = session_dir.clone();
                    model.set_view(start_view);
                    // The real engine lists devices only when asked.
                    model.refresh_devices();
                    if let Some(file) = session_file.clone() {
                        model.open_session_file(file, Instant::now());
                    }
                    model
                });
                cx.new(|cx| Shell::new(model, window, cx))
            });
            match opened {
                Ok(_) => cx.activate(true),
                Err(err) => {
                    eprintln!("openlivedaw: could not open the window: {err:#}");
                    cx.quit();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Invocation, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn defaults() {
        assert_eq!(parse(&[]), Ok(Invocation::Run(Options::default())));
        let Ok(Invocation::Run(options)) = parse(&["--demo"]) else {
            panic!()
        };
        assert!(options.demo);
        assert_eq!(options.tracks, 48);
        assert_eq!(options.window_size, (1440.0, 900.0));
    }

    #[test]
    fn all_options() {
        let parsed = parse(&[
            "--demo",
            "--tracks",
            "128",
            "--empty",
            "--demo-alerts",
            "--no-session",
            "--no-device",
            "--view",
            "Tracks",
            "--window-size",
            "1920x1080",
            "--session-dir",
            "/tmp/sessions",
            "--session",
            "/tmp/sessions/Show/Show.oldaw",
        ]);
        assert_eq!(
            parsed,
            Ok(Invocation::Run(Options {
                demo: true,
                tracks: 128,
                prepopulate: false,
                demo_alerts: true,
                open_session: false,
                open_device: false,
                view: ViewId::Tracks,
                window_size: (1920.0, 1080.0),
                session_dir: Some(PathBuf::from("/tmp/sessions")),
                session: Some(PathBuf::from("/tmp/sessions/Show/Show.oldaw")),
                sim_console: None,
            }))
        );
        assert_eq!(parse(&["--help", "--bogus"]), Ok(Invocation::Help));
    }

    #[test]
    fn errors() {
        assert!(parse(&["--tracks"]).is_err());
        assert!(parse(&["--tracks", "0"]).is_err());
        assert!(parse(&["--tracks", "many"]).is_err());
        assert!(parse(&["--view", "mixer"]).is_err());
        assert!(parse(&["--window-size", "1440"]).is_err());
        assert!(parse(&["--window-size", "10x10"]).is_err());
        assert!(parse(&["--session"]).is_err());
        assert!(parse(&["--session-dir"]).is_err());
        assert!(parse(&["--session-dir", ""]).is_err());
        assert!(parse(&["--frobnicate"]).is_err());
    }
}
