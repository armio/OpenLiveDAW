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
}

impl BridgeLayout {
    /// Compute the layout for `tracks` strips in a bridge of `width` x `height`.
    pub fn compute(tracks: usize, width: f32, height: f32) -> BridgeLayout {
        let scale_w = meter::SCALE_W;
        let usable = (width - scale_w).max(meter::STRIP_MIN_W);
        let max_per_row =
            (((usable + STRIP_GAP) / (meter::STRIP_MIN_W + STRIP_GAP)).floor() as usize).max(1);
        let tracks_or_one = tracks.max(1);

        let one_row_fits = tracks_or_one as f32 * (COMFORT_W + STRIP_GAP) <= usable + STRIP_GAP;
        let rows = if one_row_fits { 1 } else { MAX_ROWS };
        let page_cap = rows * max_per_row;
        let pages = tracks_or_one.div_ceil(page_cap);
        let per_row = tracks_or_one
            .div_ceil(pages)
            .div_ceil(rows)
            .min(max_per_row);
        let per_page = per_row * rows;

        let pitch = ((usable + STRIP_GAP) / per_row as f32).min(meter::STRIP_MAX_W + STRIP_GAP);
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
        }
    }

    /// Track indices shown on `page` (clamped to the last page).
    pub fn page_range(&self, page: usize, tracks: usize) -> Range<usize> {
        let page = page.min(self.pages.saturating_sub(1));
        let start = (page * self.per_page).min(tracks);
        start..(start + self.per_page).min(tracks)
    }

    /// The page that shows track `index`.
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
        let name = Rect {
            x: r.x,
            y: r.bottom() - NAME_H,
            w: r.w,
            h: NAME_H,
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
}
