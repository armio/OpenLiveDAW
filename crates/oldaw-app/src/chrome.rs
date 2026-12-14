//! Persistent chrome: the pieces of the top bar, the navigation rail and the transport bar.
//!
//! Each piece is its own entity that observes the model, so the shell can show it through
//! `AnyView::cached`: a piece re-renders only when the model reports a chrome change (or,
//! for the clock, when a visible character changes), not on every meter frame.

use std::time::Instant;

use gpui::{Context, Div, Entity, IntoElement, Render, Subscription, Window, div, prelude::*, px};
use oldaw_core::engine_api::{ConsoleState, DeviceState, TransportState};

use crate::assets::Icon;
use crate::components::{
    Button, ButtonSize, ButtonVariant, Chip, StatusItem, Toggle, Tone, icon, numeric, one_line,
};
use crate::format::{self, Urgency};
use crate::model::{AppModel, ViewId};
use crate::theme::{color, font, size, space, text, weight};

/// Whether the window is narrow enough for the compact top bar.
fn is_compact(window: &Window) -> bool {
    f32::from(window.viewport_size().width) < size::COMPACT_BELOW_W
}

fn observe_model<T: 'static>(model: &Entity<AppModel>, cx: &mut Context<T>) -> Subscription {
    cx.observe(model, |_, _, cx| cx.notify())
}

/// Run `f` on the model with the current time and mark the chrome dirty.
fn act<T: 'static>(
    model: &Entity<AppModel>,
    cx: &mut Context<T>,
    f: impl FnOnce(&mut AppModel, Instant),
) {
    model.update(cx, |m, cx| {
        f(m, Instant::now());
        cx.notify();
    });
}

// ---------------------------------------------------------------- top bar, left

/// Session name and transport state chip.
pub struct TopLeft {
    model: Entity<AppModel>,
    _observe: Subscription,
}

impl TopLeft {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = observe_model(&model, cx);
        TopLeft { model, _observe }
    }
}

impl Render for TopLeft {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = is_compact(window);
        let model = self.model.read(cx);
        let name = model
            .session
            .as_ref()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "No session".into());
        let chip = match model.status.transport {
            TransportState::Stopped => Chip::new(format::transport_label(TransportState::Stopped))
                .icon(Icon::Stop)
                .tone(Tone::Neutral),
            TransportState::Playing => Chip::new(format::transport_label(TransportState::Playing))
                .icon(Icon::Play)
                .tone(Tone::Play),
            TransportState::Recording => {
                Chip::new(format::transport_label(TransportState::Recording))
                    .icon(Icon::Record)
                    .tone(Tone::Record)
            }
        };
        if compact {
            // A narrow window leaves about 90 px here: the name goes under the chip, cut by
            // character count (`truncate()` needs a definite width, which a flex row lacks).
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_start()
                .justify_center()
                .gap(px(space::S1))
                .overflow_hidden()
                .child(chip)
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(text::CAPTION))
                        .font_weight(weight::NAME)
                        .child(format::ellipsize(&name, 10)),
                );
        }
        div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .overflow_hidden()
            .child(chip)
            .child(
                one_line(name)
                    .text_size(px(text::LABEL))
                    .font_weight(weight::NAME),
            )
    }
}

// ---------------------------------------------------------------- top bar, clock

/// The big time display. Notified by the shell only when its text changes.
pub struct ClockView {
    model: Entity<AppModel>,
}

impl ClockView {
    pub fn new(model: Entity<AppModel>) -> Self {
        ClockView { model }
    }
}

impl Render for ClockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let face = model.clock.clone();
        let recording = model.is_recording();
        let secondary_px = if is_compact(window) {
            text::TIME_SECONDARY_COMPACT
        } else {
            text::TIME_SECONDARY
        };
        div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S4))
            .child(
                numeric(face.primary)
                    .font_family(font::DISPLAY)
                    .text_size(px(text::TIME_PRIMARY))
                    .line_height(px(size::TOPBAR_H - space::S2))
                    .font_weight(weight::STRONG),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(text::BODY))
                            .line_height(px(text::BODY + space::S1))
                            .font_family(font::CAPS)
                            .font_weight(weight::STRONG)
                            .text_color(if recording {
                                color::RECORD_LIVE
                            } else {
                                color::TEXT_MUTED
                            })
                            .whitespace_nowrap()
                            .child(face.caption),
                    )
                    .child(
                        numeric(face.secondary)
                            .font_family(font::DISPLAY)
                            .text_size(px(secondary_px))
                            .line_height(px(secondary_px + space::S1))
                            .text_color(color::TEXT),
                    ),
            )
    }
}

// ---------------------------------------------------------------- top bar, status cluster

/// Disk, buffer, dropouts, device, console and engine load.
pub struct StatusCluster {
    model: Entity<AppModel>,
    _observe: Subscription,
}

impl StatusCluster {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = observe_model(&model, cx);
        StatusCluster { model, _observe }
    }

    /// Width of one item and of the whole cluster for a window.
    pub fn widths(window: &Window) -> (f32, f32) {
        if is_compact(window) {
            let total = COMPACT_ROW.iter().sum::<f32>() + 3.0 * space::S1;
            (COMPACT_ROW[0], total)
        } else {
            let total = WIDE_ROW.iter().sum::<f32>() + 3.0 * space::S3;
            (WIDE_ROW[0], total)
        }
    }
}

/// Compact window, first row: disk, buffer, dropouts, load in caption size. The second row
/// is the device (all the room the console state leaves) and the console.
const COMPACT_ROW: [f32; 4] = [112.0, 94.0, 94.0, 94.0];
const COMPACT_CONSOLE_W: f32 = 108.0;
/// Regular window, first row: disk, buffer, dropouts, load (each as wide as its longest
/// text). The second row is the device, which gets all the room the console state leaves,
/// so that "48 kHz · Dante Virtual Soundcard" is not cut short.
const WIDE_ROW: [f32; 4] = [128.0, 104.0, 118.0, 110.0];
const WIDE_CONSOLE_W: f32 = 150.0;

impl Render for StatusCluster {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let status = &model.status;
        let compact = is_compact(window);
        let (_, total_w) = Self::widths(window);
        let text_px = if compact { text::CAPTION } else { text::BODY };
        // Widths by position: [disk, buffer, dropouts, load, device, console].
        let widths = if compact {
            [
                COMPACT_ROW[0],
                COMPACT_ROW[1],
                COMPACT_ROW[2],
                COMPACT_ROW[3],
                total_w - COMPACT_CONSOLE_W - space::S1,
                COMPACT_CONSOLE_W,
            ]
        } else {
            [
                WIDE_ROW[0],
                WIDE_ROW[1],
                WIDE_ROW[2],
                WIDE_ROW[3],
                total_w - WIDE_CONSOLE_W - space::S3,
                WIDE_CONSOLE_W,
            ]
        };
        let item = |slot: usize, icon: Icon, value: String| {
            StatusItem::new(icon, value)
                .width(widths[slot])
                .text_px(text_px)
        };

        let disk = item(
            0,
            Icon::Disk,
            format::disk_remaining(status.disk_remaining_secs),
        )
        .numeric(true)
        .urgency(format::disk_urgency(status.disk_remaining_secs));
        let buffer = item(
            1,
            Icon::Buffer,
            format!("Buf {}", format::percent(status.capture_fill)),
        )
        .numeric(true)
        .urgency(format::buffer_urgency(status.capture_fill));
        let drops = item(2, Icon::Check, format::dropouts(status.dropouts))
            .numeric(true)
            .urgency(if status.dropouts > 0 {
                Urgency::Critical
            } else {
                Urgency::Normal
            });
        let device = item(
            4,
            Icon::Device,
            format::device_label(status.device, model.device_name(), status.sample_rate),
        )
        .urgency(match status.device {
            DeviceState::Running => Urgency::Normal,
            DeviceState::Closed => Urgency::Warning,
            DeviceState::Reconnecting => Urgency::Critical,
        });
        let console = item(
            5,
            Icon::Console,
            format::console_label(status.console).to_string(),
        )
        .urgency(match status.console {
            ConsoleState::Lost => Urgency::Warning,
            _ => Urgency::Normal,
        });
        let load = item(
            3,
            Icon::Load,
            format!("Load {}", format::percent(status.callback_load)),
        )
        .numeric(true);

        let gap = if compact { space::S1 } else { space::S3 };
        let row = || div().flex().flex_row().items_center().gap(px(gap));
        let first = row().child(disk).child(buffer).child(drops).child(load);
        let second = row().child(device).child(console);
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(space::S2))
            .child(first)
            .child(second)
    }
}

// ---------------------------------------------------------------- navigation rail

/// The four destinations. The active one has the accent bar, tint and text.
pub struct NavRail {
    model: Entity<AppModel>,
    _observe: Subscription,
}

impl NavRail {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = observe_model(&model, cx);
        NavRail { model, _observe }
    }
}

fn nav_icon(view: ViewId) -> Icon {
    match view {
        ViewId::Meters => Icon::Meters,
        ViewId::Tracks => Icon::Tracks,
        ViewId::Session => Icon::Session,
        ViewId::Setup => Icon::Setup,
    }
}

impl Render for NavRail {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.model.read(cx).view;
        let items = ViewId::ALL.into_iter().map(|view| {
            let is_active = view == active;
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                // The accent bar marks the active destination (not colour alone: position).
                .child(
                    div()
                        .flex_none()
                        .w(px(space::S1))
                        .h(px(size::NAV_ITEM_H - space::S4))
                        .rounded(px(space::S1))
                        .bg(if is_active {
                            color::ACCENT
                        } else {
                            color::TRANSPARENT
                        }),
                )
                .child(
                    Button::new(("nav", view as usize))
                        .label(view.label())
                        .icon(nav_icon(view))
                        .size(ButtonSize::Nav)
                        .variant(ButtonVariant::Ghost)
                        .selected(is_active)
                        .icon_color(if is_active {
                            color::ACCENT
                        } else {
                            color::TEXT_MUTED
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act(&this.model, cx, |m, _| m.set_view(view));
                        })),
                )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(space::S2))
            .py(px(space::S3))
            .bg(color::SURFACE)
            .border_r_1()
            .border_color(color::BORDER)
            .children(items)
    }
}

// ---------------------------------------------------------------- transport bar

/// Prev / Next marker, STOP / PLAY / RECORD, + MARKER and the record lock.
pub struct TransportBar {
    model: Entity<AppModel>,
    _observe: Subscription,
}

impl TransportBar {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = observe_model(&model, cx);
        TransportBar { model, _observe }
    }
}

impl Render for TransportBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let recording = model.is_recording();
        let playing = model.is_playing();
        let locked = model.record_lock;
        let has_session = model.session.is_some();

        let group = || div().flex().flex_row().items_center().gap(px(space::S3));

        let prev = Button::new("transport-prev")
            .label("PREV")
            .icon(Icon::Prev)
            .size(ButtonSize::TransportWide)
            .disabled(recording || !has_session)
            .on_click(cx.listener(|this, _, _, cx| {
                act(&this.model, cx, |m, now| m.locate_prev_marker(now))
            }));
        let next = Button::new("transport-next")
            .label("NEXT")
            .icon(Icon::Next)
            .size(ButtonSize::TransportWide)
            .disabled(recording || !has_session)
            .on_click(cx.listener(|this, _, _, cx| {
                act(&this.model, cx, |m, now| m.locate_next_marker(now))
            }));

        // While the lock is on, STOP looks disabled and only explains itself when tapped.
        let stop = Button::new("transport-stop")
            .label("STOP")
            .icon(if recording && locked {
                Icon::Lock
            } else {
                Icon::Stop
            })
            .size(ButtonSize::Transport)
            .disabled((recording && locked) || (!recording && !playing))
            .on_click(
                cx.listener(|this, _, _, cx| act(&this.model, cx, |m, now| m.press_stop(now))),
            );
        let play = Button::new("transport-play")
            .label("PLAY")
            .icon(Icon::Play)
            .size(ButtonSize::Transport)
            .variant(if playing {
                ButtonVariant::Play
            } else {
                ButtonVariant::Neutral
            })
            .icon_color(color::PLAY)
            .selected(playing)
            .disabled(recording || !has_session)
            .on_click(
                cx.listener(|this, _, _, cx| act(&this.model, cx, |m, now| m.press_play(now))),
            );
        // The one primary action: the only solid red control.
        let record = Button::new("transport-record")
            .label(if recording { "REC" } else { "RECORD" })
            .icon(Icon::Record)
            .size(ButtonSize::Record)
            .variant(ButtonVariant::PrimaryRecord)
            .selected(recording)
            .on_click(
                cx.listener(|this, _, _, cx| act(&this.model, cx, |m, now| m.press_record(now))),
            );

        let summary = record_summary(model);

        let marker = Button::new("transport-marker")
            .label("+ MARKER")
            .icon(Icon::MarkerAdd)
            .size(ButtonSize::TransportWide)
            .disabled(!has_session)
            .on_click(
                cx.listener(|this, _, _, cx| act(&this.model, cx, |m, now| m.add_marker(now))),
            );
        let lock = Toggle::new("transport-lock", locked)
            .labels("LOCKED", "LOCK")
            .icons(Icon::Lock, Icon::Unlock)
            .size(ButtonSize::TransportWide)
            .on_click(cx.listener(|this, _, _, cx| {
                act(&this.model, cx, |m, now| m.toggle_record_lock(now))
            }));

        div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .px(px(space::S4))
            .gap(px(space::S4))
            .bg(color::SURFACE)
            .border_t_1()
            .border_color(color::BORDER)
            .child(group().flex_1().justify_start().child(prev).child(next))
            .child(
                group()
                    .flex_none()
                    .child(stop)
                    .child(play)
                    .child(record)
                    .child(summary),
            )
            .child(group().flex_1().justify_end().child(marker).child(lock))
    }
}

/// Beside RECORD: before a take, how many armed tracks have an input on the open device and
/// which do not ("32/48 ready" / "No input: 33–48"); during a take, how many files are being
/// written. The box keeps its width when empty, so RECORD stays where it is.
fn record_summary(model: &AppModel) -> Div {
    let line = |content: String, px_size: f32, tint: gpui::Rgba| {
        numeric(content)
            .line_clamp(1)
            .text_ellipsis()
            .text_size(px(px_size))
            .text_color(tint)
    };
    let body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .justify_center()
        .gap(px(2.0));
    let (glyph, body) = if let Some(files) = model.recording_files() {
        let missing = model.recording_missing().len();
        let body = body
            .child(
                line(
                    format!(
                        "{files} file{} recording",
                        if files == 1 { "" } else { "s" }
                    ),
                    text::LABEL,
                    color::TEXT,
                )
                .font_weight(weight::NAME),
            )
            .child(if missing > 0 {
                line(
                    format!("{missing} armed not recorded"),
                    text::CAPTION,
                    color::WARNING,
                )
            } else {
                line("every armed track".into(), text::CAPTION, color::TEXT_MUTED)
            });
        (
            Some(if missing > 0 {
                (Icon::Alert, color::WARNING)
            } else {
                (Icon::Record, color::RECORD_LIVE)
            }),
            body,
        )
    } else if let Some(ready) = model.record_readiness() {
        if ready.armed == 0 {
            (
                None,
                body.child(line("0 armed".into(), text::LABEL, color::TEXT_MUTED))
                    .child(line(
                        "Arm tracks in TRACKS".into(),
                        text::CAPTION,
                        color::TEXT_MUTED,
                    )),
            )
        } else if ready.missing.is_empty() {
            (
                Some((Icon::Check, color::PLAY)),
                body.child(
                    line(
                        format!("{}/{} ready", ready.ready, ready.armed),
                        text::LABEL,
                        color::TEXT,
                    )
                    .font_weight(weight::NAME),
                )
                .child(line(
                    "every armed track has an input".into(),
                    text::CAPTION,
                    color::TEXT_MUTED,
                )),
            )
        } else {
            (
                Some((Icon::Alert, color::WARNING)),
                body.child(
                    line(
                        format!("{}/{} ready", ready.ready, ready.armed),
                        text::LABEL,
                        color::WARNING,
                    )
                    .font_weight(weight::NAME),
                )
                .child(line(
                    format!("No input: {}", format::number_ranges(&ready.missing, 2)),
                    text::CAPTION,
                    color::WARNING,
                )),
            )
        }
    } else {
        (None, body)
    };
    div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(space::S2))
        .w(px(size::RECORD_SUMMARY_W))
        .h(px(size::TRANSPORT_BTN))
        .children(glyph.map(|(name, tint)| icon(name, size::ICON_SM, tint)))
        .child(body)
}
