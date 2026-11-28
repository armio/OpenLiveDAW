//! Custom-painted timeline implemented as a full `Element` (not a `canvas`),
//! with its own hitbox and window-level mouse listeners.
//!
//! Interaction:
//! * press + move more than `DRAG_SLOP` px  -> pan (drag-to-scroll)
//! * press + release without leaving the slop -> tap: move the playhead
//! * scroll wheel / trackpad                -> pan (horizontal delta, or vertical if there is none)
//! * pinch is not available in GPUI 0.2.2; zoom uses ctrl/cmd + wheel here.
//!
//! Listeners registered with `window.on_mouse_event` live for exactly one frame
//! and see *every* mouse event in the window, so a drag keeps tracking after
//! the pointer leaves the element. Hit-testing is opt-in via `hitbox.is_hovered`.

use gpui::{
    App, BorderStyle, Bounds, ContentMask, Context, CursorStyle, DispatchPhase, Element,
    ElementId, Entity, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder,
    Pixels, Point, Render, ScrollWheelEvent, SharedString, Style, Subscription, TextRun, Window,
    fill, point, px, quad, relative, rgb, size,
};

use crate::{session::Session, theme};

const RULER_HEIGHT: f32 = 28.0;
const LANE_HEIGHT: f32 = 44.0;
const LANE_GAP: f32 = 6.0;

struct Press {
    start: Point<Pixels>,
    start_offset_secs: f64,
    dragging: bool,
}

pub struct Timeline {
    session: Entity<Session>,
    /// Session time at the left edge of the view.
    pub offset_secs: f64,
    pub px_per_sec: f32,
    press: Option<Press>,
    _subscription: Subscription,
}

impl Timeline {
    pub fn new(session: Entity<Session>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&session, |_, _, cx| cx.notify());
        Self {
            session,
            offset_secs: 0.0,
            px_per_sec: 8.0,
            press: None,
            _subscription: subscription,
        }
    }

    fn pan_by_pixels(&mut self, dx: f32, cx: &mut Context<Self>) {
        self.offset_secs = (self.offset_secs - (dx / self.px_per_sec) as f64).max(0.0);
        cx.notify();
    }

    fn zoom(&mut self, factor: f32, anchor_x: f32, cx: &mut Context<Self>) {
        let anchor_secs = self.offset_secs + (anchor_x / self.px_per_sec) as f64;
        self.px_per_sec = (self.px_per_sec * factor).clamp(1.0, 200.0);
        self.offset_secs = (anchor_secs - (anchor_x / self.px_per_sec) as f64).max(0.0);
        cx.notify();
    }
}

impl Render for Timeline {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        TimelineElement {
            view: cx.entity(),
            session: self.session.clone(),
            offset_secs: self.offset_secs,
            px_per_sec: self.px_per_sec,
            dragging: self.press.as_ref().is_some_and(|press| press.dragging),
            playhead: session.playhead,
            recording: session.recording,
            regions: session
                .regions
                .iter()
                .map(|r| (r.lane, r.start, r.len, r.color, r.name.clone()))
                .collect(),
            markers: session
                .markers
                .iter()
                .map(|m| (m.secs, m.name.clone()))
                .collect(),
        }
    }
}

struct TimelineElement {
    view: Entity<Timeline>,
    session: Entity<Session>,
    offset_secs: f64,
    px_per_sec: f32,
    dragging: bool,
    playhead: f64,
    recording: bool,
    regions: Vec<(usize, f64, f64, Hsla, SharedString)>,
    markers: Vec<(f64, SharedString)>,
}

impl IntoElement for TimelineElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl TimelineElement {
    fn label(
        &self,
        text: SharedString,
        origin: Point<Pixels>,
        color: Hsla,
        size_px: f32,
        window: &mut Window,
        cx: &mut App,
    ) {
        let run = TextRun {
            len: text.len(),
            font: window.text_style().font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text, px(size_px), &[run], None);
        line.paint(origin, px(size_px * 1.3), window, cx).ok();
    }
}

impl Element for TimelineElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // Fill the parent in both directions.
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        // Hitboxes must be inserted during prepaint; they drive hover, cursor and
        // occlusion for the *next* mouse events.
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let scale = window.scale_factor();
        let snap = |v: f32| (v * scale).round() / scale;
        let left = f32::from(bounds.origin.x);
        let top = f32::from(bounds.origin.y);
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        let x_for = |secs: f64| left + ((secs - self.offset_secs) as f32) * self.px_per_sec;

        window.set_cursor_style(
            if self.dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            },
            hitbox,
        );

        // Clip everything to our bounds.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, rgb(theme::BG)));
            window.paint_quad(fill(
                Bounds::new(bounds.origin, size(bounds.size.width, px(RULER_HEIGHT))),
                rgb(theme::PANEL),
            ));

            // Ruler: pick a tick spacing that keeps labels ~90 px apart.
            let step = [1.0f64, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0]
                .into_iter()
                .find(|step| (*step as f32) * self.px_per_sec >= 90.0)
                .unwrap_or(600.0);
            let mut tick = (self.offset_secs / step).floor() * step;
            let end_secs = self.offset_secs + (width / self.px_per_sec) as f64;
            while tick <= end_secs {
                let x = snap(x_for(tick));
                window.paint_quad(fill(
                    Bounds::new(point(px(x), px(top)), size(px(1.), px(height))),
                    rgb(theme::BORDER),
                ));
                let total = tick as u64;
                self.label(
                    format!("{:02}:{:02}", total / 60, total % 60).into(),
                    point(px(x + 4.0), px(top + 6.0)),
                    rgb(theme::TEXT_DIM).into(),
                    12.0,
                    window,
                    cx,
                );
                tick += step;
            }

            // Regions: rounded quads with a border and a clipped name.
            for (lane, start, len, color, name) in &self.regions {
                let x0 = snap(x_for(*start));
                let x1 = snap(x_for(*start + *len));
                if x1 < left || x0 > left + width {
                    continue; // cull
                }
                let y = snap(top + RULER_HEIGHT + LANE_GAP + *lane as f32 * (LANE_HEIGHT + LANE_GAP));
                let region_bounds =
                    Bounds::new(point(px(x0), px(y)), size(px(x1 - x0), px(LANE_HEIGHT)));
                window.paint_quad(quad(
                    region_bounds,
                    px(6.),
                    color.opacity(0.55),
                    px(1.),
                    *color,
                    BorderStyle::Solid,
                ));
                window.with_content_mask(
                    Some(ContentMask {
                        bounds: region_bounds,
                    }),
                    |window| {
                        self.label(
                            name.clone(),
                            point(px(x0 + 8.0), px(y + 13.0)),
                            rgb(theme::TEXT).into(),
                            13.0,
                            window,
                            cx,
                        );
                    },
                );
            }

            // Markers: 2 px line plus a flag with the name.
            for (secs, name) in &self.markers {
                let x = snap(x_for(*secs));
                if x < left - 100.0 || x > left + width {
                    continue;
                }
                window.paint_quad(fill(
                    Bounds::new(
                        point(px(x), px(top + RULER_HEIGHT)),
                        size(px(2.), px(height - RULER_HEIGHT)),
                    ),
                    rgb(theme::METER_YELLOW),
                ));
                let flag = Bounds::new(
                    point(px(x), px(top + height - 22.0)),
                    size(px(8.0 + name.len() as f32 * 7.5), px(20.)),
                );
                window.paint_quad(quad(
                    flag,
                    px(3.),
                    rgb(theme::METER_YELLOW),
                    px(0.),
                    gpui::transparent_black(),
                    BorderStyle::Solid,
                ));
                self.label(
                    name.clone(),
                    point(px(x + 4.0), px(top + height - 19.0)),
                    gpui::black(),
                    12.0,
                    window,
                    cx,
                );
            }

            // Playhead: line + triangular cap drawn with a path.
            let x = snap(x_for(self.playhead));
            let color = if self.recording {
                rgb(theme::RECORD)
            } else {
                rgb(theme::TEXT)
            };
            window.paint_quad(fill(
                Bounds::new(point(px(x - 1.0), px(top)), size(px(2.), px(height))),
                color,
            ));
            let mut cap = PathBuilder::fill();
            cap.move_to(point(px(x - 7.0), px(top)));
            cap.line_to(point(px(x + 7.0), px(top)));
            cap.line_to(point(px(x), px(top + 10.0)));
            cap.close();
            if let Ok(path) = cap.build() {
                window.paint_path(path, color);
            }
        });

        // ---- input -------------------------------------------------------

        window.on_mouse_event({
            let view = self.view.clone();
            let hitbox = hitbox.clone();
            move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == MouseButton::Left
                    && hitbox.is_hovered(window)
                {
                    view.update(cx, |timeline, _| {
                        timeline.press = Some(Press {
                            start: event.position,
                            start_offset_secs: timeline.offset_secs,
                            dragging: false,
                        });
                    });
                }
            }
        });

        window.on_mouse_event({
            let view = self.view.clone();
            move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                view.update(cx, |timeline, cx| {
                    let px_per_sec = timeline.px_per_sec;
                    let Some(press) = timeline.press.as_mut() else {
                        return;
                    };
                    if event.pressed_button != Some(MouseButton::Left) {
                        // Button was released outside the window.
                        timeline.press = None;
                        cx.notify();
                        return;
                    }
                    let dx = f32::from(event.position.x - press.start.x);
                    let dy = f32::from(event.position.y - press.start.y);
                    if !press.dragging && dx.hypot(dy) > theme::DRAG_SLOP {
                        press.dragging = true;
                    }
                    if press.dragging {
                        timeline.offset_secs =
                            (press.start_offset_secs - (dx / px_per_sec) as f64).max(0.0);
                        cx.notify();
                    }
                });
            }
        });

        window.on_mouse_event({
            let view = self.view.clone();
            let session = self.session.clone();
            let origin_x = bounds.origin.x;
            move |event: &MouseUpEvent, phase, _window, cx| {
                // Capture phase: runs even if something else stops propagation.
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let tap_secs = view.update(cx, |timeline, cx| {
                    let press = timeline.press.take()?;
                    cx.notify();
                    if press.dragging {
                        return None;
                    }
                    let x = f32::from(event.position.x - origin_x);
                    Some(timeline.offset_secs + (x / timeline.px_per_sec) as f64)
                });
                if let Some(secs) = tap_secs {
                    session.update(cx, |session, cx| session.set_playhead(secs, cx));
                }
            }
        });

        window.on_mouse_event({
            let view = self.view.clone();
            let hitbox = hitbox.clone();
            let origin_x = bounds.origin.x;
            move |event: &ScrollWheelEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                    return;
                }
                // Wheel mice report lines, trackpads report pixels.
                let delta = event.delta.pixel_delta(px(20.));
                let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
                view.update(cx, |timeline, cx| {
                    if event.modifiers.secondary() {
                        let anchor = f32::from(event.position.x - origin_x);
                        timeline.zoom(if dy > 0.0 { 1.15 } else { 1.0 / 1.15 }, anchor, cx);
                    } else {
                        timeline.pan_by_pixels(if dx != 0.0 { dx } else { dy }, cx);
                    }
                });
                cx.stop_propagation();
            }
        });
    }
}
