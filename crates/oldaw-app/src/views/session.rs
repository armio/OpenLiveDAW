//! View 4, SESSION: the facts of the open session, its takes, New / Open / Save and the
//! exports.

use gpui::{
    AnyElement, Context, Div, Entity, FocusHandle, IntoElement, KeyDownEvent, Render, SharedString,
    Subscription, UniformListScrollHandle, Window, div, point, prelude::*, px, uniform_list,
};
use oldaw_core::engine_api::ExportFormat;
use oldaw_core::{SampleRate, Take, TakeId, TakeStatus};

use crate::assets::Icon;
use crate::components::{
    Button, ButtonSize, ButtonVariant, Tone, card, empty_state, fact, field_button, field_label,
    helper_note, icon, numeric, one_line, view_header,
};
use crate::format;
use crate::model::{AppModel, Dialog, ExportOutcome, lost_files};
use crate::theme::{color, radius, size, space, text, weight};
use crate::views::{act, open_session, page_root};

pub struct SessionView {
    model: Entity<AppModel>,
    take_scroll: UniformListScrollHandle,
    file_scroll: UniformListScrollHandle,
    /// Keyboard focus of the take list (Up / Down choose the take whose files are shown)
    /// and of the file list (Up / Down / Page Up / Page Down scroll it). Both are tab stops
    /// and show the focus ring.
    takes_focus: FocusHandle,
    files_focus: FocusHandle,
    _observe: Subscription,
}

/// One line of the file list: track number, track name, file, frames (`None` = the track
/// was armed but not recorded, `Some(0)` = no audio after a recovery).
type FileLine = (Option<usize>, String, String, Option<u64>);

/// The files of `take`, those without audio first, then the armed tracks it left out.
fn file_lines(model: &AppModel, take: &Take) -> Vec<FileLine> {
    let tracks = model.tracks();
    let number_of = |id| tracks.iter().position(|t| t.id == id).map(|i| i + 1);
    let name_of = |id| {
        tracks
            .iter()
            .find(|t| t.id == id)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| "Removed track".to_string())
    };
    let lost = lost_files(take);
    let mut lines: Vec<FileLine> = take
        .files
        .iter()
        .map(|f| {
            let frames = if take.status == TakeStatus::Recording {
                f.frames.max(model.status.take_frames)
            } else {
                f.frames
            };
            (
                number_of(f.track),
                name_of(f.track),
                f.path.clone(),
                Some(frames),
            )
        })
        .collect();
    // Lost files first: they are what the list is opened for after a recovery.
    lines.sort_by_key(|(number, _, path, _)| {
        let is_lost = lost.iter().any(|f| &f.path == path);
        (!is_lost, number.unwrap_or(usize::MAX))
    });
    if let Some(missing) = model.not_recorded.get(&take.id) {
        lines.extend(missing.iter().map(|&n| {
            let name = tracks
                .get(n - 1)
                .map(|t| t.name.clone())
                .unwrap_or_default();
            (
                Some(n),
                name,
                "No input on the device: no file".to_string(),
                None,
            )
        }));
    }
    lines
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
            file_scroll: UniformListScrollHandle::new(),
            takes_focus: cx.focus_handle().tab_stop(true).tab_index(1),
            files_focus: cx.focus_handle().tab_stop(true).tab_index(2),
            _observe,
        }
    }

    /// Up / Down in the focused take list: the next older / newer take.
    fn on_takes_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta: isize = match event.keystroke.key.as_str() {
            "down" => 1,
            "up" => -1,
            _ => return,
        };
        self.model.update(cx, |m, cx| {
            let Some(session) = m.session.as_ref() else {
                return;
            };
            let mut ids: Vec<(u32, TakeId)> =
                session.takes.iter().map(|t| (t.number, t.id)).collect();
            ids.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
            let current = m
                .selected_take
                .and_then(|id| ids.iter().position(|(_, t)| *t == id))
                .unwrap_or(0);
            let next = (current as isize + delta).clamp(0, ids.len() as isize - 1);
            if let Some((_, id)) = ids.get(next as usize) {
                m.select_take(*id);
                self.take_scroll
                    .scroll_to_item(next as usize, gpui::ScrollStrategy::Top);
                cx.notify();
            }
        });
        cx.stop_propagation();
    }

    /// Up / Down / Page Up / Page Down in the focused file list.
    fn on_files_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let handle = self.file_scroll.0.borrow().base_handle.clone();
        let page = f32::from(handle.bounds().size.height).max(size::HIT_MIN);
        let step = match event.keystroke.key.as_str() {
            "down" => size::HIT_MIN,
            "up" => -size::HIT_MIN,
            "pagedown" => page,
            "pageup" => -page,
            _ => return,
        };
        let max = f32::from(handle.max_offset().height).max(0.0);
        let current = f32::from(handle.offset().y);
        handle.set_offset(point(px(0.0), px((current - step).clamp(-max, 0.0))));
        cx.stop_propagation();
        cx.notify();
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

    fn page_files(&mut self, forward: bool, cx: &mut Context<Self>) {
        let handle = self.file_scroll.0.borrow().base_handle.clone();
        let page = f32::from(handle.bounds().size.height).max(size::HIT_MIN);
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

    /// The files of one take: what was really written, what a recovery could not bring
    /// back ("Recovered 47/48") and which armed tracks had no input. Stays until another
    /// take is chosen, so the report can be read again at any time.
    fn files_card(
        &self,
        model: &AppModel,
        take: &Take,
        sr: SampleRate,
        cx: &Context<Self>,
    ) -> AnyElement {
        let lines = file_lines(model, take);
        let lost = lost_files(take);
        let written = take.files.len();
        let title = format!(
            "{} · {written} file{}",
            format::take_title(take.number, &take.name),
            if written == 1 { "" } else { "s" }
        );
        let mut notes: Vec<Div> = Vec::new();
        if !lost.is_empty() {
            let kept = written - lost.len();
            let headline = if take.status == TakeStatus::Recovered {
                format!(
                    "Recovered {kept}/{written}: {} file{} could not be recovered.",
                    lost.len(),
                    if lost.len() == 1 { "" } else { "s" }
                )
            } else {
                format!("Failed: none of the {written} files could be recovered.")
            };
            notes.push(helper_note(
                Tone::Warning,
                headline,
                vec![
                    "They are listed first below. Check the recording drive; the other files \
                     of the take are complete."
                        .into(),
                ],
            ));
        }
        if let Some(missing) = model.not_recorded.get(&take.id).filter(|m| !m.is_empty()) {
            notes.push(helper_note(
                Tone::Warning,
                format!(
                    "{} armed track{} not recorded: no input on the device.",
                    missing.len(),
                    if missing.len() == 1 { " was" } else { "s were" }
                ),
                vec![format!(
                    "Track{} {}. Reassign the inputs or open the device with more channels.",
                    if missing.len() == 1 { "" } else { "s" },
                    format::number_ranges(missing, 6)
                )],
            ));
        }
        let count = lines.len();
        let handle = self.file_scroll.0.borrow().base_handle.clone();
        let (offset, max) = (
            f32::from(handle.offset().y),
            f32::from(handle.max_offset().height),
        );
        div()
            .id("files-card")
            .track_focus(&self.files_focus)
            .on_key_down(cx.listener(Self::on_files_key))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .rounded(px(radius::CARD))
            .bg(color::SURFACE)
            .border(px(size::FOCUS_RING))
            .border_color(color::BORDER)
            .focus(|s| s.border_color(color::ACCENT))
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
                        one_line(SharedString::from(title))
                            .text_size(px(text::HEADING))
                            .font_weight(weight::NAME),
                    )
                    .child(
                        Button::new("files-page-up")
                            .icon(Icon::ChevronUp)
                            .size(ButtonSize::Compact)
                            .min_width(size::CONTROL_H)
                            .disabled(offset >= -0.5)
                            .on_click(cx.listener(|this, _, _, cx| this.page_files(false, cx))),
                    )
                    .child(
                        Button::new("files-page-down")
                            .icon(Icon::ChevronDown)
                            .size(ButtonSize::Compact)
                            .min_width(size::CONTROL_H)
                            .disabled(-offset >= max - 0.5)
                            .on_click(cx.listener(|this, _, _, cx| this.page_files(true, cx))),
                    ),
            )
            .when(!notes.is_empty(), |card| {
                card.child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_col()
                        .gap(px(space::S2))
                        .p(px(space::S2))
                        .children(notes),
                )
            })
            .child(
                uniform_list(
                    "file-rows",
                    count,
                    move |range: std::ops::Range<usize>, _window, _cx| {
                        range
                            .filter_map(|index| {
                                let (number, name, path, frames) = lines.get(index)?;
                                Some(file_row(*number, name, path, *frames, sr))
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(self.file_scroll.clone())
                .flex_1()
                .min_h_0(),
            )
            .into_any_element()
    }

    fn file_buttons(&self, with_save: bool) -> Vec<AnyElement> {
        let mut buttons = vec![
            Button::new("session-open")
                .label("Open session")
                .icon(Icon::Session)
                .on_click({
                    let model = self.model.clone();
                    move |_, _, cx| open_session(&model, cx)
                })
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

/// The status word of a take row. A recovered take that lost files says how many it kept
/// ("Recovered 47/48"), so the shortfall is visible without opening anything.
fn status_word(take: &Take) -> String {
    let (_, word, _) = status_parts(take.status);
    let lost = lost_files(take).len();
    if lost > 0 && take.status == TakeStatus::Recovered {
        format!("{word} {}/{}", take.files.len() - lost, take.files.len())
    } else {
        word.to_string()
    }
}

fn take_row(take: &Take, live_frames: u64, sr: SampleRate, selected: bool) -> Div {
    let (status_icon, _, tone) = status_parts(take.status);
    let word = status_word(take);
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
        // The take whose files are listed below: accent bar and tint, never colour alone
        // (the files card names the take).
        .when(selected, |row| {
            row.bg(color::ACCENT_TINT)
                .border_l(px(space::S1))
                .border_color(color::ACCENT)
        })
        .child(
            numeric(take.number.to_string())
                .flex_none()
                .text_right()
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
                        .line_clamp(1)
                        .text_ellipsis()
                        .text_size(px(text::LABEL))
                        .font_weight(weight::NAME)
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
                        .font_weight(weight::STRONG)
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
                .w(px(size::TAKE_STATUS_W))
                .text_size(px(text::BODY))
                .font_weight(weight::NAME)
                .child(icon(status_icon, size::ICON_SM, tone.on_surface()))
                .child(numeric(word)),
        )
}

/// One file of the selected take: track number and name, the file, its length, and
/// "Not recovered" / "Missing" where there is no audio.
fn file_row(
    number: Option<usize>,
    track_name: &str,
    path: &str,
    frames: Option<u64>,
    sr: SampleRate,
) -> Div {
    let (state, tint) = match frames {
        None => ("Not recorded".to_string(), color::WARNING),
        Some(0) => ("Not recovered".to_string(), color::WARNING),
        Some(n) => (format::clock_hms(n, sr), color::TEXT_MUTED),
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S3))
        .w_full()
        .h(px(size::HIT_MIN))
        .px(px(space::S4))
        .border_b_1()
        .border_color(color::BORDER)
        .child(
            numeric(number.map(|n| n.to_string()).unwrap_or_default())
                .flex_none()
                .text_right()
                .w(px(size::ROW_NUMBER_W))
                .text_size(px(text::BODY))
                .text_color(color::TEXT_MUTED),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    one_line(SharedString::from(track_name.to_string())).text_size(px(text::BODY)),
                )
                .child(
                    one_line(SharedString::from(path.to_string()))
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
                .text_color(tint)
                .when(frames.is_none_or(|n| n == 0), |d| {
                    d.font_weight(weight::STRONG).child(icon(
                        Icon::Alert,
                        size::ICON_SM,
                        color::WARNING,
                    ))
                })
                .child(numeric(state)),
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
                self.file_buttons(false),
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
        )
        // The last result stays here until the next export: a partial AAF is reported
        // where the export is started, not only in a toast that leaves.
        .children(model.last_export.as_ref().map(|record| {
            let (tone, headline) = match record.outcome {
                ExportOutcome::Complete => {
                    (Tone::Play, format!("Last export ({}): complete", record.at))
                }
                ExportOutcome::Partial => (
                    Tone::Warning,
                    format!("Last export ({}): partial — clips are missing", record.at),
                ),
                ExportOutcome::Failed => (
                    Tone::Critical,
                    format!("Last export ({}): failed", record.at),
                ),
            };
            helper_note(tone, headline, vec![record.message.clone()])
        }));

        // Newest take first: during a show that is the one being asked about.
        let mut takes: Vec<Take> = session.takes.clone();
        takes.sort_by_key(|t| std::cmp::Reverse(t.number));
        let take_count = takes.len();
        // The take whose files are listed: the one chosen, else the newest.
        let shown_take: Option<Take> = model
            .selected_take
            .and_then(|id| takes.iter().find(|t| t.id == id))
            .or(takes.first())
            .cloned();
        let shown_id = shown_take.as_ref().map(|t| t.id);
        let files_card = shown_take
            .as_ref()
            .map(|take| self.files_card(model, take, sr, cx));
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
            let row_model = self.model.clone();
            uniform_list(
                "take-rows",
                take_count,
                move |range: std::ops::Range<usize>, _window, _cx| {
                    range
                        .filter_map(|index| {
                            let take = takes.get(index)?;
                            let id = take.id;
                            let row_model = row_model.clone();
                            Some(
                                take_row(take, live_frames, sr, shown_id == Some(id))
                                    .id(("take-row", index))
                                    .cursor_pointer()
                                    .active(|s| s.bg(color::SURFACE_PRESSED))
                                    .on_click(move |_, _, cx| {
                                        row_model.update(cx, |m, cx| {
                                            m.select_take(id);
                                            cx.notify();
                                        })
                                    }),
                            )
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
            .id("take-card")
            .track_focus(&self.takes_focus)
            .on_key_down(cx.listener(Self::on_takes_key))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .rounded(px(radius::CARD))
            .bg(color::SURFACE)
            .border(px(size::FOCUS_RING))
            .border_color(color::BORDER)
            .focus(|s| s.border_color(color::ACCENT))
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
            .child(view_header("Session", summary).children(self.file_buttons(true)))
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
                            .children(files_card)
                            .child(export),
                    ),
            )
    }
}
