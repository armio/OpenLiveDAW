//! The content views shown beside the navigation rail, and what they share.

use std::time::Instant;

use gpui::{App, ClickEvent, Div, Entity, Window, div, prelude::*, px};

use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, empty_state};
use crate::file_dialog::{self, Pick};
use crate::model::{AppModel, ViewId};
use crate::theme::space;

pub mod arrange;
pub mod meters;
pub mod session;
pub mod setup;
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

/// [Open session], wherever the button is: show the Session view, ask for the session file
/// with the platform dialog (stubbed in demo mode) and hand the answer to the engine.
///
/// Every "Open session" button must end here. A button that only showed the Session view
/// left the operator in front of an identical card and a second tap.
pub fn open_session(model: &Entity<AppModel>, cx: &mut App) {
    let demo = model.update(cx, |m, cx| {
        if m.view != ViewId::Session {
            m.set_view(ViewId::Session);
            cx.notify();
        }
        m.demo_mode
    });
    let picked = file_dialog::pick(Pick::SessionFile, demo, cx);
    let model = model.downgrade();
    cx.spawn(async move |cx| {
        if let Some(file) = picked.await {
            model
                .update(cx, |m, cx| {
                    m.open_session_file(file, Instant::now());
                    cx.notify();
                })
                .ok();
        }
    })
    .detach();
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
                .on_click({
                    let model = model.clone();
                    move |_, _, cx| open_session(&model, cx)
                })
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
