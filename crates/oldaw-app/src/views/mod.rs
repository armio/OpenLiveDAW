//! The content views shown beside the navigation rail, and what they share.

use std::time::Instant;

use gpui::{App, ClickEvent, Div, Entity, Window, div, prelude::*, px};

use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, empty_state};
use crate::model::{AppModel, ViewId};
use crate::theme::space;

pub mod meters;
pub mod session;
pub mod setup;
pub mod timeline;
pub mod tracks;

/// The padded column every view is built in.
pub fn page_root() -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .p(px(space::S4))
}

/// A click handler that runs `f` on the model and redraws.
pub fn act(
    model: &Entity<AppModel>,
    f: impl Fn(&mut AppModel, Instant) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let model = model.clone();
    move |_, _, cx| {
        model.update(cx, |m, cx| {
            f(m, Instant::now());
            cx.notify();
        });
    }
}

/// Like [`act`] for a control that sits inside another tappable element (an Edit button in
/// a row that locates): the tap does not reach the element around it.
pub fn act_inner(
    model: &Entity<AppModel>,
    f: impl Fn(&mut AppModel, Instant) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let inner = act(model, f);
    move |event, window, cx| {
        cx.stop_propagation();
        inner(event, window, cx);
    }
}

/// Empty state shown by every view while no session is open.
pub fn no_session_state(model: &Entity<AppModel>) -> Div {
    empty_state(
        "No session open",
        "Create a session to start recording, or open an existing one for virtual soundcheck.",
        vec![
            Button::new("empty-open-session")
                .label("Open session")
                .icon(Icon::Session)
                .on_click(act(model, |m, _| m.set_view(ViewId::Session)))
                .into_any_element(),
            Button::new("empty-new-session")
                .label("New session")
                .icon(Icon::Plus)
                .variant(ButtonVariant::Accent)
                .on_click(act(model, |m, now| {
                    m.set_view(ViewId::Session);
                    m.open_new_session_dialog(now);
                }))
                .into_any_element(),
        ],
    )
}

/// Empty state shown where a view needs an open audio device.
pub fn no_device_state(model: &Entity<AppModel>) -> Div {
    empty_state(
        "Choose an audio device",
        "No audio device is open, so there is nothing to meter or record.",
        vec![
            Button::new("empty-open-setup")
                .label("Open Setup")
                .icon(Icon::Setup)
                .variant(ButtonVariant::Accent)
                .on_click(act(model, |m, _| m.set_view(ViewId::Setup)))
                .into_any_element(),
        ],
    )
}
