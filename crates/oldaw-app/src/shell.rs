//! The application shell: window chrome layout, the UI tick, dialogs, the alert banner, the
//! toast host and the keyboard accelerators.

use std::time::{Duration, Instant};

use gpui::{
    AnyView, App, Context, Div, Entity, FocusHandle, Focusable, IntoElement, KeyBinding, Render,
    SharedString, StyleRefinement, Subscription, Window, actions, div, prelude::*, px,
};
use oldaw_core::FrameRate;
use oldaw_core::engine_api::Severity;

use crate::assets::Icon;
use crate::chrome::{ClockView, NavRail, StatusCluster, TopLeft, TransportBar};
use crate::components::{
    BannerBar, Button, ButtonVariant, DialogFrame, ToastCard, Tone, choice, color_swatch,
    field_label, numeric, stepper,
};
use crate::file_dialog::{self, Pick};
use crate::format;
use crate::model::actions::{
    NEW_SESSION_MAX_TRACKS, NEW_SESSION_RATES, TRACK_COLOR_COLUMNS, TRACK_COLORS, track_color_name,
};
use crate::model::{AppModel, Dialog, ToastTone, ViewId};
use crate::text_input::{TextInput, TextInputEvent};
use crate::theme::{color, font, size, space, text};
use crate::views::arrange::ArrangeView;
use crate::views::meters::MetersView;
use crate::views::session::SessionView;
use crate::views::setup::SetupView;

actions!(
    oldaw,
    [
        /// Space bar: play or stop playback. Never stops a recording.
        PlayStop,
        /// Drop a marker at the current position.
        AddMarker,
        /// Escape: the safe choice of the open dialog.
        Dismiss,
        ShowMeters,
        ShowTracks,
        ShowSession,
        ShowSetup,
        /// Tab / Shift-Tab: move the keyboard focus between the parts of a view that take it
        /// (the take list and the file list of the Session view).
        FocusNext,
        FocusPrev,
    ]
);

/// Key context of the shell's root element.
const KEY_CONTEXT: &str = "Shell";
/// Key context while a text dialog is open: the single-key accelerators (space, m) are off
/// so that they can be typed.
const KEY_CONTEXT_EDITING: &str = "ShellEditing";

/// If no frame arrives for this long (window hidden, display asleep) a timer keeps draining
/// engine events.
const FALLBACK_TICK: Duration = Duration::from_millis(250);

/// Register the keyboard accelerators. They only ever duplicate visible controls, and no
/// single key stops a recording.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("space", PlayStop, ctx),
        KeyBinding::new("m", AddMarker, ctx),
        KeyBinding::new("escape", Dismiss, ctx),
        KeyBinding::new("cmd-1", ShowMeters, ctx),
        KeyBinding::new("cmd-2", ShowTracks, ctx),
        KeyBinding::new("cmd-3", ShowSession, ctx),
        KeyBinding::new("cmd-4", ShowSetup, ctx),
        KeyBinding::new("ctrl-1", ShowMeters, ctx),
        KeyBinding::new("ctrl-2", ShowTracks, ctx),
        KeyBinding::new("ctrl-3", ShowSession, ctx),
        KeyBinding::new("ctrl-4", ShowSetup, ctx),
        KeyBinding::new("tab", FocusNext, ctx),
        KeyBinding::new("shift-tab", FocusPrev, ctx),
        // The text field handles Escape itself while it has the focus; this covers the rest.
        KeyBinding::new("escape", Dismiss, Some(KEY_CONTEXT_EDITING)),
    ]);
}

pub struct Shell {
    model: Entity<AppModel>,
    focus: FocusHandle,
    top_left: Entity<TopLeft>,
    clock: Entity<ClockView>,
    status: Entity<StatusCluster>,
    nav: Entity<NavRail>,
    transport: Entity<TransportBar>,
    meters: Entity<MetersView>,
    tracks: Entity<ArrangeView>,
    session: Entity<SessionView>,
    setup: Entity<SetupView>,
    /// The one text field, shared by every text dialog.
    input: Entity<TextInput>,
    /// The dialog the text field was last prepared for.
    prepared_dialog: Option<Dialog>,
    last_tick: Instant,
    /// Reuse the chrome's previous paint when it did not change (off for debugging with
    /// `OLDAW_NO_VIEW_CACHE=1`).
    cache_chrome: bool,
    _observe_model: Subscription,
}

impl Shell {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);

        // Closing the window while recording must never silently end the take.
        let close_model = model.clone();
        window.on_window_should_close(cx, move |_window, cx| {
            close_model.update(cx, |m, cx| {
                cx.notify();
                m.request_quit(Instant::now())
            })
        });

        let input = cx.new(|cx| TextInput::new("", cx));
        let shell = Shell {
            focus,
            top_left: cx.new(|cx| TopLeft::new(model.clone(), cx)),
            clock: cx.new(|_| ClockView::new(model.clone())),
            status: cx.new(|cx| StatusCluster::new(model.clone(), cx)),
            nav: cx.new(|cx| NavRail::new(model.clone(), cx)),
            transport: cx.new(|cx| TransportBar::new(model.clone(), cx)),
            meters: cx.new(|cx| MetersView::new(model.clone(), cx)),
            tracks: cx.new(|cx| ArrangeView::new(model.clone(), cx)),
            session: cx.new(|cx| SessionView::new(model.clone(), cx)),
            setup: cx.new(|cx| SetupView::new(model.clone(), cx)),
            input: input.clone(),
            prepared_dialog: None,
            last_tick: Instant::now(),
            cache_chrome: std::env::var_os("OLDAW_NO_VIEW_CACHE").is_none(),
            _observe_model: cx.observe_in(&model, window, |this, _, window, cx| {
                this.sync_text_dialog(window, cx);
                cx.notify();
            }),
            model,
        };
        cx.subscribe_in(
            &input,
            window,
            |this, _, event: &TextInputEvent, _, cx| match event {
                TextInputEvent::Submitted(_) => this.submit_text(cx),
                TextInputEvent::Cancelled => this.act(cx, |m, _| {
                    m.dismiss_dialog();
                }),
            },
        )
        .detach();
        shell.schedule_frame_tick(window, cx);

        // Keep draining engine events when the platform delivers no frames.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(FALLBACK_TICK).await;
                let alive = this.update(cx, |shell, cx| {
                    if shell.last_tick.elapsed() >= FALLBACK_TICK {
                        shell.tick(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        shell
    }

    /// Run [`Shell::tick`] on every display frame. Frame callbacks run before the frame is
    /// drawn, so views rendered in the same frame see fresh meters.
    fn schedule_frame_tick(&self, window: &Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            if let Some(shell) = this.upgrade() {
                shell.update(cx, |shell, cx| {
                    shell.tick(cx);
                    shell.schedule_frame_tick(window, cx);
                });
            }
        });
    }

    /// One UI tick: the model drains engine events, reads status and meters; then exactly
    /// the parts whose content changed are marked dirty.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.last_tick = now;
        let outcome = self.model.update(cx, |m, cx| {
            let outcome = m.tick(now);
            if outcome.chrome_changed {
                cx.notify();
            }
            outcome
        });
        if outcome.clock_changed {
            self.clock.update(cx, |_, cx| cx.notify());
            // The take list shows the growing length of the running take: once a second.
            let model = self.model.read(cx);
            if model.view == ViewId::Session && model.is_recording() {
                self.session.update(cx, |_, cx| cx.notify());
            }
        }
    }

    /// When a text dialog opens, load its text into the field and give it the keyboard;
    /// when it closes, give the keyboard back to the shell.
    fn sync_text_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        // The New session dialog changes its own parameters without being a new dialog.
        let same = match (&model.dialog, &self.prepared_dialog) {
            (Some(Dialog::NewSession { .. }), Some(Dialog::NewSession { .. })) => true,
            (a, b) => a == b,
        };
        if same {
            return;
        }
        self.prepared_dialog = model.dialog.clone();
        if model.dialog.as_ref().is_some_and(Dialog::has_text_field) {
            let (initial, placeholder) = (model.dialog_initial_text(), model.dialog_placeholder());
            self.input
                .update(cx, |input, cx| input.reset(initial, placeholder, cx));
            let handle = self.input.focus_handle(cx);
            window.focus(&handle);
        } else {
            window.focus(&self.focus);
        }
    }

    /// Done / Enter in a text dialog.
    fn submit_text(&mut self, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).text();
        self.act(cx, |m, now| m.submit_text(&typed, now));
    }

    /// [Choose folder] in the New session dialog (stubbed in demo mode).
    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let demo = self.model.read(cx).demo_mode;
        let picked = file_dialog::pick(Pick::Folder, demo, cx);
        cx.spawn(async move |this, cx| {
            if let Some(folder) = picked.await {
                this.update(cx, |shell, cx| {
                    shell.act(cx, |m, _| m.set_new_session_folder(folder))
                })
                .ok();
            }
        })
        .detach();
    }

    /// The [Cancel] [Done] pair of a text dialog.
    fn text_dialog_buttons(&self, done: &'static str, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_row()
            .gap(px(space::S4))
            .child(
                Button::new("dialog-cancel")
                    .label("Cancel")
                    .min_width(size::DIALOG_BTN_MIN_W)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.act(cx, |m, _| {
                            m.dismiss_dialog();
                        })
                    })),
            )
            .child(
                Button::new("dialog-done")
                    .label(done)
                    .icon(Icon::Check)
                    .variant(ButtonVariant::Accent)
                    .min_width(size::DIALOG_BTN_MIN_W)
                    .on_click(cx.listener(|this, _, _, cx| this.submit_text(cx))),
            )
    }

    /// A text dialog: title, hint, the field and Cancel / Done.
    fn text_dialog(&self, id: &'static str, cx: &mut Context<Self>) -> DialogFrame {
        let model = self.model.read(cx);
        let (title, hint) = (model.dialog_title(), model.dialog_hint());
        let dismiss = cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
            this.act(cx, |m, _| {
                m.dismiss_dialog();
            })
        });
        DialogFrame::new(id, title).body(hint).on_dismiss(dismiss)
    }

    fn act(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut AppModel, Instant)) {
        self.model.update(cx, |m, cx| {
            f(m, Instant::now());
            cx.notify();
        });
    }

    /// A chrome piece as an element, cached unless caching is switched off.
    fn chrome<V: Render>(&self, view: &Entity<V>) -> AnyView {
        let any = AnyView::from(view.clone());
        if self.cache_chrome {
            any.cached(StyleRefinement::default().size_full())
        } else {
            any
        }
    }

    fn render_dialog(&self, dialog: &Dialog, cx: &mut Context<Self>) -> DialogFrame {
        let keep = |cx: &mut Context<Self>| {
            Button::new("dialog-keep")
                .label("Keep recording")
                .min_width(size::DIALOG_BTN_MIN_W)
                .default_choice(true)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.act(cx, |m, _| {
                        m.dismiss_dialog();
                    })
                }))
        };
        let dismiss = cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
            this.act(cx, |m, _| {
                m.dismiss_dialog();
            })
        });
        match dialog {
            Dialog::ConfirmStop => DialogFrame::new("dialog-stop", "Stop recording?")
                .body(self.model.read(cx).stop_dialog_body())
                .destructive(
                    Button::new("dialog-stop-confirm")
                        .label("Stop recording")
                        .variant(ButtonVariant::Destructive)
                        .min_width(size::DIALOG_BTN_MIN_W)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.act(cx, |m, _| m.confirm_stop_recording())
                        })),
                )
                .safe(keep(cx))
                .on_dismiss(dismiss),
            Dialog::ConfirmQuitWhileRecording => {
                DialogFrame::new("dialog-quit", "Quit while recording?")
                    .body(
                        "A recording is running. Quitting stops it, finalizes the take and closes \
                         OpenLiveDAW.",
                    )
                    .destructive(
                        Button::new("dialog-quit-confirm")
                            .label("Stop and quit")
                            .variant(ButtonVariant::Destructive)
                            .min_width(size::DIALOG_BTN_MIN_W)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let quit = this.model.update(cx, |m, cx| {
                                    cx.notify();
                                    m.confirm_quit()
                                });
                                if quit {
                                    window.remove_window();
                                }
                            })),
                    )
                    .safe(keep(cx))
                    .on_dismiss(dismiss)
            }
            Dialog::RenameTrack { .. } | Dialog::RenameSession | Dialog::ConsoleHost => self
                .text_dialog("dialog-text", cx)
                .content(self.input.clone())
                .safe(self.text_dialog_buttons("Done", cx)),
            Dialog::EditMarker { id } => {
                let id = *id;
                self.text_dialog("dialog-marker", cx)
                    .content(self.input.clone())
                    .destructive(
                        Button::new("dialog-marker-delete")
                            .label("Delete")
                            .icon(Icon::Trash)
                            .variant(ButtonVariant::Destructive)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.act(cx, |m, now| m.delete_marker(id, now))
                            })),
                    )
                    .safe(self.text_dialog_buttons("Done", cx))
            }
            Dialog::FrameRate => {
                let current = self.model.read(cx).session.as_ref().map(|s| s.frame_rate);
                // One full-width choice per rate; the current one says so in words.
                let width = size::DIALOG_W - 2.0 * space::S5;
                let choices = div().flex().flex_col().gap(px(space::S2)).children(
                    FrameRate::ALL.into_iter().enumerate().map(|(i, rate)| {
                        let is_current = current == Some(rate);
                        let label = if is_current {
                            format!("{} (current)", format::frame_rate_long(rate))
                        } else {
                            format::frame_rate_long(rate).to_string()
                        };
                        choice(("frame-rate", i), label, is_current)
                            .min_width(width)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.act(cx, |m, _| m.choose_frame_rate(rate))
                            }))
                    }),
                );
                DialogFrame::new("dialog-frame-rate", "Frame rate")
                    .body(
                        "The timecode of this session counts in these frames. The recorded \
                         audio does not change.",
                    )
                    .content(choices)
                    .safe(
                        Button::new("dialog-cancel")
                            .label("Cancel")
                            .min_width(size::DIALOG_BTN_MIN_W)
                            .default_choice(true)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.act(cx, |m, _| {
                                    m.dismiss_dialog();
                                })
                            })),
                    )
                    .on_dismiss(dismiss)
            }
            Dialog::MoveTakes { .. } => {
                DialogFrame::new("dialog-move-takes", "Move existing takes?")
                    .body(self.model.read(cx).move_takes_dialog_body())
                    .destructive(
                        Button::new("dialog-only-new-takes")
                            .label("Only new takes")
                            .min_width(size::DIALOG_BTN_MIN_W)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.act(cx, |m, now| m.choose_move_takes(false, now))
                            })),
                    )
                    .safe(
                        Button::new("dialog-move-takes-confirm")
                            .label("Move existing takes")
                            .variant(ButtonVariant::Accent)
                            .min_width(size::DIALOG_BTN_MIN_W)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.act(cx, |m, now| m.choose_move_takes(true, now))
                            })),
                    )
                    .on_dismiss(dismiss)
            }
            Dialog::TrackColor { .. } => {
                let model = self.model.read(cx);
                let current = model.track_color_dialog_current();
                let mut hint = model.track_color_dialog_hint();
                if let Some(color) = current
                    && track_color_name(color).is_none()
                {
                    hint.push_str(" · the color now is not one of these");
                }
                // Four rows of six named swatches; the current one has the ring.
                let grid = div().flex().flex_col().gap(px(space::S2)).children(
                    TRACK_COLORS
                        .chunks(TRACK_COLOR_COLUMNS)
                        .enumerate()
                        .map(|(row, colors)| {
                            div().flex().flex_row().gap(px(space::S2)).children(
                                colors.iter().enumerate().map(|(i, (rgb, name))| {
                                    let rgb = *rgb;
                                    color_swatch(
                                        ("track-color", row * TRACK_COLOR_COLUMNS + i),
                                        rgb,
                                        name,
                                        current == Some(rgb),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.act(cx, |m, now| m.choose_track_color(rgb, now))
                                        },
                                    ))
                                }),
                            )
                        }),
                );
                // Tracks hand-edited earlier can go back to the console's name and color.
                let grid = grid.when(model.track_color_dialog_can_follow_console(), |grid| {
                    grid.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S3))
                            .pt(px(space::S2))
                            .child(
                                Button::new("dialog-follow-console")
                                    .label("Follow console")
                                    .icon(Icon::Console)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.act(cx, |m, now| m.follow_console(now))
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(text::CAPTION))
                                    .text_color(color::TEXT_MUTED)
                                    .child("Name and color come from the console again."),
                            ),
                    )
                });
                DialogFrame::new("dialog-track-color", "Track color")
                    .width(size::COLOR_DIALOG_W)
                    .body(hint)
                    .content(grid)
                    .safe(
                        Button::new("dialog-cancel")
                            .label("Cancel")
                            .min_width(size::DIALOG_BTN_MIN_W)
                            .default_choice(true)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.act(cx, |m, _| {
                                    m.dismiss_dialog();
                                })
                            })),
                    )
                    .on_dismiss(dismiss)
            }
            Dialog::NewSession {
                tracks,
                sample_rate,
                frame_rate,
                folder,
            } => {
                let (tracks, sample_rate, frame_rate) = (*tracks, *sample_rate, *frame_rate);
                let rate_index = FrameRate::ALL
                    .iter()
                    .position(|rate| *rate == frame_rate)
                    .unwrap_or(0);
                let column = || div().flex().flex_col().flex_none().gap(px(space::S2));
                let form = div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S2))
                    .child(field_label("Name"))
                    .child(self.input.clone())
                    // Two steppers on one row: the dialog still fits a 700 px window.
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .gap(px(space::S3))
                            .mt(px(space::S2))
                            .child(
                                column()
                                    .child(field_label("Tracks (armed, inputs 1, 2 ...)"))
                                    .child(stepper(
                                        "new-session-tracks",
                                        tracks.to_string(),
                                        tracks > 2,
                                        tracks < NEW_SESSION_MAX_TRACKS,
                                        cx.listener(|this, _, _, cx| {
                                            this.act(cx, |m, _| m.step_new_session_tracks(false))
                                        }),
                                        cx.listener(|this, _, _, cx| {
                                            this.act(cx, |m, _| m.step_new_session_tracks(true))
                                        }),
                                    )),
                            )
                            .child(
                                column()
                                    .child(field_label("Frame rate (fps, timecode)"))
                                    .child(stepper(
                                        "new-session-frame-rate",
                                        format::frame_rate_short(frame_rate),
                                        rate_index > 0,
                                        rate_index + 1 < FrameRate::ALL.len(),
                                        cx.listener(|this, _, _, cx| {
                                            this.act(cx, |m, _| {
                                                m.step_new_session_frame_rate(false)
                                            })
                                        }),
                                        cx.listener(|this, _, _, cx| {
                                            this.act(cx, |m, _| m.step_new_session_frame_rate(true))
                                        }),
                                    )),
                            ),
                    )
                    .child(field_label("Sample rate (24-bit)").mt(px(space::S2)))
                    .child(div().flex().flex_row().gap(px(space::S2)).children(
                        NEW_SESSION_RATES.iter().enumerate().map(|(i, rate)| {
                            let rate = *rate;
                            choice(
                                ("new-session-rate", i),
                                format::sample_rate_short(rate.hz()),
                                rate == sample_rate,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.act(cx, |m, _| m.set_new_session_rate(rate))
                                },
                            ))
                        }),
                    ))
                    .child(field_label("Created in").mt(px(space::S2)))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(space::S3))
                            .child(
                                numeric(format::ellipsize_start(&folder.display().to_string(), 30))
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_size(px(text::BODY)),
                            )
                            .child(
                                Button::new("new-session-folder")
                                    .label("Choose folder")
                                    .icon(Icon::Session)
                                    .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx))),
                            ),
                    );
                self.text_dialog("dialog-new-session", cx)
                    .content(form)
                    .safe(self.text_dialog_buttons("Create", cx))
            }
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.read(cx);
        let view = model.view;
        let (_, status_w) = StatusCluster::widths(window);

        let top_bar = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S4))
            .h(px(size::TOPBAR_H))
            .px(px(space::S4))
            .bg(color::SURFACE)
            .border_b_1()
            .border_color(color::BORDER)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.chrome(&self.top_left)),
            )
            .child(self.clock.clone())
            .child(
                div()
                    .flex_1()
                    .min_w(px(status_w))
                    .h_full()
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .w(px(status_w))
                            .h_full()
                            .child(self.chrome(&self.status)),
                    ),
            );

        // The most severe unacknowledged alert; the rest wait behind it.
        let banner = model.banners.first().map(|banner| {
            let id = banner.id;
            let total = model.banners.len();
            let mut message = banner.alert.message.clone();
            if banner.count > 1 {
                message = format!("{message} (raised {} times)", banner.count);
            }
            BannerBar::new(
                "alert-banner",
                banner.alert.severity == Severity::Critical,
                message,
            )
            .position((total > 1).then(|| SharedString::from(format!("1 of {total}"))))
            .on_acknowledge(
                cx.listener(move |this, _, _, cx| this.act(cx, |m, _| m.acknowledge_banner(id))),
            )
        });

        let content: AnyView = match view {
            ViewId::Meters => self.meters.clone().into(),
            ViewId::Tracks => self.tracks.clone().into(),
            ViewId::Session => self.session.clone().into(),
            ViewId::Setup => self.setup.clone().into(),
        };

        let toasts = (!model.toasts.is_empty()).then(|| {
            let cards = model.toasts.iter().map(|toast| {
                let id = toast.id;
                let tone = match toast.tone {
                    ToastTone::Info => Tone::Info,
                    ToastTone::Success => Tone::Play,
                    ToastTone::Warning => Tone::Warning,
                };
                let card = ToastCard::new(("toast", id as usize), tone, toast.text.clone())
                    .on_dismiss(
                        cx.listener(move |this, _, _, cx| this.act(cx, |m, _| m.dismiss_toast(id))),
                    );
                let card = if toast.show_take.is_some() {
                    card.action(
                        "Files",
                        Icon::Session,
                        cx.listener(move |this, _, _, cx| {
                            this.act(cx, |m, _| m.show_take_from_toast(id))
                        }),
                    )
                } else {
                    card
                };
                let card = if toast.rename_marker.is_some() {
                    card.action(
                        "Rename",
                        Icon::Edit,
                        cx.listener(move |this, _, _, cx| {
                            this.act(cx, |m, _| m.rename_marker_from_toast(id))
                        }),
                    )
                } else {
                    card
                };
                if toast.undo.is_some() {
                    card.action(
                        "Undo",
                        Icon::Undo,
                        cx.listener(move |this, _, _, cx| this.act(cx, |m, _| m.undo_toast(id))),
                    )
                } else {
                    card
                }
            });
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(size::TRANSPORT_BAR_H + space::S3))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(space::S2))
                .children(cards)
        });

        let editing = model.dialog.as_ref().is_some_and(Dialog::has_text_field);
        let dialog = model
            .dialog
            .clone()
            .map(|dialog| self.render_dialog(&dialog, cx));

        div()
            .id("shell")
            .key_context(if editing {
                KEY_CONTEXT_EDITING
            } else {
                KEY_CONTEXT
            })
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &PlayStop, _, cx| {
                this.act(cx, |m, now| m.press_play_stop_key(now))
            }))
            .on_action(
                cx.listener(|this, _: &AddMarker, _, cx| this.act(cx, |m, now| m.add_marker(now))),
            )
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                this.act(cx, |m, _| {
                    m.dismiss_dialog();
                })
            }))
            .on_action(cx.listener(|this, _: &ShowMeters, _, cx| {
                this.act(cx, |m, _| m.set_view(ViewId::Meters))
            }))
            .on_action(cx.listener(|this, _: &ShowTracks, _, cx| {
                this.act(cx, |m, _| m.set_view(ViewId::Tracks))
            }))
            .on_action(cx.listener(|this, _: &ShowSession, _, cx| {
                this.act(cx, |m, _| m.set_view(ViewId::Session))
            }))
            .on_action(cx.listener(|this, _: &ShowSetup, _, cx| {
                this.act(cx, |m, _| m.set_view(ViewId::Setup))
            }))
            .on_action(|_: &FocusNext, window, _| window.focus_next())
            .on_action(|_: &FocusPrev, window, _| window.focus_prev())
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::BG)
            .text_color(color::TEXT)
            .font_family(font::UI)
            .text_size(px(text::BODY))
            // Running text everywhere (toasts, dialogs, help) at one leading, not gpui's
            // default of 1.618, which spreads two-line messages apart.
            .line_height(gpui::relative(text::LEADING))
            .child(top_bar)
            .children(banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .flex_none()
                            .w(px(size::NAV_RAIL_W))
                            .h_full()
                            .child(self.chrome(&self.nav)),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(size::TRANSPORT_BAR_H))
                    .w_full()
                    .child(self.chrome(&self.transport)),
            )
            .children(toasts)
            .children(dialog)
    }
}
