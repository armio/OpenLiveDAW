//! The application shell: window chrome layout, the UI tick, dialogs, the alert banner, the
//! toast host and the keyboard accelerators.

use std::time::{Duration, Instant};

use gpui::{
    AnyView, App, Context, Entity, FocusHandle, IntoElement, KeyBinding, Render, SharedString,
    StyleRefinement, Subscription, Window, actions, div, prelude::*, px,
};
use oldaw_core::engine_api::Severity;

use crate::chrome::{ClockView, NavRail, StatusCluster, TopLeft, TransportBar};
use crate::components::{BannerBar, Button, ButtonVariant, DialogFrame, ToastCard, Tone};
use crate::model::{AppModel, Dialog, ToastTone, ViewId};
use crate::theme::{color, font, size, space, text};
use crate::views::meters::MetersView;
use crate::views::placeholder::PlaceholderView;
use crate::views::tracks::TracksView;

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
        ShowTimeline,
        ShowSession,
        ShowSetup,
    ]
);

/// Key context of the shell's root element.
const KEY_CONTEXT: &str = "Shell";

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
        KeyBinding::new("cmd-3", ShowTimeline, ctx),
        KeyBinding::new("cmd-4", ShowSession, ctx),
        KeyBinding::new("cmd-5", ShowSetup, ctx),
        KeyBinding::new("ctrl-1", ShowMeters, ctx),
        KeyBinding::new("ctrl-2", ShowTracks, ctx),
        KeyBinding::new("ctrl-3", ShowTimeline, ctx),
        KeyBinding::new("ctrl-4", ShowSession, ctx),
        KeyBinding::new("ctrl-5", ShowSetup, ctx),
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
    tracks: Entity<TracksView>,
    placeholder: Entity<PlaceholderView>,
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

        let shell = Shell {
            focus,
            top_left: cx.new(|cx| TopLeft::new(model.clone(), cx)),
            clock: cx.new(|_| ClockView::new(model.clone())),
            status: cx.new(|cx| StatusCluster::new(model.clone(), cx)),
            nav: cx.new(|cx| NavRail::new(model.clone(), cx)),
            transport: cx.new(|cx| TransportBar::new(model.clone(), cx)),
            meters: cx.new(|cx| MetersView::new(model.clone(), cx)),
            tracks: cx.new(|cx| TracksView::new(model.clone(), cx)),
            placeholder: cx.new(|cx| PlaceholderView::new(model.clone(), cx)),
            last_tick: Instant::now(),
            cache_chrome: std::env::var_os("OLDAW_NO_VIEW_CACHE").is_none(),
            _observe_model: cx.observe(&model, |_, _, cx| cx.notify()),
            model,
        };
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
        }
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
        if self.cache_chrome { any.cached(StyleRefinement::default().size_full()) } else { any }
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
            .child(div().flex_1().min_w_0().h_full().child(self.chrome(&self.top_left)))
            .child(self.clock.clone())
            .child(
                div()
                    .flex_1()
                    .min_w(px(status_w))
                    .h_full()
                    .flex()
                    .justify_end()
                    .child(div().w(px(status_w)).h_full().child(self.chrome(&self.status))),
            );

        // The most severe unacknowledged alert; the rest wait behind it.
        let banner = model.banners.first().map(|banner| {
            let id = banner.id;
            let total = model.banners.len();
            let mut message = banner.alert.message.clone();
            if banner.count > 1 {
                message = format!("{message} (raised {} times)", banner.count);
            }
            BannerBar::new("alert-banner", banner.alert.severity == Severity::Critical, message)
                .position((total > 1).then(|| SharedString::from(format!("1 of {total}"))))
                .on_acknowledge(cx.listener(move |this, _, _, cx| {
                    this.act(cx, |m, _| m.acknowledge_banner(id))
                }))
        });

        let content: AnyView = match view {
            ViewId::Meters => self.meters.clone().into(),
            ViewId::Tracks => self.tracks.clone().into(),
            ViewId::Timeline | ViewId::Session | ViewId::Setup => self.placeholder.clone().into(),
        };

        let toasts = (!model.toasts.is_empty()).then(|| {
            let cards = model.toasts.iter().map(|toast| {
                let id = toast.id;
                let tone = match toast.tone {
                    ToastTone::Info => Tone::Info,
                    ToastTone::Success => Tone::Play,
                    ToastTone::Warning => Tone::Warning,
                };
                let card = ToastCard::new(("toast", id as usize), tone, toast.text.clone()).on_dismiss(
                    cx.listener(move |this, _, _, cx| this.act(cx, |m, _| m.dismiss_toast(id))),
                );
                if toast.undo.is_some() {
                    card.action(
                        "Undo",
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

        let dialog = model.dialog.clone().map(|dialog| self.render_dialog(&dialog, cx));

        div()
            .id("shell")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &PlayStop, _, cx| {
                this.act(cx, |m, now| m.press_play_stop_key(now))
            }))
            .on_action(cx.listener(|this, _: &AddMarker, _, cx| this.act(cx, |m, now| m.add_marker(now))))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                this.act(cx, |m, _| {
                    m.dismiss_dialog();
                })
            }))
            .on_action(cx.listener(|this, _: &ShowMeters, _, cx| this.act(cx, |m, _| m.set_view(ViewId::Meters))))
            .on_action(cx.listener(|this, _: &ShowTracks, _, cx| this.act(cx, |m, _| m.set_view(ViewId::Tracks))))
            .on_action(
                cx.listener(|this, _: &ShowTimeline, _, cx| this.act(cx, |m, _| m.set_view(ViewId::Timeline))),
            )
            .on_action(
                cx.listener(|this, _: &ShowSession, _, cx| this.act(cx, |m, _| m.set_view(ViewId::Session))),
            )
            .on_action(cx.listener(|this, _: &ShowSetup, _, cx| this.act(cx, |m, _| m.set_view(ViewId::Setup))))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::BG)
            .text_color(color::TEXT)
            .font_family(font::UI)
            .text_size(px(text::BODY))
            .child(top_bar)
            .children(banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(div().flex_none().w(px(size::NAV_RAIL_W)).h_full().child(self.chrome(&self.nav)))
                    .child(div().flex_1().min_w_0().h_full().child(content)),
            )
            .child(div().flex_none().h(px(size::TRANSPORT_BAR_H)).w_full().child(self.chrome(&self.transport)))
            .children(toasts)
            .children(dialog)
    }
}
