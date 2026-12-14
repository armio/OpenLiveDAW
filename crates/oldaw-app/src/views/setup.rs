//! View 5, SETUP: audio device, recording options, console link and the pre-flight checks.
//!
//! Three columns of cards on a wide window, two on a narrow one; when the cards do not fit
//! the height the page scrolls with the [Page up] / [Page down] buttons in the header.

use std::time::Instant;

use gpui::{
    Context, Div, Entity, IntoElement, Render, ScrollHandle, SharedString, Stateful, Subscription,
    Window, div, point, prelude::*, px,
};
use oldaw_core::engine_api::{
    CheckStatus, ConsoleSearch, ConsoleSearchReason, ConsoleState, DeviceId, DeviceInfo,
    DeviceState, DiscoveredConsole, PreflightCheck,
};
use oldaw_core::{SampleRate, TimelineMode};

use crate::assets::Icon;
use crate::components::{
    Button, ButtonVariant, Tone, card, card_with_action, check_option, choice, field_button,
    field_label, helper_note, icon, numeric, stepper, view_header,
};
use crate::format;
use crate::model::actions::{CONSOLE_PROTOCOLS, ConsoleOption, PRE_RECORD_MAX_SECS};
use crate::model::{AppModel, Dialog};
use crate::theme::{color, font, radius, size, space, text, weight};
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

/// The sample rate offered for a device before the operator picks one: an explicit pick,
/// else the rate the device is running at right now (OpenLiveDAW never changes it, so it is
/// the only rate that can work), else the rate the device is open at, else the session's
/// rate, else 48 kHz, else the first one the device supports. A candidate the device does
/// not support is skipped.
pub fn default_rate(
    picked: Option<u32>,
    open_rate: Option<u32>,
    session_rate: Option<u32>,
    info: &DeviceInfo,
) -> u32 {
    let supported = |hz: &u32| info.sample_rates.is_empty() || info.sample_rates.contains(hz);
    [
        picked,
        info.current_sample_rate,
        open_rate,
        session_rate,
        Some(48_000),
    ]
    .into_iter()
    .flatten()
    .find(supported)
    .or(info.sample_rates.first().copied())
    .unwrap_or(48_000)
}

/// What the helper text under the Sample rate choices has to say about the chosen rate,
/// BEFORE the operator taps Open device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateAdvice {
    /// The running rate is not known and nothing speaks against the choice.
    Nothing,
    /// The choice is the rate the device is running at (and the session's, if one is open).
    Matches { hz: u32 },
    /// The device is running at `current`, the choice is another rate: opening will be
    /// refused, because OpenLiveDAW does not change a device's rate.
    DeviceRunsAt {
        chosen: u32,
        current: u32,
        session: Option<u32>,
    },
    /// The choice suits the device, but the open session has another rate. `current` is
    /// the rate the device is running at, when known.
    SessionDiffers {
        chosen: u32,
        session: u32,
        current: Option<u32>,
    },
}

/// Compare the chosen rate with the rate the device is running at and with the rate of the
/// open session. The device comes first: its rate cannot be changed from here.
pub fn rate_advice(chosen: u32, current: Option<u32>, session: Option<u32>) -> RateAdvice {
    match (current, session) {
        (Some(current), _) if current != chosen => RateAdvice::DeviceRunsAt {
            chosen,
            current,
            session,
        },
        (_, Some(session)) if session != chosen => RateAdvice::SessionDiffers {
            chosen,
            session,
            current,
        },
        (Some(hz), _) => RateAdvice::Matches { hz },
        (None, _) => RateAdvice::Nothing,
    }
}

/// One line for the highlighted device row when the choice will not work, so the problem is
/// said where the tap happened; the full helper text is beside the Sample rate choices.
pub fn rate_advice_flag(advice: RateAdvice) -> Option<String> {
    let khz = format::sample_rate_short;
    match advice {
        RateAdvice::Nothing | RateAdvice::Matches { .. } => None,
        RateAdvice::DeviceRunsAt { chosen, .. } => Some(format!(
            "Not running at {}: see Sample rate below",
            khz(chosen)
        )),
        RateAdvice::SessionDiffers { session, .. } => Some(format!(
            "Session is {}: see Sample rate below",
            khz(session)
        )),
    }
}

/// Where the operator changes a device's sample rate outside OpenLiveDAW.
pub fn rate_settings_place() -> &'static str {
    if cfg!(target_os = "macos") {
        "Audio MIDI Setup or on the console"
    } else {
        "the system's sound settings or on the console"
    }
}

/// The helper text for a [`RateAdvice`]: `(needs attention, headline, further lines)`.
/// Every case that will not work says what the device is running at and how to fix it.
pub fn rate_advice_text(
    advice: RateAdvice,
    device: &str,
    place: &str,
) -> Option<(bool, String, Vec<String>)> {
    let khz = format::sample_rate_short;
    match advice {
        RateAdvice::Nothing => None,
        RateAdvice::Matches { hz } => Some((
            false,
            format!("{} is the rate {device} is running at now.", khz(hz)),
            Vec::new(),
        )),
        RateAdvice::DeviceRunsAt {
            chosen,
            current,
            session,
        } => {
            let mut lines =
                vec!["OpenLiveDAW does not change the sample rate of a device.".to_string()];
            let set_device = |hz: u32| format!("set the device to {} in {place}", khz(hz));
            match session {
                // The device and the session agree: the choice is the odd one out.
                None => lines.push(format!(
                    "Choose {} here, or {} and tap Refresh devices.",
                    khz(current),
                    set_device(chosen)
                )),
                Some(session) if session == current => {
                    lines.push(format!(
                        "Choose {} here: the open session is {} too.",
                        khz(current),
                        khz(session)
                    ));
                    lines.push(format!(
                        "To record at {}, {}, tap Refresh devices and create a new session at \
                         that rate.",
                        khz(chosen),
                        set_device(chosen)
                    ));
                }
                // The session wants the chosen rate: only the device can give way.
                Some(session) if session == chosen => {
                    lines.push(format!(
                        "The open session is {}: {} and tap Refresh devices.",
                        khz(session),
                        set_device(session)
                    ));
                    lines.push(format!(
                        "Or choose {} here and create a new session at that rate.",
                        khz(current)
                    ));
                }
                Some(session) => lines.push(format!(
                    "The open session is {}: {}, tap Refresh devices and choose {} here.",
                    khz(session),
                    set_device(session),
                    khz(session)
                )),
            }
            Some((
                true,
                format!(
                    "{device} is running at {}, not {}.",
                    khz(current),
                    khz(chosen)
                ),
                lines,
            ))
        }
        RateAdvice::SessionDiffers {
            chosen,
            session,
            current,
        } => {
            let (headline, fix) = match current {
                Some(current) => (
                    format!(
                        "{device} is running at {}, but the open session is {}.",
                        khz(current),
                        khz(session)
                    ),
                    format!(
                        "Set the device to {} in {place} and tap Refresh devices, or create a \
                         new session at {}.",
                        khz(session),
                        khz(chosen)
                    ),
                ),
                None => (
                    format!("The open session is {}, not {}.", khz(session), khz(chosen)),
                    format!(
                        "Choose {} here, or create a new session at {}.",
                        khz(session),
                        khz(chosen)
                    ),
                ),
            };
            Some((
                true,
                headline,
                vec![
                    "A device can only be opened at the rate of the open session.".to_string(),
                    fix,
                ],
            ))
        }
    }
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
        let rate = default_rate(self.rate, open_rate, session_rate, &info);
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
        flag: Option<String>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let id = info.id.clone();
        div()
            .id(("device-row", index))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .min_h(px(size::ROW_H))
            .px(px(space::S3))
            .py(px(space::S2))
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
                    .gap(px(space::S1))
                    // The whole name, wrapped if need be: two devices may differ only in
                    // the last characters ("Loopback Audio" / "Loopback Audio 2").
                    .child(
                        div()
                            .text_size(px(text::LABEL))
                            .line_height(px(text::LABEL * text::LEADING_TIGHT))
                            .font_weight(weight::NAME)
                            .child(SharedString::from(info.id.name.clone())),
                    )
                    // What the device is doing NOW, apart from what it could do.
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S2))
                            .child(running_rate_chip(info.current_sample_rate))
                            .when(open, |line| {
                                line.child(icon(Icon::Check, size::ICON_SM, color::PLAY))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(text::CAPTION))
                                            .font_family(font::CAPS)
                                            .font_weight(weight::STRONG)
                                            .text_color(color::PLAY)
                                            .child("OPEN"),
                                    )
                            }),
                    )
                    // Channel counts and rates only on the chosen row, so that four or five
                    // devices still leave the rate choice and its note on screen.
                    .when(selected, |rows| {
                        rows.child(
                            div()
                                .text_size(px(text::CAPTION))
                                .line_height(px(text::CAPTION * text::LEADING))
                                .text_color(color::TEXT_MUTED)
                                .child(format!(
                                    "{} in / {} out · can run at {}",
                                    info.max_inputs,
                                    info.max_outputs,
                                    rates_label(&info.sample_rates)
                                )),
                        )
                    })
                    .children(flag.map(|flag| {
                        div()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(space::S1))
                            .text_size(px(text::CAPTION))
                            .line_height(px(size::ICON_SM))
                            .font_weight(weight::STRONG)
                            .child(icon(Icon::Alert, size::ICON_SM, color::WARNING))
                            .child(div().flex_1().min_w_0().child(flag))
                    })),
            )
    }

    fn device_card(&self, model: &AppModel, cx: &Context<Self>) -> Div {
        let choice = self.choice(model);
        let open_id = model.device_config.as_ref().map(|c| &c.device);
        // Refresh is always there, also when the list is empty: the rate of a device (and
        // the list itself) can change outside the app.
        let mut body = card_with_action(
            "Audio device",
            Button::new("device-refresh")
                .label("Refresh devices")
                .icon(Icon::Refresh)
                .on_click(act(&self.model, |m, _| m.refresh_devices())),
        );
        if model.devices.is_empty() {
            body = body.child(
                div()
                    .text_size(px(text::BODY))
                    .text_color(color::TEXT_MUTED)
                    .child("No audio devices found. Connect the interface or start the Dante driver, then tap Refresh devices."),
            );
        }
        let session_rate = model.session.as_ref().map(|s| s.sample_rate.hz());
        let advice = choice
            .as_ref()
            .map(|(info, rate, _)| rate_advice(*rate, info.current_sample_rate, session_rate));
        for (index, info) in model.devices.iter().enumerate() {
            let selected = choice.as_ref().is_some_and(|(c, _, _)| c.id == info.id);
            let flag = advice.filter(|_| selected).and_then(rate_advice_flag);
            let open = open_id == Some(&info.id);
            body = body.child(self.device_row(index, info, selected, open, flag, cx));
        }
        if let Some((info, rate, buffer)) = choice {
            let options = buffer_options(info.buffer_frames_range);
            let index = options.iter().position(|b| *b == buffer).unwrap_or(0);
            let is_open = open_id == Some(&info.id);
            let unchanged = is_open
                && model.device_config.as_ref().is_some_and(|c| {
                    c.sample_rate.hz() == rate && c.buffer_frames.is_none_or(|b| b == buffer)
                });
            let advice = rate_advice(rate, info.current_sample_rate, session_rate);
            let note = rate_advice_text(advice, &info.id.name, rate_settings_place()).map(
                |(attention, headline, lines)| {
                    helper_note(
                        if attention { Tone::Warning } else { Tone::Play },
                        headline,
                        lines,
                    )
                },
            );
            let running = info.current_sample_rate;
            body = body
                // Said before Open device is tapped, and it stays as long as it is true. It
                // sits right under the list, so it is on screen with four or five devices.
                .children(note)
                .child(field_label("Sample rate"))
                // Explicit rows of two (no flex wrap): the card's height must not depend on
                // how a wrapping row is measured.
                .children(info.sample_rates.chunks(2).enumerate().map(|(row, pair)| {
                    div().flex().flex_row().gap(px(space::S2)).children(
                        pair.iter().enumerate().map(|(i, hz)| {
                            let hz = *hz;
                            choice_button(
                                ("device-rate", row * 2 + i),
                                // The rate the device is running at says so on its button.
                                if running == Some(hz) {
                                    format!("{} · now", format::sample_rate_short(hz))
                                } else {
                                    format::sample_rate_short(hz)
                                },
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
            .child(
                div()
                    .text_size(px(text::BODY))
                    .line_height(px(text::BODY * text::LEADING))
                    .text_color(color::TEXT_MUTED)
                    .child(format::TIMELINE_MODE_HELP),
            )
            .children(model.takes_out_of_place_hint().map(|hint| {
                div()
                    .text_size(px(text::BODY))
                    .line_height(px(text::BODY * text::LEADING))
                    .text_color(color::TEXT_MUTED)
                    .child(hint)
            }))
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
        // The port only when it is not the protocol's own (keeps the address readable).
        let default_port = CONSOLE_PROTOCOLS
            .iter()
            .find(|p| p.0 == draft.protocol)
            .map(|p| p.2);
        let host = if draft.host.is_empty() {
            String::new()
        } else if default_port == Some(draft.port) {
            draft.host.clone()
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
                    .child(div().flex_none().font_weight(weight::NAME).child(word)),
            )
            // The link's own sentence: model, firmware, address, or why it cannot connect.
            .when(!model.console_description.is_empty(), |card| {
                card.child(
                    div()
                        .text_size(px(text::CAPTION))
                        .line_height(px(text::CAPTION * text::LEADING))
                        .text_color(color::TEXT_MUTED)
                        .child(SharedString::from(model.console_description.clone())),
                )
            })
            // One protocol today (Yamaha RCP): no choice to show.
            .when(CONSOLE_PROTOCOLS.len() > 1, |card| {
                card.child(field_label("Protocol")).child(
                    div().flex().flex_row().gap(px(space::S2)).children(
                        CONSOLE_PROTOCOLS
                            .iter()
                            .enumerate()
                            .map(|(i, (id, label, _))| {
                                let id: &'static str = id;
                                choice_button(("console-protocol", i), *label, draft.protocol == id)
                                    .on_click(act(&self.model, move |m, _| {
                                        m.set_console_protocol(id)
                                    }))
                            }),
                    ),
                )
            })
            .child(field_label("Host (tap to edit)"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S2))
                    .child(
                        field_button(
                            "console-host",
                            host,
                            "No host set",
                            act(&self.model, |m, _| m.open_dialog(Dialog::ConsoleHost)),
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        Button::new("console-find")
                            .label("Find console")
                            .icon(Icon::Console)
                            .disabled(model.console_search.as_ref().is_some_and(|s| s.searching))
                            .on_click(act(&self.model, |m, _| m.find_consoles())),
                    ),
            )
            .when_some(model.console_search.as_ref(), |card, search| {
                card.child(self.console_search_block(search))
            })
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
                        check_option("console-sync-colors", "Sync colors", draft.sync_colors)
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

    /// Progress and results of "Find console", under the host field.
    fn console_search_block(&self, search: &ConsoleSearch) -> Div {
        let mut block = div().flex().flex_col().gap(px(space::S2));
        let headline = match (search.searching, search.reason, search.found.len()) {
            (true, ..) => Some(search_progress(search.networks.len())),
            (false, ConsoleSearchReason::Reconnect, n) => Some(format!(
                "The saved console answers at {n} addresses. Tap the one to use."
            )),
            (false, ConsoleSearchReason::Quiet, 1) => {
                Some("A console answered on this network. Tap it to connect.".into())
            }
            (false, _, 0) => None,
            (false, _, 1) => Some("1 console found. Tap it to connect.".into()),
            (false, _, n) => Some(format!("{n} consoles found. Tap one to connect.")),
        };
        if let Some(headline) = headline {
            block = block.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(space::S2))
                    .when(search.searching, |row| {
                        row.child(icon(Icon::Refresh, size::ICON, Tone::Info.on_surface()))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(text::BODY))
                            .line_height(px(text::BODY * text::LEADING))
                            .child(SharedString::from(headline)),
                    )
                    .child(if search.searching {
                        Button::new("console-search-cancel")
                            .label("Cancel")
                            .on_click(act(&self.model, |m, _| m.cancel_console_search()))
                    } else {
                        Button::new("console-search-close")
                            .label("Close")
                            .icon(Icon::Close)
                            .on_click(act(&self.model, |m, _| m.close_console_search()))
                    }),
            );
        }
        for (i, found) in search.found.iter().enumerate() {
            block = block.child(
                found_row(i, found).on_click(act(&self.model, move |m, now| {
                    m.choose_found_console(i, now)
                })),
            );
        }
        if !search.searching && search.found.is_empty() {
            block = block
                .child(helper_note(
                    Tone::Warning,
                    "No console answered.",
                    vec![
                        "The Mac and the console are on different networks: their addresses \
                         must start with the same three numbers, for example 192.168.0.10 and \
                         192.168.0.128."
                            .into(),
                        "The console is set to DHCP but nothing on the cable hands out \
                         addresses: give it a fixed address in SETUP > NETWORK > For Mixer \
                         Control."
                            .into(),
                        "The cable or the switch: check that the network lights are on at \
                         both ends."
                            .into(),
                        "Step by step help: docs/console-yamaha.md, section 1.".into(),
                    ],
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(space::S2))
                        .child(
                            Button::new("console-search-again")
                                .label("Search again")
                                .icon(Icon::Refresh)
                                .on_click(act(&self.model, |m, _| m.find_consoles())),
                        )
                        .child(
                            Button::new("console-search-close-empty")
                                .label("Close")
                                .on_click(act(&self.model, |m, _| m.close_console_search())),
                        ),
                );
        }
        block
    }

    fn preflight_card(&self, model: &AppModel) -> Div {
        // A result belongs to the session, folder, device, rate, inputs and arming it was
        // measured with; when one of them changes it is marked out of date with the reason,
        // so an old pass never reads as the current state.
        let outdated = model.preflight_outdated();
        let stale = !outdated.is_empty();
        let mut body = card("Pre-flight").child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space::S3))
                .child(
                    Button::new("preflight-run")
                        .label(if stale {
                            "Check again"
                        } else {
                            "Run pre-flight"
                        })
                        .icon(if stale { Icon::Refresh } else { Icon::Play })
                        .variant(if stale {
                            ButtonVariant::Accent
                        } else {
                            ButtonVariant::Neutral
                        })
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
                        } else if stale {
                            "The result below is from before these changes."
                        } else {
                            "Still describes the current setup."
                        }),
                ),
        );
        if stale {
            body = body.child(helper_note(
                Tone::Warning,
                "Out of date: check again.",
                vec![format!("Since it ran, {}.", outdated.join("; "))],
            ));
        }
        for check in &model.preflight {
            body = body.child(preflight_row(check).when(stale, |row| row.opacity(0.6)));
        }
        body
    }
}

/// The rate a device is running at right now, as a labelled chip ("Now 48 kHz"), so it
/// cannot be mistaken for the list of rates the device supports.
fn running_rate_chip(current: Option<u32>) -> Div {
    let chip = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::S1))
        .h(px(space::S5))
        .px(px(space::S2))
        .rounded(px(radius::PILL))
        .border_1()
        .text_size(px(text::CAPTION))
        .line_height(px(text::caps_line(text::CAPTION, space::S5 - 2.0)))
        .font_weight(weight::STRONG)
        .whitespace_nowrap();
    match current {
        Some(hz) => chip
            .bg(color::SURFACE_SUNKEN)
            .border_color(color::TEXT_MUTED)
            .text_color(color::TEXT)
            .child(format!("Now {}", format::sample_rate_short(hz))),
        None => chip
            .border_color(color::BORDER)
            .text_color(color::TEXT_MUTED)
            .child("Rate now: not reported"),
    }
}

/// A choice button; a thin wrapper so the cards read like a form.
/// "Searching 2 networks…".
pub fn search_progress(networks: usize) -> String {
    match networks {
        0 => "Searching for consoles…".into(),
        1 => "Searching 1 network…".into(),
        n => format!("Searching {n} networks…"),
    }
}

/// One found console: a full-width row (64 px) that connects to it when tapped.
fn found_row(index: usize, found: &DiscoveredConsole) -> Stateful<Div> {
    // "DM5 Compact · 169.254.145.212", then "firmware V2.00 · ..." on the line below so
    // the address never breaks in a narrow card.
    let mut title = format!("{} · {}", found.model, found.host);
    if found.port != CONSOLE_PROTOCOLS[0].2 {
        title.push_str(&format!(":{}", found.port));
    }
    let mut details: Vec<String> = Vec::new();
    if let Some(v) = &found.firmware {
        details.push(format!("firmware {v}"));
    }
    if let Some(name) = &found.device_name {
        details.push(format!("Name \"{name}\""));
    }
    if found.matches_saved {
        details.push("The console saved in this session".into());
    }
    if let Some(iface) = &found.interface {
        details.push(format!("found on {iface}"));
    }
    div()
        .id(("console-found", index))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S3))
        .min_h(px(size::ROW_H))
        .px(px(space::S4))
        .py(px(space::S2))
        .rounded(px(radius::CONTROL))
        .border_2()
        .border_color(color::BORDER)
        .bg(color::SURFACE_RAISED)
        .cursor_pointer()
        .active(|style| style.bg(color::SURFACE_PRESSED))
        .child(icon(Icon::Console, size::ICON, color::TEXT))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(text::LABEL))
                        .font_weight(weight::NAME)
                        .child(SharedString::from(title)),
                )
                .when(!details.is_empty(), |col| {
                    col.child(
                        div()
                            .text_size(px(text::BODY))
                            .text_color(color::TEXT_MUTED)
                            .child(SharedString::from(details.join(" · "))),
                    )
                }),
        )
        .child(
            div()
                .flex_none()
                .text_size(px(text::BODY))
                .font_weight(weight::NAME)
                .text_color(color::ACCENT)
                .child("Connect"),
        )
        .child(icon(Icon::ChevronRight, size::ICON, color::ACCENT))
}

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
            div()
                .flex_none()
                .w(px(space::S7 + space::S2))
                .whitespace_nowrap()
                .text_size(px(text::BODY))
                .font_family(font::CAPS)
                .font_weight(weight::STRONG)
                .text_color(tone.on_surface())
                .child(word),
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
                        .font_weight(weight::NAME)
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

/// Height the toast stack covers above the transport bar, with a little air: nothing
/// while there are no toasts. A toast is one control high, more when its text wraps.
fn toast_room(toasts: usize) -> f32 {
    if toasts == 0 {
        0.0
    } else {
        toasts as f32 * (size::CONTROL_H * 1.5 + space::S2) + space::S3
    }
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

        // Toasts float over the bottom of the page. Room under every column lets the page
        // scroll its last buttons (Close device, after a refused open) clear of them.
        let toast_room = toast_room(model.toasts.len());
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
        let room = || div().flex_none().h(px(toast_room));
        let columns = if compact {
            columns
                .child(column().child(device).child(recording).child(room()))
                .child(column().child(console).child(preflight).child(room()))
        } else {
            columns
                .child(column().child(device).child(room()))
                .child(column().child(recording).child(preflight).child(room()))
                .child(column().child(console).child(room()))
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
    fn default_rate_follows_pick_device_open_session_then_48k() {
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
        assert_eq!(default_rate(None, None, None, &info(&all, None)), 48_000);
        // Selecting a device pre-selects the rate it is running at: before the session's
        // rate and before the rate it was opened at (it may have been changed outside).
        assert_eq!(
            default_rate(None, None, None, &info(&all, Some(96_000))),
            96_000
        );
        assert_eq!(
            default_rate(None, Some(48_000), Some(44_100), &info(&all, Some(96_000))),
            96_000
        );
        // Running rate unknown: the rate it is open at, then the session's.
        assert_eq!(
            default_rate(None, Some(88_200), Some(44_100), &info(&all, None)),
            88_200
        );
        assert_eq!(
            default_rate(None, None, Some(44_100), &info(&all, None)),
            44_100
        );
        // An explicit pick wins over everything.
        assert_eq!(
            default_rate(Some(88_200), None, Some(44_100), &info(&all, Some(96_000))),
            88_200
        );
        // Unsupported candidates are skipped.
        assert_eq!(
            default_rate(Some(192_000), None, Some(176_400), &info(&all, None)),
            48_000
        );
        assert_eq!(
            default_rate(None, None, None, &info(&[44_100], None)),
            44_100
        );
        assert_eq!(
            default_rate(None, None, Some(96_000), &info(&[], None)),
            96_000
        );
    }

    #[test]
    fn rate_advice_detects_device_and_session_mismatches() {
        use RateAdvice::*;
        // Running rate unknown, no session (or the same rate): nothing to say.
        assert_eq!(rate_advice(48_000, None, None), Nothing);
        assert_eq!(rate_advice(48_000, None, Some(48_000)), Nothing);
        // The choice is what the device runs at.
        assert_eq!(
            rate_advice(48_000, Some(48_000), None),
            Matches { hz: 48_000 }
        );
        assert_eq!(
            rate_advice(48_000, Some(48_000), Some(48_000)),
            Matches { hz: 48_000 }
        );
        // The owner's case: 96 kHz chosen, the device runs at 48 kHz.
        assert_eq!(
            rate_advice(96_000, Some(48_000), None),
            DeviceRunsAt {
                chosen: 96_000,
                current: 48_000,
                session: None
            }
        );
        // The device comes first even when the session agrees with the choice.
        assert_eq!(
            rate_advice(96_000, Some(48_000), Some(96_000)),
            DeviceRunsAt {
                chosen: 96_000,
                current: 48_000,
                session: Some(96_000)
            }
        );
        // The choice suits the device but not the open session.
        assert_eq!(
            rate_advice(96_000, Some(96_000), Some(48_000)),
            SessionDiffers {
                chosen: 96_000,
                session: 48_000,
                current: Some(96_000)
            }
        );
        assert_eq!(
            rate_advice(96_000, None, Some(48_000)),
            SessionDiffers {
                chosen: 96_000,
                session: 48_000,
                current: None
            }
        );
    }

    #[test]
    fn rate_advice_text_says_what_runs_and_both_ways_to_fix_it() {
        let place = "Audio MIDI Setup or on the console";
        let text = |advice| rate_advice_text(advice, "Loopback Audio", place);
        assert_eq!(text(RateAdvice::Nothing), None);
        let (attention, headline, lines) = text(RateAdvice::Matches { hz: 48_000 }).unwrap();
        assert!(!attention && lines.is_empty());
        assert_eq!(
            headline,
            "48 kHz is the rate Loopback Audio is running at now."
        );

        let (attention, headline, lines) = text(RateAdvice::DeviceRunsAt {
            chosen: 96_000,
            current: 48_000,
            session: None,
        })
        .unwrap();
        assert!(attention);
        assert_eq!(headline, "Loopback Audio is running at 48 kHz, not 96 kHz.");
        assert_eq!(
            lines,
            vec![
                "OpenLiveDAW does not change the sample rate of a device.".to_string(),
                "Choose 48 kHz here, or set the device to 96 kHz in Audio MIDI Setup or on the \
                 console and tap Refresh devices."
                    .to_string(),
            ]
        );

        // With a session open the advice never sends the operator into the other refusal.
        let joined = |advice| text(advice).unwrap().2.join(" ");
        let same_as_device = joined(RateAdvice::DeviceRunsAt {
            chosen: 96_000,
            current: 48_000,
            session: Some(48_000),
        });
        assert!(same_as_device.contains("Choose 48 kHz here: the open session is 48 kHz too."));
        assert!(same_as_device.contains("create a new session"));
        let same_as_choice = joined(RateAdvice::DeviceRunsAt {
            chosen: 96_000,
            current: 48_000,
            session: Some(96_000),
        });
        assert!(same_as_choice.contains("The open session is 96 kHz: set the device to 96 kHz"));
        assert!(same_as_choice.contains("Or choose 48 kHz here and create a new session"));
        let third = joined(RateAdvice::DeviceRunsAt {
            chosen: 96_000,
            current: 48_000,
            session: Some(44_100),
        });
        assert!(third.contains("set the device to 44.1 kHz"));
        assert!(third.contains("choose 44.1 kHz here"));

        let (attention, headline, lines) = text(RateAdvice::SessionDiffers {
            chosen: 96_000,
            session: 48_000,
            current: Some(96_000),
        })
        .unwrap();
        assert!(attention);
        assert_eq!(
            headline,
            "Loopback Audio is running at 96 kHz, but the open session is 48 kHz."
        );
        assert!(lines[1].contains("Set the device to 48 kHz in Audio MIDI Setup"));
        assert!(lines[1].contains("create a new session at 96 kHz"));
        let (_, headline, lines) = text(RateAdvice::SessionDiffers {
            chosen: 96_000,
            session: 48_000,
            current: None,
        })
        .unwrap();
        assert_eq!(headline, "The open session is 48 kHz, not 96 kHz.");
        assert!(lines[1].starts_with("Choose 48 kHz here"));

        // No message uses a raw "48000 Hz".
        for advice in [
            RateAdvice::Matches { hz: 44_100 },
            RateAdvice::DeviceRunsAt {
                chosen: 88_200,
                current: 44_100,
                session: Some(48_000),
            },
        ] {
            let (_, headline, lines) = text(advice).unwrap();
            assert!(!format!("{headline} {}", lines.join(" ")).contains("00 Hz"));
        }
    }

    #[test]
    fn the_row_flag_appears_only_when_the_choice_will_not_work() {
        assert_eq!(rate_advice_flag(RateAdvice::Nothing), None);
        assert_eq!(rate_advice_flag(RateAdvice::Matches { hz: 48_000 }), None);
        assert_eq!(
            rate_advice_flag(rate_advice(96_000, Some(48_000), None)).as_deref(),
            Some("Not running at 96 kHz: see Sample rate below")
        );
        assert_eq!(
            rate_advice_flag(rate_advice(96_000, Some(96_000), Some(48_000))).as_deref(),
            Some("Session is 48 kHz: see Sample rate below")
        );
    }
}
