//! View 2, TRACKS: first cut. A virtualised list of 64 px rows with page buttons, enough to
//! navigate and select; rename, arm / mute / solo toggles, multi-select and the row meter
//! come next.

use gpui::{
    Context, Entity, FontWeight, IntoElement, Render, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::assets::Icon;
use crate::components::{Button, arm_badge, numeric};
use crate::model::AppModel;
use crate::theme::{self, color, radius, size, space, text};

pub struct TracksView {
    model: Entity<AppModel>,
    scroll: UniformListScrollHandle,
    /// Index of the first row of the current page (the button alternative to scrolling).
    top: usize,
    _observe: Subscription,
}

impl TracksView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        TracksView { model, scroll: UniformListScrollHandle::new(), top: 0, _observe }
    }

    /// Rows that fit the list at the current window size.
    fn rows_per_page(window: &Window) -> usize {
        let chrome = size::TOPBAR_H + size::TRANSPORT_BAR_H + size::CONTROL_H + 3.0 * space::S4;
        (((f32::from(window.viewport_size().height) - chrome) / size::ROW_H).floor() as usize).max(1)
    }

    fn page(&mut self, direction: isize, window: &Window, cx: &mut Context<Self>) {
        let count = self.model.read(cx).tracks().len();
        let step = Self::rows_per_page(window) as isize;
        let last = count.saturating_sub(1) as isize;
        self.top = (self.top as isize + direction * step).clamp(0, last.max(0)) as usize;
        self.scroll.scroll_to_item(self.top, ScrollStrategy::Top);
        cx.notify();
    }
}

impl Render for TracksView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let count = model.tracks().len();
        let armed = model.tracks().iter().filter(|t| t.armed).count();

        let header = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S4))
            .h(px(size::CONTROL_H))
            .child(div().text_size(px(text::TITLE)).font_weight(FontWeight::BOLD).child("Tracks"))
            .child(
                div()
                    .text_size(px(text::BODY))
                    .text_color(color::TEXT_MUTED)
                    .child(format!("{count} tracks · {armed} armed")),
            )
            .child(div().flex_1())
            .child(
                Button::new("tracks-page-up")
                    .label("Page up")
                    .icon(Icon::ChevronLeft)
                    .on_click(cx.listener(|this, _, window, cx| this.page(-1, window, cx))),
            )
            .child(
                Button::new("tracks-page-down")
                    .label("Page down")
                    .icon(Icon::ChevronRight)
                    .on_click(cx.listener(|this, _, window, cx| this.page(1, window, cx))),
            );

        // Only the visible range is built: `uniform_list` asks for rows by index.
        let list = uniform_list(
            "track-rows",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let model = this.model.read(cx);
                let selected = model.selected_track;
                range
                    .filter_map(|index| {
                        let track = model.tracks().get(index)?;
                        let id = track.id;
                        let is_selected = selected == Some(id);
                        let input = match track.input {
                            Some(channel) => format!("Input {}", channel + 1),
                            None => "No input".to_string(),
                        };
                        Some(
                            div()
                                .id(("track-row", index))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(space::S4))
                                .h(px(size::ROW_H))
                                .px(px(space::S4))
                                .border_b_1()
                                .border_color(color::BORDER)
                                .when(is_selected, |row| row.bg(color::ACCENT_TINT))
                                .cursor_pointer()
                                .active(|style| style.bg(color::SURFACE_PRESSED))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.model.update(cx, |m, cx| {
                                        m.select_track(Some(id));
                                        cx.notify();
                                    });
                                }))
                                .child(
                                    numeric(format!("{:>3}", index + 1))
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
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(text::LABEL))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(SharedString::from(track.name.clone())),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(120.0))
                                        .text_size(px(text::BODY))
                                        .text_color(color::TEXT_MUTED)
                                        .child(input),
                                )
                                .child(arm_badge(track.armed, true)),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .flex_1()
        .min_h_0()
        .rounded(px(radius::CARD))
        .bg(color::SURFACE)
        .border_1()
        .border_color(color::BORDER);

        div().size_full().flex().flex_col().gap(px(space::S3)).p(px(space::S4)).child(header).child(list)
    }
}
