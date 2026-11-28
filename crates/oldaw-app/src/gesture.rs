//! Pointer gestures shared by the timeline and the lists: a press becomes a drag only after
//! `size::DRAG_THRESHOLD` of travel, so a slightly shaky tap is still a tap.

use crate::theme::size;

/// How a press ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// Pressed and released without passing the drag threshold.
    Tap,
    /// The press had turned into a drag.
    Drag,
    /// There was no press.
    Idle,
}

/// Tracks one press from down to up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DragTracker {
    start: Option<(f32, f32)>,
    dragging: bool,
}

impl DragTracker {
    /// Pointer down at `(x, y)`.
    pub fn press(&mut self, x: f32, y: f32) {
        self.start = Some((x, y));
        self.dragging = false;
    }

    /// Pointer moved. Returns the travel since the press once the press is a drag.
    pub fn moved(&mut self, x: f32, y: f32) -> Option<(f32, f32)> {
        let (sx, sy) = self.start?;
        let (dx, dy) = (x - sx, y - sy);
        if !self.dragging && dx.hypot(dy) >= size::DRAG_THRESHOLD {
            self.dragging = true;
        }
        self.dragging.then_some((dx, dy))
    }

    /// Pointer up (or the pointer left with the button down).
    pub fn release(&mut self) -> Release {
        let result = match (self.start, self.dragging) {
            (None, _) => Release::Idle,
            (Some(_), true) => Release::Drag,
            (Some(_), false) => Release::Tap,
        };
        self.start = None;
        self.dragging = false;
        result
    }

    pub fn is_pressed(&self) -> bool {
        self.start.is_some()
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_movement_stays_a_tap() {
        let mut drag = DragTracker::default();
        assert_eq!(drag.release(), Release::Idle);
        drag.press(100.0, 100.0);
        assert!(drag.is_pressed());
        assert_eq!(drag.moved(103.0, 102.0), None);
        assert!(!drag.is_dragging());
        assert_eq!(drag.release(), Release::Tap);
        assert!(!drag.is_pressed());
    }

    #[test]
    fn travel_past_the_threshold_is_a_drag_and_stays_one() {
        let mut drag = DragTracker::default();
        drag.press(100.0, 100.0);
        assert_eq!(drag.moved(100.0, 105.9), None);
        assert_eq!(drag.moved(100.0, 106.0), Some((0.0, 6.0)));
        // Coming back near the start does not turn it back into a tap.
        assert_eq!(drag.moved(101.0, 100.0), Some((1.0, 0.0)));
        assert_eq!(drag.release(), Release::Drag);
        assert_eq!(drag.moved(200.0, 200.0), None, "no press, no drag");
    }
}
