//! Layout maths for the meter bridge. Pure geometry, unit-tested without a window.
//!
//! The bridge shows every track as a vertical strip. Strips are laid out in at most two rows;
//! when the tracks do not fit at the minimum strip width, the bridge is paged and the pages
//! are balanced (128 tracks become 2 pages of 64, not 82 + 46).

use std::ops::Range;

use crate::theme::{meter, space};

/// Strips this wide or wider have comfortably readable names; one row is used only when
/// every strip can be at least this wide.
pub const COMFORT_W: f32 = 52.0;
/// Strip widths the size stepper of the Meters view moves through. A step is the NARROWEST a
/// strip may be; the slim steps stay slim, the regular ones stretch to fill the row.
pub const STRIP_WIDTHS: [f32; 7] = [12.0, 16.0, 20.0, 28.0, 40.0, 52.0, 72.0];
/// Index of the default strip width (the layout the bridge always had).
pub const DEFAULT_STRIP_STEP: usize = 3;
/// Steps below this width are "slim": their strips do not stretch to fill the row.
pub const SLIM_BELOW_W: f32 = 28.0;
/// Strips narrower than this drop the name under the meter (the number and the colour stay;
/// the name shows in the detail strip when a meter is tapped).
pub const NAME_MIN_W: f32 = 32.0;

/// One step of the meter size stepper.
pub fn step_strip_width(step: usize, up: bool) -> usize {
    if up {
        (step + 1).min(STRIP_WIDTHS.len() - 1)
    } else {
        step.saturating_sub(1)
    }
}

/// Every how many strips a track number is drawn when a number is `number_w` wide and
/// strips are `pitch` apart: 1 when every number fits, else 2, 4 or 8 (numbers 1, 9, 17 ...).
pub fn number_stride(number_w: f32, pitch: f32) -> usize {
    [1usize, 2, 4, 8]
        .into_iter()
        .find(|k| *k as f32 * pitch >= number_w + 2.0)
        .unwrap_or(8)
}

/// Rows of the bridge.
pub const MAX_ROWS: usize = 2;
/// Horizontal gap between strips.
pub const STRIP_GAP: f32 = space::S1;
/// Vertical gap between rows.
pub const ROW_GAP: f32 = space::S3;
/// Height of the coloured header chip that carries the track number.
pub const HEADER_H: f32 = 20.0;
/// Height of the armed badge row under the meter.
pub const BADGE_H: f32 = 18.0;
/// Height of one line of the track name.
pub const NAME_LINE_H: f32 = 16.0;
/// Height of the name area: two lines, so two-word names keep their second word.
pub const NAME_H: f32 = 2.0 * NAME_LINE_H + 2.0;
/// Gap between the parts of a strip.
pub const PART_GAP: f32 = space::S1;

/// A rectangle relative to the bridge origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// The vertical parts of one strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StripParts {
    /// Coloured chip with the track number.
    pub header: Rect,
    /// The meter well.
    pub well: Rect,
    /// Armed badge row.
    pub badge: Rect,
    /// Track name line.
    pub name: Rect,
}

/// Where everything goes for a given track count and bridge size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BridgeLayout {
    /// Number of pages (at least 1).
    pub pages: usize,
    /// Strips on a full page.
    pub per_page: usize,
    /// Rows on a page.
    pub rows: usize,
    /// Strips in a full row.
    pub per_row: usize,
    /// Distance between the left edges of neighbouring strips.
    pub pitch: f32,
    /// Width of one strip.
    pub strip_w: f32,
    /// Height of one row.
    pub row_h: f32,
    /// Width reserved for the dB scale at the left of each row.
    pub scale_w: f32,
    /// Whether the strips are wide enough for the name under the meter.
    pub show_names: bool,
}

impl BridgeLayout {
    /// The layout at the default meter size.
    #[cfg(test)]
    pub fn compute(tracks: usize, width: f32, height: f32) -> BridgeLayout {
        Self::compute_sized(tracks, width, height, DEFAULT_STRIP_STEP)
    }

    /// Compute the layout for `tracks` strips in a bridge of `width` x `height`, with strips
    /// at least `STRIP_WIDTHS[step]` wide. Rows and pages follow from that width.
    pub fn compute_sized(tracks: usize, width: f32, height: f32, step: usize) -> BridgeLayout {
        let min_w = STRIP_WIDTHS[step.min(STRIP_WIDTHS.len() - 1)];
        let slim = min_w < SLIM_BELOW_W;
        // Slim strips stay slim; regular ones grow to fill the row.
        let max_w = if slim {
            (min_w * 1.25).floor()
        } else {
            meter::STRIP_MAX_W.max(min_w)
        };
        // Regular sizes use one row only when the names stay comfortably readable; a slim
        // size is chosen to see everything at once, so one row whenever it fits.
        let one_row_w = if slim { min_w } else { COMFORT_W.max(min_w) };

        let scale_w = meter::SCALE_W;
        let usable = (width - scale_w).max(min_w);
        let max_per_row = (((usable + STRIP_GAP) / (min_w + STRIP_GAP)).floor() as usize).max(1);
        let tracks_or_one = tracks.max(1);

        let one_row_fits = tracks_or_one as f32 * (one_row_w + STRIP_GAP) <= usable + STRIP_GAP;
        let rows = if one_row_fits { 1 } else { MAX_ROWS };
        let page_cap = rows * max_per_row;
        let pages = tracks_or_one.div_ceil(page_cap);
        let per_row = tracks_or_one
            .div_ceil(pages)
            .div_ceil(rows)
            .min(max_per_row);
        let per_page = per_row * rows;

        let pitch = ((usable + STRIP_GAP) / per_row as f32).min(max_w + STRIP_GAP);
        let strip_w = pitch - STRIP_GAP;
        let row_h = ((height - ROW_GAP * (rows as f32 - 1.0)) / rows as f32).max(1.0);
        BridgeLayout {
            pages,
            per_page,
            rows,
            per_row,
            pitch,
            strip_w,
            row_h,
            scale_w,
            show_names: strip_w >= NAME_MIN_W,
        }
    }

    /// Track indices shown on `page` (clamped to the last page).
    pub fn page_range(&self, page: usize, tracks: usize) -> Range<usize> {
        let page = page.min(self.pages.saturating_sub(1));
        let start = (page * self.per_page).min(tracks);
        start..(start + self.per_page).min(tracks)
    }

    /// The page that shows track `index`.
    /// Strips too slim to spell "IN CLIP" / "OUT CLIP": the Meters header then offers
    /// "Next CLIP" so a warning can be reached and named without reading the block.
    pub fn needs_next_clip(&self) -> bool {
        self.strip_w < meter::CLIP_WORD_MIN_STRIP_W
    }

    pub fn page_of(&self, index: usize) -> usize {
        (index / self.per_page.max(1)).min(self.pages.saturating_sub(1))
    }

    /// Top of row `row`.
    pub fn row_y(&self, row: usize) -> f32 {
        row as f32 * (self.row_h + ROW_GAP)
    }

    /// Rectangle of the strip in `slot` (index within the page).
    pub fn strip_rect(&self, slot: usize) -> Rect {
        let (row, col) = (slot / self.per_row, slot % self.per_row);
        Rect {
            x: self.scale_w + col as f32 * self.pitch,
            y: self.row_y(row),
            w: self.strip_w,
            h: self.row_h,
        }
    }

    /// The parts of the strip in `slot`.
    pub fn strip_parts(&self, slot: usize) -> StripParts {
        let r = self.strip_rect(slot);
        let header = Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: HEADER_H,
        };
        let name_h = if self.show_names { NAME_H } else { 0.0 };
        let name = Rect {
            x: r.x,
            y: r.bottom() - name_h,
            w: r.w,
            h: name_h,
        };
        let badge = Rect {
            x: r.x,
            y: name.y - BADGE_H,
            w: r.w,
            h: BADGE_H,
        };
        let well_top = header.bottom() + PART_GAP;
        let well_h = (badge.y - PART_GAP - well_top).max(1.0);
        let well = Rect {
            x: r.x,
            y: well_top,
            w: r.w,
            h: well_h,
        };
        StripParts {
            header,
            well,
            badge,
            name,
        }
    }

    /// The slot under a point, counting the gap right of a strip as part of it so there are
    /// no dead zones between strips. `count` is the number of strips on the page.
    pub fn slot_at(&self, x: f32, y: f32, count: usize) -> Option<usize> {
        if x < self.scale_w || y < 0.0 {
            return None;
        }
        let col = ((x - self.scale_w) / self.pitch).floor() as usize;
        let row_pitch = self.row_h + ROW_GAP;
        let row = (y / row_pitch).floor() as usize;
        if col >= self.per_row || row >= self.rows || y - row as f32 * row_pitch > self.row_h {
            return None;
        }
        let slot = row * self.per_row + col;
        (slot < count).then_some(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bridge width for a window width: nav rail and page padding removed.
    fn bridge_w(window_w: f32) -> f32 {
        window_w - crate::theme::size::NAV_RAIL_W - 2.0 * space::S4
    }

    #[test]
    fn forty_eight_tracks_use_two_rows_without_paging() {
        for window_w in [1024.0, 1440.0, 1920.0] {
            let l = BridgeLayout::compute(48, bridge_w(window_w), 540.0);
            assert_eq!(
                (l.pages, l.rows, l.per_row, l.per_page),
                (1, 2, 24, 48),
                "{window_w}"
            );
            assert!(l.strip_w >= meter::STRIP_MIN_W, "{window_w}: {}", l.strip_w);
            assert!(l.strip_w <= meter::STRIP_MAX_W);
            assert_eq!(l.page_range(0, 48), 0..48);
        }
    }

    #[test]
    fn hundred_twenty_eight_tracks_page_evenly() {
        let l = BridgeLayout::compute(128, bridge_w(1440.0), 540.0);
        assert_eq!((l.pages, l.rows, l.per_row, l.per_page), (2, 2, 32, 64));
        assert!(l.strip_w >= meter::STRIP_MIN_W);
        assert_eq!(l.page_range(0, 128), 0..64);
        assert_eq!(l.page_range(1, 128), 64..128);
        assert_eq!(l.page_range(9, 128), 64..128, "page is clamped");
        assert_eq!(l.page_of(0), 0);
        assert_eq!(l.page_of(63), 0);
        assert_eq!(l.page_of(64), 1);
        assert_eq!(l.page_of(127), 1);

        let wide = BridgeLayout::compute(128, bridge_w(1920.0), 700.0);
        assert_eq!((wide.pages, wide.per_page), (2, 64));

        let narrow = BridgeLayout::compute(128, bridge_w(1024.0), 340.0);
        assert_eq!(narrow.pages, 3);
        assert!(narrow.strip_w >= meter::STRIP_MIN_W);
        let shown: usize = (0..narrow.pages)
            .map(|p| narrow.page_range(p, 128).len())
            .sum();
        assert_eq!(shown, 128, "every track is on exactly one page");
    }

    #[test]
    fn few_tracks_use_one_row_and_do_not_stretch_forever() {
        let l = BridgeLayout::compute(8, bridge_w(1440.0), 540.0);
        assert_eq!((l.pages, l.rows, l.per_row), (1, 1, 8));
        assert_eq!(l.strip_w, meter::STRIP_MAX_W);
        assert_eq!(l.row_h, 540.0);
        let one = BridgeLayout::compute(0, 800.0, 300.0);
        assert_eq!((one.pages, one.per_page), (1, 1));
        assert_eq!(one.page_range(0, 0), 0..0);
    }

    #[test]
    fn strips_stay_inside_the_bridge_and_do_not_overlap() {
        for (tracks, w, h) in [
            (48, 1320.0, 540.0),
            (128, 1320.0, 540.0),
            (64, 904.0, 340.0),
        ] {
            let l = BridgeLayout::compute(tracks, w, h);
            let count = l.page_range(0, tracks).len();
            let mut previous: Option<Rect> = None;
            for slot in 0..count {
                let r = l.strip_rect(slot);
                assert!(
                    r.x >= l.scale_w && r.right() <= w + 0.01,
                    "{tracks} slot {slot}"
                );
                assert!(r.y >= 0.0 && r.bottom() <= h + 0.01, "{tracks} slot {slot}");
                if let Some(p) = previous
                    && p.y == r.y
                {
                    assert!(r.x >= p.right() + STRIP_GAP - 0.01);
                }
                previous = Some(r);
                let parts = l.strip_parts(slot);
                assert!(parts.header.bottom() <= parts.well.y);
                assert!(parts.well.bottom() <= parts.badge.y);
                assert!((parts.badge.bottom() - parts.name.y).abs() < 0.01);
                assert!((parts.name.bottom() - r.bottom()).abs() < 0.01);
                assert!(parts.well.h >= 80.0, "well too short: {}", parts.well.h);
            }
        }
    }

    #[test]
    fn hit_testing_matches_strip_rects() {
        let l = BridgeLayout::compute(48, 1320.0, 540.0);
        for slot in [0, 1, 23, 24, 47] {
            let r = l.strip_rect(slot);
            assert_eq!(l.slot_at(r.x + r.w / 2.0, r.y + r.h / 2.0, 48), Some(slot));
            assert_eq!(l.slot_at(r.x + 0.5, r.y + 0.5, 48), Some(slot));
        }
        // The gap right of a strip belongs to it.
        let r = l.strip_rect(3);
        assert_eq!(
            l.slot_at(r.right() + STRIP_GAP / 2.0, r.y + 10.0, 48),
            Some(3)
        );
        // The scale column, the row gap and empty slots hit nothing.
        assert_eq!(l.slot_at(5.0, 10.0, 48), None);
        assert_eq!(l.slot_at(100.0, l.row_h + ROW_GAP / 2.0, 48), None);
        assert_eq!(l.slot_at(100.0, -1.0, 48), None);
        let r = l.strip_rect(47);
        assert_eq!(
            l.slot_at(r.x + 1.0, r.y + 1.0, 40),
            None,
            "slot beyond the page's strips"
        );
    }

    #[test]
    fn the_size_stepper_stops_at_both_ends() {
        assert_eq!(STRIP_WIDTHS[DEFAULT_STRIP_STEP], meter::STRIP_MIN_W);
        assert_eq!(*STRIP_WIDTHS.first().unwrap(), 12.0);
        assert_eq!(*STRIP_WIDTHS.last().unwrap(), meter::STRIP_MAX_W);
        assert!(STRIP_WIDTHS.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(step_strip_width(0, false), 0);
        assert_eq!(step_strip_width(0, true), 1);
        let last = STRIP_WIDTHS.len() - 1;
        assert_eq!(step_strip_width(last, true), last);
        assert_eq!(step_strip_width(last, false), last - 1);
    }

    #[test]
    fn the_slim_end_shows_48_tracks_in_one_row_and_128_in_two() {
        for window_w in [1440.0, 1920.0] {
            let l = BridgeLayout::compute_sized(48, bridge_w(window_w), 540.0, 0);
            assert_eq!((l.pages, l.rows, l.per_row), (1, 1, 48), "{window_w}");
            assert!(l.strip_w >= 12.0 && l.strip_w <= 15.0, "slim stays slim");
            assert!(!l.show_names);
            let l = BridgeLayout::compute_sized(128, bridge_w(window_w), 540.0, 0);
            assert_eq!((l.pages, l.rows, l.per_row), (1, 2, 64), "{window_w}");
        }
        // The minimum window pages rather than going below the chosen width.
        let l = BridgeLayout::compute_sized(128, bridge_w(1024.0), 340.0, 0);
        assert!(l.strip_w >= 12.0);
        assert!(l.pages * l.per_page >= 128);
    }

    #[test]
    fn at_128_tracks_slim_strips_offer_next_clip_and_every_strip_is_reachable() {
        for (min_w, window_w) in [
            (12.0, 1440.0),
            (28.0, 1440.0),
            (52.0, 1440.0),
            (52.0, 1024.0),
        ] {
            let step = STRIP_WIDTHS.iter().position(|w| *w == min_w).unwrap();
            let l = BridgeLayout::compute_sized(128, bridge_w(window_w), 500.0, step);
            // The slim and middle sizes cannot spell the warning: "Next CLIP" is offered.
            if min_w < 52.0 {
                assert!(l.needs_next_clip(), "{min_w}: {}", l.strip_w);
            } else {
                assert_eq!(
                    l.needs_next_clip(),
                    l.strip_w < meter::CLIP_WORD_MIN_STRIP_W
                );
            }
            // Whatever page a warning is on, selecting it can show it.
            for index in [0, 63, 64, 127] {
                assert!(l.page_range(l.page_of(index), 128).contains(&index));
            }
        }
    }

    #[test]
    fn every_size_keeps_its_minimum_width_and_shows_every_track() {
        for (step, min_w) in STRIP_WIDTHS.iter().copied().enumerate() {
            for tracks in [1usize, 8, 48, 64, 128] {
                for window_w in [1024.0, 1440.0, 1920.0] {
                    let l = BridgeLayout::compute_sized(tracks, bridge_w(window_w), 500.0, step);
                    assert!(
                        l.strip_w + 0.01 >= min_w,
                        "{step} {tracks} {window_w}: {}",
                        l.strip_w
                    );
                    assert!(l.rows <= MAX_ROWS);
                    assert!(l.pages * l.per_page >= tracks);
                    let row_w = l.scale_w + l.per_row as f32 * l.pitch - STRIP_GAP;
                    assert!(
                        row_w <= bridge_w(window_w) + 0.01,
                        "{step} {tracks} {window_w}"
                    );
                    assert_eq!(l.show_names, l.strip_w >= NAME_MIN_W);
                }
            }
        }
        // A wider choice never needs fewer pages.
        let pages: Vec<usize> = (0..STRIP_WIDTHS.len())
            .map(|s| BridgeLayout::compute_sized(128, bridge_w(1440.0), 500.0, s).pages)
            .collect();
        assert!(pages.windows(2).all(|w| w[0] <= w[1]), "{pages:?}");
    }

    #[test]
    fn narrow_strips_drop_the_name_and_thin_out_the_numbers() {
        let slim = BridgeLayout::compute_sized(48, 1320.0, 540.0, 1);
        let parts = slim.strip_parts(0);
        assert_eq!(parts.name.h, 0.0);
        let regular = BridgeLayout::compute_sized(48, 1320.0, 540.0, DEFAULT_STRIP_STEP);
        assert_eq!(regular.strip_parts(0).name.h, NAME_H);
        assert!(
            parts.well.h > regular.strip_parts(0).well.h,
            "the meter gets the room"
        );
        assert_eq!(number_stride(16.0, 54.0), 1);
        assert_eq!(number_stride(24.0, 16.0), 2);
        assert_eq!(number_stride(24.0, 12.0), 4);
        assert_eq!(number_stride(60.0, 4.0), 8);
    }
}
