//! Colors for tracks and markers, with WCAG contrast helpers.
//!
//! Colors are serialized as `"#RRGGBB"` strings so session files stay readable.

use crate::error::{CoreError, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// An opaque 8-bit sRGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Rgb = Rgb::new(0, 0, 0);
    pub const WHITE: Rgb = Rgb::new(255, 255, 255);

    /// Construct from components.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Rgb { r, g, b }
    }

    /// Construct from a `0xRRGGBB` value.
    pub const fn from_u32(v: u32) -> Self {
        Rgb {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        }
    }

    /// The color as `0xRRGGBB`.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    /// Parse `"#RRGGBB"`, `"RRGGBB"` or the short `"#RGB"` form.
    pub fn from_hex(s: &str) -> Result<Self> {
        let t = s.trim().trim_start_matches('#');
        let bad = || CoreError::InvalidColor(s.to_string());
        if !t.is_ascii() {
            return Err(bad());
        }
        match t.len() {
            6 => u32::from_str_radix(t, 16)
                .map(Rgb::from_u32)
                .map_err(|_| bad()),
            3 => {
                let v = u32::from_str_radix(t, 16).map_err(|_| bad())?;
                let (r, g, b) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
                Ok(Rgb::new((r * 17) as u8, (g * 17) as u8, (b * 17) as u8))
            }
            _ => Err(bad()),
        }
    }

    /// Format as `"#RRGGBB"`.
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// WCAG 2.x relative luminance in `0.0..=1.0`.
    pub fn relative_luminance(self) -> f64 {
        fn lin(c: u8) -> f64 {
            let c = c as f64 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG 2.x contrast ratio between two colors, in `1.0..=21.0`.
    pub fn contrast_ratio(self, other: Rgb) -> f64 {
        let (a, b) = (self.relative_luminance(), other.relative_luminance());
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Black or white, whichever is more legible as text on this color.
    pub fn readable_text(self) -> Rgb {
        if self.contrast_ratio(Rgb::BLACK) >= self.contrast_ratio(Rgb::WHITE) {
            Rgb::BLACK
        } else {
            Rgb::WHITE
        }
    }

    /// Linear blend towards `other` (`t` in `0.0..=1.0`).
    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let f = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb::new(f(self.r, other.r), f(self.g, other.g), f(self.b, other.b))
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Rgb::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Default track colors, cycled when no console color is available.
///
/// Chosen to stay distinguishable on a dark surface (each holds at least 3:1 against
/// `#0F172A`).
pub const DEFAULT_TRACK_PALETTE: [Rgb; 8] = [
    Rgb::from_u32(0x3B82F6), // blue
    Rgb::from_u32(0x22D3EE), // cyan
    Rgb::from_u32(0x34D399), // green
    Rgb::from_u32(0xFACC15), // yellow
    Rgb::from_u32(0xFB923C), // orange
    Rgb::from_u32(0xF87171), // red
    Rgb::from_u32(0xF472B6), // pink
    Rgb::from_u32(0xA78BFA), // purple
];

/// Neutral color used for tracks whose console color is "off".
pub const NEUTRAL_TRACK_COLOR: Rgb = Rgb::from_u32(0x94A3B8);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let c = Rgb::from_hex("#22c55e").unwrap();
        assert_eq!(c, Rgb::new(0x22, 0xC5, 0x5E));
        assert_eq!(c.to_hex(), "#22C55E");
        assert_eq!(Rgb::from_hex("fff").unwrap(), Rgb::WHITE);
        assert!(Rgb::from_hex("#12345").is_err());
        assert!(Rgb::from_hex("#gggggg").is_err());
        assert!(Rgb::from_hex("#ééé").is_err());
    }

    #[test]
    fn serde_as_string() {
        let json = serde_json::to_string(&Rgb::from_u32(0x0F172A)).unwrap();
        assert_eq!(json, "\"#0F172A\"");
        let back: Rgb = serde_json::from_str(&json).unwrap();
        assert_eq!(back.to_u32(), 0x0F172A);
    }

    #[test]
    fn contrast() {
        assert!((Rgb::BLACK.contrast_ratio(Rgb::WHITE) - 21.0).abs() < 1e-9);
        assert!((Rgb::WHITE.contrast_ratio(Rgb::WHITE) - 1.0).abs() < 1e-9);
        assert_eq!(Rgb::from_u32(0xFACC15).readable_text(), Rgb::BLACK);
        assert_eq!(Rgb::from_u32(0x1E3A8A).readable_text(), Rgb::WHITE);
    }

    #[test]
    fn palette_is_visible_on_dark_surface() {
        let surface = Rgb::from_u32(0x0F172A);
        for c in DEFAULT_TRACK_PALETTE {
            assert!(c.contrast_ratio(surface) >= 3.0, "{c} too dim on {surface}");
        }
        assert!(NEUTRAL_TRACK_COLOR.contrast_ratio(surface) >= 3.0);
    }
}
