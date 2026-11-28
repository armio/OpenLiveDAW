//! View 5, SETUP: audio device, recording options, console link and the pre-flight checks.
//!
//! Three columns of cards on a wide window, two on a narrow one; when the cards do not fit
//! the height the page scrolls with the [Page up] / [Page down] buttons in the header.

use std::time::Instant;

use gpui::{
    Context, Div, Entity, FontWeight, IntoElement, Render, ScrollHandle, SharedString, Stateful,
    Subscription, Window, div, point, prelude::*, px,
};
use oldaw_core::engine_api::{
    CheckStatus, ConsoleState, DeviceId, DeviceInfo, DeviceState, PreflightCheck,
};
use oldaw_core::{SampleRate, TimelineMode};

use crate::assets::Icon;
use crate::components::{
    Button, ButtonVariant, Tone, card, check_option, choice, field_button, field_label, icon,
    numeric, stepper, view_header,
};
use crate::format;
use crate::model::actions::{CONSOLE_PROTOCOLS, ConsoleOption, PRE_RECORD_MAX_SECS};
use crate::model::{AppModel, Dialog};
use crate::theme::{color, radius, size, space, text};
use crate::views::{act, page_root};

/// Buffer sizes offered by the stepper.
const BUFFER_STEPS: [u32; 7] = [32, 64, 128, 256, 512, 1024, 2048];
/// Buffer size chosen when the user has not picked one.
const BUFFER_DEFAULT: u32 = 256;

/// The buffer sizes of [`BUFFER_STEPS`] a device supports.
pub fn buffer_options(range: Option<(u32, u32)>) -> Vec<u32> {
    let (min, max) = range.unwrap_or((BUFFER_STEPS[0], BUFFER_STEPS[BUFFER_STEPS.len() - 1]));
    let options: Vec<u32> = BUFFER_STEPS
        .iter()
        .copied()
        .filter(|b| (min..=max).contains(b))
        .collect();
    if options.is_empty() {
        vec![min]
    } else {
        options
    }
}

/// The option nearest to `wanted`.
pub fn nearest_buffer(options: &[u32], wanted: u32) -> u32 {
    options
        .iter()
        .copied()
        .min_by_key(|b| b.abs_diff(wanted))
        .unwrap_or(wanted)
}

/// "5.3 ms" for a buffer at a sample rate.
pub fn latency_label(buffer_frames: u32, sample_rate_hz: u32) -> String {
    format!(
        "{:.1} ms",
        buffer_frames as f64 * 1000.0 / sample_rate_hz.max(1) as f64
    )
}

/// "44.1 / 48 / 96 kHz".
pub fn rates_label(rates: &[u32]) -> String {
    if rates.is_empty() {
        return "unknown rates".to_string();
    }
    let list: Vec<String> = rates
        .iter()
        .map(|hz| {
            format::sample_rate_short(*hz)
                .trim_end_matches(" kHz")
                .to_string()
        })
        .collect();
    format!("{} kHz", list.join(" / "))
}

/// The sample rate offered for a device before the operator picks one: an explicit pick (or
/// the rate the device is open at), else the session's rate (the engine refuses a device that
/// runs at another rate than the open session), else the rate the device runs at right now
/// (an AoIP device follows its network clock), else 48 kHz, else the first one it supports.
/// A candidate the device does not support is skipped.
pub fn default_rate(picked: Option<u32>, session_rate: Option<u32>, info: &DeviceInfo) -> u32 {
    let supported = |hz: &u32| info.sample_rates.is_empty() || info.sample_rates.contains(hz);
    [picked, session_rate, info.current_sample_rate, Some(48_000)]
        .into_iter()
        .flatten()
        .find(supported)
        .or(info.sample_rates.first().copied())
        .unwrap_or(48_000)
}

pub struct SetupView {
    model: Entity<AppModel>,
    scroll: ScrollHandle,
    /// Device highlighted in the list (defaults to the open one).
    selected: Option<DeviceId>,
    /// Sample rate and buffer picked for the highlighted device.
    rate: Option<u32>,
    buffer: Option<u32>,
    _observe: Subscription,
}

impl SetupView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        let _observe = cx.observe(&model, |_, _, cx| cx.notify());
        SetupView {
            model,
            scroll: ScrollHandle::new(),
            selected: None,
            rate: None,
            buffer: None,
            _observe,
        }
    }

    fn page(&mut self, forward: bool, cx: &mut Context<Self>) {
        let page = (f32::from(self.scroll.bounds().size.height) - size::ROW_H).max(size::ROW_H);
        let max = f32::from(self.scroll.max_offset().height).max(0.0);
        let current = f32::from(self.scroll.offset().y);
        let target = if forward {
            current - page
        } else {
            current + page
        };
        self.scroll
            .set_offset(point(px(0.0), px(target.clamp(-max, 0.0))));
        cx.notify();
    }

    /// The highlighted device with the rate and buffer that would be opened.
    fn choice(&self, model: &AppModel) -> Option<(DeviceInfo, u32, u32)> {
        let open = model.device_config.as_ref();
        let wanted = self.selected.as_ref().or(open.map(|c| &c.device));
        let info = wanted
            .and_then(|id| model.devices.iter().find(|d| d.id == *id))
            .or_else(|| model.devices.first())?
            .clone();
        let is_open = open.is_some_and(|c| c.device == info.id);
        let open_rate = open.filter(|_| is_open).map(|c| c.sample_rate.hz());
        let session_rate = model.session.as_ref().map(|s| s.sample_rate.hz());
        let rate = default_rate(self.rate.or(open_rate), session_rate, &info);
        let options = buffer_options(info.buffer_frames_range);
        let open_buffer = open.filter(|_| is_open).and_then(|c| c.buffer_frames);
        let buffer = nearest_buffer(
            &options,
            self.buffer.or(open_buffer).unwrap_or(BUFFER_DEFAULT),
        );
        Some((info, rate, buffer))
    }

    fn step_buffer(&mut self, up: bool, cx: &mut Context<Self>) {
        let Some((info, _, buffer)) = self.choice(self.model.read(cx)) else {
            return;
        };
        let options = buffer_options(info.buffer_frames_range);
        let index = options.iter().position(|b| *b == buffer).unwrap_or(0);
        let next = if up {
            (index + 1).min(options.len() - 1)
        } else {
            index.saturating_sub(1)
        };
        self.buffer = Some(options[next]);
        cx.notify();
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        let Some((info, rate, buffer)) = self.choice(self.model.read(cx)) else {
            return;
        };
        let Ok(rate) = SampleRate::new(rate) else {
            return;
        };
        self.model.update(cx, |m, cx| {
            m.open_device(&info, rate, Some(buffer), Instant::now());
            cx.notify();
        });
    }

    fn device_row(
        &self,
        index: usize,
        info: &DeviceInfo,
        selected: bool,
        open: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = info.id.clone();
        div()
            .id(("device-row", index))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .h(px(size::ROW_H))
            .px(px(space::S3))
            .rounded(px(radius::CONTROL))
            .border_2()
            .border_color(if selected {
                color::ACCENT
            } else {
                color::BORDER
            })
            .bg(if selected {
                color::ACCENT_TINT
            } else {
                color::SURFACE_RAISED
            })
            .cursor_pointer()
            .active(|style| style.bg(color::SURFACE_PRESSED))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(id.clone());
                this.rate = None;
                this.buffer = None;
                cx.notify();
            }))
            .child(icon(
                if selected {
                    Icon::RadioOn
                } else {
                    Icon::RadioOff
                },
                size::ICON,
                if selected {
                    color::ACCENT
                } else {
                    color::TEXT_MUTED
                },
            ))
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
                            .child(SharedString::from(info.id.name.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S2))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(text::CAPTION))
                            .text_color(color::TEXT_MUTED)
                            .when(open, |line| {
                                line.child(icon(Icon::Check, size::ICON_SM, color::PLAY))
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(color::PLAY)
                                            .child("OPEN"),
                                    )
                            })
                            .child(format!(
                                "{} in / {} out · {}",
                                info.max_inputs,
                                info.max_outputs,
                                rates_label(&info.sample_rates)
                            )),
                    ),
            )
    }

    fn device_card(&self, model: &AppModel, cx: &Context<Self>) -> Div {
        let choice = self.choice(model);
        let open_id = model.device_config.as_ref().map(|c| &c.device);
        let mut body = card("Audio device");
        if model.devices.is_empty() {
            body = body.child(
                div()
                    .text_size(px(text::BODY))
                    .text_color(color::TEXT_MUTED)
                    .child("No audio devices found. Connect the interface or start the Dante driver, then refresh."),
            );
        }
        for (index, info) in model.devices.iter().enumerate() {
            let selected = choice.as_ref().is_some_and(|(c, _, _)| c.id == info.id);
            body =
                body.child(self.device_row(index, info, selected, open_id == Some(&info.id), cx));
        }
        if let Some((info, rate, buffer)) = choice {
            let options = buffer_options(info.buffer_frames_range);
            let index = options.iter().position(|b| *b == buffer).unwrap_or(0);
            let is_open = open_id == Some(&info.id);
            let unchanged = is_open
                && model.device_config.as_ref().is_some_and(|c| {
                    c.sample_rate.hz() == rate && c.buffer_frames.is_none_or(|b| b == buffer)
                });
            body = body
                .child(field_label("Sample rate"))
                // Explicit rows of two (no flex wrap): the card's height must not depend on
                // how a wrapping row is measured.
                .children(info.sample_rates.chunks(2).enumerate().map(|(row, pair)| {
                    div().flex().flex_row().gap(px(space::S2)).children(
                        pair.iter().enumerate().map(|(i, hz)| {
                            let hz = *hz;
                            choice_button(
                                ("device-rate", row * 2 + i),
                                format::sample_rate_short(hz),
                                hz == rate,
                            )
                            .min_width(size::DIALOG_BTN_MIN_W)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.rate = Some(hz);
                                    cx.notify();
                                },
                            ))
                        }),
                    )
                }))
                .child(field_label("Buffer"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(space::S3))
                        .child(stepper(
                            "device-buffer",
                            buffer.to_string(),
                            index > 0,
                            index + 1 < options.len(),
                            cx.listener(|this, _, _, cx| this.step_buffer(false, cx)),
                            cx.listener(|this, _, _, cx| this.step_buffer(true, cx)),
                        ))
                        .child(
                            numeric(format!("frames · {}", latency_label(buffer, rate)))
                                .text_size(px(text::CAPTION))
                                .text_color(color::TEXT_MUTED),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(space::S3))
                        .child(
                            Button::new("device-open")
                                .label(if is_open { "Apply" } else { "Open device" })
                                .icon(Icon::Check)
                                .variant(if unchanged {
                                    ButtonVariant::Neutral
                                } else {
                                    ButtonVariant::Accent
                                })
                                .disabled(unchanged)
                                .on_click(cx.listener(|this, _, _, cx| this.open_selected(cx))),
                        )
                        .child(
                            Button::new("device-close")
                                .label("Close device")
                                .disabled(model.status.device == DeviceState::Closed)
                                .on_click(act(&self.model, |m, now| m.close_device(now))),
                        ),
                )
                .child(
                    div().flex().flex_row().child(
                        Button::new("device-refresh")
                            .label("Refresh device list")
                            .icon(Icon::Refresh)
                            .on_click(act(&self.model, |m, _| m.refresh_devices())),
                    ),
                );
        }
        body
    }

    fn recording_card(&self, model: &AppModel) -> Div {
        let target = model.pre_record_target;
        let mode = model.session.as_ref().map(|s| s.timeline_mode);
        let sequential = match mode {
            Some(TimelineMode::Sequential { gap_secs }) => TimelineMode::Sequential { gap_secs },
            _ => TimelineMode::default(),
        };
        card("Recording")
            .child(field_label(
                "Pre-record (audio kept from before RECORD is pressed)",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S3))
                    .child(stepper(
                        "pre-record",
                        format!("{target} s"),
                        target > 0,
                        target < PRE_RECORD_MAX_SECS,
                        act(&self.model, |m, _| m.step_pre_record(false)),
                        act(&self.model, |m, _| m.step_pre_record(true)),
                    ))
                    .child(
                        numeric(format!(
                            "holding {:.0} s",
                            model.status.pre_record_secs.floor()
                        ))
                        .text_size(px(text::CAPTION))
                        .text_color(color::TEXT_MUTED),
                    ),
            )
            .child(field_label("Timeline mode (where a new take is placed)"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(space::S2))
                    .child(
                        choice_button(
                            "timeline-sequential",
                            "Sequential",
                            matches!(mode, Some(TimelineMode::Sequential { .. })),
                        )
                        .disabled(mode.is_none())
                        .on_click(act(&self.model, move |m, now| {
                            m.set_timeline_mode(sequential, now)
                        })),
                    )
                    .child(
                        choice_button(
                            "timeline-time-of-day",
                            "Time of day",
                            mode == Some(TimelineMode::TimeOfDay),
                        )
                        .disabled(mode.is_none())
                        .on_click(act(&self.model, |m, now| {
                            m.set_timeline_mode(TimelineMode::TimeOfDay, now)
                        })),
                    ),
            )
    }

    fn console_card(&self, model: &AppModel) -> Div {
        let draft = &model.console_draft;
        let enabled = model.console_enabled();
        let (state_icon, word, tone) = match model.status.console {
            ConsoleState::Disabled => (Icon::Console, "Off", Tone::Neutral),
            ConsoleState::Connecting => (Icon::Refresh, "Connecting", Tone::Info),
            ConsoleState::Connected => (Icon::Check, "Connected", Tone::Play),
            ConsoleState::Lost => (Icon::Alert, "Connection lost, retrying", Tone::Warning),
        };
        let host = if draft.host.is_empty() {
            String::new()
        } else {
            format!("{}:{}", draft.host, draft.port)
        };
        card("Console")
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S2))
                    .text_size(px(text::BODY))
                    .child(icon(state_icon, size::ICON, tone.on_surface()))
                    .child(div().flex_none().font_weight(FontWeight::BOLD).child(word))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(color::TEXT_MUTED)
                            .child(SharedString::from(model.console_description.clone())),
                    ),
            )
            .child(field_label("Protocol"))
            .child(
                div().flex().flex_row().gap(px(space::S2)).children(
                    CONSOLE_PROTOCOLS
                        .iter()
                        .enumerate()
                        .map(|(i, (id, label, _))| {
                            let id: &'static str = id;
                            choice_button(("console-protocol", i), *label, draft.protocol == id)
                                .on_click(act(&self.model, move |m, _| m.set_console_protocol(id)))
                        }),
                ),
            )
            .child(field_label("Host (tap to edit)"))
            .child(field_button(
                "console-host",
                host,
                "No host set",
                act(&self.model, |m, _| m.open_dialog(Dialog::ConsoleHost)),
            ))
            .child(div().flex().flex_row().child(if enabled {
                Button::new("console-disconnect")
                    .label("Disconnect")
                    .min_width(size::DIALOG_BTN_MIN_W)
                    .on_click(act(&self.model, |m, now| {
                        m.set_console_connected(false, now)
                    }))
            } else {
                Button::new("console-connect")
                    .label("Connect")
                    .variant(ButtonVariant::Accent)
                    .min_width(size::DIALOG_BTN_MIN_W)
                    .on_click(act(&self.model, |m, now| {
                        m.set_console_connected(true, now)
                    }))
            }))
            .child(field_label("Follow the console"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(space::S2))
                    .child(
                        check_option("console-sync-names", "Sync names", draft.sync_names)
                            .on_click(act(&self.model, |m, _| {
                                m.toggle_console_option(ConsoleOption::SyncNames)
                            })),
                    )
                    .child(
                        check_option("console-sync-colors", "Sync colours", draft.sync_colors)
                            .on_click(act(&self.model, |m, _| {
                                m.toggle_console_option(ConsoleOption::SyncColors)
                            })),
                    ),
            )
            .child(
                div().flex().flex_row().child(
                    check_option(
                        "console-scene-markers",
                        "Scene markers",
                        draft.scene_markers,
                    )
                    .on_click(act(&self.model, |m, _| {
                        m.toggle_console_option(ConsoleOption::SceneMarkers)
                    })),
                ),
            )
    }

    fn preflight_card(&self, model: &AppModel) -> Div {
        let mut body = card("Pre-flight").child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S3))
                .child(
                    Button::new("preflight-run")
                        .label("Run pre-flight")
                        .icon(Icon::Play)
                        .on_click(act(&self.model, |m, _| m.run_preflight())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(text::CAPTION))
                        .text_color(color::TEXT_MUTED)
                        .child(if model.preflight.is_empty() {
                            "Checks the device, disk and console before the show."
                        } else {
                            "Run again after changing anything."
                        }),
                ),
        );
        for check in &model.preflight {
            body = body.child(preflight_row(check));
        }
        body
    }
}

/// A choice button; a thin wrapper so the cards read like a form.
fn choice_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Button {
    choice(id, label, selected)
}

/// One pre-flight result: icon, the word PASS / WARN / FAIL, the check and its detail.
fn preflight_row(check: &PreflightCheck) -> Div {
    let (status_icon, word, tone) = match check.status {
        CheckStatus::Pass => (Icon::Check, "PASS", Tone::Play),
        CheckStatus::Warn => (Icon::Alert, "WARN", Tone::Warning),
        CheckStatus::Fail => (Icon::Critical, "FAIL", Tone::Critical),
    };
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(space::S2))
        .pt(px(space::S2))
        .border_t_1()
        .border_color(color::BORDER)
        .child(icon(status_icon, size::ICON, tone.on_surface()))
        .child(
            numeric(word)
                .flex_none()
                .w(px(space::S7))
                .text_size(px(text::BODY))
                .font_weight(FontWeight::BOLD)
                .text_color(tone.on_surface()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(text::BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(check.name.clone())),
                )
                .child(
                    div()
                        .text_size(px(text::CAPTION))
                        .text_color(color::TEXT_MUTED)
                        .child(SharedString::from(check.detail.clone())),
                ),
        )
}

impl Render for SetupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model_entity = self.model.clone();
        let model = model_entity.read(cx);
        let compact = f32::from(window.viewport_size().width) < size::COMPACT_BELOW_W;
        let summary = format::device_label(
            model.status.device,
            model.device_name(),
            model.status.sample_rate,
        );

        let (offset, max) = (
            f32::from(self.scroll.offset().y),
            f32::from(self.scroll.max_offset().height),
        );
        let scrollable = max > 0.5;
        let header = view_header("Setup", summary)
            .child(
                Button::new("setup-page-up")
                    .label("Page up")
                    .icon(Icon::ChevronUp)
                    .disabled(!scrollable || offset >= -0.5)
                    .on_click(cx.listener(|this, _, _, cx| this.page(false, cx))),
            )
            .child(
                Button::new("setup-page-down")
                    .label("Page down")
                    .icon(Icon::ChevronDown)
                    .disabled(!scrollable || -offset >= max - 0.5)
                    .on_click(cx.listener(|this, _, _, cx| this.page(true, cx))),
            );

        let column = || {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(space::S3))
        };
        let device = self.device_card(model, cx);
        let recording = self.recording_card(model);
        let console = self.console_card(model);
        let preflight = self.preflight_card(model);
        // The scroll container is itself the row of columns; `items_start` keeps every
        // column (and so every card) at its own height when another column is taller.
        let columns = div()
            .id("setup-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_row()
            .items_start()
            .gap(px(space::S3));
        let columns = if compact {
            columns
                .child(column().child(device).child(recording))
                .child(column().child(console).child(preflight))
        } else {
            columns
                .child(column().child(device))
                .child(column().child(recording).child(preflight))
                .child(column().child(console))
        };

        page_root().child(header).child(columns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_options_respect_the_device_range() {
        assert_eq!(
            buffer_options(Some((64, 2048))),
            vec![64, 128, 256, 512, 1024, 2048]
        );
        assert_eq!(buffer_options(Some((100, 300))), vec![128, 256]);
        assert_eq!(
            buffer_options(Some((48, 48))),
            vec![48],
            "odd fixed size is kept"
        );
        assert_eq!(buffer_options(None).len(), BUFFER_STEPS.len());
    }

    #[test]
    fn nearest_buffer_picks_an_offered_size() {
        let options = buffer_options(Some((64, 2048)));
        assert_eq!(nearest_buffer(&options, 256), 256);
        assert_eq!(nearest_buffer(&options, 300), 256);
        assert_eq!(nearest_buffer(&options, 16), 64);
        assert_eq!(nearest_buffer(&[], 16), 16);
    }

    #[test]
    fn labels() {
        assert_eq!(latency_label(256, 48_000), "5.3 ms");
        assert_eq!(latency_label(64, 96_000), "0.7 ms");
        assert_eq!(rates_label(&[44_100, 48_000, 96_000]), "44.1 / 48 / 96 kHz");
        assert_eq!(rates_label(&[]), "unknown rates");
    }

    #[test]
    fn default_rate_follows_pick_session_device_then_48k() {
        let info = |rates: &[u32], current: Option<u32>| DeviceInfo {
            id: DeviceId {
                backend: "sim".into(),
                name: "Sim 64".into(),
            },
            max_inputs: 64,
            max_outputs: 64,
            sample_rates: rates.to_vec(),
            current_sample_rate: current,
            buffer_frames_range: None,
            is_default_input: false,
            is_default_output: false,
        };
        let all = [44_100, 48_000, 88_200, 96_000];
        // Nothing known: 48 kHz, not the first rate in the list.
        assert_eq!(default_rate(None, None, &info(&all, None)), 48_000);
        // The device's running rate wins over 48 kHz, the session's over the device's,
        // an explicit pick over everything.
        assert_eq!(default_rate(None, None, &info(&all, Some(96_000))), 96_000);
        assert_eq!(
            default_rate(None, Some(44_100), &info(&all, Some(96_000))),
            44_100
        );
        assert_eq!(
            default_rate(Some(88_200), Some(44_100), &info(&all, Some(96_000))),
            88_200
        );
        // Unsupported candidates are skipped.
        assert_eq!(
            default_rate(Some(192_000), Some(176_400), &info(&all, None)),
            48_000
        );
        assert_eq!(default_rate(None, None, &info(&[44_100], None)), 44_100);
        assert_eq!(default_rate(None, Some(96_000), &info(&[], None)), 96_000);
    }
}
