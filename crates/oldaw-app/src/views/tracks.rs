//! View 2, TRACKS: a virtualised list of 64 px rows.
//!
//! Each row: number, colour chip, name (tap = rename), input, a small horizontal meter and
//! the ARM / MUTE / SOLO toggles. [Select] switches the rows to multi-select mode, where a
//! tap anywhere on a row toggles it, so arming a group never needs a modifier key. The list
//! scrolls by dragging (after the drag threshold) and by the page buttons beside it.

use gpui::{
    App, Bounds, Context, Div, ElementId, Entity, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, Rgba, SharedString, Stateful,
    Subscription, UniformListScrollHandle, Window, canvas, div, fill, font, point, prelude::*, px,
    size as gsize, uniform_list,
};
use oldaw_core::meter::MeterBallistics;
use oldaw_core::{Track, TrackId};

use crate::assets::Icon;
use crate::components::{Button, ButtonSize, arm_badge, icon, numeric, view_header};
use crate::gesture::{DragTracker, Release};
use crate::model::{AppModel, Dialog};
use crate::theme::{self, color, font as font_token, meter, radius, size, space, text};
use crate::views::meters::{Align, paint_text};
use crate::views::{act, no_session_state, page_root};

/// The tracks picked in multi-select mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    ids: Vec<TrackId>,
}

impl Selection {
    pub fn contains(&self, id: TrackId) -> bool {
        self.ids.contains(&id)
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Tap on a row: in if it was out, out if it was in.
    pub fn toggle(&mut self, id: TrackId) {
        match self.ids.iter().position(|x| *x == id) {
            Some(index) => {
                self.ids.remove(index);
            }
            None => self.ids.push(id),
        }
    }

    pub fn clear(&mut self) {
        self.ids.clear();
    }

    /// [Select all] / [Select none]: everything unless everything is already selected.
    pub fn toggle_all(&mut self, tracks: &[Track]) {
        if self.len() == tracks.len() {
            self.ids.clear();
        } else {
            self.ids = tracks.iter().map(|t| t.id).collect();
        }
    }

    /// Forget tracks that no longer exist.
    pub fn retain_existing(&mut self, tracks: &[Track]) {
        self.ids.retain(|id| tracks.iter().any(|t| t.id == *id));
    }

    /// The selection in session order (not tap order), for commands.
    pub fn in_session_order(&self, tracks: &[Track]) -> Vec<TrackId> {
        tracks
            .iter()
            .map(|t| t.id)
            .filter(|id| self.contains(*id))
            .collect()
    }
}

/// First row index after turning a page: whole pages, never past the last full page.
pub fn page_target(top: usize, rows_visible: usize, count: usize, forward: bool) -> usize {
    let page = rows_visible.max(1);
    let last_top = count.saturating_sub(page);
    if forward {
        (top + page).min(last_top)
    } else {
        top.saturating_sub(page)
    }
}

/// "1-9 of 48" for the page indicator.
pub fn range_label(top: usize, rows_visible: usize, count: usize) -> String {
    if count == 0 {
        return "0 of 0".to_string();
    }
    let first = top.min(count - 1) + 1;
    let last = (top + rows_visible.max(1)).min(count);
    format!("{first}-{last} of {count}")
}

pub struct TracksView {
    model: Entity<AppModel>,
    scroll: UniformListScrollHandle,
    select_mode: bool,
    selection: Selection,
    drag: DragTracker,
    /// Scroll offset when the press began.
    drag_origin: f32,
    /// A drag just ended: the click that the release produces must not act on a row.
    swallow_click: bool,
    _observe: Subscription,
}

impl TracksView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        TracksView {
            model,
            scroll: UniformListScrollHandle::new(),
            select_mode: false,
            selection: Selection::default(),
            drag: DragTracker::default(),
            drag_origin: 0.0,
            swallow_click: false,
            _observe,
        }
    }

    /// `(first visible row, rows that fit)` from the list as laid out last.
    fn viewport(&self) -> (usize, usize) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let height = f32::from(handle.bounds().size.height);
        let top = (-f32::from(handle.offset().y) / size::ROW_H)
            .round()
            .max(0.0) as usize;
        (top, ((height / size::ROW_H).floor() as usize).max(1))
    }

    fn set_scroll(&self, offset_y: f32) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let max = f32::from(handle.max_offset().height).max(0.0);
        handle.set_offset(point(px(0.0), px(offset_y.clamp(-max, 0.0))));
    }

    fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.model.read(cx).tracks().len();
        let (top, visible) = self.viewport();
        let target = page_target(top, visible, count, forward);
        let handle = self.scroll.0.borrow().base_handle.clone();
        // Not clamped to the laid-out maximum: whole rows are always a valid offset.
        handle.set_offset(point(px(0.0), px(-(target as f32) * size::ROW_H)));
        cx.notify();
    }

    fn on_press(&mut self, event: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.swallow_click = false;
        self.drag
            .press(f32::from(event.position.x), f32::from(event.position.y));
        self.drag_origin = f32::from(self.scroll.0.borrow().base_handle.offset().y);
    }

    fn on_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag.release();
            return;
        }
        if let Some((_, dy)) = self
            .drag
            .moved(f32::from(event.position.x), f32::from(event.position.y))
        {
            self.swallow_click = true;
            self.set_scroll(self.drag_origin + dy);
            cx.notify();
        }
    }

    fn on_release(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.release() == Release::Drag {
            cx.notify();
        }
    }

    fn render_header(&self, model: &AppModel, cx: &Context<Self>) -> Div {
        let tracks = model.tracks();
        let armed = tracks.iter().filter(|t| t.armed).count();
        if self.select_mode {
            let all = self.selection.len() == tracks.len() && !tracks.is_empty();
            view_header("Tracks", format!("{} selected", self.selection.len()))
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
                    Button::new("tracks-select-done")
                        .label("Done")
                        .icon(Icon::Check)
                        .selected(true)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.select_mode = false;
                            this.selection.clear();
                            cx.notify();
                        })),
                )
        } else {
            view_header("Tracks", format!("{} tracks · {armed} armed", tracks.len()))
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
                    Button::new("tracks-clear-solos")
                        .label("Clear solos")
                        .disabled(!tracks.iter().any(|t| t.soloed))
                        .on_click(act(&self.model, |m, _| m.clear_solos())),
                )
                .child(
                    Button::new("tracks-select")
                        .label("Select")
                        .icon(Icon::CheckboxOff)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.select_mode = true;
                            this.selection.clear();
                            cx.notify();
                        })),
                )
        }
    }

    fn arm_selection(&mut self, armed: bool, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let ids = self.selection.in_session_order(model.tracks());
        self.model.update(cx, |m, cx| {
            m.arm_tracks(&ids, armed, std::time::Instant::now());
            cx.notify();
        });
    }

    fn render_row(
        &self,
        index: usize,
        track: &Track,
        model: &AppModel,
        compact: bool,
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
        let input: SharedString = match track.input {
            Some(channel) => format!("Input {}", channel + 1).into(),
            None => "No input".into(),
        };
        let ballistics = model.track_meter(track).copied().unwrap_or_default();
        let levels = MeterLevels {
            level: MeterBallistics::normalized(ballistics.level_db),
            rms: MeterBallistics::normalized(ballistics.rms_db),
            hold: MeterBallistics::normalized(ballistics.hold_db),
            clip: model.track_clipped(track),
        };
        let meter_w = if compact {
            size::ROW_METER_COMPACT_W
        } else {
            size::ROW_METER_W
        };

        let row = div()
            .id(("track-row", index))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .w_full()
            .h(px(size::ROW_H))
            .px(px(space::S3))
            .border_b_1()
            .border_color(color::BORDER)
            .when(highlighted, |row| row.bg(color::ACCENT_TINT))
            .cursor_pointer()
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
            .when(select_mode, |row| {
                row.active(|style| style.bg(color::SURFACE_PRESSED))
                    .child(icon(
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
            })
            .child(
                numeric(format!("{:>3}", index + 1))
                    .flex_none()
                    .w(px(size::ROW_NUMBER_W))
                    .text_size(px(text::LABEL))
                    .text_color(color::TEXT_MUTED),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(space::S3))
                    .h(px(size::HIT_MIN - space::S2))
                    .rounded(px(space::S1))
                    .bg(theme::from_rgb(track.color)),
            );

        let name = SharedString::from(track.name.clone());
        let row = if select_mode {
            row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(text::LABEL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
        } else {
            // The name is its own target: tap to rename.
            row.child(
                div()
                    .id(("track-name", index))
                    .flex_1()
                    .min_w_0()
                    .h(px(size::HIT_MIN))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S2))
                    .px(px(space::S2))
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(text::LABEL))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(icon(Icon::Edit, size::ICON_SM, color::TEXT_MUTED)),
            )
        };

        let row = row
            .child(
                div()
                    .flex_none()
                    .w(px(size::ROW_INPUT_W))
                    .whitespace_nowrap()
                    .text_size(px(text::BODY))
                    .text_color(color::TEXT_MUTED)
                    .child(input),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds: Bounds<Pixels>, _, window: &mut Window, cx: &mut App| {
                        paint_row_meter(bounds, levels, window, cx);
                    },
                )
                .flex_none()
                .w(px(meter_w))
                .h(px(size::HIT_MIN - space::S3)),
            );

        if select_mode {
            // Read-only state in select mode: the whole row is the one target.
            return row
                .child(arm_badge(track.armed, false))
                .child(state_word("MUTED", track.muted))
                .child(state_word("SOLOED", track.soloed));
        }
        row.child(
            row_toggle(("track-arm", index), size::ARM_TOGGLE_W, track.armed, None)
                .gap(px(space::S2))
                .child(arm_badge(track.armed, true))
                .child("ARM")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.swallow_click {
                        this.model.update(cx, |m, cx| {
                            m.toggle_arm(id, std::time::Instant::now());
                            cx.notify();
                        });
                    }
                })),
        )
        .child(
            row_toggle(
                ("track-mute", index),
                size::ROW_TOGGLE_W,
                track.muted,
                Some((color::WARNING, color::ON_WARNING)),
            )
            .child(if track.muted { "MUTED" } else { "MUTE" })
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
            row_toggle(
                ("track-solo", index),
                size::ROW_TOGGLE_W,
                track.soloed,
                Some((color::ACCENT, color::ON_ACCENT)),
            )
            .child(if track.soloed { "SOLOED" } else { "SOLO" })
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.swallow_click {
                    this.model.update(cx, |m, cx| {
                        m.toggle_solo(id);
                        cx.notify();
                    });
                }
            })),
        )
    }
}

/// A fixed-size toggle inside a track row. On = filled (or, for ARM, the filled badge) with
/// a light ring, and the word changes too.
fn row_toggle(
    id: impl Into<ElementId>,
    width: f32,
    on: bool,
    fill_on: Option<(Rgba, Rgba)>,
) -> Stateful<Div> {
    let (bg, fg, border) = match (on, fill_on) {
        (true, Some((bg, fg))) => (bg, fg, color::TEXT),
        (true, None) => (color::SURFACE_RAISED, color::TEXT, color::RECORD_LIVE),
        (false, _) => (color::SURFACE_RAISED, color::TEXT_MUTED, color::BORDER),
    };
    div()
        .id(id)
        .flex()
        .flex_none()
        .flex_row()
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
        .font_weight(FontWeight::BOLD)
        .cursor_pointer()
        .active(|style| style.bg(color::SURFACE_PRESSED))
}

/// A state shown as a word (read-only rows of select mode); empty space when off, so the
/// columns stay aligned.
fn state_word(word: &'static str, on: bool) -> Div {
    div()
        .flex_none()
        .w(px(size::ROW_TOGGLE_W))
        .text_size(px(text::CAPTION))
        .font_weight(FontWeight::BOLD)
        .text_color(color::TEXT_MUTED)
        .when(on, |d| d.child(word))
}

/// Levels of one row meter as fractions of the scale.
#[derive(Clone, Copy)]
struct MeterLevels {
    level: f32,
    rms: f32,
    hold: f32,
    clip: bool,
}

/// The small horizontal meter of a row: dimmed peak bar, brighter RMS bar, hold line, and a
/// red "CLIP" block at the right end while the clip latch is set.
fn paint_row_meter(bounds: Bounds<Pixels>, levels: MeterLevels, window: &mut Window, cx: &mut App) {
    let (x0, w) = (f32::from(bounds.origin.x), f32::from(bounds.size.width));
    let cy = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
    let (bar_h, top) = (size::ROW_METER_H, cy - size::ROW_METER_H / 2.0);
    let rect =
        |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), gsize(px(w), px(h)));
    window.paint_quad(fill(rect(x0, top, w, bar_h), color::SURFACE_SUNKEN));
    let mid = MeterBallistics::normalized(meter::MID_FROM_DB);
    let high = MeterBallistics::normalized(meter::HIGH_FROM_DB);
    let zones = [
        (0.0, mid, color::METER_LOW),
        (mid, high, color::METER_MID),
        (high, 1.0, color::METER_HIGH),
    ];
    let zone_of = |n: f32| {
        zones
            .iter()
            .find(|z| n <= z.1)
            .map(|z| z.2)
            .unwrap_or(color::METER_HIGH)
    };
    for (from, to, c) in zones {
        let to_peak = to.min(levels.level);
        if to_peak > from {
            let dimmed = theme::mix(color::SURFACE_SUNKEN, c, meter::PEAK_DIM);
            window.paint_quad(fill(
                rect(x0 + from * w, top, (to_peak - from) * w, bar_h),
                dimmed,
            ));
        }
        let to_rms = to.min(levels.rms);
        if to_rms > from {
            let inset = bar_h / 4.0;
            window.paint_quad(fill(
                rect(
                    x0 + from * w,
                    top + inset,
                    (to_rms - from) * w,
                    bar_h - 2.0 * inset,
                ),
                c,
            ));
        }
    }
    if levels.hold > 0.0 {
        let x = (x0 + levels.hold.min(1.0) * w - meter::HOLD_LINE).max(x0);
        window.paint_quad(fill(
            rect(x, top, meter::HOLD_LINE, bar_h),
            zone_of(levels.hold),
        ));
    }
    if levels.clip {
        let block_w = meter::CLIP_TEXT_MIN_W.min(w);
        let block_h = meter::CLIP_BLOCK_H;
        let block_x = x0 + w - block_w;
        window.paint_quad(fill(
            rect(block_x, cy - block_h / 2.0, block_w, block_h),
            color::METER_CLIP,
        ));
        paint_text(
            window,
            cx,
            &SharedString::from("CLIP"),
            &font(font_token::UI).bold(),
            text::CAPTION,
            color::ON_METER_CLIP,
            block_x + block_w / 2.0,
            cy - block_h / 2.0,
            block_h,
            Align::Center,
        );
    }
}

impl Render for TracksView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The row meters move: repaint at display rate while this view is on screen.
        window.request_animation_frame();

        let model_entity = self.model.clone();
        let model = model_entity.read(cx);
        if model.session.is_none() {
            return page_root().child(no_session_state(&self.model));
        }
        let count = model.tracks().len();
        self.selection.retain_existing(model.tracks());
        let compact = f32::from(window.viewport_size().width) < size::COMPACT_BELOW_W;
        let (top, visible) = self.viewport();

        // Only the visible range is built: `uniform_list` asks for rows by index.
        let list = uniform_list(
            "track-rows",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let model_entity = this.model.clone();
                let model = model_entity.read(cx);
                range
                    .filter_map(|index| {
                        let track = model.tracks().get(index)?;
                        Some(this.render_row(index, track, model, compact, cx))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .size_full();

        let list_box = div()
            .id("track-list")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .rounded(px(radius::CARD))
            .bg(color::SURFACE)
            .border_1()
            .border_color(color::BORDER)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_press))
            .on_mouse_move(cx.listener(Self::on_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_release))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_release))
            .child(list);

        let pager = div()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .gap(px(space::S3))
            .w(px(size::PAGE_COLUMN_W))
            .child(
                Button::new("tracks-page-up")
                    .label("Page up")
                    .icon(Icon::ChevronUp)
                    .size(ButtonSize::TransportWide)
                    .disabled(top == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.page(false, cx))),
            )
            .child(
                Button::new("tracks-page-down")
                    .label("Page down")
                    .icon(Icon::ChevronDown)
                    .size(ButtonSize::TransportWide)
                    .disabled(top + visible >= count)
                    .on_click(cx.listener(|this, _, _, cx| this.page(true, cx))),
            )
            .child(
                numeric(range_label(top, visible, count))
                    .text_size(px(text::CAPTION))
                    .text_color(color::TEXT_MUTED),
            );

        page_root().child(self.render_header(model, cx)).child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .gap(px(space::S3))
                .child(list_box)
                .child(pager),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oldaw_core::{SampleFormat, SampleRate, Session};

    fn tracks(count: u16) -> Vec<Track> {
        let mut session = Session::new(
            "Test".to_string(),
            SampleRate::SR_48000,
            SampleFormat::Pcm24,
        );
        let event = session.tracks_added_event(count, 0, "Ch");
        session.apply(&event).unwrap();
        session.tracks
    }

    #[test]
    fn selection_toggles_and_keeps_session_order() {
        let tracks = tracks(6);
        let mut selection = Selection::default();
        selection.toggle(tracks[4].id);
        selection.toggle(tracks[1].id);
        selection.toggle(tracks[3].id);
        assert_eq!(selection.len(), 3);
        assert!(selection.contains(tracks[1].id) && !selection.contains(tracks[0].id));
        assert_eq!(
            selection.in_session_order(&tracks),
            vec![tracks[1].id, tracks[3].id, tracks[4].id]
        );
        selection.toggle(tracks[3].id);
        assert_eq!(
            selection.in_session_order(&tracks),
            vec![tracks[1].id, tracks[4].id]
        );
    }

    #[test]
    fn select_all_then_none_and_removed_tracks_are_forgotten() {
        let tracks = tracks(4);
        let mut selection = Selection::default();
        selection.toggle(tracks[2].id);
        selection.toggle_all(&tracks);
        assert_eq!(selection.len(), 4);
        selection.toggle_all(&tracks);
        assert_eq!(selection.len(), 0);
        selection.toggle_all(&tracks);
        selection.retain_existing(&tracks[..2]);
        assert_eq!(
            selection.in_session_order(&tracks),
            vec![tracks[0].id, tracks[1].id]
        );
        selection.clear();
        assert_eq!(selection.len(), 0);
    }

    #[test]
    fn paging_moves_whole_pages_and_stops_at_the_ends() {
        assert_eq!(page_target(0, 9, 48, true), 9);
        assert_eq!(page_target(36, 9, 48, true), 39, "last page is full");
        assert_eq!(page_target(39, 9, 48, true), 39);
        assert_eq!(page_target(39, 9, 48, false), 30);
        assert_eq!(page_target(4, 9, 48, false), 0);
        assert_eq!(page_target(0, 9, 5, true), 0, "everything fits");
        assert_eq!(page_target(0, 0, 5, true), 1, "a page is at least one row");
    }

    #[test]
    fn range_label_counts_from_one() {
        assert_eq!(range_label(0, 9, 48), "1-9 of 48");
        assert_eq!(range_label(39, 9, 48), "40-48 of 48");
        assert_eq!(range_label(0, 9, 5), "1-5 of 5");
        assert_eq!(range_label(0, 9, 0), "0 of 0");
    }
}
