//! Dark, high-contrast palette for a front-of-house environment.
//!
//! Colors are plain `u32` RGB so they can be used both with `rgb(..)` in the
//! div styling API and inside custom paint code.

pub const BG: u32 = 0x0e1013;
pub const PANEL: u32 = 0x16191e;
pub const PANEL_RAISED: u32 = 0x1f242b;
pub const BORDER: u32 = 0x2c333c;
pub const TEXT: u32 = 0xe6e9ee;
pub const TEXT_DIM: u32 = 0x8b94a1;
pub const ACCENT: u32 = 0x3d8bfd;
pub const RECORD: u32 = 0xe5383b;
pub const RECORD_DIM: u32 = 0x5a1a1c;
pub const PLAY: u32 = 0x2fbf71;
pub const PLAY_DIM: u32 = 0x174d31;
pub const METER_GREEN: u32 = 0x2fbf71;
pub const METER_YELLOW: u32 = 0xf2c14e;
pub const METER_RED: u32 = 0xe5383b;
pub const METER_TRACK: u32 = 0x090a0c;

/// Minimum touch target edge, in logical pixels.
pub const TOUCH: f32 = 56.0;
/// Pointer travel (logical px) before a press turns into a drag.
pub const DRAG_SLOP: f32 = 6.0;
