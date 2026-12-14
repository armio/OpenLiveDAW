//! Design tokens for the touch UI. Views use only these; no literal sizes or colours elsewhere.
//!
//! All sizes are logical pixels. The palette is a dark theme for a front-of-house position:
//! sky-blue accent (purple is a console channel colour, and RECORD red must stay unique).
//!
//! The token set is complete by design; tokens not referenced by the views built so far are
//! kept (hence the `dead_code` allowance) so that later views do not invent their own values.
#![allow(dead_code)]

use gpui::Rgba;
use oldaw_core::Rgb;

/// Build an opaque colour from `0xRRGGBB` at compile time.
pub const fn hex(v: u32) -> Rgba {
    Rgba {
        r: ((v >> 16) & 0xFF) as f32 / 255.0,
        g: ((v >> 8) & 0xFF) as f32 / 255.0,
        b: (v & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

/// `color` with a different alpha.
pub const fn alpha(color: Rgba, a: f32) -> Rgba {
    Rgba {
        r: color.r,
        g: color.g,
        b: color.b,
        a,
    }
}

/// Linear blend of two colours (`t` = 0 gives `a`, 1 gives `b`).
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let f = |x: f32, y: f32| x + (y - x) * t;
    Rgba {
        r: f(a.r, b.r),
        g: f(a.g, b.g),
        b: f(a.b, b.b),
        a: f(a.a, b.a),
    }
}

/// A session colour (track colour) as a paintable colour.
pub fn from_rgb(c: Rgb) -> Rgba {
    Rgba {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: 1.0,
    }
}

/// Black or white, whichever reads better on the session colour `c`.
pub fn readable_on(c: Rgb) -> Rgba {
    from_rgb(c.readable_text())
}

/// Colours.
pub mod color {
    use super::{alpha, hex};
    use gpui::Rgba;

    pub const BG: Rgba = hex(0x0F172A);
    pub const SURFACE: Rgba = hex(0x192134);
    pub const SURFACE_RAISED: Rgba = hex(0x232D45);
    /// Pressed state of a raised (neutral) control.
    pub const SURFACE_PRESSED: Rgba = hex(0x33405F);
    /// Meter wells, timeline background.
    pub const SURFACE_SUNKEN: Rgba = hex(0x0A0F1C);
    pub const BORDER: Rgba = hex(0x2A3550);

    pub const TEXT: Rgba = hex(0xF8FAFC);
    pub const TEXT_MUTED: Rgba = hex(0x94A3B8);
    pub const TEXT_DISABLED: Rgba = hex(0x64748B);

    /// Focus ring, selection, active navigation item.
    pub const ACCENT: Rgba = hex(0x38BDF8);
    pub const ACCENT_PRESSED: Rgba = hex(0x0EA5E9);
    pub const ON_ACCENT: Rgba = hex(0x0F172A);
    /// Tint behind a selected item.
    pub const ACCENT_TINT: Rgba = alpha(ACCENT, 0.16);

    /// RECORD button fill, and the fill of an armed ARM button.
    pub const RECORD: Rgba = hex(0xDC2626);
    pub const RECORD_PRESSED: Rgba = hex(0xB91C1C);
    pub const ON_RECORD: Rgba = hex(0xFFFFFF);
    /// Indicator while recording.
    pub const RECORD_LIVE: Rgba = hex(0xEF4444);

    pub const PLAY: Rgba = hex(0x22C55E);
    pub const PLAY_PRESSED: Rgba = hex(0x16A34A);
    pub const ON_PLAY: Rgba = hex(0x0F172A);

    pub const WARNING: Rgba = hex(0xF59E0B);
    pub const ON_WARNING: Rgba = hex(0x0F172A);
    pub const CRITICAL: Rgba = hex(0xDC2626);
    pub const CRITICAL_PRESSED: Rgba = hex(0xB91C1C);
    pub const ON_CRITICAL: Rgba = hex(0xFFFFFF);
    pub const INFO: Rgba = hex(0x38BDF8);

    /// Dialog scrim: 60 % black.
    pub const SCRIM: Rgba = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.6,
    };
    pub const TRANSPARENT: Rgba = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    // Meter zones.
    pub const METER_LOW: Rgba = hex(0x22C55E);
    pub const METER_MID: Rgba = hex(0xF59E0B);
    pub const METER_HIGH: Rgba = hex(0xEF4444);
    /// The CLIP block carries white text: #DC2626 gives 4.83:1 (#EF4444 gave 3.76:1).
    pub const METER_CLIP: Rgba = hex(0xDC2626);
    pub const ON_METER_CLIP: Rgba = hex(0xFFFFFF);
}

/// Meter scale constants (dBFS).
pub mod meter {
    /// Top of the green zone.
    pub const MID_FROM_DB: f32 = -12.0;
    /// Top of the amber zone.
    pub const HIGH_FROM_DB: f32 = -3.0;
    /// Scale ticks, top to bottom.
    pub const TICKS_DB: [f32; 8] = [0.0, -6.0, -12.0, -18.0, -24.0, -36.0, -48.0, -60.0];
    /// How much the peak bar is dimmed so the brighter RMS bar reads on top of it.
    pub const PEAK_DIM: f32 = 0.45;
    /// Thickness of the peak-hold line.
    pub const HOLD_LINE: f32 = 2.0;
    /// Height of the clip latch block at the top of a meter.
    pub const CLIP_BLOCK_H: f32 = 18.0;
    /// Minimum meter width at which the word "CLIP" is drawn inside the block.
    pub const CLIP_TEXT_MIN_W: f32 = 40.0;
    /// Below this strip width the block cannot carry "IN CLIP" / "OUT CLIP": the Meters
    /// header then offers "Next CLIP", which selects (and names) the next warning.
    pub const CLIP_WORD_MIN_STRIP_W: f32 = 64.0;
    /// Minimum width of one strip in the meter bridge.
    pub const STRIP_MIN_W: f32 = 28.0;
    /// Widest a strip is allowed to grow.
    pub const STRIP_MAX_W: f32 = 72.0;
    /// Width of the dB scale drawn at the left of each meter row.
    pub const SCALE_W: f32 = 32.0;
}

/// Sizes of controls and chrome.
pub mod size {
    /// Smallest allowed hit target edge.
    pub const HIT_MIN: f32 = 48.0;
    pub const CONTROL_H: f32 = 56.0;
    pub const TRANSPORT_BTN: f32 = 72.0;
    pub const RECORD_BTN_W: f32 = 120.0;
    /// The readiness summary beside RECORD ("32/48 ready", "No input: 33–48"). Its width is
    /// reserved in every state, so RECORD never moves when the text changes.
    pub const RECORD_SUMMARY_W: f32 = 176.0;
    /// Width of the labelled secondary transport buttons (+ MARKER, LOCK, PREV, NEXT).
    pub const TRANSPORT_WIDE_W: f32 = 96.0;
    pub const NAV_ITEM_W: f32 = 80.0;
    pub const NAV_ITEM_H: f32 = 64.0;
    pub const ROW_H: f32 = 64.0;
    pub const TOPBAR_H: f32 = 72.0;
    pub const TRANSPORT_BAR_H: f32 = 104.0;
    pub const NAV_RAIL_W: f32 = 88.0;
    pub const ICON: f32 = 24.0;
    pub const ICON_SM: f32 = 20.0;
    pub const ICON_LG: f32 = 28.0;
    /// Minimum width of a dialog button.
    pub const DIALOG_BTN_MIN_W: f32 = 140.0;
    pub const DIALOG_W: f32 = 520.0;
    pub const TOAST_MAX_W: f32 = 720.0;
    /// Width of the Track color dialog: six named swatches to a row.
    pub const COLOR_DIALOG_W: f32 = 680.0;
    /// A swatch of the color picker: height, and the width it never goes below.
    pub const SWATCH_H: f32 = 64.0;
    pub const SWATCH_MIN: f32 = 56.0;
    /// The colour chip of a track row as it is drawn; its hit area is `HIT_MIN` square.
    pub const COLOR_CHIP: f32 = 40.0;
    /// Width of an action button inside a toast.
    pub const TOAST_ACTION_W: f32 = 104.0;
    /// Width of the status column of a take row ("Recovered 47/48").
    pub const TAKE_STATUS_W: f32 = 176.0;
    /// Width of the label column of a fact row.
    pub const FACT_LABEL_W: f32 = 120.0;
    /// Width of the value between the two buttons of a stepper.
    pub const STEPPER_VALUE_W: f32 = 88.0;
    /// Width of the marker list beside the timeline.
    pub const SIDE_LIST_W: f32 = 340.0;
    /// Track row: width of the MUTE and SOLO toggles.
    pub const ROW_TOGGLE_W: f32 = 80.0;
    /// Track row: width of the ARM toggle.
    pub const ARM_TOGGLE_W: f32 = 88.0;
    /// Track row: width of the track number.
    pub const ROW_NUMBER_W: f32 = 36.0;
    /// Track row: width of the input column.
    pub const ROW_INPUT_W: f32 = 84.0;
    /// Track row: width of the mini meter (regular and compact windows).
    pub const ROW_METER_W: f32 = 200.0;
    pub const ROW_METER_COMPACT_W: f32 = 96.0;
    /// Track row: height of the mini meter bar.
    pub const ROW_METER_H: f32 = 14.0;
    /// Width of the column of page buttons beside a list.
    pub const PAGE_COLUMN_W: f32 = 96.0;
    pub const FOCUS_RING: f32 = 2.0;
    /// Pointer travel before a press becomes a drag.
    pub const DRAG_THRESHOLD: f32 = 6.0;
    /// Below this window width the top bar switches to its compact layout.
    pub const COMPACT_BELOW_W: f32 = 1280.0;
    pub const WINDOW_W: f32 = 1440.0;
    pub const WINDOW_H: f32 = 900.0;
    pub const WINDOW_MIN_W: f32 = 1024.0;
    pub const WINDOW_MIN_H: f32 = 700.0;
}

/// Spacing scale.
pub mod space {
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 24.0;
    pub const S6: f32 = 32.0;
    pub const S7: f32 = 48.0;
}

/// Corner radii.
pub mod radius {
    pub const CONTROL: f32 = 8.0;
    pub const CARD: f32 = 12.0;
    pub const PILL: f32 = 999.0;
}

/// Type scale (font sizes) and leading.
///
/// One family throughout (Inter, with Inter Display from 22 px); hierarchy comes from size
/// and weight (see `weight`): TITLE bold for a view or dialog, HEADING semibold for a card,
/// LABEL medium for controls and semibold for names, BODY regular for text, CAPTION (medium
/// when it labels a field) for everything smaller.
pub mod text {
    /// Smallest text anywhere.
    pub const CAPTION: f32 = 13.0;
    pub const BODY: f32 = 15.0;
    /// Control labels (buttons, choices, field values).
    pub const LABEL: f32 = 17.0;
    /// Card titles: a step above the controls inside the card.
    pub const HEADING: f32 = 19.0;
    /// View and dialog titles.
    pub const TITLE: f32 = 24.0;
    pub const TIME_SECONDARY: f32 = 30.0;
    /// The secondary time line of a narrow window.
    pub const TIME_SECONDARY_COMPACT: f32 = 22.0;
    pub const TIME_PRIMARY: f32 = 56.0;

    /// Line height of running text (help, notes, toasts), as a multiple of the size.
    pub const LEADING: f32 = 1.45;
    /// Line height of headings and of labels that may wrap to a second line.
    pub const LEADING_TIGHT: f32 = 1.25;

    /// How far the middle of Inter's capitals and figures is above the baseline, in em:
    /// (ascender - descender) / 2 = (1984 - 494) / 2 / 2048. Inter is drawn so that this is
    /// also the middle of its line box (ascender - cap height = descender).
    const CAPS_MIDDLE_EM: f32 = 0.363_77;

    /// Where GPUI can put a baseline, in device pixels: it rounds a baseline down to a whole
    /// pixel on Linux and Windows, and to a quarter of one on macOS.
    const BASELINE_STEPS_PER_PX: f32 = if cfg!(target_os = "macos") { 4.0 } else { 1.0 };

    /// `baseline` (in logical pixels) moved to the nearest place GPUI can draw it, plus a
    /// hair so that GPUI's rounding down keeps it there. Rounded down instead, a short label
    /// in capitals or figures sits up to a pixel above the middle of its badge on Linux.
    pub fn snap_baseline(baseline: f32, scale: f32) -> f32 {
        let steps = scale * BASELINE_STEPS_PER_PX;
        ((baseline * steps).round() + 0.05) / steps
    }

    /// Line height for a short label (capitals, figures) in a box of its own, such as a
    /// badge, a chip or a header cell: close to `box_h`, it puts the middle of the capitals
    /// as near the middle of the box as GPUI's baseline grid allows. Give the text's box the
    /// height `box_h` (its content height, inside any border) and this line height. Assumes
    /// a Retina screen on macOS and 1x elsewhere; elsewhere it is only less exact.
    pub fn caps_line(size: f32, box_h: f32) -> f32 {
        let middle = size * CAPS_MIDDLE_EM;
        let scale = if cfg!(target_os = "macos") { 2.0 } else { 1.0 };
        2.0 * (snap_baseline(box_h / 2.0 + middle, scale) - middle)
    }
}

/// Font families and features.
///
/// The UI font is bundled with the app (`assets/fonts`, cut from Inter by
/// `scripts/build-fonts.py`), so it looks the same on every computer. Inter was chosen for
/// legibility: a tall lowercase that stays readable at 13 px from a step back, and, baked into
/// the bundled files, a capital I with serifs and a lowercase l with a tail, so that I, l and 1
/// are three different shapes ("Kick In" never reads "Kick ln").
pub mod font {
    use std::sync::Arc;

    use gpui::{Font, FontFeatures};

    /// The UI font, also for numbers.
    pub const UI: &str = "Inter";
    /// Inter's cut for large sizes (tighter spacing, finer detail), for text of 22 px and more:
    /// the clock, the timecode, view and dialog titles. Regular, semibold and bold only.
    pub const DISPLAY: &str = "Inter Display";
    /// Inter with 0.06 em between letters, for short all-caps labels (ARM, MUTE, SOLO, CLIP,
    /// PLAYHEAD, the transport): capitals at small sizes clump together without it. GPUI has
    /// no letter-spacing, so the spacing is built into the font. Medium and bold only.
    pub const CAPS: &str = "Inter Caps";

    /// Tabular (equal-width) figures: numbers that change (clock, timecode, levels, disk
    /// time) keep their width, so nothing beside them moves. Inter's figures are
    /// proportional by default.
    pub fn tabular() -> FontFeatures {
        FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
    }

    /// The family for a control's label: Inter Caps for a word in capitals (at least two
    /// letters, none lowercase: "MUTE", "REC"), Inter for anything else.
    pub fn for_label(label: &str) -> &'static str {
        let mut capitals = 0;
        for c in label.chars() {
            if c.is_lowercase() {
                return UI;
            }
            if c.is_uppercase() {
                capitals += 1;
            }
        }
        if capitals >= 2 { CAPS } else { UI }
    }

    /// The UI font with tabular figures, for numbers painted on a canvas.
    pub fn numbers() -> Font {
        Font {
            features: tabular(),
            ..gpui::font(UI)
        }
    }
}

/// Font weights by role. Light text on a dark background looks heavier than the same weight
/// on paper, so controls are medium rather than semibold, and bold is kept for the few
/// things that must be found at a glance.
pub mod weight {
    use gpui::FontWeight;

    /// Control labels (buttons, toggles, choices) and values in steppers.
    pub const CONTROL: FontWeight = FontWeight::MEDIUM;
    /// The name that identifies a row (track, take, marker, device), a card heading, the
    /// headline of a note.
    pub const NAME: FontWeight = FontWeight::SEMIBOLD;
    /// View and dialog titles, the clock, and short all-caps state labels (ARM, CLIP, R).
    pub const STRONG: FontWeight = FontWeight::BOLD;
}

/// Timing.
pub mod timing {
    use std::time::Duration;
    /// Informational toasts disappear after this long.
    pub const TOAST: Duration = Duration::from_secs(4);
    /// Toasts that explain a refused action stay a little longer.
    pub const TOAST_LONG: Duration = Duration::from_secs(6);
    /// At most this many toasts are visible at once.
    pub const TOAST_MAX_VISIBLE: usize = 3;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapped_baselines_land_on_the_grid_near_the_middle() {
        for (size, box_h) in [
            (text::CAPTION, 14.0),
            (text::CAPTION, 40.0),
            (text::BODY, 32.0),
        ] {
            let line = text::caps_line(size, box_h);
            assert!((line - box_h).abs() <= 1.0, "{size} in {box_h}: {line}");
            // GPUI: baseline = top + (line - ascent - descent) / 2 + ascent.
            let baseline = line / 2.0 + size * 0.363_77;
            let steps = if cfg!(target_os = "macos") { 8.0 } else { 1.0 };
            assert_eq!(
                (baseline * steps).floor(),
                (baseline * steps).round(),
                "{size} in {box_h}"
            );
        }
        // At 1x: GPUI's rounding down keeps a snapped baseline on the nearest grid line.
        let steps = if cfg!(target_os = "macos") { 4.0 } else { 1.0 };
        for baseline in [11.73_f32, 12.2] {
            let snapped = text::snap_baseline(baseline, 1.0);
            assert_eq!(
                (snapped * steps).floor(),
                (baseline * steps).round(),
                "{baseline}"
            );
        }
    }

    #[test]
    fn labels_in_capitals_use_the_tracked_font() {
        for label in ["MUTE", "REC", "+ MARKER", "TAKE 3 ELAPSED"] {
            assert_eq!(font::for_label(label), font::CAPS, "{label}");
        }
        for label in ["Arm all", "48 kHz", "R", "Loop start", ""] {
            assert_eq!(font::for_label(label), font::UI, "{label}");
        }
    }

    fn luminance(c: Rgba) -> f32 {
        let f = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    }

    fn contrast(a: Rgba, b: Rgba) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn hex_decodes_channels() {
        let c = hex(0x38BDF8);
        assert!((c.r - 56.0 / 255.0).abs() < 1e-6);
        assert!((c.g - 189.0 / 255.0).abs() < 1e-6);
        assert!((c.b - 248.0 / 255.0).abs() < 1e-6);
        assert_eq!(c.a, 1.0);
    }

    #[test]
    fn text_pairs_meet_wcag_aa() {
        use color::*;
        for (fg, bg, name) in [
            (TEXT, BG, "text/bg"),
            (TEXT, SURFACE, "text/surface"),
            (TEXT, SURFACE_RAISED, "text/raised"),
            (TEXT_MUTED, BG, "muted/bg"),
            (TEXT_MUTED, SURFACE, "muted/surface"),
            (TEXT_MUTED, SURFACE_RAISED, "muted/raised"),
            (ON_ACCENT, ACCENT, "on accent"),
            (ON_RECORD, RECORD, "on record"),
            (ON_PLAY, PLAY, "on play"),
            (ON_WARNING, WARNING, "on warning"),
            (ON_CRITICAL, CRITICAL, "on critical"),
            (ON_METER_CLIP, METER_CLIP, "on meter clip"),
            (ACCENT, SURFACE, "accent/surface"),
        ] {
            assert!(contrast(fg, bg) >= 4.5, "{name}: {:.2}", contrast(fg, bg));
        }
    }

    #[test]
    fn sizes_respect_touch_minimums() {
        // Compile-time checks: a token below the touch minimum does not build.
        const {
            assert!(size::HIT_MIN >= 48.0);
            assert!(size::CONTROL_H >= size::HIT_MIN);
            assert!(size::NAV_ITEM_H >= size::HIT_MIN && size::NAV_ITEM_W >= size::HIT_MIN);
            assert!(size::TRANSPORT_BTN >= size::HIT_MIN);
            assert!(size::ROW_TOGGLE_W >= size::HIT_MIN && size::ARM_TOGGLE_W >= 56.0);
            assert!(size::ROW_H >= size::HIT_MIN && size::TOAST_ACTION_W >= size::HIT_MIN);
            assert!(text::CAPTION >= 13.0);
        }
    }
}
