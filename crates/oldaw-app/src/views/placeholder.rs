//! Stand-in for the views that are not built yet (Timeline, Session, Setup): a title and a
//! short statement of what will be there, so navigation is complete and testable.

use gpui::{Context, Entity, FontWeight, IntoElement, Render, Subscription, Window, div, prelude::*, px};

use crate::model::{AppModel, ViewId};
use crate::theme::{color, radius, space, text};

pub struct PlaceholderView {
    model: Entity<AppModel>,
    _observe: Subscription,
}

impl PlaceholderView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        PlaceholderView { model, _observe }
    }
}

fn plan(view: ViewId) -> &'static [&'static str] {
    match view {
        ViewId::Meters | ViewId::Tracks => &[],
        ViewId::Timeline => &[
            "Time ruler, takes as blocks, marker flags, loop range and playhead",
            "Tap to locate, drag to pan; zoom and loop buttons",
            "Marker list with rename and delete",
        ],
        ViewId::Session => &[
            "Session name, folder, sample rate and bit depth",
            "Take list with start, length, status and dropout count",
            "New, Open, Save and the Export card (AAF, Reaper project, markers CSV)",
        ],
        ViewId::Setup => &[
            "Audio device picker, sample rate, channel counts and buffer",
            "Pre-record seconds and timeline mode",
            "Console link and the pre-flight checks",
        ],
    }
}

impl Render for PlaceholderView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.model.read(cx).view;
        div().size_full().flex().flex_col().gap(px(space::S4)).p(px(space::S4)).child(
            div()
                .flex()
                .flex_col()
                .gap(px(space::S3))
                .p(px(space::S5))
                .rounded(px(radius::CARD))
                .bg(color::SURFACE)
                .border_1()
                .border_color(color::BORDER)
                .child(div().text_size(px(text::TITLE)).font_weight(FontWeight::BOLD).child(view.label()))
                .child(
                    div()
                        .text_size(px(text::BODY))
                        .text_color(color::TEXT_MUTED)
                        .child("This view is not built yet. It will contain:"),
                )
                .children(plan(view).iter().map(|line| {
                    div().text_size(px(text::BODY)).child(format!("•  {line}"))
                })),
        )
    }
}
