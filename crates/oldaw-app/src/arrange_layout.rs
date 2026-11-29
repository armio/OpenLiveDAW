//! Geometry and gesture maths of the arrange view (track headers + lanes on one time scale).
//! Nothing here needs a window; the time scale itself lives in `timeline_layout`.

use std::ops::Range;
use std::time::{Duration, Instant};

use oldaw_core::peaks::Peak;
use oldaw_core::{Frames, SampleRate};

use crate::timeline_layout::TimeScale;

/// Height of the time ruler above the lanes.
pub const RULER_H: f32 = 56.0;
/// Height of the loop strip under the ruler.
pub const LOOP_STRIP_H: f32 = 48.0;
/// Width of the track header column (regular and compact windows): 8 px padding, the 48 px
/// colour chip target, the name, then ARM / MUTE / SOLO, with 8 px between neighbours.
pub const HEADER_W: f32 = 364.0;
pub const HEADER_COMPACT_W: f32 = 320.0;
/// Width of the marker panel.
pub const MARKER_PANEL_W: f32 = 320.0;
/// The marker panel is open by default from this window width.
pub const MARKER_PANEL_FROM_W: f32 = 1440.0;
/// Row heights the stepper moves through. The smallest still holds 48 px toggles.
pub const ROW_HEIGHTS: [f32; 7] = [56.0, 64.0, 72.0, 88.0, 104.0, 128.0, 160.0];
/// Index of the default row height.
pub const DEFAULT_ROW_STEP: usize = 2;
/// Width of the hit area of a loop handle and of the playhead handle.
pub const HANDLE_HIT_W: f32 = 48.0;
/// Loop ranges shorter than this are discarded.
pub const MIN_LOOP_SECS: f64 = 0.1;
/// While scrubbing, Locate is sent at most this often.
pub const SCRUB_INTERVAL: Duration = Duration::from_millis(50);
/// Follow turns the page when the playhead passes this fraction of the lane width.
pub const FOLLOW_EDGE: f32 = 0.9;
/// After turning the page the playhead sits this fraction from the left edge.
pub const FOLLOW_LANDING: f32 = 0.1;
/// Continuous follow holds the playhead this fraction of the lane width from the left edge.
pub const FOLLOW_ANCHOR: f32 = 0.8;
/// A preview is kept this long after its command was sent, until the engine confirms.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_millis(300);

/// One step of the row-height stepper.
pub fn step_row_height(step: usize, up: bool) -> usize {
    if up {
        (step + 1).min(ROW_HEIGHTS.len() - 1)
    } else {
        step.saturating_sub(1)
    }
}

/// Part of the arrange box a point lies in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// Above the header column (holds the page buttons).
    Corner,
    Ruler,
    LoopStrip,
    Headers,
    Lanes,
}

/// The arrange box as laid out: everything is relative to its top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub width: f32,
    pub height: f32,
    pub header_w: f32,
    pub row_h: f32,
}

impl Geometry {
    /// Height of the fixed part above the rows.
    pub fn top_h(&self) -> f32 {
        RULER_H + LOOP_STRIP_H
    }

    /// Width of the lane area (what the time scale spans).
    pub fn lane_w(&self) -> f32 {
        (self.width - self.header_w).max(1.0)
    }

    /// Height of the area the rows scroll in.
    pub fn rows_h(&self) -> f32 {
        (self.height - self.top_h()).max(0.0)
    }

    pub fn zone_at(&self, x: f32, y: f32) -> Zone {
        let left = x < self.header_w;
        if y < self.top_h() {
            match (left, y < RULER_H) {
                (true, _) => Zone::Corner,
                (false, true) => Zone::Ruler,
                (false, false) => Zone::LoopStrip,
            }
        } else if left {
            Zone::Headers
        } else {
            Zone::Lanes
        }
    }

    /// Largest scroll offset for `count` rows.
    pub fn max_scroll(&self, count: usize) -> f32 {
        (count as f32 * self.row_h - self.rows_h()).max(0.0)
    }

    pub fn clamp_scroll(&self, scroll: f32, count: usize) -> f32 {
        scroll.clamp(0.0, self.max_scroll(count))
    }

    /// Rows at least partly on screen.
    pub fn visible_rows(&self, scroll: f32, count: usize) -> Range<usize> {
        let first = (scroll / self.row_h).floor().max(0.0) as usize;
        let last = ((scroll + self.rows_h()) / self.row_h).ceil().max(0.0) as usize;
        first.min(count)..last.min(count)
    }

    /// Top of row `index`, relative to the top of the row area.
    pub fn row_top(&self, index: usize, scroll: f32) -> f32 {
        index as f32 * self.row_h - scroll
    }

    /// Whole rows that fit (a page of the page buttons).
    pub fn rows_per_page(&self) -> usize {
        ((self.rows_h() / self.row_h).floor() as usize).max(1)
    }

    /// The row at the top edge, for the page buttons and the page indicator.
    pub fn first_row(&self, scroll: f32) -> usize {
        (scroll / self.row_h).round().max(0.0) as usize
    }
}

/// What a press in the loop strip lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopHit {
    Start,
    End,
    Body,
    Empty,
}

/// Hit test in the loop strip: `x` and the band's edges are pixels from the lane's left edge.
/// Each handle answers within [`HANDLE_HIT_W`] centred on its edge; where the two areas
/// overlap the nearer edge wins.
pub fn loop_hit(x: f32, band: Option<(f32, f32)>) -> LoopHit {
    let Some((xa, xb)) = band else {
        return LoopHit::Empty;
    };
    let (to_start, to_end) = ((x - xa).abs(), (x - xb).abs());
    let half = HANDLE_HIT_W / 2.0;
    if to_start.min(to_end) <= half {
        if to_start <= to_end {
            LoopHit::Start
        } else {
            LoopHit::End
        }
    } else if x > xa && x < xb {
        LoopHit::Body
    } else {
        LoopHit::Empty
    }
}

/// A drag in the loop strip, from press to release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopDrag {
    /// Drawing a new range from where the finger went down.
    New { anchor: Frames },
    /// Moving the start; the end stays.
    Start { end: Frames },
    /// Moving the end; the start stays.
    End { start: Frames },
    /// Moving the whole range, held at `grab`.
    Body {
        start: Frames,
        end: Frames,
        grab: Frames,
    },
}

impl LoopDrag {
    /// Start a drag at `frame` given what the press hit and the loop that exists.
    pub fn begin(hit: LoopHit, frame: Frames, range: Option<(Frames, Frames)>) -> LoopDrag {
        match (hit, range) {
            (LoopHit::Start, Some((_, end))) => LoopDrag::Start { end },
            (LoopHit::End, Some((start, _))) => LoopDrag::End { start },
            (LoopHit::Body, Some((start, end))) => LoopDrag::Body {
                start,
                end,
                grab: frame,
            },
            _ => LoopDrag::New { anchor: frame },
        }
    }

    /// The range to show while the finger is at `frame`. `limit` is the end of the timeline.
    /// Dragging an end across the other one swaps them.
    pub fn preview(&self, frame: Frames, limit: Frames) -> (Frames, Frames) {
        let frame = frame.min(limit);
        match *self {
            LoopDrag::New { anchor } => (anchor.min(frame), anchor.max(frame)),
            LoopDrag::Start { end } => (end.min(frame), end.max(frame)),
            LoopDrag::End { start } => (start.min(frame), start.max(frame)),
            LoopDrag::Body { start, end, grab } => {
                let length = end - start;
                let moved = (start as i128 + frame as i128 - grab as i128)
                    .clamp(0, limit.saturating_sub(length) as i128)
                    as Frames;
                (moved, moved + length)
            }
        }
    }

    /// The range to send on release, or `None` when it is too short to be a loop (the loop
    /// that existed stays as it was).
    #[cfg(test)]
    pub fn commit(&self, frame: Frames, limit: Frames, sr: SampleRate) -> Option<(Frames, Frames)> {
        Some(self.preview(frame, limit)).filter(|range| loop_long_enough(*range, sr))
    }
}

/// Whether a range drawn in the loop strip is long enough to become the loop.
pub fn loop_long_enough(range: (Frames, Frames), sr: SampleRate) -> bool {
    range.1.saturating_sub(range.0) >= (MIN_LOOP_SECS * sr.hz() as f64) as Frames
}

/// Direction a drag in the lanes is locked to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Pan time.
    Horizontal,
    /// Scroll rows.
    Vertical,
}

/// The axis a drag is locked to, decided from its travel when it passes the threshold.
pub fn dominant_axis(dx: f32, dy: f32) -> Axis {
    if dx.abs() >= dy.abs() {
        Axis::Horizontal
    } else {
        Axis::Vertical
    }
}

/// What a wheel or trackpad movement does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WheelAction {
    /// Zoom by this factor around the pointer.
    Zoom(f64),
    /// Pan time by this many pixels.
    Pan(f32),
    /// Scroll the rows by this many pixels.
    Scroll(f32),
}

/// Vertical scrolls rows, horizontal (or shift + wheel) pans, ctrl/cmd + wheel zooms.
/// `dx` / `dy` are the pixel deltas as delivered (positive = content moves right / down).
pub fn wheel_action(dx: f32, dy: f32, shift: bool, zoom_modifier: bool) -> WheelAction {
    let main = if dy.abs() >= dx.abs() { dy } else { dx };
    if zoom_modifier {
        WheelAction::Zoom(2f64.powf((main / 240.0).clamp(-1.0, 1.0) as f64))
    } else if shift || dx.abs() > dy.abs() {
        WheelAction::Pan(main)
    } else {
        WheelAction::Scroll(-dy)
    }
}

/// Follow: the scale after turning the page, when the playhead has left the view on the
/// left or passed [`FOLLOW_EDGE`] on the right. `None` when the page stays.
pub fn follow_page(scale: &TimeScale, playhead: Frames, lane_w: f32) -> Option<TimeScale> {
    let x = scale.x_of(playhead);
    if x >= 0.0 && x <= lane_w * FOLLOW_EDGE {
        return None;
    }
    Some(TimeScale {
        origin: playhead as f64 - (FOLLOW_LANDING * lane_w) as f64 * scale.frames_per_px,
        ..*scale
    })
}

/// Continuous follow: the scale that holds the playhead at [`FOLLOW_ANCHOR`], with the
/// waveforms moving under it. The view never starts before 0, so at the beginning of the
/// timeline the playhead first travels to the anchor and the page moves from there on.
pub fn follow_continuous(scale: &TimeScale, playhead: Frames, lane_w: f32) -> TimeScale {
    let lead = (FOLLOW_ANCHOR * lane_w) as f64 * scale.frames_per_px;
    TimeScale {
        origin: (playhead as f64 - lead).max(0.0),
        ..*scale
    }
}

/// How the Tracks view keeps the playhead in sight while the transport runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FollowMode {
    /// The view stays where the operator left it.
    Off,
    /// Turn the page when the playhead reaches the right edge ([`follow_page`]).
    #[default]
    Page,
    /// Hold the playhead still and move the waveforms ([`follow_continuous`]).
    Continuous,
}

impl FollowMode {
    pub const ALL: [FollowMode; 3] = [FollowMode::Off, FollowMode::Page, FollowMode::Continuous];

    /// The next mode of the Follow button: Off, Page, Continuous, Off ...
    pub fn next(self) -> FollowMode {
        match self {
            FollowMode::Off => FollowMode::Page,
            FollowMode::Page => FollowMode::Continuous,
            FollowMode::Continuous => FollowMode::Off,
        }
    }

    /// Text of the Follow button: the mode is always spelled out.
    pub fn label(self) -> &'static str {
        match self {
            FollowMode::Off => "Follow: Off",
            FollowMode::Page => "Follow: Page",
            FollowMode::Continuous => "Follow: Continuous",
        }
    }

    /// The label for a narrow window: still the mode in words, with the longest one cut.
    pub fn short_label(self) -> &'static str {
        match self {
            FollowMode::Continuous => "Follow: Cont.",
            other => other.label(),
        }
    }

    /// Value in the preferences file.
    pub fn key(self) -> &'static str {
        match self {
            FollowMode::Off => "off",
            FollowMode::Page => "page",
            FollowMode::Continuous => "continuous",
        }
    }

    pub fn from_key(key: &str) -> Option<FollowMode> {
        FollowMode::ALL.into_iter().find(|mode| mode.key() == key)
    }

    /// The scale to show while the transport runs with the playhead at `playhead`, or
    /// `None` when the view stays as it is.
    pub fn apply(self, scale: &TimeScale, playhead: Frames, lane_w: f32) -> Option<TimeScale> {
        match self {
            FollowMode::Off => None,
            FollowMode::Page => follow_page(scale, playhead, lane_w),
            FollowMode::Continuous => Some(follow_continuous(scale, playhead, lane_w))
                .filter(|followed| followed.origin != scale.origin),
        }
    }
}

/// Lets something happen at most once per interval.
#[derive(Clone, Copy, Debug, Default)]
pub struct Throttle {
    last: Option<Instant>,
}

impl Throttle {
    /// Whether the interval since the last `true` has passed (and if so, restart it).
    pub fn ready(&mut self, now: Instant, interval: Duration) -> bool {
        match self.last {
            Some(last) if now.duration_since(last) < interval => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }
}

/// One painted piece of a waveform: `columns` pixel columns starting at `column`, from
/// `top` (relative to the lane's centre line, negative = up) for `height` pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub column: u32,
    pub columns: u32,
    pub top: f32,
    pub height: f32,
}

/// Turn per-column peaks into bars around the centre line of a lane whose waveform may
/// reach `half_h` above and below it. Whole pixels; never less than 1 px tall where there is
/// audio; neighbouring columns with the same extent become one bar.
pub fn waveform_bars(columns: &[Option<Peak>], half_h: f32, out: &mut Vec<Bar>) {
    out.clear();
    for (index, column) in columns.iter().enumerate() {
        let Some(peak) = column else {
            continue;
        };
        let top = (-peak.max_f32().clamp(-1.0, 1.0) * half_h).round();
        let bottom = (-peak.min_f32().clamp(-1.0, 1.0) * half_h).round();
        let height = (bottom - top).max(1.0);
        match out.last_mut() {
            Some(last)
                if last.column + last.columns == index as u32
                    && last.top == top
                    && last.height == height =>
            {
                last.columns += 1;
            }
            _ => out.push(Bar {
                column: index as u32,
                columns: 1,
                top,
                height,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: SampleRate = SampleRate::SR_48000;

    fn geometry() -> Geometry {
        Geometry {
            width: 1000.0,
            height: 104.0 + 360.0,
            header_w: 300.0,
            row_h: 72.0,
        }
    }

    #[test]
    fn zones_split_the_box() {
        let g = geometry();
        assert_eq!(g.zone_at(10.0, 10.0), Zone::Corner);
        assert_eq!(g.zone_at(299.0, 103.0), Zone::Corner);
        assert_eq!(g.zone_at(300.0, 0.0), Zone::Ruler);
        assert_eq!(g.zone_at(900.0, 55.9), Zone::Ruler);
        assert_eq!(g.zone_at(900.0, 56.0), Zone::LoopStrip);
        assert_eq!(g.zone_at(900.0, 103.9), Zone::LoopStrip);
        assert_eq!(g.zone_at(900.0, 104.0), Zone::Lanes);
        assert_eq!(g.zone_at(100.0, 300.0), Zone::Headers);
        assert_eq!(g.lane_w(), 700.0);
        assert_eq!(g.rows_h(), 360.0);
    }

    #[test]
    fn rows_are_virtualised_and_scroll_is_clamped() {
        let g = geometry();
        assert_eq!(g.rows_per_page(), 5);
        assert_eq!(g.visible_rows(0.0, 128), 0..5);
        assert_eq!(g.visible_rows(36.0, 128), 0..6, "half a row at each end");
        assert_eq!(g.visible_rows(720.0, 128), 10..15);
        assert_eq!(g.visible_rows(0.0, 3), 0..3);
        assert_eq!(g.max_scroll(128), 128.0 * 72.0 - 360.0);
        assert_eq!(g.max_scroll(3), 0.0, "everything fits");
        assert_eq!(g.clamp_scroll(-20.0, 128), 0.0);
        assert_eq!(g.clamp_scroll(1e9, 128), g.max_scroll(128));
        assert_eq!(g.row_top(10, 720.0), 0.0);
        assert_eq!(g.first_row(700.0), 10);
        let last = g.visible_rows(g.max_scroll(128), 128);
        assert_eq!(last.end, 128);
    }

    #[test]
    fn the_header_has_room_for_the_colour_chip_target_beside_name_and_toggles() {
        use crate::theme::{size, space};
        // Padding, the 48 px colour chip target, the name, ARM / MUTE / SOLO, with 8 px
        // between neighbours; the name keeps at least 72 px (seven characters).
        let fixed = |toggle: f32| {
            2.0 * space::S2 + size::HIT_MIN + space::S2 + space::S2 + 3.0 * toggle + 2.0 * space::S2
        };
        assert!(HEADER_COMPACT_W - fixed(48.0) >= 72.0);
        assert!(HEADER_W - fixed(52.0) >= 100.0);
        const { assert!(size::COLOR_CHIP <= size::HIT_MIN) };
        // The smallest row still holds the 48 px targets above its meter line.
        const { assert!(ROW_HEIGHTS[0] >= size::HIT_MIN + 7.0) };
    }

    #[test]
    fn row_height_stepper_stops_at_both_ends_and_keeps_the_toggles() {
        assert_eq!(ROW_HEIGHTS[DEFAULT_ROW_STEP], 72.0);
        const { assert!(ROW_HEIGHTS[0] >= crate::theme::size::HIT_MIN + 8.0) };
        assert_eq!(step_row_height(0, false), 0);
        assert_eq!(step_row_height(0, true), 1);
        assert_eq!(
            step_row_height(ROW_HEIGHTS.len() - 1, true),
            ROW_HEIGHTS.len() - 1
        );
        assert!(ROW_HEIGHTS.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(*ROW_HEIGHTS.last().unwrap(), 160.0);
    }

    #[test]
    fn loop_handles_have_48_px_hit_areas() {
        let band = Some((200.0, 400.0));
        assert_eq!(loop_hit(100.0, band), LoopHit::Empty);
        assert_eq!(loop_hit(176.0, band), LoopHit::Start, "24 px outside");
        assert_eq!(loop_hit(175.0, band), LoopHit::Empty);
        assert_eq!(loop_hit(224.0, band), LoopHit::Start, "24 px inside");
        assert_eq!(loop_hit(300.0, band), LoopHit::Body);
        assert_eq!(loop_hit(380.0, band), LoopHit::End);
        assert_eq!(loop_hit(424.0, band), LoopHit::End);
        assert_eq!(loop_hit(425.0, band), LoopHit::Empty);
        assert_eq!(loop_hit(300.0, None), LoopHit::Empty);
        // A band narrower than the handles: the nearer edge wins, there is no body.
        let narrow = Some((200.0, 220.0));
        assert_eq!(loop_hit(205.0, narrow), LoopHit::Start);
        assert_eq!(loop_hit(216.0, narrow), LoopHit::End);
        assert_eq!(loop_hit(240.0, narrow), LoopHit::End);
    }

    #[test]
    fn drawing_a_new_loop_works_in_both_directions() {
        let drag = LoopDrag::begin(LoopHit::Empty, 48_000, None);
        assert_eq!(drag, LoopDrag::New { anchor: 48_000 });
        assert_eq!(drag.preview(96_000, 1_000_000), (48_000, 96_000));
        assert_eq!(drag.preview(10_000, 1_000_000), (10_000, 48_000));
        assert_eq!(drag.preview(9_000_000, 1_000_000), (48_000, 1_000_000));
        assert_eq!(drag.commit(96_000, 1_000_000, SR), Some((48_000, 96_000)));
        assert_eq!(drag.commit(50_000, 1_000_000, SR), None, "under 0.1 s");
        assert_eq!(drag.commit(52_800, 1_000_000, SR), Some((48_000, 52_800)));
        // Drawing over an existing loop replaces it.
        let over = LoopDrag::begin(LoopHit::Empty, 5, Some((100, 200)));
        assert_eq!(over, LoopDrag::New { anchor: 5 });
    }

    #[test]
    fn loop_handles_move_one_end_and_may_cross() {
        let range = Some((100_000, 300_000));
        let start = LoopDrag::begin(LoopHit::Start, 100_500, range);
        assert_eq!(start.preview(150_000, 1_000_000), (150_000, 300_000));
        assert_eq!(start.preview(400_000, 1_000_000), (300_000, 400_000));
        assert_eq!(
            start.commit(299_000, 1_000_000, SR),
            None,
            "too short: dropped"
        );
        let end = LoopDrag::begin(LoopHit::End, 299_000, range);
        assert_eq!(end.preview(500_000, 1_000_000), (100_000, 500_000));
        assert_eq!(end.preview(50_000, 1_000_000), (50_000, 100_000));
    }

    #[test]
    fn the_loop_body_moves_whole_and_stays_on_the_timeline() {
        let drag = LoopDrag::begin(LoopHit::Body, 200_000, Some((100_000, 300_000)));
        assert_eq!(drag.preview(250_000, 1_000_000), (150_000, 350_000));
        assert_eq!(drag.preview(0, 1_000_000), (0, 200_000));
        assert_eq!(drag.preview(2_000_000, 1_000_000), (800_000, 1_000_000));
        assert_eq!(
            drag.commit(250_000, 1_000_000, SR),
            Some((150_000, 350_000))
        );
    }

    #[test]
    fn lane_drags_lock_to_the_dominant_axis() {
        assert_eq!(dominant_axis(6.0, 1.0), Axis::Horizontal);
        assert_eq!(dominant_axis(-6.0, 2.0), Axis::Horizontal);
        assert_eq!(dominant_axis(1.0, -6.0), Axis::Vertical);
        assert_eq!(dominant_axis(4.0, 4.0), Axis::Horizontal);
    }

    #[test]
    fn wheel_scrolls_pans_and_zooms() {
        assert_eq!(
            wheel_action(0.0, -40.0, false, false),
            WheelAction::Scroll(40.0)
        );
        assert_eq!(
            wheel_action(0.0, -40.0, true, false),
            WheelAction::Pan(-40.0)
        );
        assert_eq!(
            wheel_action(30.0, 4.0, false, false),
            WheelAction::Pan(30.0)
        );
        match wheel_action(0.0, 120.0, false, true) {
            WheelAction::Zoom(f) => assert!(f > 1.0 && f < 2.0),
            other => panic!("expected zoom, got {other:?}"),
        }
        match wheel_action(0.0, -9_999.0, false, true) {
            WheelAction::Zoom(f) => assert_eq!(f, 0.5, "one event never zooms more than 2x"),
            other => panic!("expected zoom, got {other:?}"),
        }
    }

    #[test]
    fn follow_turns_the_page_at_the_right_edge() {
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 480.0,
        };
        // 1000 px wide: 10 s across. The page turns after 9 s.
        assert_eq!(follow_page(&scale, 48_000 * 5, 1000.0), None);
        assert_eq!(follow_page(&scale, 48_000 * 9, 1000.0), None);
        let paged = follow_page(&scale, 48_000 * 9 + 4_800, 1000.0).unwrap();
        assert_eq!(paged.frames_per_px, 480.0, "a page flip keeps the zoom");
        assert!((paged.x_of(48_000 * 9 + 4_800) - 100.0).abs() < 0.01);
        // The playhead jumped back before the view: page back.
        let later = TimeScale {
            origin: 4_800_000.0,
            ..scale
        };
        let back = follow_page(&later, 48_000, 1000.0).unwrap();
        assert!((back.x_of(48_000) - 100.0).abs() < 0.01);
        // Paging again right after a flip changes nothing.
        assert_eq!(follow_page(&paged, 48_000 * 9 + 4_800, 1000.0), None);
    }

    #[test]
    fn continuous_follow_holds_the_playhead_at_four_fifths() {
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 480.0,
        };
        // 900 px wide: the anchor is at 720 px = 7.2 s at this zoom, so four fifths of the
        // lanes show what was just played.
        // At the start of the timeline the view stays at 0 and the playhead travels.
        for secs in [0, 1, 3, 7] {
            let followed = follow_continuous(&scale, 48_000 * secs, 900.0);
            assert_eq!(followed.origin, 0.0, "{secs} s");
        }
        assert_eq!(
            FollowMode::Continuous.apply(&scale, 48_000 * 2, 900.0),
            None
        );
        // From the anchor on the playhead stands still and the content moves.
        let mut current = scale;
        for tenths in 73..200 {
            let playhead = 4_800 * tenths;
            let followed = follow_continuous(&current, playhead, 900.0);
            assert!((followed.x_of(playhead) - 720.0).abs() < 0.01, "{tenths}");
            assert!(
                followed.origin > current.origin,
                "the view only moves forward"
            );
            assert_eq!(followed.frames_per_px, 480.0, "following keeps the zoom");
            current = followed;
        }
        // Wherever the view was (panned away, playhead located backwards) it comes back.
        let away = TimeScale {
            origin: 9_600_000.0,
            ..scale
        };
        let back = FollowMode::Continuous
            .apply(&away, 48_000 * 10, 900.0)
            .unwrap();
        assert!((back.x_of(48_000 * 10) - 720.0).abs() < 0.01);
        assert_eq!(
            FollowMode::Continuous.apply(&back, 48_000 * 10, 900.0),
            None
        );
        // Another zoom, another width: still four fifths.
        let wide = TimeScale {
            origin: 0.0,
            frames_per_px: 48.0,
        };
        let followed = follow_continuous(&wide, 48_000 * 60, 1200.0);
        assert!((followed.x_of(48_000 * 60) - 960.0).abs() < 0.01);
    }

    #[test]
    fn follow_modes_cycle_and_apply() {
        assert_eq!(FollowMode::default(), FollowMode::Page);
        assert_eq!(FollowMode::Off.next(), FollowMode::Page);
        assert_eq!(FollowMode::Page.next(), FollowMode::Continuous);
        assert_eq!(FollowMode::Continuous.next(), FollowMode::Off);
        for mode in FollowMode::ALL {
            assert_eq!(FollowMode::from_key(mode.key()), Some(mode));
            assert!(
                mode.label().starts_with("Follow: "),
                "the mode is in the text"
            );
        }
        assert_eq!(FollowMode::from_key("sideways"), None);
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 480.0,
        };
        let far = 48_000 * 30;
        assert_eq!(FollowMode::Off.apply(&scale, far, 1000.0), None);
        assert_eq!(
            FollowMode::Page.apply(&scale, far, 1000.0),
            follow_page(&scale, far, 1000.0)
        );
        assert_eq!(FollowMode::Page.apply(&scale, 48_000 * 5, 1000.0), None);
        let scrolled = FollowMode::Continuous.apply(&scale, far, 1000.0).unwrap();
        assert!((scrolled.x_of(far) - 1000.0 * FOLLOW_ANCHOR).abs() < 0.01);
    }

    #[test]
    fn scrubbing_is_throttled() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        assert!(throttle.ready(t0, SCRUB_INTERVAL));
        assert!(!throttle.ready(t0 + Duration::from_millis(10), SCRUB_INTERVAL));
        assert!(!throttle.ready(t0 + Duration::from_millis(49), SCRUB_INTERVAL));
        assert!(throttle.ready(t0 + Duration::from_millis(50), SCRUB_INTERVAL));
        assert!(!throttle.ready(t0 + Duration::from_millis(60), SCRUB_INTERVAL));
        assert!(
            SCRUB_INTERVAL.as_millis() >= 50,
            "at most 20 Locates per second"
        );
    }

    #[test]
    fn waveform_bars_merge_runs_and_never_vanish() {
        let p = |min: i16, max: i16| Some(Peak { min, max });
        let columns = [
            p(-16_384, 16_384),
            p(-16_384, 16_384),
            None,
            p(0, 0),
            p(-32_767, 32_767),
        ];
        let mut bars = Vec::new();
        waveform_bars(&columns, 20.0, &mut bars);
        assert_eq!(
            bars,
            vec![
                Bar {
                    column: 0,
                    columns: 2,
                    top: -10.0,
                    height: 20.0
                },
                Bar {
                    column: 3,
                    columns: 1,
                    top: 0.0,
                    height: 1.0
                },
                Bar {
                    column: 4,
                    columns: 1,
                    top: -20.0,
                    height: 40.0
                },
            ]
        );
        waveform_bars(&[], 20.0, &mut bars);
        assert!(bars.is_empty());
    }
}
