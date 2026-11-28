//! Coordinate maths of the timeline view: frames to pixels, zooming, panning, ruler ticks,
//! lanes and label placement. Nothing here needs a window.

use oldaw_core::{Frames, SampleRate};

/// Height of the time ruler.
pub const RULER_H: f32 = 36.0;
/// Height of the lane holding the marker flags' labels.
pub const MARKER_LANE_H: f32 = 40.0;
/// Shortest span the whole width may show, in seconds (the zoom-in limit).
pub const MIN_VISIBLE_SECS: f64 = 5.0;
/// Shortest session length the view is laid out for, so an empty session still has a ruler.
pub const MIN_SESSION_SECS: f64 = 60.0;
/// Free space kept after the end of the material, as a fraction of the visible span.
pub const END_MARGIN: f64 = 0.04;
/// Space left of frame zero, so the playhead's head is whole at the very start.
pub const START_PAD_PX: f32 = 12.0;
/// One tap of a zoom button.
pub const ZOOM_STEP: f64 = 2.0;
/// Major ruler ticks are at least this far apart.
pub const TICK_MIN_PX: f32 = 96.0;
/// A tap this close to a marker flag locates to the marker itself.
pub const SNAP_PX: f32 = 14.0;

/// Maps session frames to pixels along the timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeScale {
    /// Frame at the left edge.
    pub origin: f64,
    /// Frames per logical pixel.
    pub frames_per_px: f64,
}

/// Length the view is laid out for: the material, or a minute for an empty session.
pub fn extent(total: Frames, sr: SampleRate) -> f64 {
    (total as f64).max(MIN_SESSION_SECS * sr.hz() as f64)
}

impl TimeScale {
    /// The whole session across `width` pixels.
    pub fn fit(total: Frames, width: f32, sr: SampleRate) -> TimeScale {
        let usable = (width - START_PAD_PX).max(1.0) as f64;
        let frames_per_px = extent(total, sr) * (1.0 + END_MARGIN) / usable;
        TimeScale {
            origin: -(START_PAD_PX as f64) * frames_per_px,
            frames_per_px,
        }
    }

    /// Pixel offset of `frame` from the left edge (may be outside the view).
    pub fn x_of(&self, frame: Frames) -> f32 {
        ((frame as f64 - self.origin) / self.frames_per_px) as f32
    }

    /// Frame under pixel offset `x`.
    pub fn frame_at(&self, x: f32) -> Frames {
        (self.origin + x as f64 * self.frames_per_px)
            .round()
            .max(0.0) as Frames
    }

    /// First and last visible frame for a view `width` pixels wide.
    #[cfg(test)]
    pub fn visible(&self, width: f32) -> (Frames, Frames) {
        (self.frame_at(0.0), self.frame_at(width))
    }

    /// Zoom by `factor` (> 1 zooms in) keeping the frame under `anchor_x` where it is.
    pub fn zoomed(&self, factor: f64, anchor_x: f32) -> TimeScale {
        let anchor = self.origin + anchor_x as f64 * self.frames_per_px;
        let frames_per_px = self.frames_per_px / factor;
        TimeScale {
            origin: anchor - anchor_x as f64 * frames_per_px,
            frames_per_px,
        }
    }

    /// Move the content by `dx` pixels (positive = content moves right, earlier time shows).
    pub fn panned(&self, dx: f32) -> TimeScale {
        TimeScale {
            origin: self.origin - dx as f64 * self.frames_per_px,
            ..*self
        }
    }

    /// Keep the zoom between "five seconds across" and "whole session", and the view inside
    /// the session.
    pub fn clamped(&self, total: Frames, width: f32, sr: SampleRate) -> TimeScale {
        let width = width.max(1.0) as f64;
        let widest = TimeScale::fit(total, width as f32, sr).frames_per_px;
        let closest = (MIN_VISIBLE_SECS * sr.hz() as f64 / width).min(widest);
        let frames_per_px = self.frames_per_px.clamp(closest, widest);
        let span = frames_per_px * width;
        let min_origin = -(START_PAD_PX as f64) * frames_per_px;
        let max_origin = (extent(total, sr) * (1.0 + END_MARGIN) - span).max(min_origin);
        TimeScale {
            origin: self.origin.clamp(min_origin, max_origin),
            frames_per_px,
        }
    }

    /// Whether the zoom buttons can still move: `(can zoom out, can zoom in)`.
    pub fn zoom_limits(&self, total: Frames, width: f32, sr: SampleRate) -> (bool, bool) {
        let out = self
            .zoomed(1.0 / ZOOM_STEP, 0.0)
            .clamped(total, width, sr)
            .frames_per_px;
        let inn = self
            .zoomed(ZOOM_STEP, 0.0)
            .clamped(total, width, sr)
            .frames_per_px;
        (
            out > self.frames_per_px * 1.001,
            inn < self.frames_per_px * 0.999,
        )
    }

    /// Bring `frame` into view if it is outside: it lands a tenth of the width from the
    /// left edge, like turning a page.
    pub fn revealing(&self, frame: Frames, width: f32) -> TimeScale {
        let x = self.x_of(frame);
        if (0.0..=width).contains(&x) {
            *self
        } else {
            TimeScale {
                origin: frame as f64 - 0.1 * width as f64 * self.frames_per_px,
                ..*self
            }
        }
    }
}

/// Ruler steps in seconds, ascending.
const STEPS: [f64; 15] = [
    1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
    14400.0,
];

/// Seconds between major ticks so that they are at least `TICK_MIN_PX` apart.
pub fn tick_step_secs(scale: &TimeScale, sr: SampleRate) -> f64 {
    let secs_per_px = scale.frames_per_px / sr.hz() as f64;
    let wanted = secs_per_px * TICK_MIN_PX as f64;
    STEPS
        .iter()
        .copied()
        .find(|s| *s >= wanted)
        .unwrap_or(STEPS[STEPS.len() - 1])
}

/// One major tick of the ruler.
#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub x: f32,
    pub label: String,
}

/// The major ticks visible in a view `width` pixels wide.
pub fn ticks(scale: &TimeScale, width: f32, sr: SampleRate) -> Vec<Tick> {
    let step = tick_step_secs(scale, sr);
    let hz = sr.hz() as f64;
    let first = (scale.origin / hz / step).ceil().max(0.0) as u64;
    let mut out = Vec::new();
    for n in first.. {
        let secs = n as f64 * step;
        let x = ((secs * hz - scale.origin) / scale.frames_per_px) as f32;
        if x > width || out.len() >= 256 {
            break;
        }
        out.push(Tick {
            x,
            label: ruler_label(secs as u64),
        });
    }
    out
}

/// `m:ss` below an hour, `h:mm:ss` from there.
pub fn ruler_label(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Vertical bands of the timeline canvas: `(top, height)` each, relative to the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lanes {
    pub ruler: (f32, f32),
    pub markers: (f32, f32),
    pub takes: (f32, f32),
}

impl Lanes {
    pub fn compute(height: f32) -> Lanes {
        let ruler = RULER_H.min(height);
        let markers = MARKER_LANE_H.min((height - ruler).max(0.0));
        let top = ruler + markers;
        Lanes {
            ruler: (0.0, ruler),
            markers: (ruler, markers),
            takes: (top, (height - top).max(0.0)),
        }
    }
}

/// Decide which labels are drawn so that none overlap: `(left edge, width)` per label, in
/// ascending order of `left`. A label that would touch the previous drawn one is dropped
/// (its flag line is still drawn).
pub fn place_labels(labels: &[(f32, f32)], gap: f32) -> Vec<bool> {
    let mut next_free = f32::NEG_INFINITY;
    labels
        .iter()
        .map(|(left, width)| {
            let fits = *left >= next_free;
            if fits {
                next_free = left + width + gap;
            }
            fits
        })
        .collect()
}

/// The marker position a tap at `x` snaps to, if a flag is within [`SNAP_PX`].
pub fn snap_to_marker(x: f32, scale: &TimeScale, markers: &[Frames]) -> Option<Frames> {
    markers
        .iter()
        .map(|m| (*m, (scale.x_of(*m) - x).abs()))
        .filter(|(_, distance)| *distance <= SNAP_PX)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(m, _)| m)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: SampleRate = SampleRate::SR_48000;
    const MINUTE: Frames = 48_000 * 60;

    #[test]
    fn fit_shows_the_whole_session_with_a_margin() {
        let scale = TimeScale::fit(10 * MINUTE, 1000.0, SR);
        assert!((scale.x_of(0) - START_PAD_PX).abs() < 0.01);
        let end_x = scale.x_of(10 * MINUTE);
        assert!(end_x > 950.0 && end_x < 1000.0, "{end_x}");
        // An empty session is laid out as one minute.
        let empty = TimeScale::fit(0, 1000.0, SR);
        assert!(empty.x_of(MINUTE) > 950.0);
    }

    #[test]
    fn frames_and_pixels_round_trip() {
        let scale = TimeScale {
            origin: 96_000.0,
            frames_per_px: 480.0,
        };
        assert_eq!(scale.x_of(96_000), 0.0);
        assert_eq!(scale.x_of(144_000), 100.0);
        assert_eq!(scale.frame_at(100.0), 144_000);
        assert_eq!(scale.frame_at(-1_000.0), 0, "never negative");
        assert_eq!(scale.visible(200.0), (96_000, 192_000));
    }

    #[test]
    fn zoom_keeps_the_anchor_in_place() {
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 1000.0,
        };
        let anchor_frame = scale.frame_at(300.0);
        let zoomed = scale.zoomed(ZOOM_STEP, 300.0);
        assert_eq!(zoomed.frames_per_px, 500.0);
        assert_eq!(zoomed.frame_at(300.0), anchor_frame);
        let back = zoomed.zoomed(1.0 / ZOOM_STEP, 300.0);
        assert!((back.origin - scale.origin).abs() < 1e-6);
    }

    #[test]
    fn pan_moves_content_with_the_finger() {
        let scale = TimeScale {
            origin: 48_000.0,
            frames_per_px: 100.0,
        };
        // Dragging right by 50 px shows earlier material.
        assert_eq!(scale.panned(50.0).origin, 43_000.0);
        assert_eq!(scale.panned(-50.0).origin, 53_000.0);
    }

    #[test]
    fn clamping_limits_zoom_and_position() {
        let total = 10 * MINUTE;
        let fit = TimeScale::fit(total, 1000.0, SR);
        // Cannot zoom out past the whole session, cannot pan before zero.
        let out = fit.zoomed(0.25, 500.0).clamped(total, 1000.0, SR);
        assert_eq!(out, fit);
        // Cannot zoom in past five seconds across the width.
        let mut close = fit;
        for _ in 0..40 {
            close = close.zoomed(ZOOM_STEP, 0.0).clamped(total, 1000.0, SR);
        }
        assert!((close.frames_per_px - 5.0 * 48_000.0 / 1000.0).abs() < 1e-6);
        // Panned all the way back, frame zero sits at the start padding.
        let home = close.panned(1.0e9).clamped(total, 1000.0, SR);
        assert!((home.x_of(0) - START_PAD_PX).abs() < 0.01);
        assert_eq!(close.zoom_limits(total, 1000.0, SR), (true, false));
        assert_eq!(fit.zoom_limits(total, 1000.0, SR), (false, true));
        // Cannot pan past the end.
        let far = close.panned(-1.0e9).clamped(total, 1000.0, SR);
        let (_, last) = far.visible(1000.0);
        assert!(last >= total && last as f64 <= total as f64 * (1.0 + END_MARGIN) + 1.0);
    }

    #[test]
    fn revealing_pages_only_when_needed() {
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 480.0,
        };
        assert_eq!(scale.revealing(48_000, 1000.0), scale);
        let paged = scale.revealing(960_000, 1000.0);
        assert!((paged.x_of(960_000) - 100.0).abs() < 0.01);
    }

    #[test]
    fn ruler_steps_follow_the_zoom() {
        // 10 minutes over 1000 px: 0.6 s per px -> a tick every 60 s is 100 px apart.
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 0.6 * 48_000.0,
        };
        assert_eq!(tick_step_secs(&scale, SR), 60.0);
        let all = ticks(&scale, 1000.0, SR);
        assert_eq!(all.len(), 11);
        assert_eq!(
            all[0],
            Tick {
                x: 0.0,
                label: "0:00".into()
            }
        );
        assert_eq!(all[1].label, "1:00");
        assert!((all[1].x - 100.0).abs() < 0.01);
        // Zoomed far in: one-second steps.
        let close = TimeScale {
            origin: 90.5 * 48_000.0,
            frames_per_px: 240.0,
        };
        assert_eq!(tick_step_secs(&close, SR), 1.0);
        assert_eq!(ticks(&close, 1000.0, SR)[0].label, "1:31");
        assert_eq!(ruler_label(3_725), "1:02:05");
    }

    #[test]
    fn lanes_stack_and_fill_the_height() {
        let lanes = Lanes::compute(300.0);
        assert_eq!(lanes.ruler, (0.0, RULER_H));
        assert_eq!(lanes.markers, (RULER_H, MARKER_LANE_H));
        assert_eq!(
            lanes.takes,
            (RULER_H + MARKER_LANE_H, 300.0 - RULER_H - MARKER_LANE_H)
        );
        assert_eq!(Lanes::compute(20.0).takes.1, 0.0);
    }

    #[test]
    fn overlapping_labels_are_dropped() {
        let labels = [(0.0, 50.0), (40.0, 50.0), (60.0, 30.0), (95.0, 10.0)];
        assert_eq!(place_labels(&labels, 4.0), vec![true, false, true, true]);
        assert!(place_labels(&[], 4.0).is_empty());
    }

    #[test]
    fn taps_snap_to_the_nearest_flag() {
        let scale = TimeScale {
            origin: 0.0,
            frames_per_px: 100.0,
        };
        let markers = [10_000, 12_000, 50_000];
        assert_eq!(snap_to_marker(105.0, &scale, &markers), Some(10_000));
        assert_eq!(snap_to_marker(116.0, &scale, &markers), Some(12_000));
        assert_eq!(snap_to_marker(300.0, &scale, &markers), None);
    }
}
