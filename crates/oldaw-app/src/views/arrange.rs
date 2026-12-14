//! View 2, TRACKS: the arrange view. One row per track = a header cell (number, colour,
//! name, ARM / MUTE / SOLO, meter) and a lane with the track's takes as waveform clips, all
//! lanes on one time scale under a ruler and a loop strip.
//!
//! Touch gestures (single pointer, tap and drag only):
//! - ruler: tap = locate, drag = scrub the playhead;
//! - loop strip: drag across empty space = new loop, drag a handle = move that end, drag the
//!   band = move the loop;
//! - lanes: tap = locate, horizontal drag = pan time, vertical drag = scroll rows;
//! - header column: tap targets, vertical drag = scroll rows.
//!
//! Every drag has a button: zoom and row-height steppers, loop buttons, page buttons, the
//! marker panel and the transport's previous / next marker.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, Bounds, Context, Corners, Div, ElementId, Entity, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, Rgba, ScrollWheelEvent,
    SharedString, Stateful, Subscription, Task, UniformListScrollHandle, Window, canvas, div, fill,
    font, point, prelude::*, px, quad, size as gsize, uniform_list,
};
use oldaw_core::meter::MeterBallistics;
use oldaw_core::peaks::Peak;
use oldaw_core::{
    Frames, Marker, MarkerId, MarkerKind, SampleRate, TakeId, TakeStatus, TimelineMode, Track,
    TrackId,
};

use crate::arrange_layout::{
    self as arrange, Axis, Bar, FollowMode, Geometry, LoopDrag, Throttle, WheelAction, Zone,
};
use crate::assets::Icon;
use crate::components::{Button, ButtonSize, field_label, icon, numeric, view_header};
use crate::format;
use crate::gesture::{DragTracker, Release};
use crate::model::{AppModel, Dialog};
use crate::theme::{self, color, font as font_token, meter, radius, size, space, text, weight};
use crate::timeline_layout::{self as layout, Span, TimeScale};
use crate::views::meters::{Align, fit_label, measure, paint_text};
use crate::views::tracks::{Selection, page_target, range_label};
use crate::views::{act, act_inner, no_session_state, page_root};
use crate::waveform::{
    ClipRequest, FileWaveforms, SERVICE_INTERVAL, SyntheticWaveforms, Waveform, WaveformSource,
};

/// Height of the meter along the bottom edge of a header cell.
/// Width of the Follow button: its longest label fits, so cycling never moves its neighbours.
const FOLLOW_BUTTON_W: f32 = 212.0;
const FOLLOW_BUTTON_COMPACT_W: f32 = 136.0;
const HEAD_METER_H: f32 = 6.0;
/// The chevron under the number of a track's colour chip (it marks the chip as a button).
const CHIP_CHEVRON: f32 = 14.0;
/// Height of the CLIP tag above a track name. Odd, so that 13 px capitals can sit within a
/// quarter pixel of its middle on a 1x screen.
const CLIP_TAG_H: f32 = 15.0;
/// Space between a clip and the edges of its lane.
const CLIP_INSET: f32 = 3.0;
/// A clip narrower than this shows no label.
const CLIP_LABEL_MIN_W: f32 = 72.0;

/// One take file on a lane.
#[derive(Clone)]
struct ClipData {
    take: TakeId,
    track: TrackId,
    start: Frames,
    frames: Frames,
    recording: bool,
    label: SharedString,
    waveform: Option<Arc<Waveform>>,
    /// Timeline positions of the take's dropouts.
    dropouts: Vec<Frames>,
}

/// One visible lane.
#[derive(Clone)]
struct LaneRow {
    /// Top edge relative to the row area.
    top: f32,
    color: Rgba,
    highlighted: bool,
    clips: Vec<ClipData>,
}

/// What a marker flag stands for (coloured by kind, always with its name).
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

/// Everything the canvas needs, copied out of the model once per frame.
#[derive(Clone)]
struct ArrangeData {
    sr: SampleRate,
    /// First frame the view shows (see [`start_frame`]).
    start: Frames,
    total: Frames,
    header_w: f32,
    row_h: f32,
    rows: Vec<LaneRow>,
    flags: Vec<Flag>,
    has_takes: bool,
    loop_range: Option<(Frames, Frames)>,
    /// A loop start waiting for its end (set with the header button).
    loop_pending: Option<Frames>,
    /// The loop band is a preview of a drag in progress.
    loop_live: bool,
    playhead: Frames,
    recording: bool,
    running: bool,
}

impl ArrangeData {
    fn span(&self) -> Span {
        Span {
            start: self.start,
            end: self.total,
        }
    }
}

/// End of the material: the session, or the take being recorded.
fn total_frames(model: &AppModel) -> Frames {
    let Some(session) = model.session.as_ref() else {
        return 0;
    };
    session
        .takes
        .iter()
        .map(|take| take.timeline_start + take_length(take, model))
        .fold(session.end_frame(), Frames::max)
}

/// Where the view starts: frame zero, or in a time-of-day session the earliest take or
/// marker, so that Fit does not show the empty hours since midnight.
fn start_frame(model: &AppModel) -> Frames {
    let Some(session) = model.session.as_ref() else {
        return 0;
    };
    if session.timeline_mode != TimelineMode::TimeOfDay {
        return 0;
    }
    session
        .takes
        .iter()
        .map(|take| take.timeline_start)
        .chain(session.markers.iter().map(|marker| marker.position))
        .min()
        .unwrap_or(0)
}

/// The stretch of the timeline the view shows.
fn span_of(model: &AppModel) -> Span {
    Span {
        start: start_frame(model),
        end: total_frames(model),
    }
}

fn take_length(take: &oldaw_core::Take, model: &AppModel) -> Frames {
    if take.status == TakeStatus::Recording {
        take.frames.max(model.status.take_frames)
    } else {
        take.frames
    }
}

/// Bars of one clip as painted last, with what they were computed for.
struct CachedBars {
    key: (usize, i64, u64, usize, u32),
    bars: Vec<Bar>,
    stamp: u64,
}

/// Per-clip waveform bars: recomputed only when zoom, scroll, row height or the clip's
/// length changed.
#[derive(Default)]
struct BarCache {
    clips: HashMap<(TakeId, TrackId), CachedBars>,
    columns: Vec<Option<Peak>>,
    stamp: u64,
}

impl BarCache {
    /// Start a frame: forget clips that were not painted in the previous one.
    fn begin_frame(&mut self) {
        let stamp = self.stamp;
        self.clips.retain(|_, c| c.stamp == stamp);
        self.stamp += 1;
    }

    fn bars(
        &mut self,
        clip: &ClipData,
        waveform: &Waveform,
        start: i64,
        frames_per_px: f64,
        columns: usize,
        half_h: f32,
    ) -> &[Bar] {
        let key = (
            waveform.len(),
            start,
            frames_per_px.to_bits(),
            columns,
            half_h as u32,
        );
        let stamp = self.stamp;
        let scratch = &mut self.columns;
        let entry = self
            .clips
            .entry((clip.take, clip.track))
            .or_insert_with(|| CachedBars {
                key: (usize::MAX, 0, 0, 0, 0),
                bars: Vec::new(),
                stamp,
            });
        entry.stamp = stamp;
        if entry.key != key {
            entry.key = key;
            waveform.with(|p| p.columns(start, frames_per_px, columns, scratch));
            arrange::waveform_bars(scratch, half_h, &mut entry.bars);
        }
        &entry.bars
    }
}

/// What the pointer is doing between press and release.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    None,
    /// In the ruler: tap = locate, drag = scrub.
    Ruler,
    /// In the ruler while recording: nothing moves, a tap explains why.
    RulerLocked,
    /// In the loop strip.
    Loop(LoopDrag),
    /// In the lanes: pan or scroll once the axis is known.
    Lanes {
        axis: Option<Axis>,
        scale: TimeScale,
        scroll: f32,
    },
    /// In the header column: scroll rows.
    Headers {
        scroll: f32,
    },
}

pub struct ArrangeView {
    model: Entity<AppModel>,
    source: Arc<dyn WaveformSource>,
    /// The scale as painted last; `None` until the canvas has been laid out once.
    scale: Rc<Cell<Option<TimeScale>>>,
    /// Show the whole session and keep doing so while it grows (until zoom or pan).
    fit: Rc<Cell<bool>>,
    /// How the view keeps up with the playhead while the transport runs. Starts as the
    /// saved preference; panning by hand sets it to Off without touching the preference.
    follow: Rc<Cell<FollowMode>>,
    /// Bounds of the arrange box as painted last, for hit testing.
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Playhead painted last: the view reveals the playhead when it jumps out of sight.
    last_playhead: Rc<Cell<Option<Frames>>>,
    bars: Rc<RefCell<BarCache>>,
    scroll_y: f32,
    row_h: Cell<f32>,
    select_mode: bool,
    selection: Selection,
    drag: DragTracker,
    gesture: Gesture,
    /// A drag just ended: the click that the release produces must not act on a header.
    swallow_click: bool,
    /// Where the finger holds the playhead while scrubbing.
    scrub: Option<Frames>,
    scrub_throttle: Throttle,
    /// `AppModel::rejected_commands` when the scrub began: if it moves, the engine refuses
    /// Locate and the scrub stops sending.
    scrub_rejections: u64,
    /// A located position shown until the engine reports it (or the wait times out).
    pending_locate: Option<(Frames, Instant)>,
    /// The loop band while a drag in the loop strip is in progress.
    loop_preview: Option<(Frames, Frames)>,
    /// A loop sent to the engine, shown until the engine reports it (or the wait times out).
    pending_loop: Option<((Frames, Frames), Instant)>,
    /// `None` = follow the window width (open from 1440 px).
    markers_open: Option<bool>,
    marker_scroll: UniformListScrollHandle,
    session_id: Option<uuid::Uuid>,
    _service: Option<Task<()>>,
    _observe: Subscription,
}

impl ArrangeView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        let demo = model.read(cx).demo_mode;
        let follow = model.read(cx).prefs.follow;
        let (source, _service): (Arc<dyn WaveformSource>, Option<Task<()>>) = if demo {
            (Arc::new(SyntheticWaveforms::new()), None)
        } else {
            let source: Arc<dyn WaveformSource> = Arc::new(FileWaveforms::new());
            let worker = source.clone();
            // Peak files are read here, off the UI thread, about four times per second.
            let task = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(SERVICE_INTERVAL).await;
                    let worker = worker.clone();
                    let changed = cx
                        .background_executor()
                        .spawn(async move { worker.service() })
                        .await;
                    let alive = this.update(cx, |_, cx| {
                        if changed {
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            });
            (source, Some(task))
        };
        ArrangeView {
            model,
            source,
            scale: Rc::new(Cell::new(None)),
            fit: Rc::new(Cell::new(true)),
            follow: Rc::new(Cell::new(follow)),
            bounds: Rc::new(Cell::new(None)),
            last_playhead: Rc::new(Cell::new(None)),
            bars: Rc::new(RefCell::new(BarCache::default())),
            scroll_y: 0.0,
            row_h: Cell::new(arrange::ROW_HEIGHTS[arrange::DEFAULT_ROW_STEP]),
            select_mode: false,
            selection: Selection::default(),
            drag: DragTracker::default(),
            gesture: Gesture::None,
            swallow_click: false,
            scrub: None,
            scrub_throttle: Throttle::default(),
            scrub_rejections: 0,
            pending_locate: None,
            loop_preview: None,
            pending_loop: None,
            markers_open: None,
            marker_scroll: UniformListScrollHandle::new(),
            session_id: None,
            _service,
            _observe,
        }
    }

    /// Row height, from the preferences (cached at each render).
    fn row_h(&self) -> f32 {
        self.row_h.get()
    }

    fn header_w(window: &Window) -> f32 {
        if f32::from(window.viewport_size().width) < size::COMPACT_BELOW_W {
            arrange::HEADER_COMPACT_W
        } else {
            arrange::HEADER_W
        }
    }

    /// The box as laid out last (a generous guess before the first layout).
    fn geometry(&self, header_w: f32) -> Geometry {
        let (width, height) = match self.bounds.get() {
            Some(b) => (f32::from(b.size.width), f32::from(b.size.height)),
            None => (size::WINDOW_W, size::WINDOW_H),
        };
        Geometry {
            width,
            height,
            header_w,
            row_h: self.row_h(),
        }
    }

    /// Pointer position relative to the arrange box.
    fn local(&self, position: gpui::Point<Pixels>) -> Option<(f32, f32)> {
        let b = self.bounds.get()?;
        Some((
            f32::from(position.x - b.origin.x),
            f32::from(position.y - b.origin.y),
        ))
    }

    fn track_count(&self, cx: &App) -> usize {
        self.model.read(cx).tracks().len()
    }

    fn extent(&self, cx: &App) -> (Span, SampleRate) {
        let model = self.model.read(cx);
        (span_of(model), model.sample_rate())
    }

    fn set_scale(&mut self, scale: TimeScale, geometry: &Geometry, cx: &App) {
        let (span, sr) = self.extent(cx);
        self.fit.set(false);
        self.scale
            .set(Some(scale.clamped(span, geometry.lane_w(), sr)));
    }

    fn zoom(&mut self, factor: f64, anchor: Option<f32>, window: &Window, cx: &mut Context<Self>) {
        let geometry = self.geometry(Self::header_w(window));
        let Some(scale) = self.scale.get() else {
            return;
        };
        // Around the pointer, else around the playhead when it is visible, else the centre.
        let width = geometry.lane_w();
        let anchor = anchor.unwrap_or_else(|| {
            let x = scale.x_of(self.model.read(cx).status.position);
            if (0.0..=width).contains(&x) {
                x
            } else {
                width / 2.0
            }
        });
        self.set_scale(scale.zoomed(factor, anchor), &geometry, cx);
        cx.notify();
    }

    fn zoom_fit(&mut self, cx: &mut Context<Self>) {
        self.fit.set(true);
        self.scale.set(None);
        cx.notify();
    }

    fn step_rows(&mut self, up: bool, window: &Window, cx: &mut Context<Self>) {
        let before = self.geometry(Self::header_w(window));
        let top = before.first_row(self.scroll_y);
        let step = self.model.update(cx, |m, cx| {
            m.step_row_height(up);
            cx.notify();
            m.prefs.row_step
        });
        self.row_h.set(arrange::ROW_HEIGHTS[step]);
        // Keep the same track at the top.
        let after = self.geometry(before.header_w);
        self.scroll_y = after.clamp_scroll(top as f32 * after.row_h, self.track_count(cx));
        cx.notify();
    }

    fn page(&mut self, forward: bool, window: &Window, cx: &mut Context<Self>) {
        let geometry = self.geometry(Self::header_w(window));
        let count = self.track_count(cx);
        let target = page_target(
            geometry.first_row(self.scroll_y),
            geometry.rows_per_page(),
            count,
            forward,
        );
        self.scroll_y = geometry.clamp_scroll(target as f32 * geometry.row_h, count);
        cx.notify();
    }

    /// The frame under a pointer `x` (relative to the box), snapped to a marker flag nearby.
    fn frame_at(&self, x: f32, geometry: &Geometry, snap: bool, cx: &App) -> Option<Frames> {
        let scale = self.scale.get()?;
        let lane_x = (x - geometry.header_w).clamp(0.0, geometry.lane_w());
        let model = self.model.read(cx);
        let total = total_frames(model);
        if snap && let Some(session) = model.session.as_ref() {
            let positions: Vec<Frames> = session.markers.iter().map(|m| m.position).collect();
            if let Some(marker) = layout::snap_to_marker(lane_x, &scale, &positions) {
                return Some(marker);
            }
        }
        Some(scale.frame_at(lane_x).min(total))
    }

    fn locate(&mut self, frame: Frames, cx: &mut Context<Self>) {
        let now = Instant::now();
        let recording = self.model.read(cx).is_recording();
        self.model.update(cx, |m, cx| {
            m.locate(frame, now);
            cx.notify();
        });
        if !recording {
            self.pending_locate = Some((frame, now));
        }
    }

    fn on_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.swallow_click = false;
        self.gesture = Gesture::None;
        let geometry = self.geometry(Self::header_w(window));
        let Some((x, y)) = self.local(event.position) else {
            return;
        };
        self.drag
            .press(f32::from(event.position.x), f32::from(event.position.y));
        let model = self.model.read(cx);
        self.gesture = match geometry.zone_at(x, y) {
            Zone::Corner => Gesture::None,
            Zone::Ruler if model.is_recording() => Gesture::RulerLocked,
            Zone::Ruler => {
                self.scrub_rejections = model.rejected_commands;
                self.scrub_throttle = Throttle::default();
                Gesture::Ruler
            }
            Zone::LoopStrip => {
                let range = model.status.loop_range;
                match (self.scale.get(), self.frame_at(x, &geometry, false, cx)) {
                    (Some(scale), Some(frame)) => {
                        let band = range.map(|(a, b)| (scale.x_of(a), scale.x_of(b)));
                        let hit = arrange::loop_hit(x - geometry.header_w, band);
                        Gesture::Loop(LoopDrag::begin(hit, frame, range))
                    }
                    _ => Gesture::None,
                }
            }
            Zone::Lanes => match self.scale.get() {
                Some(scale) => Gesture::Lanes {
                    axis: None,
                    scale,
                    scroll: self.scroll_y,
                },
                None => Gesture::None,
            },
            Zone::Headers => Gesture::Headers {
                scroll: self.scroll_y,
            },
        };
    }

    fn on_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            // The button went up somewhere we did not see: end the gesture without acting.
            if self.drag.release() != Release::Idle {
                self.cancel_gesture(cx);
            }
            return;
        }
        let Some((dx, dy)) = self
            .drag
            .moved(f32::from(event.position.x), f32::from(event.position.y))
        else {
            return;
        };
        let geometry = self.geometry(Self::header_w(window));
        let Some((x, _)) = self.local(event.position) else {
            return;
        };
        let count = self.track_count(cx);
        match self.gesture {
            Gesture::None | Gesture::RulerLocked => return,
            Gesture::Ruler => {
                let Some(frame) = self.frame_at(x, &geometry, false, cx) else {
                    return;
                };
                self.scrub = Some(frame);
                let now = Instant::now();
                let refused = self.model.read(cx).rejected_commands != self.scrub_rejections;
                if !refused && self.scrub_throttle.ready(now, arrange::SCRUB_INTERVAL) {
                    self.model.update(cx, |m, _| m.locate_scrub(frame));
                }
            }
            Gesture::Loop(drag) => {
                let Some(frame) = self.frame_at(x, &geometry, false, cx) else {
                    return;
                };
                let (span, _) = self.extent(cx);
                self.loop_preview = Some(drag.preview(frame, span.end));
            }
            Gesture::Lanes {
                axis,
                scale,
                scroll,
            } => {
                let axis = axis.unwrap_or_else(|| arrange::dominant_axis(dx, dy));
                self.gesture = Gesture::Lanes {
                    axis: Some(axis),
                    scale,
                    scroll,
                };
                match axis {
                    Axis::Horizontal => {
                        // Panning by hand turns Follow off.
                        self.follow.set(FollowMode::Off);
                        self.set_scale(scale.panned(dx), &geometry, cx);
                    }
                    Axis::Vertical => self.scroll_y = geometry.clamp_scroll(scroll - dy, count),
                }
            }
            Gesture::Headers { scroll } => {
                self.swallow_click = true;
                self.scroll_y = geometry.clamp_scroll(scroll - dy, count);
            }
        }
        cx.notify();
    }

    /// Finish the gesture. `inside` is false when the pointer was released outside the box:
    /// drags still take effect there, taps do not.
    fn finish(&mut self, x: Option<f32>, inside: bool, window: &Window, cx: &mut Context<Self>) {
        let release = self.drag.release();
        let gesture = std::mem::replace(&mut self.gesture, Gesture::None);
        let geometry = self.geometry(Self::header_w(window));
        let now = Instant::now();
        match (gesture, release) {
            (Gesture::Ruler | Gesture::Lanes { .. }, Release::Tap) if inside => {
                if let Some(frame) = x.and_then(|x| self.frame_at(x, &geometry, true, cx)) {
                    self.locate(frame, cx);
                }
            }
            (Gesture::RulerLocked, Release::Tap) if inside => {
                // The model explains (once: the same toast is replaced) that the playhead
                // is locked while recording.
                self.model.update(cx, |m, cx| {
                    m.locate(0, now);
                    cx.notify();
                });
            }
            (Gesture::Ruler, Release::Drag) => {
                let refused = self.model.read(cx).rejected_commands != self.scrub_rejections;
                if let (Some(frame), false) = (self.scrub, refused) {
                    self.model.update(cx, |m, _| m.locate_scrub(frame));
                    self.pending_locate = Some((frame, now));
                }
            }
            (Gesture::Loop(_), Release::Drag) => {
                let (_, sr) = self.extent(cx);
                if let Some(range) = self
                    .loop_preview
                    .filter(|range| arrange::loop_long_enough(*range, sr))
                {
                    self.model.update(cx, |m, cx| {
                        m.set_loop_range(range);
                        cx.notify();
                    });
                    self.pending_loop = Some((range, now));
                }
            }
            _ => {}
        }
        self.scrub = None;
        self.loop_preview = None;
        cx.notify();
    }

    fn cancel_gesture(&mut self, cx: &mut Context<Self>) {
        self.gesture = Gesture::None;
        self.scrub = None;
        self.loop_preview = None;
        cx.notify();
    }

    fn on_release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let x = self.local(event.position).map(|(x, _)| x);
        self.finish(x, true, window, cx);
    }

    fn on_release_outside(
        &mut self,
        _: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish(None, false, window, cx);
    }

    fn on_wheel(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let geometry = self.geometry(Self::header_w(window));
        let Some((x, y)) = self.local(event.position) else {
            return;
        };
        let delta = event.delta.pixel_delta(px(size::ROW_H / 2.0));
        let zoom_modifier = event.modifiers.control || event.modifiers.platform;
        let over_time = !matches!(geometry.zone_at(x, y), Zone::Corner | Zone::Headers);
        match arrange::wheel_action(
            f32::from(delta.x),
            f32::from(delta.y),
            event.modifiers.shift,
            zoom_modifier,
        ) {
            WheelAction::Zoom(factor) if over_time => {
                self.zoom(factor, Some(x - geometry.header_w), window, cx);
            }
            WheelAction::Pan(dx) if over_time => {
                if let Some(scale) = self.scale.get() {
                    self.follow.set(FollowMode::Off);
                    self.set_scale(scale.panned(dx), &geometry, cx);
                }
            }
            WheelAction::Scroll(dy) => {
                self.scroll_y = geometry.clamp_scroll(self.scroll_y + dy, self.track_count(cx));
            }
            _ => {}
        }
        cx.notify();
    }

    fn arm_selection(&mut self, armed: bool, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let ids = self.selection.in_session_order(model.tracks());
        self.model.update(cx, |m, cx| {
            m.arm_tracks(&ids, armed, Instant::now());
            cx.notify();
        });
    }

    fn color_selection(&mut self, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let ids = self.selection.in_session_order(model.tracks());
        self.model.update(cx, |m, cx| {
            m.open_track_color_dialog(&ids, Instant::now());
            cx.notify();
        });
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

    /// First header row: what the Tracks view always had, plus Follow and Markers.
    fn render_track_bar(
        &self,
        model: &AppModel,
        compact: bool,
        markers_open: bool,
        cx: &Context<Self>,
    ) -> Div {
        let tracks = model.tracks();
        if self.select_mode {
            let all = self.selection.len() == tracks.len() && !tracks.is_empty();
            return view_header("Tracks", format!("{} selected", self.selection.len()))
                .child(
                    Button::new("tracks-select-all")
                        .label(if all { "Select none" } else { "Select all" })
                        .min_width(132.0)
                        .on_click(cx.listener(|this, _, _, cx| {
                            let model = this.model.read(cx);
                            this.selection.toggle_all(model.tracks());
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("tracks-arm-selected")
                        .label("Arm selected")
                        .on_click(cx.listener(|this, _, _, cx| this.arm_selection(true, cx))),
                )
                .child(
                    Button::new("tracks-disarm-selected")
                        .label("Disarm selected")
                        .on_click(cx.listener(|this, _, _, cx| this.arm_selection(false, cx))),
                )
                .child(
                    // Opens the same dialog as a row's colour chip, for every picked track.
                    Button::new("tracks-color-selected")
                        .label("Color")
                        .disabled(self.selection.len() == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.color_selection(cx))),
                )
                .child(
                    Button::new("tracks-select-done")
                        .label("Done")
                        .icon(Icon::Check)
                        .selected(true)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.select_mode = false;
                            this.selection.clear();
                            cx.notify();
                        })),
                );
        }
        let armed = tracks.iter().filter(|t| t.armed).count();
        let takes = model.session.as_ref().map_or(0, |s| s.takes.len());
        let summary = if compact {
            String::new()
        } else {
            format!(
                "{} tracks · {armed} armed · {takes} take{}",
                tracks.len(),
                if takes == 1 { "" } else { "s" }
            )
        };
        let check = |on: bool| {
            if on {
                Icon::CheckboxOn
            } else {
                Icon::CheckboxOff
            }
        };
        let panel_open = model.prefs.view_panel_open;
        // Left: what decides what is recorded (arming, and Select to arm a few). Right: how
        // the view looks. The labels keep their scope ("Disarm all", never "Disarm") at
        // every width: the view and loop settings moved into their own panel to make room.
        let arming = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .child(
                Button::new("tracks-arm-all")
                    .label("Arm all")
                    .on_click(act(&self.model, |m, now| m.arm_all(true, now))),
            )
            .child(
                Button::new("tracks-disarm-all")
                    .label("Disarm all")
                    .on_click(act(&self.model, |m, now| m.arm_all(false, now))),
            )
            .child(
                Button::new("tracks-select")
                    .label("Select")
                    // Decorative here (Select opens a mode, it is not a toggle): dropped
                    // in a narrow window so that the row fits without shrinking targets.
                    .when(!compact, |b| b.icon(Icon::CheckboxOff))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.select_mode = true;
                        this.selection.clear();
                        cx.notify();
                    })),
            );
        let view = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .child(
                Button::new("tracks-clear-solos")
                    .label(if compact { "Solo off" } else { "Clear solos" })
                    .disabled(!tracks.iter().any(|t| t.soloed))
                    .on_click(act(&self.model, |m, _| m.clear_solos())),
            )
            .child(
                Button::new("arrange-markers")
                    .label("Markers")
                    .icon(check(markers_open))
                    .selected(markers_open)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.markers_open = Some(!markers_open);
                        cx.notify();
                    })),
            )
            .child(
                // Opens the panel of zoom, row height, follow and loop; remembered open or
                // closed on this computer.
                Button::new("arrange-view-panel")
                    .label("View & loop")
                    .icon(if panel_open {
                        Icon::ChevronUp
                    } else {
                        Icon::ChevronDown
                    })
                    .selected(panel_open)
                    .on_click(act(&self.model, move |m, _| {
                        m.set_view_panel_open(!panel_open)
                    })),
            );
        view_header("Tracks", summary)
            .child(arming)
            .child(div().flex_none().w(px(space::S3)))
            .child(view)
    }

    /// The "View & loop" panel: time zoom, row height, follow and loop.
    fn render_tool_bar(
        &self,
        data: &ArrangeData,
        geometry: &Geometry,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let (can_out, can_in) = match self.scale.get() {
            Some(scale) => scale.zoom_limits(data.span(), geometry.lane_w(), data.sr),
            None => (false, true),
        };
        let group = |label: &'static str| {
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(space::S2))
                .child(field_label(label))
        };
        let has_loop = data.loop_range.is_some() || data.loop_pending.is_some();
        let gap = if compact { space::S3 } else { space::S5 };
        let follow = self.follow.get();
        // In a narrow window the panel keeps to one row: the step buttons take the minimum
        // target width (48 px), Fit drops its icon and Follow its fixed width.
        let step_w = if compact {
            size::HIT_MIN
        } else {
            size::CONTROL_H
        };
        div()
            .flex()
            .flex_none()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(gap))
            .min_h(px(size::CONTROL_H))
            .child(
                group("Zoom")
                    .child(
                        Button::new("arrange-zoom-out")
                            .icon(Icon::Minus)
                            .min_width(step_w)
                            .disabled(!can_out)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.zoom(1.0 / layout::ZOOM_STEP, None, window, cx)
                            })),
                    )
                    .child(
                        Button::new("arrange-zoom-in")
                            .icon(Icon::Plus)
                            .min_width(step_w)
                            .disabled(!can_in)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.zoom(layout::ZOOM_STEP, None, window, cx)
                            })),
                    )
                    .child(
                        Button::new("arrange-zoom-fit")
                            .label("Fit")
                            .when(!compact, |b| b.icon(Icon::Fit))
                            .selected(self.fit.get())
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_fit(cx))),
                    ),
            )
            .child(
                group("Rows")
                    .child(
                        Button::new("arrange-rows-smaller")
                            .icon(Icon::Minus)
                            .min_width(step_w)
                            .disabled(self.row_h() <= arrange::ROW_HEIGHTS[0])
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.step_rows(false, window, cx)
                                }),
                            ),
                    )
                    .child(
                        numeric(format!("{} px", self.row_h() as u32))
                            .flex()
                            .flex_none()
                            .justify_center()
                            .w(px(size::CONTROL_H))
                            .text_size(px(text::BODY)),
                    )
                    .child(
                        Button::new("arrange-rows-taller")
                            .icon(Icon::Plus)
                            .min_width(step_w)
                            .disabled(
                                self.row_h()
                                    >= arrange::ROW_HEIGHTS[arrange::ROW_HEIGHTS.len() - 1],
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.step_rows(true, window, cx)),
                            ),
                    ),
            )
            .child(
                // One tap per step: Off, Page, Continuous. The label names the mode, so the
                // state never depends on the colour; the width fits the longest label.
                Button::new("arrange-follow")
                    .label(if compact {
                        follow.short_label()
                    } else {
                        follow.label()
                    })
                    .selected(follow != FollowMode::Off)
                    .min_width(if compact {
                        FOLLOW_BUTTON_COMPACT_W
                    } else {
                        FOLLOW_BUTTON_W
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mode = this.follow.get().next();
                        this.follow.set(mode);
                        this.model.update(cx, |m, _| m.set_follow_mode(mode));
                        // Turning it on brings the playhead back at once.
                        this.last_playhead.set(None);
                        cx.notify();
                    })),
            )
            .child(
                group("Loop")
                    .child(
                        Button::new("loop-start")
                            .label(if compact { "Start" } else { "Loop start" })
                            .on_click(act(&self.model, |m, now| m.set_loop_start(now))),
                    )
                    .child(
                        Button::new("loop-end")
                            .label(if compact { "End" } else { "Loop end" })
                            .on_click(act(&self.model, |m, now| m.set_loop_end(now))),
                    )
                    .child(
                        Button::new("loop-clear")
                            .label(if compact { "Clear" } else { "Clear loop" })
                            .disabled(!has_loop)
                            .on_click(act(&self.model, |m, _| m.clear_loop())),
                    ),
            )
    }

    fn render_head(
        &self,
        index: usize,
        top: f32,
        track: &Track,
        model: &AppModel,
        geometry: &Geometry,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = track.id;
        let select_mode = self.select_mode;
        let picked = self.selection.contains(id);
        let highlighted = if select_mode {
            picked
        } else {
            model.selected_track == Some(id)
        };
        let clip = model.track_clip(track);
        let clipped = clip.any();
        let ballistics = model.track_meter(track).copied().unwrap_or_default();
        let levels = MeterLevels {
            level: MeterBallistics::normalized(ballistics.level_db),
            rms: MeterBallistics::normalized(ballistics.rms_db),
            hold: MeterBallistics::normalized(ballistics.hold_db),
            clip: clipped,
        };
        let compact = geometry.header_w < arrange::HEADER_W;
        // Wide enough for MUTE in Inter Caps with a little air at each side. Select mode adds
        // the checkbox; the state cells are not buttons there, so they take the compact width.
        let toggle_w = if compact || select_mode { 48.0 } else { 52.0 };

        // The colour chip: the track number on the track colour (text in black or white,
        // whichever reads better). In the normal mode it is a button that opens the Track
        // colour dialog; the hit area is a full 48 px square around the 40 px chip.
        let chip_base = || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(size::COLOR_CHIP))
                .rounded(px(radius::CONTROL))
                .bg(theme::from_rgb(track.color))
                .text_color(theme::readable_on(track.color))
        };
        let chip = chip_base().child(
            numeric(format!("{}", index + 1))
                .text_size(px(text::BODY))
                .line_height(px(text::caps_line(text::BODY, size::COLOR_CHIP)))
                .font_weight(weight::STRONG),
        );
        // As a button the chip carries a small chevron: it opens something.
        let chip_button = chip_base()
            .flex_col()
            .child(
                numeric(format!("{}", index + 1))
                    .text_size(px(text::BODY))
                    .line_height(px(text::caps_line(text::BODY, text::BODY + 1.0)))
                    .font_weight(weight::STRONG),
            )
            .child(icon(
                Icon::ChevronDown,
                CHIP_CHEVRON,
                theme::readable_on(track.color),
            ));

        // The name, with the clip flag above it while the latch is set. A narrow header
        // keeps more of the name at the body size.
        let name_px = if compact { text::BODY } else { text::LABEL };
        let name_block = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.0))
            .when(clipped, |block| {
                block.child(
                    div().flex().flex_row().child(
                        div()
                            .px(px(space::S1))
                            .rounded(px(2.0))
                            .bg(color::METER_CLIP)
                            .text_color(color::ON_METER_CLIP)
                            .h(px(CLIP_TAG_H))
                            .text_size(px(text::CAPTION))
                            .font_family(font_token::CAPS)
                            .font_weight(weight::STRONG)
                            .line_height(px(text::caps_line(text::CAPTION, CLIP_TAG_H)))
                            // With its origin: the head meter shows the output while
                            // playing, the input otherwise.
                            .child(clip.label().unwrap_or("CLIP")),
                    ),
                )
            })
            .child(
                // Cut with "…" where the name meets the toggles, measured at the real width.
                div()
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_size(px(name_px))
                    .line_height(px(name_px * text::LEADING_TIGHT))
                    .font_weight(weight::NAME)
                    .child(SharedString::from(track.name.clone())),
            );

        let main = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S2))
            .px(px(space::S2));
        let main = if select_mode {
            main.child(icon(
                if picked {
                    Icon::CheckboxOn
                } else {
                    Icon::CheckboxOff
                },
                size::ICON_LG,
                if picked {
                    color::ACCENT
                } else {
                    color::TEXT_MUTED
                },
            ))
            .child(chip)
            .child(name_block)
            // Read-only in select mode, with the look of the buttons they stand for.
            .child(head_state(toggle_w, track.armed, ARM_FILL).child("ARM"))
            .child(head_state(toggle_w, track.muted, MUTE_FILL).child("MUTE"))
            .child(head_state(toggle_w, track.soloed, SOLO_FILL).child("SOLO"))
        } else {
            main.child(
                div()
                    .id(("track-color", index))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(size::HIT_MIN))
                    .rounded(px(radius::CONTROL))
                    .cursor_pointer()
                    .active(|style| style.bg(color::SURFACE_PRESSED))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if this.swallow_click {
                            return;
                        }
                        this.model.update(cx, |m, cx| {
                            m.select_track(Some(id));
                            m.open_track_color_dialog(&[id], Instant::now());
                            cx.notify();
                        });
                    }))
                    .child(chip_button),
            )
            .child(
                // The name is its own target: tap to rename.
                div()
                    .id(("track-name", index))
                    .flex_1()
                    .min_w_0()
                    .h(px(size::HIT_MIN))
                    .flex()
                    .px(px(space::S1))
                    .rounded(px(radius::CONTROL))
                    .cursor_pointer()
                    .active(|style| style.bg(color::SURFACE_PRESSED))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.swallow_click {
                            return;
                        }
                        this.model.update(cx, |m, cx| {
                            m.select_track(Some(id));
                            m.open_dialog(Dialog::RenameTrack { id });
                            cx.notify();
                        });
                    }))
                    .child(name_block),
            )
            .child(
                head_toggle(("track-arm", index), toggle_w, track.armed, ARM_FILL)
                    .child("ARM")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.swallow_click {
                            this.model.update(cx, |m, cx| {
                                m.toggle_arm(id, Instant::now());
                                cx.notify();
                            });
                        }
                    })),
            )
            .child(
                head_toggle(("track-mute", index), toggle_w, track.muted, MUTE_FILL)
                    .child("MUTE")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.swallow_click {
                            this.model.update(cx, |m, cx| {
                                m.toggle_mute(id);
                                cx.notify();
                            });
                        }
                    })),
            )
            .child(
                head_toggle(("track-solo", index), toggle_w, track.soloed, SOLO_FILL)
                    .child("SOLO")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.swallow_click {
                            this.model.update(cx, |m, cx| {
                                m.toggle_solo(id);
                                cx.notify();
                            });
                        }
                    })),
            )
        };

        div()
            .id(("track-head", index))
            .absolute()
            .left_0()
            .top(px(top))
            .w(px(geometry.header_w))
            .h(px(geometry.row_h))
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(color::BORDER)
            .when(highlighted, |cell| cell.bg(color::ACCENT_TINT))
            .cursor_pointer()
            .when(select_mode, |cell| {
                cell.active(|style| style.bg(color::SURFACE_PRESSED))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.swallow_click {
                    return;
                }
                if this.select_mode {
                    this.selection.toggle(id);
                } else {
                    this.model.update(cx, |m, cx| {
                        m.select_track(Some(id));
                        cx.notify();
                    });
                }
                cx.notify();
            }))
            .child(main)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, _: &mut App| {
                        paint_head_meter(bounds, levels, window);
                    },
                )
                .flex_none()
                .w_full()
                .h(px(HEAD_METER_H)),
            )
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
                            .line_clamp(1)
                            .text_ellipsis()
                            .text_size(px(text::BODY))
                            .font_weight(weight::NAME)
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

    /// The marker panel: the way to move around without dragging.
    fn render_marker_panel(
        &self,
        mut markers: Vec<Marker>,
        playhead: Frames,
        sr: SampleRate,
        cx: &mut Context<Self>,
    ) -> Div {
        markers.sort_by_key(|m| m.position);
        let marker_count = markers.len();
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
        div()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(arrange::MARKER_PANEL_W))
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
                            .text_size(px(text::HEADING))
                            .font_weight(weight::NAME)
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
            .child(list)
    }

    /// Copy what the canvas draws out of the model, for the visible rows only.
    fn collect(&mut self, model: &AppModel, geometry: &Geometry, now: Instant) -> ArrangeData {
        let session = model.session.as_ref().expect("checked by the caller");
        let sr = session.sample_rate;
        let rows = geometry
            .visible_rows(self.scroll_y, session.tracks.len())
            .map(|index| {
                let track = &session.tracks[index];
                let clips = session
                    .takes
                    .iter()
                    .filter_map(|take| {
                        let file = take.files.iter().find(|f| f.track == track.id)?;
                        let recording = take.status == TakeStatus::Recording;
                        let frames = take_length(take, model);
                        let waveform = self.source.waveform(&ClipRequest {
                            take: take.id,
                            track: track.id,
                            audio_path: &file.path,
                            frames,
                            recording,
                        });
                        Some(ClipData {
                            take: take.id,
                            track: track.id,
                            start: take.timeline_start,
                            frames,
                            recording,
                            label: match take.name.trim() {
                                "" => format::take_title(take.number, "").into(),
                                // An en space, not two spaces: one clean gap after the number.
                                name => format!("{}\u{2002}{name}", take.number).into(),
                            },
                            waveform,
                            dropouts: take
                                .dropouts
                                .iter()
                                .map(|d| take.timeline_start + d.at)
                                .collect(),
                        })
                    })
                    .collect();
                LaneRow {
                    top: geometry.row_top(index, self.scroll_y),
                    color: theme::from_rgb(track.color),
                    highlighted: model.selected_track == Some(track.id),
                    clips,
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

        // Previews: what the finger holds, then what was sent and is not yet confirmed.
        let fresh = |since: Instant| now.duration_since(since) < arrange::CONFIRM_TIMEOUT;
        if self
            .pending_locate
            .is_some_and(|(frame, since)| model.status.position == frame || !fresh(since))
        {
            self.pending_locate = None;
        }
        if self
            .pending_loop
            .is_some_and(|(range, since)| model.status.loop_range == Some(range) || !fresh(since))
        {
            self.pending_loop = None;
        }
        let (engine_loop, loop_pending) = model.loop_display();
        let loop_range = self
            .loop_preview
            .or(self.pending_loop.map(|(range, _)| range))
            .or(engine_loop);
        ArrangeData {
            sr,
            start: start_frame(model),
            total: total_frames(model),
            header_w: geometry.header_w,
            row_h: geometry.row_h,
            rows,
            flags,
            has_takes: !session.takes.is_empty(),
            loop_range,
            loop_pending: loop_pending.filter(|_| loop_range.is_none()),
            loop_live: self.loop_preview.is_some(),
            playhead: self
                .scrub
                .or(self.pending_locate.map(|(frame, _)| frame))
                .unwrap_or(model.status.position),
            recording: model.is_recording(),
            running: model.is_playing() || model.is_recording(),
        }
    }
}

/// Fill and text colour of an active ARM / MUTE / SOLO button. The owner asked for these
/// three to show their state by the fill alone (see docs/ui-guidelines.md, P5): one
/// centred word that never changes, neutral outline when off, filled when on.
type ToggleFill = (Rgba, Rgba);
/// Armed: record red, white text.
const ARM_FILL: ToggleFill = (color::RECORD, color::ON_RECORD);
/// Muted: amber, dark text.
const MUTE_FILL: ToggleFill = (color::WARNING, color::ON_WARNING);
/// Soloed: the accent, dark text.
const SOLO_FILL: ToggleFill = (color::ACCENT, color::ON_ACCENT);

/// The look shared by the ARM / MUTE / SOLO buttons and their read-only twins: all the
/// same size, one centred label.
fn head_state(width: f32, on: bool, (fill, on_fill): ToggleFill) -> Div {
    let (bg, fg, border) = if on {
        (fill, on_fill, fill)
    } else {
        (color::SURFACE_RAISED, color::TEXT_MUTED, color::BORDER)
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(width))
        .h(px(size::HIT_MIN))
        .rounded(px(radius::CONTROL))
        .border_2()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(px(text::CAPTION))
        .line_height(px(text::caps_line(text::CAPTION, size::HIT_MIN - 4.0)))
        .font_family(font_token::CAPS)
        .font_weight(weight::STRONG)
}

/// A fixed-size ARM / MUTE / SOLO button in a header cell.
fn head_toggle(id: impl Into<ElementId>, width: f32, on: bool, fill: ToggleFill) -> Stateful<Div> {
    head_state(width, on, fill)
        .id(id)
        .cursor_pointer()
        .active(|style| style.bg(color::SURFACE_PRESSED))
}

/// Levels of one header meter as fractions of the scale.
#[derive(Clone, Copy)]
struct MeterLevels {
    level: f32,
    rms: f32,
    hold: f32,
    clip: bool,
}

/// The meter along the bottom of a header cell: dimmed peak bar, brighter RMS bar, hold
/// line, and a red block at the right end while the clip latch is set (the word CLIP is in
/// the cell's first line).
fn paint_head_meter(bounds: Bounds<Pixels>, levels: MeterLevels, window: &mut Window) {
    let (x0, y0) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let rect =
        |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), gsize(px(w), px(h)));
    window.paint_quad(fill(rect(x0, y0, w, h), color::SURFACE_SUNKEN));
    let mid = MeterBallistics::normalized(meter::MID_FROM_DB);
    let high = MeterBallistics::normalized(meter::HIGH_FROM_DB);
    let zones = [
        (0.0, mid, color::METER_LOW),
        (mid, high, color::METER_MID),
        (high, 1.0, color::METER_HIGH),
    ];
    for (from, to, c) in zones {
        let to_peak = to.min(levels.level);
        if to_peak > from {
            let dimmed = theme::mix(color::SURFACE_SUNKEN, c, meter::PEAK_DIM);
            window.paint_quad(fill(
                rect(x0 + from * w, y0, (to_peak - from) * w, h),
                dimmed,
            ));
        }
        let to_rms = to.min(levels.rms);
        if to_rms > from {
            window.paint_quad(fill(
                rect(x0 + from * w, y0 + 1.0, (to_rms - from) * w, h - 2.0),
                c,
            ));
        }
    }
    if levels.hold > 0.0 {
        let x = (x0 + levels.hold.min(1.0) * w - meter::HOLD_LINE).max(x0);
        window.paint_quad(fill(rect(x, y0, meter::HOLD_LINE, h), color::TEXT));
    }
    if levels.clip {
        window.paint_quad(fill(
            rect(x0 + w - space::S5, y0, space::S5, h),
            color::METER_CLIP,
        ));
    }
}

/// Room kept for "Playhead locked while recording" in the loop strip (caption size).
const REC_HINT_W: f32 = 230.0;
/// Room the REC tag takes left of the record head.
const REC_TAG_W: f32 = 44.0;

/// Paint ruler, loop strip, lanes and playhead. `bounds` is the whole arrange box; the
/// header column and the corner are covered by elements painted afterwards.
fn paint_arrange(
    bounds: Bounds<Pixels>,
    data: &ArrangeData,
    scale: TimeScale,
    cache: &RefCell<BarCache>,
    window: &mut Window,
    cx: &mut App,
) {
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let lane_w = (w - data.header_w).max(1.0);
    // Everything below is relative to the lane area's top-left corner (the ruler's).
    let (ox, oy) = (
        f32::from(bounds.origin.x) + data.header_w,
        f32::from(bounds.origin.y),
    );
    let rect = |x: f32, y: f32, rw: f32, rh: f32| {
        Bounds::new(
            point(px((ox + x).round()), px((oy + y).round())),
            gsize(px(rw.max(0.0)), px(rh.max(0.0))),
        )
    };
    let ui = font(font_token::UI);
    let ui_bold = font(font_token::UI).bold();
    let caps_bold = font(font_token::CAPS).bold();
    let numbers = font_token::numbers();
    let caption_line = text::CAPTION + 5.0;
    let (ruler_h, strip_h) = (arrange::RULER_H, arrange::LOOP_STRIP_H);
    let top_h = ruler_h + strip_h;
    let ticks = layout::ticks(&scale, lane_w, data.sr);
    let mut cache = cache.borrow_mut();
    cache.begin_frame();

    window.paint_layer(rect(0.0, 0.0, lane_w, h), |window| {
        // ---- lanes. Rows scrolled half out at the top spill upwards: the ruler and the
        // loop strip are painted over them afterwards (one layer, painter's order), so that
        // the playhead, painted last, is on top of everything.
        {
            for tick in &ticks {
                window.paint_quad(fill(
                    rect(tick.x, top_h, 1.0, h - top_h),
                    theme::alpha(color::TEXT, 0.06),
                ));
            }
            for row in &data.rows {
                let y = top_h + row.top;
                if row.highlighted {
                    window.paint_quad(fill(
                        rect(0.0, y, lane_w, data.row_h),
                        theme::alpha(color::ACCENT, 0.06),
                    ));
                }
                window.paint_quad(fill(
                    rect(0.0, y + data.row_h - 1.0, lane_w, 1.0),
                    color::BORDER,
                ));
                let (clip_y, clip_h) = (y + CLIP_INSET, data.row_h - 2.0 * CLIP_INSET - 1.0);
                for clip in &row.clips {
                    let (x1, x2) = (scale.x_of(clip.start), scale.x_of(clip.start + clip.frames));
                    if x2 < 0.0 || x1 > lane_w {
                        continue;
                    }
                    // Never thinner than a sliver, so a short take stays visible.
                    let clip_w = (x2 - x1).max(2.0);
                    let (background, border, wave) = if clip.recording {
                        (
                            theme::mix(color::SURFACE_SUNKEN, color::RECORD, 0.35),
                            color::RECORD_LIVE,
                            theme::mix(row.color, color::RECORD_LIVE, 0.6),
                        )
                    } else {
                        (
                            theme::mix(color::SURFACE_SUNKEN, row.color, 0.28),
                            theme::mix(color::SURFACE_SUNKEN, row.color, 0.55),
                            row.color,
                        )
                    };
                    // Only the visible part is painted (a three-hour clip is wide).
                    let (left, right) = (x1.max(-8.0), (x1 + clip_w).min(lane_w + 8.0));
                    window.paint_quad(quad(
                        rect(left, clip_y, right - left, clip_h),
                        Corners::all(px(6f32.min(clip_w / 2.0))),
                        background,
                        px(1.0),
                        border,
                        gpui::BorderStyle::default(),
                    ));
                    let (c0, c1) = (x1.max(0.0).floor(), (x1 + clip_w).min(lane_w).ceil());
                    let columns = (c1 - c0).max(0.0) as usize;
                    let half_h = ((clip_h - 6.0) / 2.0).floor().max(1.0);
                    let centre = clip_y + clip_h / 2.0;
                    if let (Some(waveform), true) = (&clip.waveform, columns > 0) {
                        let start = (scale.origin + c0 as f64 * scale.frames_per_px).round() as i64
                            - clip.start as i64;
                        let bars =
                            cache.bars(clip, waveform, start, scale.frames_per_px, columns, half_h);
                        for bar in bars {
                            window.paint_quad(fill(
                                rect(
                                    c0 + bar.column as f32,
                                    centre + bar.top,
                                    bar.columns as f32,
                                    bar.height,
                                ),
                                wave,
                            ));
                        }
                    }
                    for dropout in &clip.dropouts {
                        let x = scale.x_of(*dropout);
                        if (0.0..=lane_w).contains(&x) {
                            window.paint_quad(fill(
                                rect(x - 1.0, clip_y, 3.0, space::S2),
                                color::RECORD_LIVE,
                            ));
                        }
                    }
                    // The label stays readable while the clip's start is scrolled away.
                    let label_x = x1.max(0.0) + space::S1;
                    let available = x1 + clip_w - label_x - space::S2;
                    if available >= CLIP_LABEL_MIN_W && clip_h >= caption_line + space::S4 {
                        let label = fit_label(
                            window,
                            &clip.label,
                            &ui_bold,
                            text::CAPTION,
                            available.min(180.0),
                        );
                        let label_w = measure(window, &label, &ui_bold, text::CAPTION);
                        window.paint_quad(quad(
                            rect(
                                label_x,
                                clip_y + 2.0,
                                label_w + 2.0 * space::S1,
                                caption_line,
                            ),
                            Corners::all(px(space::S1)),
                            theme::alpha(color::SURFACE_SUNKEN, 0.8),
                            px(0.0),
                            color::TRANSPARENT,
                            gpui::BorderStyle::default(),
                        ));
                        paint_text(
                            window,
                            cx,
                            &label,
                            &ui_bold,
                            text::CAPTION,
                            color::TEXT,
                            ox + label_x + space::S1,
                            oy + clip_y + 2.0,
                            caption_line,
                            Align::Left,
                        );
                    }
                }
            }
            if !data.has_takes && h - top_h > text::BODY * 3.0 {
                paint_text(
                    window,
                    cx,
                    &SharedString::from("No takes yet. Press RECORD to start the first take."),
                    &ui,
                    text::BODY,
                    color::TEXT_MUTED,
                    ox + lane_w / 2.0,
                    oy + top_h + (h - top_h) / 2.0 - text::BODY,
                    text::BODY * 1.4,
                    Align::Center,
                );
            }
        }

        // ---- ruler
        window.paint_quad(fill(rect(0.0, 0.0, lane_w, ruler_h), color::SURFACE));
        let label_color = if data.recording {
            color::TEXT_DISABLED
        } else {
            color::TEXT_MUTED
        };
        for tick in &ticks {
            window.paint_quad(fill(rect(tick.x, 0.0, 1.0, space::S3), label_color));
            paint_text(
                window,
                cx,
                &SharedString::from(tick.label.clone()),
                &numbers,
                text::CAPTION,
                label_color,
                ox + tick.x + space::S2,
                oy + space::S1,
                caption_line,
                Align::Left,
            );
        }
        // ---- loop strip
        window.paint_quad(fill(
            rect(0.0, ruler_h, lane_w, strip_h),
            theme::mix(color::SURFACE, color::SURFACE_SUNKEN, 0.5),
        ));
        window.paint_quad(fill(rect(0.0, ruler_h, lane_w, 1.0), color::BORDER));
        window.paint_quad(fill(rect(0.0, top_h - 1.0, lane_w, 1.0), color::BORDER));
        let strip_text_y = ruler_h + (strip_h - caption_line) / 2.0;
        match (data.loop_range, data.loop_pending) {
            (Some((start, end)), _) => {
                let (xa, xb) = (scale.x_of(start), scale.x_of(end));
                if xb >= 0.0 && xa <= lane_w {
                    let (left, right) = (xa.max(-8.0), xb.min(lane_w + 8.0));
                    // Through the lanes: a tint with an edge line at each end.
                    window.paint_quad(fill(
                        rect(left, top_h, right - left, h - top_h),
                        theme::alpha(color::ACCENT, 0.10),
                    ));
                    for x in [xa, xb - 1.0] {
                        window.paint_quad(fill(
                            rect(x, top_h, 1.0, h - top_h),
                            theme::alpha(color::ACCENT, 0.6),
                        ));
                    }
                    // In the strip: the band and a handle at each end.
                    let band_y = ruler_h + space::S2;
                    let band_h = strip_h - 2.0 * space::S2;
                    window.paint_quad(quad(
                        rect(left, band_y, right - left, band_h),
                        Corners::all(px(space::S1)),
                        theme::alpha(color::ACCENT, if data.loop_live { 0.45 } else { 0.28 }),
                        px(1.0),
                        color::ACCENT,
                        gpui::BorderStyle::default(),
                    ));
                    let handle_w = space::S3;
                    for (x, grip_x) in [(xa, xa), (xb, xb - handle_w)] {
                        if (-handle_w..=lane_w + handle_w).contains(&x) {
                            window.paint_quad(quad(
                                rect(grip_x, ruler_h + space::S1, handle_w, strip_h - space::S2),
                                Corners::all(px(space::S1)),
                                color::ACCENT,
                                px(0.0),
                                color::TRANSPARENT,
                                gpui::BorderStyle::default(),
                            ));
                            window.paint_quad(fill(
                                rect(
                                    grip_x + handle_w / 2.0 - 1.0,
                                    ruler_h + space::S4,
                                    2.0,
                                    strip_h - 2.0 * space::S4,
                                ),
                                color::ON_ACCENT,
                            ));
                        }
                    }
                    let text_x = xa.max(0.0) + handle_w + space::S2;
                    let word = SharedString::from(format!(
                        "LOOP\u{2002}{} – {}",
                        format::clock_short(start, data.sr),
                        format::clock_short(end, data.sr)
                    ));
                    let short = SharedString::from("LOOP");
                    let room = xb.min(lane_w) - handle_w - space::S2 - text_x;
                    let label = [word, short]
                        .into_iter()
                        .find(|l| measure(window, l, &caps_bold, text::CAPTION) <= room);
                    if let Some(label) = label {
                        paint_text(
                            window,
                            cx,
                            &label,
                            &caps_bold,
                            text::CAPTION,
                            color::TEXT,
                            ox + text_x,
                            oy + strip_text_y,
                            caption_line,
                            Align::Left,
                        );
                    }
                }
            }
            (None, Some(start)) => {
                let xa = scale.x_of(start);
                if (0.0..=lane_w).contains(&xa) {
                    window.paint_quad(fill(
                        rect(xa, ruler_h, size::FOCUS_RING, h - ruler_h),
                        color::ACCENT,
                    ));
                    paint_text(
                        window,
                        cx,
                        &SharedString::from("LOOP START"),
                        &caps_bold,
                        text::CAPTION,
                        color::ACCENT,
                        ox + xa + space::S2,
                        oy + strip_text_y,
                        caption_line,
                        Align::Left,
                    );
                }
            }
            (None, None) if data.recording => {
                // Locate is ignored while recording: say so where the finger would go, but
                // keep clear of the record head and its REC tag, which travel through
                // this strip (text is painted above every quad, so nothing can mask it).
                let head = scale.x_of(data.playhead);
                let right_of_head = head + space::S3;
                let hint_x = if right_of_head + REC_HINT_W <= lane_w {
                    Some(right_of_head.max(space::S3))
                } else if head - REC_TAG_W >= space::S3 + REC_HINT_W {
                    Some(space::S3)
                } else {
                    None
                };
                if let Some(hint_x) = hint_x {
                    paint_text(
                        window,
                        cx,
                        &SharedString::from("Playhead locked while recording"),
                        &ui,
                        text::CAPTION,
                        color::TEXT_MUTED,
                        ox + hint_x,
                        oy + strip_text_y,
                        caption_line,
                        Align::Left,
                    );
                }
            }
            (None, None) => {
                // The strip's name, then what to do with it (not padded with spaces).
                let name_w = paint_text(
                    window,
                    cx,
                    &SharedString::from("LOOP"),
                    &caps_bold,
                    text::CAPTION,
                    color::TEXT_MUTED,
                    ox + space::S3,
                    oy + strip_text_y,
                    caption_line,
                    Align::Left,
                );
                paint_text(
                    window,
                    cx,
                    &SharedString::from("Drag here to set a loop range"),
                    &ui,
                    text::CAPTION,
                    color::TEXT_MUTED,
                    ox + space::S3 + name_w + space::S3,
                    oy + strip_text_y,
                    caption_line,
                    Align::Left,
                );
            }
        }

        // ---- marker flags: a name tag in the ruler, a line through strip and lanes
        let tag_h = caption_line + space::S1;
        let tag_y = ruler_h - tag_h - space::S1;
        let visible: Vec<(&Flag, f32, SharedString, f32)> = data
            .flags
            .iter()
            .filter_map(|flag| {
                let x = scale.x_of(flag.position);
                if !(-1.0..=lane_w + 1.0).contains(&x) {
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
        for (flag, x, _, _) in &visible {
            let c = flag_color(flag.kind);
            window.paint_quad(fill(rect(*x, tag_y, size::FOCUS_RING, ruler_h - tag_y), c));
            window.paint_quad(fill(
                rect(*x, ruler_h, 1.0, h - ruler_h),
                theme::alpha(c, 0.4),
            ));
        }
        for ((flag, x, label, label_w), show_label) in visible.iter().zip(placed) {
            if !show_label {
                continue;
            }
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
                flag_color(flag.kind),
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

        // ---- playhead: a line through everything with a handle in the ruler. While
        // recording it is the record head: red and labelled.
        let x = scale.x_of(data.playhead);
        if (-space::S3..=lane_w + space::S3).contains(&x) {
            let c = if data.recording {
                color::RECORD_LIVE
            } else {
                color::ACCENT
            };
            window.paint_quad(fill(rect(x - 1.0, 0.0, size::FOCUS_RING, h), c));
            let (head_w, head_h) = (space::S4, space::S5 - 2.0);
            window.paint_quad(quad(
                rect(x - head_w / 2.0, 0.0, head_w, head_h),
                Corners {
                    top_left: px(2.0),
                    top_right: px(2.0),
                    bottom_left: px(head_w / 2.0),
                    bottom_right: px(head_w / 2.0),
                },
                c,
                px(1.0),
                color::SURFACE_SUNKEN,
                gpui::BorderStyle::default(),
            ));
            if data.recording {
                paint_text(
                    window,
                    cx,
                    &SharedString::from("REC"),
                    &caps_bold,
                    text::CAPTION,
                    color::RECORD_LIVE,
                    ox + x - space::S2,
                    oy + ruler_h + (strip_h - caption_line) / 2.0,
                    caption_line,
                    Align::Right,
                );
            }
        }
    });
}

impl Render for ArrangeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The header meters move: repaint at display rate while this view is on screen.
        window.request_animation_frame();

        let model_entity = self.model.clone();
        let model = model_entity.read(cx);
        let Some(session) = model.session.as_ref() else {
            self.session_id = None;
            return page_root().child(no_session_state(&self.model));
        };
        if self.session_id != Some(session.id) {
            self.session_id = Some(session.id);
            self.source.set_session_dir(model.session_dir.as_deref());
            self.scale.set(None);
            self.fit.set(true);
            self.follow.set(model.prefs.follow);
            self.scroll_y = 0.0;
        }
        self.row_h
            .set(arrange::ROW_HEIGHTS[model.prefs.row_step.min(arrange::ROW_HEIGHTS.len() - 1)]);
        let count = session.tracks.len();
        self.selection.retain_existing(&session.tracks);

        let viewport_w = f32::from(window.viewport_size().width);
        let compact = viewport_w < size::COMPACT_BELOW_W;
        let geometry = self.geometry(Self::header_w(window));
        self.scroll_y = geometry.clamp_scroll(self.scroll_y, count);
        let markers_open = self
            .markers_open
            .unwrap_or(viewport_w >= arrange::MARKER_PANEL_FROM_W);

        let data = self.collect(model, &geometry, Instant::now());
        let sr = data.sr;
        let track_bar = self.render_track_bar(model, compact, markers_open, cx);
        let tool_bar = model
            .prefs
            .view_panel_open
            .then(|| self.render_tool_bar(&data, &geometry, compact, cx));

        // Header cells: only the visible rows exist as elements.
        let heads: Vec<Stateful<Div>> = geometry
            .visible_rows(self.scroll_y, count)
            .filter_map(|index| {
                let track = session.tracks.get(index)?;
                let top = geometry.row_top(index, self.scroll_y);
                Some(self.render_head(index, top, track, model, &geometry, cx))
            })
            .collect();
        let first = geometry.first_row(self.scroll_y);
        let per_page = geometry.rows_per_page();
        let corner = div()
            .absolute()
            .left_0()
            .top_0()
            .w(px(geometry.header_w))
            .h(px(geometry.top_h()))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S2))
            .px(px(space::S2))
            .bg(color::SURFACE)
            .border_b_1()
            .border_r_1()
            .border_color(color::BORDER)
            .child(
                Button::new("tracks-page-up")
                    .icon(Icon::ChevronUp)
                    .min_width(size::CONTROL_H)
                    .disabled(self.scroll_y <= 0.5)
                    .on_click(cx.listener(|this, _, window, cx| this.page(false, window, cx))),
            )
            .child(
                Button::new("tracks-page-down")
                    .icon(Icon::ChevronDown)
                    .min_width(size::CONTROL_H)
                    .disabled(self.scroll_y >= geometry.max_scroll(count) - 0.5)
                    .on_click(cx.listener(|this, _, window, cx| this.page(true, window, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(field_label("Tracks"))
                    .child(
                        numeric(range_label(first, per_page, count))
                            .whitespace_nowrap()
                            .text_size(px(text::CAPTION))
                            .text_color(color::TEXT_MUTED),
                    ),
            );
        let head_column = div()
            .absolute()
            .left_0()
            .top(px(geometry.top_h()))
            .bottom_0()
            .w(px(geometry.header_w))
            .overflow_hidden()
            .bg(color::SURFACE)
            .border_r_1()
            .border_color(color::BORDER)
            .children(heads);

        let (scale_cell, fit, follow, bounds_cell, last_playhead, bars) = (
            self.scale.clone(),
            self.fit.clone(),
            self.follow.clone(),
            self.bounds.clone(),
            self.last_playhead.clone(),
            self.bars.clone(),
        );
        let hands_on = self.drag.is_pressed();
        let paint_data = data.clone();
        let arrange_box = div()
            .id("arrange")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .rounded(px(radius::CARD))
            .bg(color::SURFACE_SUNKEN)
            .border_1()
            .border_color(color::BORDER)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_press))
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_release_outside))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _window: &mut Window, _cx: &mut App| {
                        bounds_cell.set(Some(bounds));
                        let width = (f32::from(bounds.size.width) - paint_data.header_w).max(1.0);
                        let (span, playhead) = (paint_data.span(), paint_data.playhead);
                        let fitted = fit.get() || scale_cell.get().is_none();
                        let mut scale = match scale_cell.get() {
                            Some(scale) if !fitted => scale,
                            _ => TimeScale::fit(span, width, sr),
                        };
                        if !hands_on && !fitted && last_playhead.get() != Some(playhead) {
                            if paint_data.running {
                                // Follow: turn the page at the edge, or hold the playhead
                                // and move the waveforms, as the Follow button says.
                                if let Some(followed) = follow.get().apply(&scale, playhead, width)
                                {
                                    scale = followed;
                                }
                            } else {
                                // A located playhead is brought into view.
                                scale = scale.revealing(playhead, width);
                            }
                        }
                        last_playhead.set(Some(playhead));
                        // While recording the material ends at the record head: let the
                        // view run ahead of it, or a page flip could not show empty tape.
                        let reach = if paint_data.recording && !fitted {
                            Span {
                                end: span.end + (scale.frames_per_px * width as f64) as Frames,
                                ..span
                            }
                        } else {
                            span
                        };
                        let scale = scale.clamped(reach, width, sr);
                        scale_cell.set(Some(scale));
                        (scale, paint_data)
                    },
                    move |bounds: Bounds<Pixels>,
                          (scale, data): (TimeScale, ArrangeData),
                          window: &mut Window,
                          cx: &mut App| {
                        paint_arrange(bounds, &data, scale, &bars, window, cx);
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(head_column)
            .child(corner);

        let panel_markers = session.markers.clone();
        let panel =
            markers_open.then(|| self.render_marker_panel(panel_markers, data.playhead, sr, cx));

        page_root().child(track_bar).children(tool_bar).child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .gap(px(space::S3))
                .child(arrange_box)
                .children(panel),
        )
    }
}
