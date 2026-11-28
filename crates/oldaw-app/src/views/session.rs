//! View 4, SESSION: the facts of the open session, its takes, New / Open / Save and the
//! exports.

use std::time::Instant;

use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, IntoElement, Render, SharedString, Subscription,
    UniformListScrollHandle, Window, div, point, prelude::*, px, uniform_list,
};
use oldaw_core::engine_api::ExportFormat;
use oldaw_core::{SampleRate, Take, TakeStatus};

use crate::assets::Icon;
use crate::components::{
    Button, ButtonSize, ButtonVariant, Tone, card, empty_state, fact, field_button, field_label,
    icon, numeric, view_header,
};
use crate::file_dialog::{self, Pick};
use crate::format;
use crate::model::{AppModel, Dialog};
use crate::theme::{color, radius, size, space, text};
use crate::views::{act, page_root};

pub struct SessionView {
    model: Entity<AppModel>,
    take_scroll: UniformListScrollHandle,
    _observe: Subscription,
}

/// Icon, word and tone for a take status: never colour alone.
fn status_parts(status: TakeStatus) -> (Icon, &'static str, Tone) {
    match status {
        TakeStatus::Recording => (Icon::Record, "Recording", Tone::Record),
        TakeStatus::Complete => (Icon::Check, "Complete", Tone::Play),
        TakeStatus::Recovered => (Icon::Alert, "Recovered", Tone::Warning),
        TakeStatus::Failed => (Icon::Critical, "Failed", Tone::Critical),
    }
}

impl SessionView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        SessionView {
            model,
            take_scroll: UniformListScrollHandle::new(),
            _observe,
        }
    }

    /// [Open session]: the platform file dialog (stubbed in demo mode), then the engine.
    fn open_session(&mut self, cx: &mut Context<Self>) {
        let demo = self.model.read(cx).demo_mode;
        let picked = file_dialog::pick(Pick::SessionFile, demo, cx);
        cx.spawn(async move |this, cx| {
            if let Some(file) = picked.await {
                this.update(cx, |view, cx| {
                    view.model.update(cx, |m, cx| {
                        m.open_session_file(file, Instant::now());
                        cx.notify();
                    });
                })
                .ok();
            }
        })
        .detach();
    }

    fn page_takes(&mut self, forward: bool, cx: &mut Context<Self>) {
        let handle = self.take_scroll.0.borrow().base_handle.clone();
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

    fn file_buttons(&self, cx: &mut Context<Self>, with_save: bool) -> Vec<AnyElement> {
        let mut buttons = vec![
            Button::new("session-open")
                .label("Open session")
                .icon(Icon::Session)
                .on_click(cx.listener(|this, _, _, cx| this.open_session(cx)))
                .into_any_element(),
            Button::new("session-new")
                .label("New session")
                .icon(Icon::Plus)
                .variant(if with_save {
                    ButtonVariant::Neutral
                } else {
                    ButtonVariant::Accent
                })
                .on_click(act(&self.model, |m, now| m.open_new_session_dialog(now)))
                .into_any_element(),
        ];
        if with_save {
            buttons.push(
                Button::new("session-save")
                    .label("Save")
                    .icon(Icon::Save)
                    .on_click(act(&self.model, |m, _| m.save_session()))
                    .into_any_element(),
            );
        }
        buttons
    }
}

fn take_row(take: &Take, live_frames: u64, sr: SampleRate) -> Div {
    let (status_icon, word, tone) = status_parts(take.status);
    let frames = if take.status == TakeStatus::Recording {
        take.frames.max(live_frames)
    } else {
        take.frames
    };
    let dropouts = take.dropouts.len();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S3))
        .w_full()
        .h(px(size::ROW_H))
        .px(px(space::S4))
        .border_b_1()
        .border_color(color::BORDER)
        .child(
            numeric(format!("{:>2}", take.number))
                .flex_none()
                .w(px(size::ROW_NUMBER_W))
                .text_size(px(text::LABEL))
                .text_color(color::TEXT_MUTED),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .text_size(px(text::LABEL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(format::take_title(
                            take.number,
                            &take.name,
                        ))),
                )
                .child(
                    numeric(format!(
                        "Start {}  Length {}",
                        format::clock_hms(take.timeline_start, sr),
                        format::clock_hms(frames, sr)
                    ))
                    .overflow_hidden()
                    .text_size(px(text::CAPTION))
                    .text_color(color::TEXT_MUTED),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(space::S1))
                .text_size(px(text::CAPTION))
                .when(dropouts > 0, |d| {
                    d.text_color(color::WARNING)
                        .font_weight(FontWeight::BOLD)
                        .child(icon(Icon::Alert, size::ICON_SM, color::WARNING))
                        .child(format::dropouts(dropouts as u64))
                }),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .flex_row()
                .items_center()
                .gap(px(space::S2))
                .w(px(size::FACT_LABEL_W))
                .text_size(px(text::BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .child(icon(status_icon, size::ICON_SM, tone.on_surface()))
                .child(word),
        )
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = f32::from(window.viewport_size().width) < size::COMPACT_BELOW_W;
        let model_entity = self.model.clone();
        let model = model_entity.read(cx);
        let Some(session) = model.session.as_ref() else {
            return page_root().child(empty_state(
                "No session open",
                "Create a session to start recording, or open an existing one for virtual soundcheck.",
                self.file_buttons(cx, false),
            ));
        };
        let sr = session.sample_rate;
        let folder = model
            .session_dir
            .as_ref()
            .map(|dir| dir.display().to_string())
            .unwrap_or_else(|| "Not saved yet".to_string());
        let recorded =
            format::clock_hms(session.recorded_frames().max(model.status.take_frames), sr);
        let summary = if compact {
            format!(
                "{} tracks · {} takes",
                session.tracks.len(),
                session.takes.len()
            )
        } else {
            format!(
                "{} tracks · {} takes · {} recorded",
                session.tracks.len(),
                session.takes.len(),
                recorded
            )
        };

        let facts = card("Session")
            .child(field_label("Name (tap to rename)"))
            .child(field_button(
                "session-name",
                session.name.clone(),
                "Session name",
                act(&self.model, |m, _| m.open_dialog(Dialog::RenameSession)),
            ))
            .child(field_label("Timecode frame rate (tap to change)"))
            .child(field_button(
                "session-frame-rate",
                format::frame_rate_long(session.frame_rate),
                "Frame rate",
                act(&self.model, |m, now| m.open_frame_rate_dialog(now)),
            ))
            .child(fact("Folder", folder))
            .child(fact(
                "Format",
                format!(
                    "{} · {}",
                    format::sample_rate_short(sr.hz()),
                    session.sample_format.label()
                ),
            ))
            .child(fact(
                "Created",
                session
                    .created_utc
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string(),
            ))
            .child(fact("Markers", session.markers.len().to_string()));

        let export_button = |id: &'static str, label: &'static str, format: ExportFormat| {
            Button::new(id)
                .label(label)
                .icon(Icon::Export)
                .on_click(act(&self.model, move |m, now| m.export(format, now)))
        };
        // Short labels on a narrow window keep the three buttons on one row.
        let labels = if compact {
            ["AAF", "Reaper", "Markers CSV"]
        } else {
            ["Export AAF", "Export Reaper project", "Export markers CSV"]
        };
        let export = card(if compact {
            "Export to the Exports folder"
        } else {
            "Export to the session's Exports folder"
        })
        .flex_none()
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(space::S3))
                .child(export_button("export-aaf", labels[0], ExportFormat::Aaf))
                .child(export_button(
                    "export-reaper",
                    labels[1],
                    ExportFormat::ReaperProject,
                ))
                .child(export_button(
                    "export-csv",
                    labels[2],
                    ExportFormat::MarkersCsv,
                )),
        );

        // Newest take first: during a show that is the one being asked about.
        let mut takes: Vec<Take> = session.takes.clone();
        takes.sort_by_key(|t| std::cmp::Reverse(t.number));
        let take_count = takes.len();
        let live_frames = model.status.take_frames;
        let handle = self.take_scroll.0.borrow().base_handle.clone();
        let (offset, max) = (
            f32::from(handle.offset().y),
            f32::from(handle.max_offset().height),
        );
        let list: AnyElement = if takes.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p(px(space::S4))
                .text_size(px(text::BODY))
                .text_color(color::TEXT_MUTED)
                .child("No takes yet. Press RECORD to start the first take.")
                .into_any_element()
        } else {
            uniform_list(
                "take-rows",
                take_count,
                move |range: std::ops::Range<usize>, _window, _cx| {
                    range
                        .filter_map(|index| {
                            takes.get(index).map(|take| take_row(take, live_frames, sr))
                        })
                        .collect::<Vec<_>>()
                },
            )
            .track_scroll(self.take_scroll.clone())
            .flex_1()
            .min_h_0()
            .into_any_element()
        };
        let take_card = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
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
                            .child(format!("Takes ({take_count})")),
                    )
                    .child(
                        Button::new("takes-page-up")
                            .icon(Icon::ChevronUp)
                            .size(ButtonSize::Compact)
                            .min_width(size::CONTROL_H)
                            .disabled(offset >= -0.5)
                            .on_click(cx.listener(|this, _, _, cx| this.page_takes(false, cx))),
                    )
                    .child(
                        Button::new("takes-page-down")
                            .icon(Icon::ChevronDown)
                            .size(ButtonSize::Compact)
                            .min_width(size::CONTROL_H)
                            .disabled(-offset >= max - 0.5)
                            .on_click(cx.listener(|this, _, _, cx| this.page_takes(true, cx))),
                    ),
            )
            .child(list);

        page_root()
            .child(view_header("Session", summary).children(self.file_buttons(cx, true)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .gap(px(space::S3))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(gpui::relative(0.42))
                            .child(facts),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .gap(px(space::S3))
                            .child(take_card)
                            .child(export),
                    ),
            )
    }
}
