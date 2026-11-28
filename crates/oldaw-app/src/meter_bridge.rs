//! 64 peak meters with peak-hold, painted in ONE `canvas` element.
//!
//! Animation model (GPUI 0.2.2):
//! * `render()` reads the engine atomics, applies ballistics, and - while
//!   animating - calls `window.request_animation_frame()`.
//! * `request_animation_frame()` == `on_next_frame(|_, cx| cx.notify(current_view))`:
//!   on the next display refresh this view (and only this view) is marked dirty,
//!   the window redraws, `render()` runs again, and the cycle continues.
//! * Sibling views wrapped in `AnyView::cached(..)` are NOT re-rendered by this;
//!   their previous frame's paint commands are replayed.
//! * When `animate` is false nothing is requested: the platform frame tick still
//!   fires, but GPUI finds the window clean and skips layout, paint and present.

use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, IntoElement, Pixels, Render, SharedString, TextRun, Window, canvas, div,
    fill, point, prelude::*, px, rgb, size,
};

use crate::{
    engine::{CHANNELS, Engine},
    theme,
};

const RELEASE_TAU: f32 = 0.35; // seconds, exponential fall-back
const HOLD_TIME: Duration = Duration::from_millis(1500);
const FLOOR_DB: f32 = -60.0;

pub struct MeterBridge {
    engine: Engine,
    label: &'static str,
    display: Vec<f32>,
    hold: Vec<f32>,
    hold_set_at: Vec<Instant>,
    last_tick: Instant,
    pub animate: bool,
    // frame statistics, to prove what the frame loop does
    second_started: Instant,
    frames_this_second: u32,
    pub fps: u32,
    pub total_frames: u64,
    log_frames: bool,
}

impl MeterBridge {
    pub fn new(engine: Engine, label: &'static str, _cx: &mut Context<Self>) -> Self {
        let now = Instant::now();
        Self {
            engine,
            label,
            display: vec![0.0; CHANNELS],
            hold: vec![0.0; CHANNELS],
            hold_set_at: vec![now; CHANNELS],
            last_tick: now,
            animate: true,
            second_started: now,
            frames_this_second: 0,
            fps: 0,
            total_frames: 0,
            log_frames: std::env::var_os("OLDAW_FRAME_LOG").is_some(),
        }
    }

    pub fn set_animate(&mut self, animate: bool, cx: &mut Context<Self>) {
        self.animate = animate;
        self.last_tick = Instant::now();
        cx.notify();
    }

    /// Pull the newest levels from the engine and advance the ballistics.
    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.25);
        self.last_tick = now;
        let decay = (-dt / RELEASE_TAU).exp();

        for ch in 0..CHANNELS {
            let level = self.engine.0.level(ch);
            self.display[ch] = (self.display[ch] * decay).max(level);
            if level >= self.hold[ch] {
                self.hold[ch] = level;
                self.hold_set_at[ch] = now;
            } else if now.duration_since(self.hold_set_at[ch]) > HOLD_TIME {
                self.hold[ch] = (self.hold[ch] * decay).max(level);
            }
        }

        self.total_frames += 1;
        self.frames_this_second += 1;
        if now.duration_since(self.second_started) >= Duration::from_secs(1) {
            self.fps = self.frames_this_second;
            self.frames_this_second = 0;
            self.second_started = now;
            if self.log_frames {
                eprintln!(
                    "[frames] {} fps={} total={}",
                    self.label, self.fps, self.total_frames
                );
            }
        }
    }
}

/// Linear peak (0..1) -> meter travel (0..1) on a dB scale.
fn travel(level: f32) -> f32 {
    if level <= 0.000_01 {
        return 0.0;
    }
    let db = 20.0 * level.log10();
    ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
}

impl Render for MeterBridge {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.tick();
        if self.animate {
            // Re-render this view on the next display refresh.
            window.request_animation_frame();
        }

        // The canvas closures are 'static, so hand them owned snapshots.
        let levels: Vec<f32> = self.display.iter().copied().map(travel).collect();
        let holds: Vec<f32> = self.hold.iter().copied().map(travel).collect();
        let status: SharedString = format!(
            "{}  {} fps  frame {}{}",
            self.label,
            self.fps,
            self.total_frames,
            if self.animate { "" } else { "  (paused)" }
        )
        .into();

        div().size_full().bg(rgb(theme::PANEL)).child(
            canvas(
                // prepaint: runs after layout; compute anything that depends on bounds.
                move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                    MeterGeometry::new(bounds, CHANNELS)
                },
                // paint: emit primitives.
                move |bounds: Bounds<Pixels>,
                      geo: MeterGeometry,
                      window: &mut Window,
                      cx: &mut App| {
                    paint_meters(bounds, &geo, &levels, &holds, &status, window, cx);
                },
            )
            .size_full(),
        )
    }
}

struct MeterGeometry {
    left: f32,
    top: f32,
    slot: f32,
    bar_width: f32,
    height: f32,
}

impl MeterGeometry {
    fn new(bounds: Bounds<Pixels>, channels: usize) -> Self {
        const PAD: f32 = 8.0;
        const LABEL: f32 = 16.0;
        let width = f32::from(bounds.size.width) - 2.0 * PAD;
        let slot = width / channels as f32;
        Self {
            left: f32::from(bounds.origin.x) + PAD,
            top: f32::from(bounds.origin.y) + PAD,
            slot,
            bar_width: (slot - 2.0).max(1.0),
            height: (f32::from(bounds.size.height) - 2.0 * PAD - LABEL).max(4.0),
        }
    }
}

fn paint_meters(
    bounds: Bounds<Pixels>,
    geo: &MeterGeometry,
    levels: &[f32],
    holds: &[f32],
    status: &SharedString,
    window: &mut Window,
    cx: &mut App,
) {
    // Snap to device pixels: GPUI does not round quad bounds, so un-snapped
    // edges are anti-aliased and thin lines look soft.
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;

    const GREEN_TOP: f32 = 0.70; // -18 dBFS
    const YELLOW_TOP: f32 = 0.90; // -6 dBFS

    let bottom = snap(geo.top + geo.height);
    let bar_w = px(snap(geo.bar_width).max(1.0 / scale));

    // One layer for the whole bridge: all quads are batched together.
    window.paint_layer(bounds, |window| {
        for (ch, (&level, &hold)) in levels.iter().zip(holds).enumerate() {
            let x = px(snap(geo.left + ch as f32 * geo.slot + 1.0));

            // track
            window.paint_quad(fill(
                Bounds::new(point(x, px(snap(geo.top))), size(bar_w, px(geo.height))),
                rgb(theme::METER_TRACK),
            ));

            // level, as up to three stacked colour zones
            let zones = [
                (0.0, GREEN_TOP, theme::METER_GREEN),
                (GREEN_TOP, YELLOW_TOP, theme::METER_YELLOW),
                (YELLOW_TOP, 1.0, theme::METER_RED),
            ];
            for (from, to, color) in zones {
                if level <= from {
                    break;
                }
                let y_top = snap(bottom - level.min(to) * geo.height);
                let y_bottom = snap(bottom - from * geo.height);
                window.paint_quad(fill(
                    Bounds::new(point(x, px(y_top)), size(bar_w, px(y_bottom - y_top))),
                    rgb(color),
                ));
            }

            // peak-hold line
            if hold > 0.0 {
                let color = if hold > YELLOW_TOP {
                    theme::METER_RED
                } else if hold > GREEN_TOP {
                    theme::METER_YELLOW
                } else {
                    theme::TEXT
                };
                let y = snap(bottom - hold * geo.height);
                window.paint_quad(fill(
                    Bounds::new(point(x, px(y)), size(bar_w, px(2.0))),
                    rgb(color),
                ));
            }
        }
    });

    // Text inside a canvas: shape a line with the window text system, then paint it.
    let text_style = window.text_style();
    let font_size = px(11.0);
    let line_height = px(14.0);
    let label_y = px(bottom + 2.0);

    for ch in (0..levels.len()).step_by(8) {
        let text: SharedString = format!("{}", ch + 1).into();
        let run = TextRun {
            len: text.len(),
            font: text_style.font(),
            color: rgb(theme::TEXT_DIM).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text, font_size, &[run], None);
        let x = px(geo.left + ch as f32 * geo.slot + 1.0);
        line.paint(point(x, label_y), line_height, window, cx).ok();
    }

    let run = TextRun {
        len: status.len(),
        font: text_style.font(),
        color: rgb(theme::TEXT_DIM).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(status.clone(), font_size, &[run], None);
    let x = bounds.origin.x + bounds.size.width - line.width - px(8.0);
    line.paint(point(x, label_y), line_height, window, cx).ok();
}
