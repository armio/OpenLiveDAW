//! View 1, METERS: a meter bridge of every track painted in one `canvas` element.
//!
//! Per frame the view copies one small `Strip` per track out of the model and the canvas
//! paints quads and a few shaped text lines for the visible page. No element tree is built
//! per meter. The view asks for an animation frame while it is on screen, so it repaints at
//! display rate and stops when another view is shown.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, Corners, Div, Entity, Font, IntoElement, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, Render, Rgba, SharedString, Subscription, TextRun, Window, canvas,
    div, fill, font, point, prelude::*, px, quad, size as gsize,
};
use oldaw_core::engine_api::DeviceState;
use oldaw_core::meter::MeterBallistics;

use crate::assets::Icon;
use crate::components::{
    Button, ButtonSize, ButtonVariant, Chip, Toggle, ToggleTone, Tone, field_label, numeric,
};
use crate::format;
use crate::meter_layout::{
    BridgeLayout, NAME_LINE_H, Rect, STRIP_GAP, STRIP_WIDTHS, number_stride,
};
use crate::model::{AppModel, ClipOrigin, TrackClip};
use crate::theme::{self, color, font as font_token, meter, radius, size, space, text, weight};
use crate::views::{act, no_device_state, no_session_state};

/// What the canvas needs to know about one track.
#[derive(Clone)]
struct Strip {
    number: SharedString,
    name: SharedString,
    color: Rgba,
    on_color: Rgba,
    armed: bool,
    /// Clip latches with their origin.
    clip: TrackClip,
    /// Peak, RMS and peak-hold as fractions of the scale (0 = floor, 1 = 0 dBFS).
    level: f32,
    rms: f32,
    hold: f32,
}

/// Geometry of the bridge as painted last, for hit testing and the page indicator.
#[derive(Clone, Copy)]
struct Geometry {
    origin: Point<Pixels>,
    layout: BridgeLayout,
    first: usize,
    count: usize,
}

type LabelCache = HashMap<(SharedString, u32), (SharedString, SharedString)>;

pub struct MetersView {
    model: Entity<AppModel>,
    page: usize,
    pressed: Option<usize>,
    last_selected: Option<usize>,
    /// Track numbers and names as shared strings, rebuilt when the session changes.
    labels: Vec<(SharedString, SharedString)>,
    geometry: Rc<Cell<Option<Geometry>>>,
    label_cache: Rc<RefCell<LabelCache>>,
    _observe_model: Subscription,
}

impl MetersView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&model, |this, _, cx| {
            this.rebuild_labels(cx);
            cx.notify();
        });
        let mut view = MetersView {
            model,
            page: 0,
            pressed: None,
            last_selected: None,
            labels: Vec::new(),
            geometry: Rc::new(Cell::new(None)),
            label_cache: Rc::new(RefCell::new(HashMap::new())),
            _observe_model: observe,
        };
        view.rebuild_labels(cx);
        view
    }

    fn rebuild_labels(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let tracks = model.tracks();
        let unchanged = self.labels.len() == tracks.len()
            && self
                .labels
                .iter()
                .zip(tracks)
                .all(|((_, name), t)| name.as_ref() == t.name);
        if !unchanged {
            self.labels = tracks
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    (
                        SharedString::from((i + 1).to_string()),
                        SharedString::from(t.name.clone()),
                    )
                })
                .collect();
            self.label_cache.borrow_mut().clear();
        }
    }

    /// Track index under a window position, from the geometry painted last.
    fn index_at(&self, position: Point<Pixels>) -> Option<usize> {
        let g = self.geometry.get()?;
        let x = f32::from(position.x - g.origin.x);
        let y = f32::from(position.y - g.origin.y);
        g.layout.slot_at(x, y, g.count).map(|slot| g.first + slot)
    }

    fn pages(&self) -> usize {
        self.geometry.get().map(|g| g.layout.pages).unwrap_or(1)
    }

    fn turn_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let last = self.pages().saturating_sub(1) as isize;
        self.page = (self.page as isize + delta).clamp(0, last) as usize;
        cx.notify();
    }

    fn strips(&self, model: &AppModel) -> Vec<Strip> {
        model
            .tracks()
            .iter()
            .zip(&self.labels)
            .map(|(track, (number, name))| {
                let ballistics = model.track_meter(track).copied().unwrap_or_default();
                Strip {
                    number: number.clone(),
                    name: name.clone(),
                    color: theme::from_rgb(track.color),
                    on_color: theme::readable_on(track.color),
                    armed: track.armed,
                    clip: model.track_clip(track),
                    level: MeterBallistics::normalized(ballistics.level_db),
                    rms: MeterBallistics::normalized(ballistics.rms_db),
                    hold: MeterBallistics::normalized(ballistics.hold_db),
                }
            })
            .collect()
    }

    fn render_header(&self, model: &AppModel, cx: &Context<Self>) -> Div {
        let tracks = model.tracks().len();
        let armed = model.tracks().iter().filter(|t| t.armed).count();
        let pages = self.pages();
        let summary = format!("{tracks} tracks · {armed} armed");
        let paging = (pages > 1).then(|| {
            let range = self
                .geometry
                .get()
                .map(|g| format::track_range(g.first, g.count))
                .unwrap_or_default();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S3))
                .child(
                    Button::new("meters-page-prev")
                        .icon(Icon::ChevronLeft)
                        .min_width(size::CONTROL_H)
                        .disabled(self.page == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.turn_page(-1, cx))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .min_w(px(150.0))
                        .child(numeric(format!("Tracks {range}")).text_size(px(text::LABEL)))
                        .child(
                            numeric(format!("Page {} of {pages}", self.page + 1))
                                .text_size(px(text::CAPTION))
                                .text_color(color::TEXT_MUTED),
                        ),
                )
                .child(
                    Button::new("meters-page-next")
                        .icon(Icon::ChevronRight)
                        .min_width(size::CONTROL_H)
                        .disabled(self.page + 1 >= pages)
                        .on_click(cx.listener(|this, _, _, cx| this.turn_page(1, cx))),
                )
        });
        let clipped = model.clipped_tracks();
        let step = model.prefs.meter_step;
        // The width the strips actually have (a regular size stretches to fill the row).
        let strip_w = match self.geometry.get() {
            Some(g) => format!("{} px", g.layout.strip_w.round() as u32),
            None => format!("{} px", STRIP_WIDTHS[step] as u32),
        };
        div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S4))
            .h(px(size::CONTROL_H))
            .child(
                div()
                    .font_family(font_token::DISPLAY)
                    .text_size(px(text::TITLE))
                    .font_weight(weight::STRONG)
                    .child("Meters"),
            )
            .child(
                div()
                    .text_size(px(text::BODY))
                    .text_color(color::TEXT_MUTED)
                    .child(summary),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S2))
                    .child(field_label("Size"))
                    .child(
                        Button::new("meters-size-smaller")
                            .icon(Icon::Minus)
                            .min_width(size::CONTROL_H)
                            .disabled(step == 0)
                            .on_click(act(&self.model, |m, _| m.step_meter_size(false))),
                    )
                    .child(
                        numeric(strip_w)
                            .flex()
                            .flex_none()
                            .justify_center()
                            .w(px(size::CONTROL_H))
                            .text_size(px(text::BODY)),
                    )
                    .child(
                        Button::new("meters-size-larger")
                            .icon(Icon::Plus)
                            .min_width(size::CONTROL_H)
                            .disabled(step + 1 >= STRIP_WIDTHS.len())
                            .on_click(act(&self.model, |m, _| m.step_meter_size(true))),
                    ),
            )
            .children(paging)
            // Slim strips cannot spell the warning: one tap goes to the next one instead
            // (48 px square at least; it selects, so the detail strip names track and origin).
            .children(
                (clipped > 0
                    && self
                        .geometry
                        .get()
                        .is_some_and(|g| g.layout.needs_next_clip()))
                .then(|| {
                    Button::new("meters-next-clip")
                        .label("Next CLIP")
                        .icon(Icon::Alert)
                        .icon_color(color::WARNING)
                        .min_width(size::HIT_MIN)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.model.update(cx, |m, cx| {
                                m.select_next_clip();
                                cx.notify();
                            });
                        }))
                }),
            )
            .child(
                Button::new("meters-clear-clips")
                    // The counter says how many warnings this clears (and that there are any
                    // on another page).
                    .label(if clipped > 0 {
                        format!("Clear clips ({clipped})")
                    } else {
                        "Clear clips".to_string()
                    })
                    .icon(Icon::Close)
                    .disabled(clipped == 0 && !model.any_clip())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.clear_all_clips();
                            cx.notify();
                        });
                    })),
            )
    }

    fn render_detail(&self, model: &AppModel, cx: &Context<Self>) -> Div {
        let bar = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .h(px(size::TRANSPORT_BTN))
            .px(px(space::S3))
            .rounded(px(radius::CARD))
            .bg(color::SURFACE)
            .border_1()
            .border_color(color::BORDER);
        let step = |id: &'static str, icon: Icon, delta: isize, cx: &Context<Self>| {
            Button::new(id)
                .icon(icon)
                .size(ButtonSize::Compact)
                .min_width(size::CONTROL_H)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.update(cx, |m, cx| {
                        m.select_neighbour(delta);
                        cx.notify();
                    });
                }))
        };
        let Some((index, track)) = model
            .selected_index()
            .and_then(|i| Some((i, model.tracks().get(i)?)))
        else {
            return bar
                .child(step("meters-select-prev", Icon::ChevronLeft, -1, cx))
                .child(step("meters-select-next", Icon::ChevronRight, 1, cx))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(text::BODY))
                        .text_color(color::TEXT_MUTED)
                        .child("Tap a meter to select its track, or step through tracks with the arrows."),
                );
        };
        let id = track.id;
        let ballistics = model.track_meter(track).copied().unwrap_or_default();
        let clip = model.track_clip(track);
        // While playing the meter shows what the track sends out, not what comes in.
        let input = match (model.status.is_playing(), track.input, track.output) {
            (true, _, Some(channel)) => format!("Output {} · playback", channel + 1),
            (true, _, None) => "No output".to_string(),
            (false, Some(channel), _) => format!("Input {}", channel + 1),
            (false, None, _) => "No input".to_string(),
        };
        bar.child(step("meters-select-prev", Icon::ChevronLeft, -1, cx))
            .child(step("meters-select-next", Icon::ChevronRight, 1, cx))
            .child(
                div()
                    .flex_none()
                    .w(px(space::S3))
                    .h(px(size::HIT_MIN))
                    .rounded(px(space::S1))
                    .bg(theme::from_rgb(track.color)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S2))
                            .text_size(px(text::LABEL))
                            .font_weight(weight::NAME)
                            .child(
                                numeric(format!("{:02}", index + 1)).text_color(color::TEXT_MUTED),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .child(SharedString::from(track.name.clone())),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(text::CAPTION))
                            .text_color(color::TEXT_MUTED)
                            .child(input),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_end()
                    .child(
                        numeric(format::db(ballistics.hold_db, MeterBallistics::FLOOR_DB))
                            .text_size(px(text::LABEL)),
                    )
                    .child(
                        div()
                            .text_size(px(text::CAPTION))
                            .text_color(color::TEXT_MUTED)
                            .child("peak hold"),
                    ),
            )
            .children(
                clip.label()
                    .map(|label| Chip::new(label).icon(Icon::Alert).tone(Tone::Critical)),
            )
            .child(
                Toggle::new("meters-arm", track.armed)
                    .tone(ToggleTone::Arm)
                    .labels("ARM", "ARM")
                    .disabled(model.is_recording())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.toggle_arm(id, Instant::now());
                            cx.notify();
                        });
                    })),
            )
            // One Clear button per origin: clearing the input warning leaves an output
            // warning standing, and the reverse.
            .children(clip.output.then(|| {
                Button::new("meters-clear-out-clip")
                    .label("Clear OUT clip")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.clear_track_clip(id, ClipOrigin::Output);
                            cx.notify();
                        });
                    }))
            }))
            .child(
                Button::new("meters-clear-clip")
                    // Named by origin as soon as an output warning stands beside it.
                    .label(if clip.output {
                        "Clear IN clip"
                    } else {
                        "Clear clip"
                    })
                    .disabled(!clip.input)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.clear_track_clip(id, ClipOrigin::Input);
                            cx.notify();
                        });
                    })),
            )
            .child(
                Button::new("meters-deselect")
                    .icon(Icon::Close)
                    .variant(ButtonVariant::Ghost)
                    .min_width(size::CONTROL_H)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.select_track(None);
                            cx.notify();
                        });
                    })),
            )
    }
}

/// What the parts of a meter mean, in one compact line: each entry is a miniature of the
/// part next to its name.
fn legend() -> Div {
    let low = color::METER_LOW;
    let dim = theme::mix(color::SURFACE_SUNKEN, low, meter::PEAK_DIM);
    let swatch = || {
        div()
            .relative()
            .flex_none()
            .w(px(space::S4))
            .h(px(space::S4))
            .rounded(px(2.0))
            .bg(color::SURFACE_SUNKEN)
    };
    let entry = |swatch: Div, label: &'static str| {
        div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S2))
            .child(swatch)
            .child(label)
    };
    let inner = |left: f32, top: f32, w: f32, h: f32, c: Rgba| {
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(w))
            .h(px(h))
            .bg(c)
    };
    div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(space::S4))
        .h(px(space::S5))
        .text_size(px(text::CAPTION))
        .text_color(color::TEXT_MUTED)
        .child(entry(
            swatch().child(inner(0.0, 3.0, 16.0, 13.0, dim)),
            "wide dim bar = peak",
        ))
        .child(entry(
            swatch()
                .child(inner(0.0, 3.0, 16.0, 13.0, dim))
                .child(inner(4.0, 7.0, 8.0, 9.0, low)),
            "bright inner bar = RMS",
        ))
        .child(entry(
            swatch().child(inner(0.0, 5.0, 16.0, meter::HOLD_LINE, low)),
            "thin line = peak hold",
        ))
        .child(entry(
            swatch().child(inner(0.0, 0.0, 16.0, 8.0, color::METER_CLIP)),
            "red block = IN CLIP (input) or OUT CLIP (playback); stays until cleared",
        ))
}

impl Render for MetersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Repaint at display rate while this view is on screen.
        window.request_animation_frame();

        let model_entity = self.model.clone();
        let model = model_entity.read(cx);
        let page_root = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(space::S3))
            .p(px(space::S4));

        if model.session.is_none() {
            return page_root.child(no_session_state(&self.model));
        }
        if model.status.device == DeviceState::Closed {
            return page_root.child(no_device_state(&self.model));
        }

        // Follow the selection to its page when it changes (arrow buttons, other views).
        let selected = model.selected_index();
        if selected != self.last_selected {
            self.last_selected = selected;
            if let (Some(index), Some(g)) = (selected, self.geometry.get()) {
                self.page = g.layout.page_of(index);
            }
        }
        self.page = self.page.min(self.pages().saturating_sub(1));

        let strips = self.strips(model);
        let (page, pressed) = (self.page, self.pressed);
        let meter_step = model.prefs.meter_step;
        let geometry = self.geometry.clone();
        let label_cache = self.label_cache.clone();

        let bridge = div()
            .id("meter-bridge")
            .flex_1()
            .min_h_0()
            .w_full()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.pressed = this.index_at(event.position);
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.pressed = None;
                    cx.notify();
                }),
            )
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                let hit = this.index_at(event.position());
                if hit.is_some() && hit == this.pressed {
                    this.model.update(cx, |m, cx| {
                        if let Some(id) = hit.and_then(|i| m.tracks().get(i)).map(|t| t.id) {
                            // A tap only selects. A clip warning stays until it is cleared
                            // on purpose (Clear clip in the detail strip, or Clear clips).
                            m.select_track(Some(id));
                        }
                        cx.notify();
                    });
                }
                this.pressed = None;
                cx.notify();
            }))
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                        let layout = BridgeLayout::compute_sized(
                            strips.len(),
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                            meter_step,
                        );
                        let range = layout.page_range(page, strips.len());
                        geometry.set(Some(Geometry {
                            origin: bounds.origin,
                            layout,
                            first: range.start,
                            count: range.len(),
                        }));
                        (layout, range, strips)
                    },
                    move |bounds: Bounds<Pixels>,
                          (layout, range, strips): (BridgeLayout, Range<usize>, Vec<Strip>),
                          window: &mut Window,
                          cx: &mut App| {
                        let paint = BridgePaint {
                            layout,
                            range,
                            strips: &strips,
                            selected,
                            pressed,
                        };
                        paint.paint(bounds, &label_cache, window, cx);
                    },
                )
                .size_full(),
            );

        page_root
            .child(self.render_header(model, cx))
            .child(legend())
            .child(bridge)
            .child(self.render_detail(model, cx))
    }
}

struct BridgePaint<'a> {
    layout: BridgeLayout,
    range: Range<usize>,
    strips: &'a [Strip],
    selected: Option<usize>,
    pressed: Option<usize>,
}

/// Horizontal alignment of painted text.
#[derive(Clone, Copy)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

/// Shape and paint one line of text; returns its width.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_text(
    window: &mut Window,
    cx: &mut App,
    text_value: &SharedString,
    font_value: &Font,
    size_px: f32,
    color_value: Rgba,
    anchor_x: f32,
    top: f32,
    line_h: f32,
    align: Align,
) -> f32 {
    if text_value.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text_value.len(),
        font: font_value.clone(),
        color: color_value.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(text_value.clone(), px(size_px), &[run], None);
    let width = f32::from(line.width);
    // Centered text keeps its exact middle (GPUI places glyphs on quarter pixels across);
    // the others start on a whole pixel.
    let x = match align {
        Align::Left => anchor_x.round(),
        Align::Center => anchor_x - width / 2.0,
        Align::Right => (anchor_x - width).round(),
    };
    // GPUI puts the baseline at top + (line_h - ascent - descent) / 2 + ascent and rounds it
    // down to its grid; move it to the nearest grid line instead, so that a label in a badge
    // is not lifted.
    let (ascent, descent) = (f32::from(line.ascent), f32::from(line.descent));
    let baseline = top + (line_h - ascent - descent) / 2.0 + ascent;
    let top = top + text::snap_baseline(baseline, window.scale_factor()) - baseline;
    line.paint(point(px(x), px(top)), px(line_h), window, cx)
        .ok();
    width
}

/// Width of `candidate` in the given font.
pub(crate) fn measure(
    window: &mut Window,
    candidate: &SharedString,
    font_value: &Font,
    size_px: f32,
) -> f32 {
    if candidate.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: candidate.len(),
        font: font_value.clone(),
        color: color::TEXT.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .shape_line(candidate.clone(), px(size_px), &[run], None)
            .width,
    )
}

/// Shorten `label` with an ellipsis so that it fits `max_w`, measuring with the real font.
pub(crate) fn fit_label(
    window: &mut Window,
    label: &str,
    font_value: &Font,
    size_px: f32,
    max_w: f32,
) -> SharedString {
    let whole = SharedString::from(label.to_string());
    if measure(window, &whole, font_value, size_px) <= max_w {
        return whole;
    }
    // Largest `low` such that `low - 1` characters plus an ellipsis fit.
    let (mut low, mut high) = (0usize, label.chars().count().saturating_sub(1));
    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate = SharedString::from(format::ellipsize(label, mid));
        if measure(window, &candidate, font_value, size_px) <= max_w {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    SharedString::from(format::ellipsize(label, low.max(2)))
}

/// Like [`fit_label`], but when the label ends in a short token ("1", "L", "Hi") that token is
/// kept and the text before it is shortened: "Tom 1" becomes "T…1", not "To…". The short
/// token is usually what tells two neighbouring channels apart.
fn fit_label_keep_tail(
    window: &mut Window,
    label: &str,
    font_value: &Font,
    size_px: f32,
    max_w: f32,
) -> SharedString {
    let whole = SharedString::from(label.to_string());
    if measure(window, &whole, font_value, size_px) <= max_w {
        return whole;
    }
    if let Some((head, tail)) = label.rsplit_once(char::is_whitespace)
        && tail.chars().count() <= 3
    {
        let head: Vec<char> = head.trim_end().chars().collect();
        for keep in (1..head.len()).rev() {
            let candidate = SharedString::from(format!(
                "{}…{tail}",
                head[..keep].iter().collect::<String>()
            ));
            if measure(window, &candidate, font_value, size_px) <= max_w {
                return candidate;
            }
        }
    }
    fit_label(window, label, font_value, size_px, max_w)
}

/// Where a word of `len` characters may be hyphenated, best first: nearest the middle, the
/// longer half first, and never leaving fewer than two letters on either side.
fn hyphen_points(len: usize) -> Vec<usize> {
    let mut points: Vec<usize> = (2..=len.saturating_sub(2)).collect();
    points.sort_by_key(|&k| ((2 * k).abs_diff(len), std::cmp::Reverse(k)));
    points
}

/// Split `word` as "head-" / "tail" + `suffix` with both lines within `max_w`, at the best
/// [`hyphen_points`] that fits. `None` when no split fits.
fn hyphenate(
    window: &mut Window,
    word: &str,
    suffix: &str,
    font_value: &Font,
    size_px: f32,
    max_w: f32,
) -> Option<(SharedString, SharedString)> {
    let chars: Vec<char> = word.chars().collect();
    hyphen_points(chars.len()).into_iter().find_map(|k| {
        let head = SharedString::from(format!("{}-", chars[..k].iter().collect::<String>()));
        let tail = SharedString::from(format!("{}{suffix}", chars[k..].iter().collect::<String>()));
        (measure(window, &head, font_value, size_px) <= max_w
            && measure(window, &tail, font_value, size_px) <= max_w)
            .then_some((head, tail))
    })
}

/// Break `label` into at most two lines that fit `max_w`: as many whole words as fit on the
/// first line, the rest (shortened if necessary) on the second. Stage names are mostly two
/// words ("Snare Top", "Snare Bot"), so this keeps the distinguishing word visible.
fn wrap_label(
    cache: &RefCell<LabelCache>,
    window: &mut Window,
    label: &SharedString,
    font_value: &Font,
    size_px: f32,
    max_w: f32,
) -> (SharedString, SharedString) {
    let key = (label.clone(), max_w.max(0.0).round() as u32);
    if let Some(hit) = cache.borrow().get(&key) {
        return hit.clone();
    }
    let words: Vec<&str> = label.split_whitespace().collect();
    let mut first_len = 0;
    for count in 1..=words.len() {
        let candidate = SharedString::from(words[..count].join(" "));
        if measure(window, &candidate, font_value, size_px) <= max_w {
            first_len = count;
        } else {
            break;
        }
    }
    let lines = if first_len == words.len() {
        (label.clone(), SharedString::default())
    } else if first_len == 0 {
        // The first word alone is too wide: hyphenate it near its middle ("Trum-" / "pet",
        // "Audi-" / "ence L") so that both lines read as parts of a word, rather than
        // cutting at the last letter that fits ("Trumpe" / "t").
        let rest = words[1..].join(" ");
        let suffix = if rest.is_empty() {
            String::new()
        } else {
            format!(" {rest}")
        };
        hyphenate(window, words[0], &suffix, font_value, size_px, max_w).unwrap_or_else(|| {
            (
                fit_label(window, words[0], font_value, size_px, max_w),
                fit_label_keep_tail(window, rest.trim(), font_value, size_px, max_w),
            )
        })
    } else {
        // The first line takes the words that fit.
        let rest = words[first_len..].join(" ");
        (
            SharedString::from(words[..first_len].join(" ")),
            fit_label_keep_tail(window, &rest, font_value, size_px, max_w),
        )
    };
    let mut cache = cache.borrow_mut();
    if cache.len() > 2048 {
        cache.clear();
    }
    cache.insert(key, lines.clone());
    lines
}

impl BridgePaint<'_> {
    fn paint(
        &self,
        bounds: Bounds<Pixels>,
        label_cache: &RefCell<LabelCache>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let scale = window.scale_factor();
        let snap = |v: f32| (v * scale).round() / scale;
        let (ox, oy) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        let rect = |r: Rect| {
            let (x0, y0) = (snap(ox + r.x), snap(oy + r.y));
            let (x1, y1) = (snap(ox + r.x + r.w), snap(oy + r.y + r.h));
            Bounds::new(
                point(px(x0), px(y0)),
                gsize(px((x1 - x0).max(0.0)), px((y1 - y0).max(0.0))),
            )
        };
        let ui = font(font_token::UI);
        let ui_bold = font(font_token::UI).bold();
        let caps_bold = font(font_token::CAPS).bold();
        let numbers_bold = font_token::numbers().bold();
        let numbers = font_token::numbers();
        let layout = &self.layout;
        let count = self.range.len();
        if count == 0 {
            return;
        }
        let caption_line = text::CAPTION + 4.0;
        let mid_n = MeterBallistics::normalized(meter::MID_FROM_DB);
        let high_n = MeterBallistics::normalized(meter::HIGH_FROM_DB);
        let dim = |c: Rgba| theme::mix(color::SURFACE_SUNKEN, c, meter::PEAK_DIM);
        let zone_color = |n: f32| {
            if n > high_n {
                color::METER_HIGH
            } else if n > mid_n {
                color::METER_MID
            } else {
                color::METER_LOW
            }
        };

        window.paint_layer(bounds, |window| {
            // Selection and press feedback behind the strips.
            for slot in 0..count {
                let index = self.range.start + slot;
                let is_selected = self.selected == Some(index);
                let is_pressed = self.pressed == Some(index);
                if !is_selected && !is_pressed {
                    continue;
                }
                let r = layout.strip_rect(slot);
                let grow = STRIP_GAP / 2.0;
                let outer = rect(Rect {
                    x: r.x - grow,
                    y: r.y - grow,
                    w: r.w + 2.0 * grow,
                    h: r.h + 2.0 * grow,
                });
                let background = if is_pressed {
                    color::SURFACE_PRESSED
                } else {
                    color::ACCENT_TINT
                };
                let border = if is_selected {
                    color::ACCENT
                } else {
                    color::TRANSPARENT
                };
                window.paint_quad(quad(
                    outer,
                    Corners::all(px(space::S1 + grow)),
                    background,
                    px(size::FOCUS_RING),
                    border,
                    gpui::BorderStyle::default(),
                ));
            }

            for slot in 0..count {
                let strip = &self.strips[self.range.start + slot];
                let parts = layout.strip_parts(slot);

                // Header chip in the track colour.
                window.paint_quad(quad(
                    rect(parts.header),
                    Corners::all(px(space::S1)),
                    strip.color,
                    px(0.0),
                    color::TRANSPARENT,
                    gpui::BorderStyle::default(),
                ));

                // Meter well.
                let well = parts.well;
                window.paint_quad(fill(rect(well), color::SURFACE_SUNKEN));
                let y_of = |n: f32| well.y + (1.0 - n.clamp(0.0, 1.0)) * well.h;
                let bar = |from: f32, to: f32, x: f32, w: f32, c: Rgba, window: &mut Window| {
                    if to > from {
                        let r = Rect {
                            x,
                            y: y_of(to),
                            w,
                            h: y_of(from) - y_of(to),
                        };
                        window.paint_quad(fill(rect(r), c));
                    }
                };
                // Peak bar, dimmed, in up to three zones.
                let zones = [
                    (0.0, mid_n, color::METER_LOW),
                    (mid_n, high_n, color::METER_MID),
                    (high_n, 1.0, color::METER_HIGH),
                ];
                for (from, to, c) in zones {
                    bar(from, to.min(strip.level), well.x, well.w, dim(c), window);
                }
                // RMS as a brighter inner bar.
                let inner_w = (well.w * 0.5).max(4.0).min(well.w);
                let inner_x = well.x + (well.w - inner_w) / 2.0;
                for (from, to, c) in zones {
                    bar(from, to.min(strip.rms), inner_x, inner_w, c, window);
                }
                // Peak hold line.
                if strip.hold > 0.0 {
                    let y = (y_of(strip.hold) - meter::HOLD_LINE / 2.0).max(well.y);
                    let r = Rect {
                        x: well.x,
                        y,
                        w: well.w,
                        h: meter::HOLD_LINE,
                    };
                    window.paint_quad(fill(rect(r), zone_color(strip.hold)));
                }
                // Clip latch block.
                if strip.clip.any() {
                    let r = Rect {
                        x: well.x,
                        y: well.y,
                        w: well.w,
                        h: meter::CLIP_BLOCK_H.min(well.h),
                    };
                    window.paint_quad(fill(rect(r), color::METER_CLIP));
                }
                // Armed badge.
                if strip.armed {
                    let w = (parts.badge.w - 4.0).clamp(12.0, 24.0);
                    let r = Rect {
                        x: parts.badge.x + (parts.badge.w - w) / 2.0,
                        y: parts.badge.y + 1.0,
                        w,
                        h: parts.badge.h - 2.0,
                    };
                    window.paint_quad(quad(
                        rect(r),
                        Corners::all(px(space::S1)),
                        color::RECORD_LIVE,
                        px(0.0),
                        color::TRANSPARENT,
                        gpui::BorderStyle::default(),
                    ));
                }
            }

            // Scale lines across each row, over the bars.
            for row in 0..layout.rows {
                let first_slot = row * layout.per_row;
                if first_slot >= count {
                    break;
                }
                let in_row = (count - first_slot).min(layout.per_row);
                let well = layout.strip_parts(first_slot).well;
                let right = layout.strip_rect(first_slot + in_row - 1).right();
                for db in meter::TICKS_DB {
                    let n = MeterBallistics::normalized(db);
                    let y = well.y + (1.0 - n) * well.h;
                    let r = Rect {
                        x: layout.scale_w - space::S1,
                        y,
                        w: right - layout.scale_w + space::S1,
                        h: 1.0,
                    };
                    window.paint_quad(fill(rect(r), theme::alpha(color::TEXT, 0.12)));
                }
            }
        });

        // Text, after the quads so that it stays on top.
        for row in 0..layout.rows {
            let first_slot = row * layout.per_row;
            if first_slot >= count {
                break;
            }
            let well = layout.strip_parts(first_slot).well;
            let mut last_label_bottom = f32::MIN;
            for db in meter::TICKS_DB {
                let n = MeterBallistics::normalized(db);
                let y = well.y + (1.0 - n) * well.h - caption_line / 2.0;
                if y < last_label_bottom {
                    continue;
                }
                last_label_bottom = y + caption_line - 2.0;
                let label = SharedString::from(format!("{}", -db as i32));
                paint_text(
                    window,
                    cx,
                    &label,
                    &numbers,
                    text::CAPTION,
                    color::TEXT_MUTED,
                    ox + layout.scale_w - space::S2,
                    oy + y,
                    caption_line,
                    Align::Right,
                );
            }
        }

        // Slim strips are narrower than their number: then only every 2nd, 4th or 8th strip
        // is numbered (1, 9, 17 ...), and that number may reach over its neighbours' chips.
        let widest_number = self
            .strips
            .last()
            .map(|s| measure(window, &s.number, &numbers_bold, text::CAPTION))
            .unwrap_or(0.0);
        let stride = number_stride(widest_number, layout.pitch);
        for slot in 0..count {
            let index = self.range.start + slot;
            let strip = &self.strips[index];
            let parts = layout.strip_parts(slot);
            // Labels are centered on the pixel-snapped boxes they sit in, as painted above.
            let center = (snap(ox + parts.header.x) + snap(ox + parts.header.right())) / 2.0;
            let snapped_v = |y: f32, h: f32| {
                let top = snap(oy + y);
                (top, snap(oy + y + h) - top)
            };
            if index.is_multiple_of(stride) {
                // A number wider than its chip gets a backing in the chip's colour, so that
                // its outer digits are not lost in the gap between chips.
                let number_w = measure(window, &strip.number, &numbers_bold, text::CAPTION);
                if number_w > parts.header.w {
                    let w = number_w + 4.0;
                    window.paint_quad(quad(
                        Bounds {
                            origin: point(px(center - w / 2.0), px(oy + parts.header.y)),
                            size: gpui::size(px(w), px(parts.header.h)),
                        },
                        Corners::all(px(space::S1)),
                        strip.color,
                        px(0.0),
                        color::TRANSPARENT,
                        gpui::BorderStyle::default(),
                    ));
                }
                paint_text(
                    window,
                    cx,
                    &strip.number,
                    &numbers_bold,
                    text::CAPTION,
                    strip.on_color,
                    center,
                    snapped_v(parts.header.y, parts.header.h).0,
                    snapped_v(parts.header.y, parts.header.h).1,
                    Align::Center,
                );
            }
            // The word with its origin, in the longest form that fits the block: "IN CLIP",
            // "IN", or nothing at all on the slimmest strips (the detail strip, the counter
            // of Clear clips and "Next CLIP" name it there).
            if let (Some(long), Some(short)) = (strip.clip.label(), strip.clip.short_label()) {
                let room = parts.well.w - 2.0;
                let label = [long, short]
                    .into_iter()
                    .map(SharedString::from)
                    .find(|l| measure(window, l, &caps_bold, text::CAPTION) <= room);
                if let Some(label) = label {
                    let (top, h) = snapped_v(parts.well.y, meter::CLIP_BLOCK_H.min(parts.well.h));
                    paint_text(
                        window,
                        cx,
                        &label,
                        &caps_bold,
                        text::CAPTION,
                        color::ON_METER_CLIP,
                        center,
                        top,
                        h,
                        Align::Center,
                    );
                }
            }
            if strip.armed {
                // The badge is narrower than the strip and centered in it (see above).
                let w = (parts.badge.w - 4.0).clamp(12.0, 24.0);
                let x = parts.badge.x + (parts.badge.w - w) / 2.0;
                let (top, h) = snapped_v(parts.badge.y + 1.0, parts.badge.h - 2.0);
                paint_text(
                    window,
                    cx,
                    &SharedString::from("R"),
                    &ui_bold,
                    text::CAPTION,
                    color::ON_RECORD,
                    (snap(ox + x) + snap(ox + x + w)) / 2.0,
                    top,
                    h,
                    Align::Center,
                );
            }
            if !layout.show_names {
                continue;
            }
            let name_color = if self.selected == Some(index) {
                color::TEXT
            } else {
                color::TEXT_MUTED
            };
            let (line_one, line_two) = wrap_label(
                label_cache,
                window,
                &strip.name,
                &ui,
                text::CAPTION,
                parts.name.w + STRIP_GAP - 2.0,
            );
            for (line_index, line) in [line_one, line_two].iter().enumerate() {
                paint_text(
                    window,
                    cx,
                    line,
                    &ui,
                    text::CAPTION,
                    name_color,
                    center,
                    oy + parts.name.y + line_index as f32 * NAME_LINE_H,
                    NAME_LINE_H,
                    Align::Center,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::hyphen_points;

    #[test]
    fn words_are_hyphenated_near_the_middle_with_two_letters_each_side() {
        // "Trumpet": "Trum-" / "pet" first, then "Tru-" / "mpet".
        assert_eq!(hyphen_points(7)[..2], [4, 3]);
        // "Trombone": "Trom-" / "bone".
        assert_eq!(hyphen_points(8)[0], 4);
        // Never one letter alone on either line.
        assert!(hyphen_points(7).iter().all(|&k| (2..=5).contains(&k)));
        assert!(hyphen_points(3).is_empty());
    }
}
