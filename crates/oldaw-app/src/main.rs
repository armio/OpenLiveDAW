//! OpenLiveDAW desktop application: a touch-first live multitrack recorder front end.
//!
//! The UI talks to the engine only through `oldaw_core::engine_api::EngineControl`. For now
//! the only engine is the in-memory [`demo_engine::DemoEngine`]; the real one will be chosen
//! here, behind the same trait.

mod assets;
mod chrome;
mod components;
mod demo_engine;
mod file_dialog;
mod format;
mod gesture;
mod meter_layout;
mod model;
mod shell;
mod text_input;
mod theme;
mod timeline_layout;
mod views;

use std::sync::Arc;

use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px,
    size,
};
use oldaw_core::engine_api::EngineControl;

use crate::demo_engine::{DemoConfig, DemoEngine};
use crate::model::{AppModel, ViewId};
use crate::shell::Shell;

const USAGE: &str = "\
OpenLiveDAW - live multitrack recorder

Usage: openlivedaw [OPTIONS]

Options:
  --demo                Use the in-memory demo engine (currently the only engine)
  --tracks N            Demo: number of tracks, 1-512 (default 48)
  --empty               Demo: start without the two example takes and their markers
  --demo-alerts         Demo: raise one toast, one warning and one dropout after start
  --no-session          Demo: start without a session (shows the empty state)
  --no-device           Demo: start without an open audio device
  --view NAME           Start on a view: meters, tracks, timeline, session, setup
  --window-size WxH     Initial window size in logical pixels (default 1440x900)
  -h, --help            Show this help

Environment:
  OLDAW_LOG=LEVEL       Log to stderr (error, warn, info, debug, trace)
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

/// The engine the UI talks to, and whether it is the in-memory demo (the UI then stubs the
/// platform file dialogs, because the demo has no disk).
struct EngineChoice {
    engine: Arc<dyn EngineControl>,
    is_demo: bool,
}

/// Create the engine. This is the ONLY place an engine is constructed: the real audio engine
/// is to be selected here, behind the same trait. `--demo` forces the demo engine; it is
/// also the only one so far.
fn create_engine(options: &Options) -> EngineChoice {
    if !options.demo {
        log::info!("no audio engine is built in yet; using the demo engine");
    }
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
    EngineChoice {
        engine,
        is_demo: true,
    }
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
    let EngineChoice { engine, is_demo } = create_engine(&options);

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            shell::bind_keys(cx);
            text_input::bind_keys(cx);
            // The window is the application: closing it quits.
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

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
                    model.set_view(start_view);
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
        assert!(parse(&["--frobnicate"]).is_err());
    }
}
