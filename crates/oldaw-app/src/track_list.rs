//! Virtualised track list: 128 rows, only the visible ones are built each frame.
//!
//! `uniform_list` scrolls with the wheel / trackpad out of the box. A touchscreen
//! on macOS is a single-pointer mouse and never produces scroll-wheel events, so
//! finger scrolling is added here by hand: press, move more than `DRAG_SLOP`,
//! and the list follows the pointer through `ScrollHandle::set_offset`.

use std::ops::Range;

use gpui::{
    Context, Entity, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Render,
    ScrollStrategy, Subscription, UniformListScrollHandle, Window, div, point, prelude::*, px, rgb,
    uniform_list,
};

use crate::{
    session::{Session, SessionEvent},
    theme,
};

pub const ROW_HEIGHT: f32 = 56.0;

struct DragScroll {
    start_y: Pixels,
    start_offset_y: Pixels,
    active: bool,
}

pub struct TrackList {
    session: Entity<Session>,
    scroll: UniformListScrollHandle,
    drag: Option<DragScroll>,
    /// Set while/after a drag-scroll so the release is not treated as a row click.
    suppress_click: bool,
    _subscriptions: Vec<Subscription>,
}

impl TrackList {
    pub fn new(session: Entity<Session>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            // Re-render whenever the model calls cx.notify().
            cx.observe(&session, |_, _, cx| cx.notify()),
            // React to a typed event.
            cx.subscribe(&session, |this, _, event: &SessionEvent, _| {
                if let SessionEvent::TrackSelected { index } = event {
                    this.scroll.scroll_to_item(*index, ScrollStrategy::Center);
                }
            }),
        ];
        Self {
            session,
            scroll: UniformListScrollHandle::new(),
            drag: None,
            suppress_click: false,
            _subscriptions: subscriptions,
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<impl IntoElement + use<>> {
        let session = self.session.read(cx);
        let selected = session.selected_track;
        // Snapshot what the rows need so the borrow of `cx` ends before `cx.listener`.
        let rows: Vec<_> = range
            .map(|ix| {
                let track = &session.tracks[ix];
                (ix, track.name.clone(), track.color, track.armed)
            })
            .collect();

        rows.into_iter()
            .map(|(ix, name, color, armed)| {
                div()
                    .id(("track-row", ix))
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .border_b_1()
                    .border_color(rgb(theme::BORDER))
                    .when(selected == Some(ix), |row| {
                        row.bg(rgb(theme::PANEL_RAISED))
                    })
                    .active(|row| row.bg(rgb(theme::BORDER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.suppress_click {
                            return;
                        }
                        this.session
                            .update(cx, |session, cx| session.select_track(ix, cx));
                    }))
                    // colour chip
                    .child(div().w(px(10.)).h(px(36.)).rounded_sm().bg(color))
                    .child(
                        div()
                            .w(px(34.))
                            .text_sm()
                            .text_color(rgb(theme::TEXT_DIM))
                            .child(format!("{}", ix + 1)),
                    )
                    .child(div().flex_1().truncate().child(name))
                    .child(
                        div()
                            .id(("arm", ix))
                            .w(px(72.))
                            .h(px(44.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_md()
                            .border_1()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .map(|button| {
                                if armed {
                                    button
                                        .bg(rgb(theme::RECORD))
                                        .border_color(rgb(theme::RECORD))
                                        .text_color(gpui::white())
                                } else {
                                    button
                                        .bg(rgb(theme::PANEL))
                                        .border_color(rgb(theme::BORDER))
                                        .text_color(rgb(theme::TEXT_DIM))
                                }
                            })
                            .active(|button| button.opacity(0.6))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                // The row underneath must not also see this click.
                                cx.stop_propagation();
                                if this.suppress_click {
                                    return;
                                }
                                this.session
                                    .update(cx, |session, cx| session.toggle_arm(ix, cx));
                            }))
                            .child("ARM"),
                    )
            })
            .collect()
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.suppress_click = false;
        self.drag = Some(DragScroll {
            start_y: event.position.y,
            start_offset_y: self.scroll.0.borrow().base_handle.offset().y,
            active: false,
        });
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let delta = event.position.y - drag.start_y;
        if !drag.active && delta.abs() > px(theme::DRAG_SLOP) {
            drag.active = true;
            self.suppress_click = true;
        }
        if drag.active {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let max = handle.max_offset().height;
            // Scroll offsets are negative: 0 is the top, -max the bottom.
            let y = (drag.start_offset_y + delta).clamp(-max, px(0.));
            handle.set_offset(point(handle.offset().x, y));
            cx.notify();
        }
    }
}

impl Render for TrackList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.session.read(cx).tracks.len();

        // GPUI ships no scrollbar widget; draw a position indicator from the handle.
        let (thumb_top, thumb_height) = {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let viewport = f32::from(handle.bounds().size.height);
            let max = f32::from(handle.max_offset().height);
            if viewport > 0.0 && max > 0.0 {
                let content = viewport + max;
                let height = (viewport * viewport / content).max(32.0);
                let progress = (-f32::from(handle.offset().y) / max).clamp(0.0, 1.0);
                (progress * (viewport - height), height)
            } else {
                (0.0, 0.0)
            }
        };

        div()
            .id("track-list")
            .relative()
            .size_full()
            .bg(rgb(theme::PANEL))
            .text_color(rgb(theme::TEXT))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .child(
                uniform_list(
                    "tracks",
                    count,
                    // `cx.processor` turns a `Fn(&mut Self, Range<usize>, &mut Window, &mut Context<Self>)`
                    // into the `Fn(Range<usize>, &mut Window, &mut App)` uniform_list wants.
                    cx.processor(Self::render_rows),
                )
                .track_scroll(self.scroll.clone())
                .size_full(),
            )
            .when(thumb_height > 0.0, |list| {
                list.child(
                    div()
                        .absolute()
                        .top(px(thumb_top))
                        .right(px(2.))
                        .w(px(6.))
                        .h(px(thumb_height))
                        .rounded_full()
                        .bg(rgb(theme::TEXT_DIM))
                        .opacity(0.6),
                )
            })
    }
}
