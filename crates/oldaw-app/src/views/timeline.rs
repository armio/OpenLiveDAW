//! View 3, TIMELINE (virtual soundcheck): one custom-painted element with the time ruler,
//! the takes as blocks, marker flags, the loop range and the playhead, plus a marker list.
//!
//! Tap = locate (a tap near a flag snaps to the marker). Drag = pan, after the drag
//! threshold. Every gesture has a button: zoom [-] [+] [Fit] for the scale, the marker list
//! and the transport's previous / next marker for moving around.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, Corners, Div, Entity, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, Rgba, SharedString, Stateful,
    Subscription, UniformListScrollHandle, Window, canvas, div, fill, font, point, prelude::*, px,
    quad, size as gsize, uniform_list,
};
use oldaw_core::{Frames, Marker, MarkerId, MarkerKind, SampleRate, TakeStatus};

use crate::assets::Icon;
use crate::components::{Button, ButtonSize, icon, numeric, view_header};
use crate::format;
use crate::gesture::{DragTracker, Release};
use crate::model::{AppModel, Dialog};
use crate::theme::{self, color, font as font_token, radius, size, space, text};
use crate::timeline_layout::{self as layout, Lanes, TimeScale};
use crate::views::meters::{Align, fit_label, measure, paint_text};
use crate::views::{act, act_inner, no_session_state, page_root};

/// A take as the canvas draws it.
#[derive(Clone)]
struct TakeBlock {
    start: Frames,
    frames: Frames,
    label: String,
    detail: SharedString,
    recording: bool,
}

/// What a marker flag stands for (drawn as a word-bearing label, coloured by kind).
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlagKind {
    User,
    Scene,
    TakeStart,
    Dropout,
}

#[derive(Clone)]
struct Flag {
    position: Frames,
    name: String,
    kind: FlagKind,
}

/// Everything the canvas needs, copied out of the model once per frame.
#[derive(Clone)]
struct TimelineData {
    sr: SampleRate,
    total: Frames,
    takes: Vec<TakeBlock>,
    flags: Vec<Flag>,
    loop_range: Option<(Frames, Frames)>,
    loop_pending: Option<Frames>,
    playhead: Frames,
    recording: bool,
}

fn flag_kind(kind: &MarkerKind) -> FlagKind {
    match kind {
        MarkerKind::User => FlagKind::User,
        MarkerKind::Scene { .. } => FlagKind::Scene,
        MarkerKind::TakeStart { .. } => FlagKind::TakeStart,
        MarkerKind::Dropout => FlagKind::Dropout,
    }
}

fn flag_color(kind: FlagKind) -> Rgba {
    match kind {
        FlagKind::User => color::ACCENT,
        FlagKind::Scene => color::WARNING,
        FlagKind::TakeStart => color::TEXT_MUTED,
        FlagKind::Dropout => color::RECORD_LIVE,
    }
}

/// Word describing the kind of a marker in the list.
fn kind_word(kind: &MarkerKind) -> &'static str {
    match kind {
        MarkerKind::User => "Marker",
        MarkerKind::Scene { .. } => "Scene",
        MarkerKind::TakeStart { .. } => "Take start",
        MarkerKind::Dropout => "Dropout",
    }
}

impl TimelineData {
    fn from_model(model: &AppModel) -> Option<TimelineData> {
        let session = model.session.as_ref()?;
        let sr = session.sample_rate;
        let recording = model.is_recording();
        let mut total = session.end_frame();
        let takes = session
            .takes
            .iter()
            .map(|take| {
                let live = take.status == TakeStatus::Recording;
                let frames = if live {
                    take.frames.max(model.status.take_frames)
                } else {
                    take.frames
                };
                total = total.max(take.timeline_start + frames);
                TakeBlock {
                    start: take.timeline_start,
                    frames,
                    label: match take.name.trim() {
                        "" => format::take_title(take.number, ""),
                        name => format!("{}  {name}", take.number),
                    },
                    detail: if live {
                        format!("REC {}", format::clock_hms(frames, sr)).into()
                    } else {
                        format::clock_hms(frames, sr).into()
                    },
                    recording: live,
                }
            })
            .collect();
        let mut flags: Vec<Flag> = session
            .markers
            .iter()
            .map(|m| Flag {
                position: m.position,
                name: m.name.clone(),
                kind: flag_kind(&m.kind),
            })
            .collect();
        flags.sort_by_key(|f| f.position);
        let (loop_range, loop_pending) = model.loop_display();
        Some(TimelineData {
            sr,
            total,
            takes,
            flags,
            loop_range,
            loop_pending,
            playhead: model.status.position,
            recording,
        })
    }
}

pub struct TimelineView {
    model: Entity<AppModel>,
    /// The scale as painted last; `None` until the canvas has been laid out once.
    scale: Rc<Cell<Option<TimeScale>>>,
    /// Show the whole session and keep doing so while it grows (until the user zooms or pans).
    fit: Rc<Cell<bool>>,
    /// Canvas bounds as painted last, for hit testing.
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Playhead position painted last: the view pages when the playhead moves out of sight.
    last_playhead: Rc<Cell<Option<Frames>>>,
    drag: DragTracker,
    drag_scale: Option<TimeScale>,
    marker_scroll: UniformListScrollHandle,
    session_id: Option<uuid::Uuid>,
    _observe: Subscription,
}

impl TimelineView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        TimelineView {
            model,
            scale: Rc::new(Cell::new(None)),
            fit: Rc::new(Cell::new(true)),
            bounds: Rc::new(Cell::new(None)),
            last_playhead: Rc::new(Cell::new(None)),
            drag: DragTracker::default(),
            drag_scale: None,
            marker_scroll: UniformListScrollHandle::new(),
            session_id: None,
            _observe,
        }
    }

    fn width(&self) -> Option<f32> {
        self.bounds.get().map(|b| f32::from(b.size.width))
    }

    /// Session length and sample rate, for clamping.
    fn extent(&self, cx: &App) -> Option<(Frames, SampleRate)> {
        TimelineData::from_model(self.model.read(cx)).map(|d| (d.total, d.sr))
    }

    fn zoom(&mut self, factor: f64, cx: &mut Context<Self>) {
        let (Some(scale), Some(width), Some((total, sr))) =
            (self.scale.get(), self.width(), self.extent(cx))
        else {
            return;
        };
        // Zoom around the playhead when it is visible, else around the centre.
        let playhead_x = scale.x_of(self.model.read(cx).status.position);
        let anchor = if (0.0..=width).contains(&playhead_x) {
            playhead_x
        } else {
            width / 2.0
        };
        self.fit.set(false);
        self.scale
            .set(Some(scale.zoomed(factor, anchor).clamped(total, width, sr)));
        cx.notify();
    }

    fn zoom_fit(&mut self, cx: &mut Context<Self>) {
        self.fit.set(true);
        self.scale.set(None);
        cx.notify();
    }

    fn on_press(&mut self, event: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag
            .press(f32::from(event.position.x), f32::from(event.position.y));
        self.drag_scale = self.scale.get();
    }

    fn on_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag.release();
            return;
        }
        let travel = self
            .drag
            .moved(f32::from(event.position.x), f32::from(event.position.y));
        if let (Some((dx, _)), Some(start), Some(width), Some((total, sr))) =
            (travel, self.drag_scale, self.width(), self.extent(cx))
        {
            self.fit.set(false);
            self.scale
                .set(Some(start.panned(dx).clamped(total, width, sr)));
            cx.notify();
        }
    }

    fn on_release(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.release() != Release::Tap {
            cx.notify();
            return;
        }
        let (Some(scale), Some(bounds)) = (self.scale.get(), self.bounds.get()) else {
            return;
        };
        let x = f32::from(event.position.x - bounds.origin.x);
        self.model.update(cx, |m, cx| {
            let Some(session) = m.session.as_ref() else {
                return;
            };
            let positions: Vec<Frames> = session.markers.iter().map(|k| k.position).collect();
            let target =
                layout::snap_to_marker(x, &scale, &positions).unwrap_or_else(|| scale.frame_at(x));
            m.locate(target, Instant::now());
            cx.notify();
        });
    }

    fn on_release_outside(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.release() != Release::Idle {
            cx.notify();
        }
    }

    fn page_markers(&mut self, forward: bool, cx: &mut Context<Self>) {
        let handle = self.marker_scroll.0.borrow().base_handle.clone();
        let page = (f32::from(handle.bounds().size.height) / size::ROW_H)
            .floor()
            .max(1.0)
            * size::ROW_H;
        let max = f32::from(handle.max_offset().height).max(0.0);
        let current = f32::from(handle.offset().y);
        let target = if forward {
            current - page
        } else {
            current + page
        };
        handle.set_offset(point(px(0.0), px(target.clamp(-max, 0.0))));
        cx.notify();
    }

    fn render_marker_row(
        &self,
        index: usize,
        marker: &Marker,
        at_playhead: bool,
        sr: SampleRate,
    ) -> Stateful<Div> {
        let (id, position): (MarkerId, Frames) = (marker.id, marker.position);
        let kind = flag_kind(&marker.kind);
        div()
            .id(("marker-row", index))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S2))
            .w_full()
            .h(px(size::ROW_H))
            .pl(px(space::S3))
            .pr(px(space::S2))
            .border_b_1()
            .border_color(color::BORDER)
            .when(at_playhead, |row| row.bg(color::ACCENT_TINT))
            .cursor_pointer()
            .active(|style| style.bg(color::SURFACE_PRESSED))
            .on_click(act(&self.model, move |m, now| m.locate(position, now)))
            .child(icon(Icon::Marker, size::ICON, flag_color(kind)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(text::BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(marker.name.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(space::S2))
                            .text_size(px(text::CAPTION))
                            .text_color(color::TEXT_MUTED)
                            .child(numeric(format::clock_hms(position, sr)))
                            .child(kind_word(&marker.kind)),
                    ),
            )
            .child(
                Button::new(("marker-edit", index))
                    .label("Edit")
                    .icon(Icon::Edit)
                    .size(ButtonSize::Compact)
                    .on_click(act_inner(&self.model, move |m, _| {
                        m.open_dialog(Dialog::EditMarker { id })
                    })),
            )
    }
}

/// Paint the whole timeline.
fn paint_timeline(
    bounds: Bounds<Pixels>,
    data: &TimelineData,
    scale: TimeScale,
    window: &mut Window,
    cx: &mut App,
) {
    let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let lanes = Lanes::compute(h);
    let rect = |x: f32, y: f32, rw: f32, rh: f32| {
        Bounds::new(
            point(px((ox + x).round()), px((oy + y).round())),
            gsize(px(rw.max(0.0)), px(rh.max(0.0))),
        )
    };
    let ui = font(font_token::UI);
    let ui_bold = font(font_token::UI).bold();
    let mono = font(font_token::MONO);
    let caption_line = text::CAPTION + 5.0;

    window.paint_layer(bounds, |window| {
        // Ruler.
        window.paint_quad(fill(
            rect(0.0, lanes.ruler.0, w, lanes.ruler.1),
            color::SURFACE,
        ));
        window.paint_quad(fill(rect(0.0, lanes.ruler.1 - 1.0, w, 1.0), color::BORDER));
        for tick in layout::ticks(&scale, w, data.sr) {
            window.paint_quad(fill(
                rect(tick.x, lanes.ruler.1, 1.0, h - lanes.ruler.1),
                theme::alpha(color::TEXT, 0.06),
            ));
            window.paint_quad(fill(
                rect(tick.x, lanes.ruler.1 - space::S3, 1.0, space::S3),
                color::TEXT_MUTED,
            ));
            paint_text(
                window,
                cx,
                &SharedString::from(tick.label),
                &mono,
                text::CAPTION,
                color::TEXT_MUTED,
                ox + tick.x + space::S2,
                oy + (lanes.ruler.1 - caption_line) / 2.0,
                caption_line,
                Align::Left,
            );
        }

        // Takes.
        let (lane_y, lane_h) = lanes.takes;
        let block_h = (lane_h - 2.0 * space::S3).clamp(0.0, 160.0);
        let block_y = lane_y + (lane_h - block_h) / 2.0;
        if data.takes.is_empty() && lane_h > text::BODY * 2.0 {
            paint_text(
                window,
                cx,
                &SharedString::from("No takes yet. Press RECORD to start the first take."),
                &ui,
                text::BODY,
                color::TEXT_MUTED,
                ox + w / 2.0,
                oy + lane_y + lane_h / 2.0 - text::BODY,
                text::BODY * 1.4,
                Align::Center,
            );
        }
        for take in &data.takes {
            let (x1, x2) = (scale.x_of(take.start), scale.x_of(take.start + take.frames));
            if x2 < 0.0 || x1 > w {
                continue;
            }
            // Never thinner than a sliver, so a short take stays visible when zoomed out.
            let block_w = (x2 - x1).max(space::S1);
            let (background, border) = if take.recording {
                (
                    theme::mix(color::SURFACE_RAISED, color::RECORD, 0.3),
                    color::RECORD_LIVE,
                )
            } else {
                (color::SURFACE_RAISED, color::BORDER)
            };
            window.paint_quad(quad(
                rect(x1, block_y, block_w, block_h),
                Corners::all(px(radius::CONTROL.min(block_w / 2.0))),
                background,
                px(size::FOCUS_RING),
                border,
                gpui::BorderStyle::default(),
            ));
            // The label stays readable while the block's start is scrolled out of view.
            let label_x = x1.max(0.0) + space::S3;
            let available = x1 + block_w - label_x - space::S3;
            if available >= space::S7 && block_h >= text::LABEL + caption_line + space::S4 {
                let label = fit_label(window, &take.label, &ui_bold, text::LABEL, available);
                paint_text(
                    window,
                    cx,
                    &label,
                    &ui_bold,
                    text::LABEL,
                    color::TEXT,
                    ox + label_x,
                    oy + block_y + space::S2,
                    text::LABEL * 1.4,
                    Align::Left,
                );
                let detail_color = if take.recording {
                    color::TEXT
                } else {
                    color::TEXT_MUTED
                };
                if measure(window, &take.detail, &mono, text::CAPTION) <= available {
                    paint_text(
                        window,
                        cx,
                        &take.detail,
                        &mono,
                        text::CAPTION,
                        detail_color,
                        ox + label_x,
                        oy + block_y + space::S2 + text::LABEL * 1.4,
                        caption_line,
                        Align::Left,
                    );
                }
            }
        }

        // Loop range: a tinted band with a bracket at each end and the word LOOP.
        let below_ruler = lanes.markers.0;
        let loop_label = |window: &mut Window, cx: &mut App, x: f32, word: &'static str| {
            paint_text(
                window,
                cx,
                &SharedString::from(word),
                &ui_bold,
                text::CAPTION,
                color::ACCENT,
                ox + x + space::S2,
                oy + h - caption_line - space::S1,
                caption_line,
                Align::Left,
            );
        };
        if let Some((start, end)) = data.loop_range {
            let (xa, xb) = (scale.x_of(start), scale.x_of(end));
            if xb >= 0.0 && xa <= w {
                window.paint_quad(fill(
                    rect(xa, below_ruler, xb - xa, h - below_ruler),
                    color::ACCENT_TINT,
                ));
                for x in [xa, xb - size::FOCUS_RING] {
                    window.paint_quad(fill(
                        rect(x, below_ruler, size::FOCUS_RING, h - below_ruler),
                        color::ACCENT,
                    ));
                }
                if xb - xa.max(0.0) >= space::S7 {
                    loop_label(window, cx, xa.max(0.0), "LOOP");
                }
            }
        } else if let Some(start) = data.loop_pending {
            let xa = scale.x_of(start);
            if (0.0..=w).contains(&xa) {
                window.paint_quad(fill(
                    rect(xa, below_ruler, size::FOCUS_RING, h - below_ruler),
                    color::ACCENT,
                ));
                loop_label(window, cx, xa, "LOOP START");
            }
        }

        // Marker flags: a line through the lanes and a name tag in the marker lane.
        let tag_h = (lanes.markers.1 - space::S2).max(0.0);
        let tag_y = lanes.markers.0 + space::S1;
        let visible: Vec<(&Flag, f32, SharedString, f32)> = data
            .flags
            .iter()
            .filter_map(|flag| {
                let x = scale.x_of(flag.position);
                if !(-1.0..=w + 1.0).contains(&x) {
                    return None;
                }
                let label = fit_label(window, &flag.name, &ui, text::CAPTION, 150.0);
                let label_w = measure(window, &label, &ui, text::CAPTION) + 2.0 * space::S2;
                Some((flag, x, label, label_w))
            })
            .collect();
        let placed = layout::place_labels(
            &visible
                .iter()
                .map(|(_, x, _, label_w)| (*x, *label_w))
                .collect::<Vec<_>>(),
            space::S1,
        );
        // All lines first, so that no line crosses another marker's name tag.
        let lane_bottom = lanes.takes.0;
        for (flag, x, _, _) in &visible {
            let c = flag_color(flag.kind);
            window.paint_quad(fill(
                rect(*x, tag_y, size::FOCUS_RING, lane_bottom - tag_y),
                c,
            ));
            window.paint_quad(fill(
                rect(*x, lane_bottom, size::FOCUS_RING, h - lane_bottom),
                theme::alpha(c, 0.45),
            ));
        }
        for ((flag, x, label, label_w), show_label) in visible.iter().zip(placed) {
            let c = flag_color(flag.kind);
            if show_label && tag_h >= caption_line {
                window.paint_quad(quad(
                    rect(*x, tag_y, *label_w, tag_h),
                    Corners {
                        top_left: px(0.0),
                        bottom_left: px(0.0),
                        top_right: px(space::S1),
                        bottom_right: px(space::S1),
                    },
                    color::SURFACE_RAISED,
                    px(1.0),
                    c,
                    gpui::BorderStyle::default(),
                ));
                paint_text(
                    window,
                    cx,
                    label,
                    &ui,
                    text::CAPTION,
                    color::TEXT,
                    ox + x + space::S2,
                    oy + tag_y + (tag_h - caption_line) / 2.0,
                    caption_line,
                    Align::Left,
                );
            }
        }

        // Playhead: a line with a head in the ruler. While recording it is the record head,
        // red and labelled.
        let x = scale.x_of(data.playhead);
        if (-space::S2..=w + space::S2).contains(&x) {
            let c = if data.recording {
                color::RECORD_LIVE
            } else {
                color::TEXT
            };
            window.paint_quad(fill(rect(x - 1.0, 0.0, size::FOCUS_RING, h), c));
            window.paint_quad(quad(
                rect(x - space::S2, 0.0, space::S4, space::S3),
                Corners {
                    top_left: px(0.0),
                    top_right: px(0.0),
                    bottom_left: px(space::S1),
                    bottom_right: px(space::S1),
                },
                c,
                px(0.0),
                color::TRANSPARENT,
                gpui::BorderStyle::default(),
            ));
            if data.recording {
                paint_text(
                    window,
                    cx,
                    &SharedString::from("REC"),
                    &ui_bold,
                    text::CAPTION,
                    color::RECORD_LIVE,
                    ox + x - space::S2,
                    oy + h - caption_line - space::S1,
                    caption_line,
                    Align::Right,
                );
            }
        }
    });
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model_entity = self.model.clone();
        let model = model_entity.read(cx);
        let Some(data) = TimelineData::from_model(model) else {
            return page_root().child(no_session_state(&self.model));
        };
        let session = model.session.as_ref().expect("checked by from_model");
        if self.session_id != Some(session.id) {
            self.session_id = Some(session.id);
            self.scale.set(None);
            self.fit.set(true);
        }
        // The playhead moves while the transport runs: repaint at display rate then.
        let running = model.is_playing() || model.is_recording();
        if running {
            window.request_animation_frame();
        }

        let sr = data.sr;
        let width = self.width();
        let (can_out, can_in) = match (self.scale.get(), width) {
            (Some(scale), Some(width)) => scale.zoom_limits(data.total, width, sr),
            _ => (false, true),
        };
        let summary = {
            let takes = data.takes.len();
            let markers = data.flags.len();
            let mut text = format!(
                "{takes} take{} · {markers} marker{}",
                if takes == 1 { "" } else { "s" },
                if markers == 1 { "" } else { "s" }
            );
            if let Some((start, end)) = data.loop_range {
                text.push_str(&format!(
                    " · loop {} to {}",
                    format::clock_short(start, sr),
                    format::clock_short(end, sr)
                ));
            }
            text
        };
        let header = view_header("Timeline", summary)
            .child(
                Button::new("timeline-zoom-out")
                    .label("Zoom")
                    .icon(Icon::Minus)
                    .disabled(!can_out)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(1.0 / layout::ZOOM_STEP, cx))),
            )
            .child(
                Button::new("timeline-zoom-in")
                    .label("Zoom")
                    .icon(Icon::Plus)
                    .disabled(!can_in)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(layout::ZOOM_STEP, cx))),
            )
            .child(
                Button::new("timeline-zoom-fit")
                    .label("Fit")
                    .icon(Icon::Fit)
                    .selected(self.fit.get())
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_fit(cx))),
            );

        let (scale_cell, fit, bounds_cell, last_playhead) = (
            self.scale.clone(),
            self.fit.clone(),
            self.bounds.clone(),
            self.last_playhead.clone(),
        );
        let dragging = self.drag.is_pressed();
        let paint_data = data.clone();
        let timeline = div()
            .id("timeline-canvas")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .rounded(px(radius::CARD))
            .bg(color::SURFACE_SUNKEN)
            .border_1()
            .border_color(color::BORDER)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_press))
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_release_outside))
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                        let width = f32::from(bounds.size.width);
                        bounds_cell.set(Some(bounds));
                        let (total, playhead) = (paint_data.total, paint_data.playhead);
                        let mut scale = match scale_cell.get() {
                            Some(scale) if !fit.get() => scale,
                            _ => TimeScale::fit(total, width, sr),
                        };
                        // Follow the playhead when it moved out of sight (not mid-drag).
                        if !dragging && last_playhead.get() != Some(playhead) {
                            scale = scale.revealing(playhead, width);
                        }
                        last_playhead.set(Some(playhead));
                        let scale = scale.clamped(total, width, sr);
                        scale_cell.set(Some(scale));
                        (scale, paint_data)
                    },
                    move |bounds: Bounds<Pixels>,
                          (scale, data): (TimeScale, TimelineData),
                          window: &mut Window,
                          cx: &mut App| {
                        paint_timeline(bounds, &data, scale, window, cx);
                    },
                )
                .size_full(),
            );

        let has_loop = data.loop_range.is_some() || data.loop_pending.is_some();
        let loop_bar = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .child(
                Button::new("loop-start")
                    .label("Set loop start")
                    .on_click(act(&self.model, |m, now| m.set_loop_start(now))),
            )
            .child(
                Button::new("loop-end")
                    .label("Set loop end")
                    .on_click(act(&self.model, |m, now| m.set_loop_end(now))),
            )
            .child(
                Button::new("loop-clear")
                    .label("Clear loop")
                    .disabled(!has_loop)
                    .on_click(act(&self.model, |m, _| m.clear_loop())),
            );

        // Marker list: the way to move around without dragging.
        let mut markers: Vec<Marker> = session.markers.clone();
        markers.sort_by_key(|m| m.position);
        let marker_count = markers.len();
        let playhead = data.playhead;
        let list_handle = self.marker_scroll.0.borrow().base_handle.clone();
        let list_offset = f32::from(list_handle.offset().y);
        let list_max = f32::from(list_handle.max_offset().height);
        let list: gpui::AnyElement = if markers.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p(px(space::S4))
                .text_size(px(text::BODY))
                .text_color(color::TEXT_MUTED)
                .child("No markers yet. + MARKER drops one at the playhead.")
                .into_any_element()
        } else {
            uniform_list(
                "marker-rows",
                marker_count,
                cx.processor(move |this, range: std::ops::Range<usize>, _window, _cx| {
                    range
                        .filter_map(|index| {
                            let marker = markers.get(index)?;
                            Some(this.render_marker_row(
                                index,
                                marker,
                                marker.position == playhead,
                                sr,
                            ))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.marker_scroll.clone())
            .flex_1()
            .min_h_0()
            .into_any_element()
        };
        let side = div()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(size::SIDE_LIST_W))
            .h_full()
            .overflow_hidden()
            .rounded(px(radius::CARD))
            .bg(color::SURFACE)
            .border_1()
            .border_color(color::BORDER)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S2))
                    .p(px(space::S2))
                    .pl(px(space::S4))
                    .border_b_1()
                    .border_color(color::BORDER)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(text::LABEL))
                            .font_weight(FontWeight::BOLD)
                            .child(format!("Markers ({marker_count})")),
                    )
                    .child(
                        Button::new("markers-page-up")
                            .icon(Icon::ChevronUp)
                            .size(ButtonSize::Compact)
                            .min_width(size::CONTROL_H)
                            .disabled(list_offset >= -0.5)
                            .on_click(cx.listener(|this, _, _, cx| this.page_markers(false, cx))),
                    )
                    .child(
                        Button::new("markers-page-down")
                            .icon(Icon::ChevronDown)
                            .size(ButtonSize::Compact)
                            .min_width(size::CONTROL_H)
                            .disabled(-list_offset >= list_max - 0.5)
                            .on_click(cx.listener(|this, _, _, cx| this.page_markers(true, cx))),
                    ),
            )
            .child(list);

        page_root().child(header).child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .gap(px(space::S3))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .gap(px(space::S3))
                        // The loop buttons sit above the timeline: toasts appear over the
                        // bottom edge of a view and must not cover controls.
                        .child(loop_bar)
                        .child(timeline),
                )
                .child(side),
        )
    }
}
