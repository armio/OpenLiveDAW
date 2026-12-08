//! Reusable touch components: Button, Toggle, Chip, StatusItem, Dialog, Toast, Banner.
//!
//! Rules every component follows:
//! * hit targets are at least `size::HIT_MIN` in both directions;
//! * the pressed state is a style (`.active`), so it shows in the same frame as the press;
//! * selected / on states change colours and borders only, never the size (the border is
//!   always there, transparent when unused);
//! * state is never carried by colour alone: every state also changes an icon or a word.
//!
//! This is the application's component library: a few builder methods are not called by the
//! views that exist so far, hence the `dead_code` allowance.
#![allow(dead_code)]

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, IntoElement, ParentElement, RenderOnce, Rgba,
    SharedString, Stateful, Styled, Svg, Window, div, prelude::*, px, svg,
};

use crate::assets::Icon;
use crate::format::Urgency;
use crate::theme::{self, color, font, radius, size, space, text, weight};
use oldaw_core::Rgb;

/// A click handler as stored by components.
pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// An icon element of the given size and colour.
pub fn icon(icon: Icon, size_px: f32, color: Rgba) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size_px))
        .flex_none()
        .text_color(color)
}

/// Text with tabular figures, for values that change: the digits keep their width, so a
/// running value does not jitter or push its neighbours.
pub fn numeric(value: impl Into<SharedString>) -> Div {
    tabular(div()).whitespace_nowrap().child(value.into())
}

/// Switch on tabular figures for `element` and everything in it.
pub fn tabular<E: Styled>(mut element: E) -> E {
    element
        .text_style()
        .get_or_insert_with(Default::default)
        .font_features = Some(font::tabular());
    element
}

// ---------------------------------------------------------------- Button

/// Visual role of a button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Default: raised neutral surface.
    Neutral,
    /// The one primary action of the application: RECORD. Solid red.
    PrimaryRecord,
    /// Play, shown solid green while playing.
    Play,
    /// Irreversible choice inside a confirmation dialog.
    Destructive,
    /// No surface until pressed.
    Ghost,
    /// Primary action of a card or empty state (never used next to RECORD).
    Accent,
}

/// Size and arrangement of a button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    /// 56 px high, icon beside the label.
    Control,
    /// 48 px high, icon beside the label; the smallest allowed.
    Compact,
    /// 72 x 72, icon above the label.
    Transport,
    /// 96 x 72, icon above the label.
    TransportWide,
    /// 120 x 72, icon beside a large label.
    Record,
    /// 80 x 64 navigation item, icon above the label.
    Nav,
}

struct ButtonColors {
    bg: Rgba,
    pressed: Rgba,
    fg: Rgba,
    border: Rgba,
}

/// A tappable button with an icon and/or a label.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<Icon>,
    variant: ButtonVariant,
    size: ButtonSize,
    selected: bool,
    disabled: bool,
    default_choice: bool,
    min_width: Option<f32>,
    icon_color: Option<Rgba>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Button {
            id: id.into(),
            label: None,
            icon: None,
            variant: ButtonVariant::Neutral,
            size: ButtonSize::Control,
            selected: false,
            disabled: false,
            default_choice: false,
            min_width: None,
            icon_color: None,
            on_click: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Color of the icon when it differs from the label, on a neutral or ghost button. A
    /// solid button (PLAY while playing, RECORD) and a disabled one draw the icon in the
    /// label's color, so that the icon cannot vanish into the button's own fill.
    pub fn icon_color(mut self, color: Rgba) -> Self {
        self.icon_color = Some(color);
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// Selected / active: accent border and tint. Does not change the size.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Greyed out, without a pressed state. A handler that is still set keeps firing, so the
    /// application can explain why the action is unavailable instead of going silent.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Mark the safe default of a dialog with the focus ring.
    pub fn default_choice(mut self, default_choice: bool) -> Self {
        self.default_choice = default_choice;
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = Some(width);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn colors(&self) -> ButtonColors {
        if self.disabled {
            return ButtonColors {
                bg: color::SURFACE,
                pressed: color::SURFACE,
                fg: color::TEXT_DISABLED,
                border: color::BORDER,
            };
        }
        let mut colors = match self.variant {
            ButtonVariant::Neutral => ButtonColors {
                bg: color::SURFACE_RAISED,
                pressed: color::SURFACE_PRESSED,
                fg: color::TEXT,
                border: color::BORDER,
            },
            ButtonVariant::PrimaryRecord => ButtonColors {
                bg: color::RECORD,
                pressed: color::RECORD_PRESSED,
                fg: color::ON_RECORD,
                border: color::RECORD,
            },
            ButtonVariant::Play => ButtonColors {
                bg: color::PLAY,
                pressed: color::PLAY_PRESSED,
                fg: color::ON_PLAY,
                border: color::PLAY,
            },
            ButtonVariant::Destructive => ButtonColors {
                bg: color::CRITICAL,
                pressed: color::CRITICAL_PRESSED,
                fg: color::ON_CRITICAL,
                border: color::CRITICAL,
            },
            ButtonVariant::Ghost => ButtonColors {
                bg: color::TRANSPARENT,
                pressed: color::SURFACE_PRESSED,
                fg: color::TEXT,
                border: color::TRANSPARENT,
            },
            ButtonVariant::Accent => ButtonColors {
                bg: color::ACCENT,
                pressed: color::ACCENT_PRESSED,
                fg: color::ON_ACCENT,
                border: color::ACCENT,
            },
        };
        if self.selected {
            match self.variant {
                ButtonVariant::Neutral | ButtonVariant::Ghost => {
                    colors.bg = crate::theme::mix(color::SURFACE_RAISED, color::ACCENT, 0.16);
                    colors.border = color::ACCENT;
                }
                // Solid variants show "active" with a light ring.
                _ => colors.border = color::TEXT,
            }
        }
        if self.default_choice {
            colors.border = color::ACCENT;
        }
        colors
    }

    fn icon_tint(&self, colors: &ButtonColors) -> Rgba {
        let on_surface = matches!(self.variant, ButtonVariant::Neutral | ButtonVariant::Ghost);
        match self.icon_color {
            Some(tint) if on_surface && !self.disabled => tint,
            _ => colors.fg,
        }
    }
}

/// Line height of a control's label (see `text::caps_line`): a label beside an icon, or
/// alone, fills the content box inside the 2 px border; one stacked under an icon gets a
/// line of its own.
fn label_line(label_px: f32, height: f32, stacked: bool) -> f32 {
    if stacked {
        text::caps_line(label_px, (label_px * text::LEADING).round())
    } else {
        text::caps_line(label_px, height - 4.0)
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let colors = self.colors();
        let (width, height, stacked, icon_px, label_px) = match self.size {
            ButtonSize::Control => (None, size::CONTROL_H, false, size::ICON, text::LABEL),
            ButtonSize::Compact => (None, size::HIT_MIN, false, size::ICON_SM, text::BODY),
            ButtonSize::Transport => (
                Some(size::TRANSPORT_BTN),
                size::TRANSPORT_BTN,
                true,
                size::ICON_LG,
                text::CAPTION,
            ),
            ButtonSize::TransportWide => (
                Some(size::TRANSPORT_WIDE_W),
                size::TRANSPORT_BTN,
                true,
                size::ICON_LG,
                text::CAPTION,
            ),
            ButtonSize::Record => (
                Some(size::RECORD_BTN_W),
                size::TRANSPORT_BTN,
                false,
                size::ICON,
                text::LABEL,
            ),
            ButtonSize::Nav => (
                Some(size::NAV_ITEM_W),
                size::NAV_ITEM_H,
                true,
                size::ICON,
                text::CAPTION,
            ),
        };
        let icon_color = self.icon_tint(&colors);
        let pressed = colors.pressed;
        let family = self.label.as_ref().map_or(font::UI, |l| font::for_label(l));

        let mut root: Stateful<Div> = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(height))
            .min_w(px(self
                .min_width
                .unwrap_or(size::HIT_MIN)
                .max(size::HIT_MIN)))
            .rounded(px(radius::CONTROL))
            .border_2()
            .border_color(colors.border)
            .bg(colors.bg)
            .text_color(colors.fg)
            .text_size(px(label_px))
            .line_height(px(label_line(label_px, height, stacked)))
            .font_family(family)
            .font_weight(weight::CONTROL)
            .whitespace_nowrap();
        root = match width {
            Some(w) => root.w(px(w)),
            None => root.px(px(if self.label.is_some() {
                space::S4
            } else {
                space::S2
            })),
        };
        root = if stacked {
            root.flex_col().gap(px(space::S1))
        } else {
            root.flex_row().gap(px(space::S2))
        };
        if !self.disabled {
            root = root.cursor_pointer().active(move |style| style.bg(pressed));
        }
        if let Some(handler) = self.on_click {
            root = root.on_click(handler);
        }
        root.children(self.icon.map(|i| icon(i, icon_px, icon_color)))
            .children(self.label)
    }
}

// ---------------------------------------------------------------- Toggle

/// How an "on" toggle is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleTone {
    /// Filled with the accent colour when on (LOCK, sync options).
    Accent,
    /// Record arming: filled record red with white text when armed, the neutral outline
    /// when not (the owner's choice for ARM; see docs/ui-guidelines.md, P5 and P8).
    Arm,
}

/// A two-state control. The label and the icon change with the state, so the state does not
/// depend on colour.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    on: bool,
    label_on: SharedString,
    label_off: SharedString,
    icon_on: Option<Icon>,
    icon_off: Option<Icon>,
    tone: ToggleTone,
    size: ButtonSize,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl Toggle {
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Toggle {
            id: id.into(),
            on,
            label_on: "On".into(),
            label_off: "Off".into(),
            icon_on: None,
            icon_off: None,
            tone: ToggleTone::Accent,
            size: ButtonSize::Control,
            disabled: false,
            on_click: None,
        }
    }

    /// Words shown for the two states.
    pub fn labels(mut self, on: impl Into<SharedString>, off: impl Into<SharedString>) -> Self {
        self.label_on = on.into();
        self.label_off = off.into();
        self
    }

    /// Icons shown for the two states.
    pub fn icons(mut self, on: Icon, off: Icon) -> Self {
        self.icon_on = Some(on);
        self.icon_off = Some(off);
        self
    }

    pub fn tone(mut self, tone: ToggleTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (width, height, stacked, icon_px, label_px) = match self.size {
            ButtonSize::Transport => (
                Some(size::TRANSPORT_BTN),
                size::TRANSPORT_BTN,
                true,
                size::ICON_LG,
                text::CAPTION,
            ),
            ButtonSize::TransportWide | ButtonSize::Record => (
                Some(size::TRANSPORT_WIDE_W),
                size::TRANSPORT_BTN,
                true,
                size::ICON_LG,
                text::CAPTION,
            ),
            ButtonSize::Compact => (None, size::HIT_MIN, false, size::ICON_SM, text::BODY),
            ButtonSize::Control | ButtonSize::Nav => {
                (None, size::CONTROL_H, false, size::ICON, text::LABEL)
            }
        };
        let (bg, pressed, fg, border) = if self.on && self.tone == ToggleTone::Arm {
            // Armed stays red while the control is disabled (during a take): what is
            // being recorded must not look switched off.
            (
                color::RECORD,
                if self.disabled {
                    color::RECORD
                } else {
                    color::RECORD_PRESSED
                },
                color::ON_RECORD,
                color::RECORD,
            )
        } else if self.disabled {
            (
                color::SURFACE,
                color::SURFACE,
                color::TEXT_DISABLED,
                color::BORDER,
            )
        } else if self.on {
            (
                color::ACCENT,
                color::ACCENT_PRESSED,
                color::ON_ACCENT,
                color::ACCENT,
            )
        } else {
            (
                color::SURFACE_RAISED,
                color::SURFACE_PRESSED,
                color::TEXT,
                color::BORDER,
            )
        };
        let label = if self.on {
            self.label_on
        } else {
            self.label_off
        };
        let state_icon = if self.on { self.icon_on } else { self.icon_off };

        let mut root: Stateful<Div> = div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(height))
            .min_w(px(size::CONTROL_H))
            .rounded(px(radius::CONTROL))
            .border_2()
            .border_color(border)
            .bg(bg)
            .text_color(fg)
            .text_size(px(label_px))
            .line_height(px(label_line(label_px, height, stacked)))
            .font_family(font::for_label(&label))
            .font_weight(weight::CONTROL)
            .whitespace_nowrap();
        root = match width {
            Some(w) => root.w(px(w)),
            None => root.px(px(space::S4)),
        };
        root = if stacked {
            root.flex_col().gap(px(space::S1))
        } else {
            root.flex_row().gap(px(space::S2))
        };
        if !self.disabled {
            root = root.cursor_pointer().active(move |style| style.bg(pressed));
        }
        if let Some(handler) = self.on_click {
            root = root.on_click(handler);
        }
        root.children(state_icon.map(|i| icon(i, icon_px, fg)))
            .child(label)
    }
}

// ---------------------------------------------------------------- Chip and status item

/// Colour role of a chip, toast or status item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Info,
    Play,
    Record,
    Warning,
    Critical,
}

impl Tone {
    /// `(background, foreground)` of a solid chip.
    fn solid(self) -> (Rgba, Rgba) {
        match self {
            Tone::Neutral => (color::SURFACE_RAISED, color::TEXT),
            Tone::Info => (color::INFO, color::ON_ACCENT),
            Tone::Play => (color::PLAY, color::ON_PLAY),
            Tone::Record => (color::RECORD_LIVE, color::ON_RECORD),
            Tone::Warning => (color::WARNING, color::ON_WARNING),
            Tone::Critical => (color::CRITICAL, color::ON_CRITICAL),
        }
    }

    /// Colour for an icon or text of this tone on a dark surface.
    pub fn on_surface(self) -> Rgba {
        match self {
            Tone::Neutral => color::TEXT_MUTED,
            Tone::Info => color::INFO,
            Tone::Play => color::PLAY,
            Tone::Record | Tone::Critical => color::RECORD_LIVE,
            Tone::Warning => color::WARNING,
        }
    }
}

/// A pill-shaped state indicator (not tappable): icon + word.
#[derive(IntoElement)]
pub struct Chip {
    label: SharedString,
    icon: Option<Icon>,
    tone: Tone,
}

impl Chip {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Chip {
            label: label.into(),
            icon: None,
            tone: Tone::Neutral,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
}

impl RenderOnce for Chip {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (bg, fg) = self.tone.solid();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::S1))
            .h(px(space::S6))
            .px(px(space::S3))
            .rounded(px(radius::PILL))
            .bg(bg)
            .text_color(fg)
            .text_size(px(text::BODY))
            .line_height(px(text::caps_line(text::BODY, space::S6)))
            .font_family(font::for_label(&self.label))
            .font_weight(weight::STRONG)
            .whitespace_nowrap()
            .children(self.icon.map(|i| icon(i, size::ICON_SM, fg)))
            .child(self.label)
    }
}

/// One entry of the status cluster: icon + short text. Urgency changes the icon as well as
/// the colour.
#[derive(IntoElement)]
pub struct StatusItem {
    icon: Icon,
    text: SharedString,
    urgency: Urgency,
    numeric: bool,
    width: f32,
    text_px: f32,
}

impl StatusItem {
    pub fn new(icon: Icon, text: impl Into<SharedString>) -> Self {
        StatusItem {
            icon,
            text: text.into(),
            urgency: Urgency::Normal,
            numeric: false,
            width: 150.0,
            text_px: text::BODY,
        }
    }

    pub fn urgency(mut self, urgency: Urgency) -> Self {
        self.urgency = urgency;
        self
    }

    /// Tabular figures (for values that change).
    pub fn numeric(mut self, numeric: bool) -> Self {
        self.numeric = numeric;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn text_px(mut self, text_px: f32) -> Self {
        self.text_px = text_px;
        self
    }
}

impl RenderOnce for StatusItem {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (shown_icon, icon_color, text_color) = match self.urgency {
            Urgency::Normal => (self.icon, color::TEXT_MUTED, color::TEXT),
            Urgency::Warning => (Icon::Alert, color::WARNING, color::WARNING),
            Urgency::Critical => (Icon::Critical, color::RECORD_LIVE, color::RECORD_LIVE),
        };
        // Shortened here by character count: gpui's `truncate()` only adds an ellipsis when
        // the first measure pass already has a definite width, which is not the case inside
        // nested flex rows.
        let text_w = self.width - size::ICON_SM - space::S2;
        let max_chars = (text_w / (self.text_px * 0.6)).floor() as usize;
        let shown = SharedString::from(crate::format::ellipsize(&self.text, max_chars));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::S2))
            .w(px(self.width))
            .overflow_hidden()
            .text_size(px(self.text_px))
            .text_color(text_color)
            .child(icon(shown_icon, size::ICON_SM, icon_color))
            .child(
                div()
                    .flex_none()
                    .w(px(text_w))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .map(|d| if self.numeric { tabular(d) } else { d })
                    .child(shown),
            )
    }
}

// ---------------------------------------------------------------- Dialog

/// A modal card over a scrim. A tap on the scrim is the safe choice (`on_dismiss`).
///
/// Buttons: `safe` is the default and sits on the right with the focus ring; `destructive`
/// sits on the left, separated by the remaining width.
#[derive(IntoElement)]
pub struct DialogFrame {
    id: ElementId,
    title: SharedString,
    body: SharedString,
    safe: Option<AnyElement>,
    destructive: Option<AnyElement>,
    content: Option<AnyElement>,
    width: f32,
    on_dismiss: Option<ClickHandler>,
}

impl DialogFrame {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        DialogFrame {
            id: id.into(),
            title: title.into(),
            body: SharedString::default(),
            safe: None,
            destructive: None,
            content: None,
            width: size::DIALOG_W,
            on_dismiss: None,
        }
    }

    pub fn body(mut self, body: impl Into<SharedString>) -> Self {
        self.body = body.into();
        self
    }

    /// The safe default (right).
    pub fn safe(mut self, button: impl IntoElement) -> Self {
        self.safe = Some(button.into_any_element());
        self
    }

    /// The destructive or secondary choice (left).
    pub fn destructive(mut self, button: impl IntoElement) -> Self {
        self.destructive = Some(button.into_any_element());
        self
    }

    /// Extra content between the body text and the buttons (for example a text field).
    pub fn content(mut self, content: impl IntoElement) -> Self {
        self.content = Some(content.into_any_element());
        self
    }

    /// A wider card than `size::DIALOG_W` (it still never grows past the window).
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn on_dismiss(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for DialogFrame {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let card = div()
            .id("dialog-card")
            .occlude()
            .flex()
            .flex_col()
            .gap(px(space::S4))
            .w(px(self.width))
            .max_w_full()
            .p(px(space::S5))
            .rounded(px(radius::CARD))
            .bg(color::SURFACE)
            .border_1()
            .border_color(color::BORDER)
            .child(
                div()
                    .font_family(font::DISPLAY)
                    .text_size(px(text::TITLE))
                    .line_height(px(text::TITLE * text::LEADING_TIGHT))
                    .font_weight(weight::STRONG)
                    .text_color(color::TEXT)
                    .child(self.title),
            )
            .when(!self.body.is_empty(), |card| {
                card.child(
                    div()
                        .text_size(px(text::BODY))
                        .line_height(px(text::BODY * text::LEADING))
                        .text_color(color::TEXT_MUTED)
                        .child(self.body),
                )
            })
            .children(self.content)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(space::S4))
                    .pt(px(space::S2))
                    .child(div().flex().children(self.destructive))
                    .child(div().flex().children(self.safe)),
            );

        let mut scrim = div()
            .id(self.id)
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(space::S5))
            .bg(color::SCRIM);
        if let Some(handler) = self.on_dismiss {
            scrim = scrim.on_click(handler);
        }
        scrim.child(card)
    }
}

// ---------------------------------------------------------------- Toast

/// A transient message. Never takes focus; may carry one action (Undo).
#[derive(IntoElement)]
pub struct ToastCard {
    id: ElementId,
    tone: Tone,
    text: SharedString,
    actions: Vec<(SharedString, Icon, ClickHandler)>,
    on_dismiss: Option<ClickHandler>,
}

impl ToastCard {
    pub fn new(id: impl Into<ElementId>, tone: Tone, text: impl Into<SharedString>) -> Self {
        ToastCard {
            id: id.into(),
            tone,
            text: text.into(),
            actions: Vec::new(),
            on_dismiss: None,
        }
    }

    /// Add an action button (Undo, Rename). At most two fit.
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        icon: Icon,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.actions.push((label.into(), icon, Box::new(handler)));
        self
    }

    /// Called when the toast itself is tapped (toasts also expire on their own).
    pub fn on_dismiss(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for ToastCard {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let tone_icon = match self.tone {
            Tone::Warning => Icon::Alert,
            Tone::Critical | Tone::Record => Icon::Critical,
            Tone::Play => Icon::Check,
            Tone::Neutral | Tone::Info => Icon::Info,
        };
        let mut card = div().id(self.id);
        if let Some(handler) = self.on_dismiss {
            card = card.cursor_pointer().on_click(handler);
        }
        card.occlude()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .min_h(px(size::CONTROL_H))
            .max_w(px(size::TOAST_MAX_W))
            .pl(px(space::S4))
            .pr(px(if self.actions.is_empty() {
                space::S4
            } else {
                space::S1
            }))
            .py(px(space::S1))
            .rounded(px(radius::CARD))
            .bg(color::SURFACE_RAISED)
            .border_1()
            .border_color(color::BORDER)
            .shadow_lg()
            .text_size(px(text::BODY))
            .text_color(color::TEXT)
            .child(icon(tone_icon, size::ICON, self.tone.on_surface()))
            .child(div().flex_1().min_w_0().child(self.text))
            .children(self.actions.into_iter().enumerate().map(
                |(index, (label, action_icon, handler))| {
                    Button::new(("toast-action", index))
                        .label(label)
                        .icon(action_icon)
                        .size(ButtonSize::Compact)
                        .min_width(size::TOAST_ACTION_W)
                        .on_click(handler)
                },
            ))
    }
}

// ---------------------------------------------------------------- Banner

/// A persistent alert bar: icon, severity word, cause and next step, and an Acknowledge
/// button. It stays until acknowledged.
#[derive(IntoElement)]
pub struct BannerBar {
    id: ElementId,
    critical: bool,
    message: SharedString,
    /// Text such as "1 of 3" when more alerts are waiting.
    position: Option<SharedString>,
    on_acknowledge: Option<ClickHandler>,
}

impl BannerBar {
    pub fn new(id: impl Into<ElementId>, critical: bool, message: impl Into<SharedString>) -> Self {
        BannerBar {
            id: id.into(),
            critical,
            message: message.into(),
            position: None,
            on_acknowledge: None,
        }
    }

    pub fn position(mut self, position: Option<SharedString>) -> Self {
        self.position = position;
        self
    }

    pub fn on_acknowledge(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_acknowledge = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for BannerBar {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (bg, fg, word, lead_icon) = if self.critical {
            (
                color::CRITICAL,
                color::ON_CRITICAL,
                "CRITICAL",
                Icon::Critical,
            )
        } else {
            (color::WARNING, color::ON_WARNING, "WARNING", Icon::Alert)
        };
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(space::S3))
            .min_h(px(size::ROW_H))
            .px(px(space::S4))
            .py(px(space::S2))
            .bg(bg)
            .text_color(fg)
            .text_size(px(text::BODY))
            .child(icon(lead_icon, size::ICON_LG, fg))
            .child(
                div()
                    .flex_none()
                    .font_family(font::CAPS)
                    .font_weight(weight::STRONG)
                    .text_size(px(text::LABEL))
                    .child(word),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(weight::CONTROL)
                    .child(self.message),
            )
            .children(self.position.map(|p| numeric(p).flex_none()))
            .children(self.on_acknowledge.map(|handler| {
                Button::new("banner-ack")
                    .label("Acknowledge")
                    .icon(Icon::Check)
                    .size(ButtonSize::Compact)
                    .min_width(size::DIALOG_BTN_MIN_W)
                    .on_click(handler)
            }))
    }
}

/// A centred card for empty states: title, explanation and up to two actions.
pub fn empty_state(
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    actions: Vec<AnyElement>,
) -> Div {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(space::S5))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(space::S4))
                .p(px(space::S6))
                .rounded(px(radius::CARD))
                .bg(color::SURFACE)
                .border_1()
                .border_color(color::BORDER)
                .child(
                    div()
                        .font_family(font::DISPLAY)
                        .text_size(px(text::TITLE))
                        .font_weight(weight::STRONG)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(text::BODY))
                        .text_color(color::TEXT_MUTED)
                        .child(body.into()),
                )
                .child(div().flex().flex_row().gap(px(space::S4)).children(actions)),
        )
}

// ---------------------------------------------------------------- cards and form parts

/// A titled card: the container of every group of settings or facts.
pub fn card(title: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .p(px(space::S4))
        .rounded(px(radius::CARD))
        .bg(color::SURFACE)
        .border_1()
        .border_color(color::BORDER)
        .child(
            div()
                .text_size(px(text::HEADING))
                .line_height(px(text::HEADING * text::LEADING_TIGHT))
                .font_weight(weight::NAME)
                .child(title.into()),
        )
}

/// A [`card`] whose title row carries one control on the right (for example Refresh).
pub fn card_with_action(title: impl Into<SharedString>, action: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(space::S3))
        .p(px(space::S4))
        .rounded(px(radius::CARD))
        .bg(color::SURFACE)
        .border_1()
        .border_color(color::BORDER)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(space::S3))
                .child(
                    div()
                        .text_size(px(text::HEADING))
                        .line_height(px(text::HEADING * text::LEADING_TIGHT))
                        .font_weight(weight::NAME)
                        .child(title.into()),
                )
                .child(action),
        )
}

/// Persistent helper text under a control: an icon, a headline that states the situation
/// and lines that say what to do about it. `Tone::Warning` is for something that will not
/// work as chosen (shown BEFORE the action is tried); `Tone::Play` confirms a good choice.
pub fn helper_note(tone: Tone, headline: impl Into<SharedString>, lines: Vec<String>) -> Div {
    let (note_icon, border) = match tone {
        Tone::Warning => (Icon::Alert, color::WARNING),
        Tone::Critical | Tone::Record => (Icon::Critical, color::CRITICAL),
        Tone::Play => (Icon::Check, color::BORDER),
        Tone::Neutral | Tone::Info => (Icon::Info, color::BORDER),
    };
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(space::S2))
        .p(px(space::S3))
        .rounded(px(radius::CONTROL))
        .bg(color::SURFACE_SUNKEN)
        .border_1()
        .border_color(border)
        .child(icon(note_icon, size::ICON, tone.on_surface()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(space::S1))
                .child(
                    div()
                        .text_size(px(text::BODY))
                        .line_height(px(text::BODY * text::LEADING))
                        .font_weight(weight::NAME)
                        .child(headline.into()),
                )
                .children(lines.into_iter().map(|line| {
                    div()
                        .text_size(px(text::CAPTION))
                        .line_height(px(text::CAPTION * text::LEADING))
                        .text_color(color::TEXT_MUTED)
                        .child(SharedString::from(line))
                })),
        )
}

/// The heading of a view: title, a muted summary, then the view's buttons.
pub fn view_header(title: impl Into<SharedString>, summary: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(space::S3))
        .min_h(px(size::CONTROL_H))
        .child(
            div()
                .flex_none()
                .font_family(font::DISPLAY)
                .text_size(px(text::TITLE))
                .font_weight(weight::STRONG)
                .child(title.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(text::BODY))
                .text_color(color::TEXT_MUTED)
                .child(summary.into()),
        )
}

/// A caption above or beside a control.
pub fn field_label(label: impl Into<SharedString>) -> Div {
    // Medium, not regular: small muted text stays legible from arm's length in the dark.
    div()
        .flex_none()
        .text_size(px(text::CAPTION))
        .line_height(px(text::CAPTION * text::LEADING_TIGHT))
        .font_weight(weight::CONTROL)
        .text_color(color::TEXT_MUTED)
        .child(label.into())
}

/// One fact: a muted label and its value on one line.
pub fn fact(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_row()
        .items_baseline()
        .gap(px(space::S3))
        .child(field_label(label).w(px(size::FACT_LABEL_W)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(text::BODY))
                .child(value.into()),
        )
}

/// One option of an exclusive group. The radio glyph carries the state, so the choice does
/// not depend on colour, and the glyph is always there, so the size never changes.
pub fn choice(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Button {
    Button::new(id)
        .label(label)
        .icon(if selected {
            Icon::RadioOn
        } else {
            Icon::RadioOff
        })
        .selected(selected)
}

/// An on/off option: the checkbox glyph and the border carry the state.
pub fn check_option(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Button {
    Button::new(id)
        .label(label)
        .icon(if on {
            Icon::CheckboxOn
        } else {
            Icon::CheckboxOff
        })
        .selected(on)
}

/// One color of a color picker: a filled tile with the NAME of the color on it (text in
/// black or white, whichever reads better), so a color can be chosen without telling the
/// hues apart. The current one is marked by a ring only (the owner's choice: no second
/// marker); the ring is always there (transparent when unused), so the size never changes.
pub fn color_swatch(
    id: impl Into<ElementId>,
    rgb: Rgb,
    name: &'static str,
    current: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_1()
        .min_w(px(size::SWATCH_MIN))
        .h(px(size::SWATCH_H))
        .p(px(2.0))
        .rounded(px(radius::CARD))
        .border_2()
        .border_color(if current {
            color::TEXT
        } else {
            color::TRANSPARENT
        })
        .cursor_pointer()
        .active(|style| style.opacity(0.7))
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .rounded(px(radius::CONTROL))
                .bg(theme::from_rgb(rgb))
                .text_color(theme::readable_on(rgb))
                .text_size(px(text::LABEL))
                .font_weight(weight::NAME)
                .child(name),
        )
}

/// A value with a minus button and a plus button (the touch replacement for a spin box).
pub fn stepper(
    id: &'static str,
    value: impl Into<SharedString>,
    can_decrease: bool,
    can_increase: bool,
    on_decrease: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_increase: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_row()
        .items_center()
        .gap(px(space::S2))
        .child(
            Button::new((id, 0usize))
                .icon(Icon::Minus)
                .min_width(size::CONTROL_H)
                .disabled(!can_decrease)
                .on_click(on_decrease),
        )
        .child(
            numeric(value)
                .flex()
                .justify_center()
                .min_w(px(size::STEPPER_VALUE_W))
                .text_size(px(text::LABEL))
                .font_weight(weight::CONTROL),
        )
        .child(
            Button::new((id, 1usize))
                .icon(Icon::Plus)
                .min_width(size::CONTROL_H)
                .disabled(!can_increase)
                .on_click(on_increase),
        )
}

/// A tappable field that shows a value and opens the dialog that changes it (text entry,
/// or a list of choices).
pub fn field_button(
    id: impl Into<ElementId>,
    value: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let value: SharedString = value.into();
    let empty = value.is_empty();
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(space::S2))
        .h(px(size::CONTROL_H))
        .px(px(space::S4))
        .rounded(px(radius::CONTROL))
        .border_2()
        .border_color(color::BORDER)
        .bg(color::SURFACE_SUNKEN)
        .cursor_pointer()
        .active(|style| style.bg(color::SURFACE_PRESSED))
        .on_click(on_click)
        .child(
            one_line(if empty { placeholder.into() } else { value })
                .text_size(px(text::LABEL))
                .text_color(if empty {
                    color::TEXT_MUTED
                } else {
                    color::TEXT
                }),
        )
        .child(icon(Icon::Edit, size::ICON_SM, color::TEXT_MUTED))
}

/// One line of text that fills the rest of a row and ends with an ellipsis when it does not
/// fit. Not `truncate()`: gpui measures no-wrap text once, before the row has a width, and
/// keeps that measure, so the ellipsis never appears. Wrapping text clamped to one line is
/// measured again at the real width.
pub fn one_line(content: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .line_clamp(1)
        .text_ellipsis()
        .child(content.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_tint_never_matches_a_solid_fill() {
        // PLAY keeps a green icon while stopped and turns solid green while playing.
        let stopped = Button::new("play").icon_color(color::PLAY);
        assert_eq!(stopped.icon_tint(&stopped.colors()), color::PLAY);
        let playing = Button::new("play")
            .icon_color(color::PLAY)
            .variant(ButtonVariant::Play);
        let colors = playing.colors();
        assert_eq!(playing.icon_tint(&colors), color::ON_PLAY);
        assert_ne!(playing.icon_tint(&colors), colors.bg);
        let disabled = Button::new("play").icon_color(color::PLAY).disabled(true);
        assert_eq!(disabled.icon_tint(&disabled.colors()), color::TEXT_DISABLED);
    }
}
