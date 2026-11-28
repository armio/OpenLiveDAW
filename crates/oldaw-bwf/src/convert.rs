//! Sample format conversion between the engine's `f32` and on-disk encodings.
//!
//! # Bit transparency
//!
//! Audio drivers hand 24-bit network audio to applications as `f32` scaled by
//! `1 / 2^23`. Every 24-bit integer is exactly representable in an `f32` (24-bit
//! significand), so multiplying by `2^23` and rounding restores the original integer:
//! a 24-bit file written by this module is a bit-exact copy of a 24-bit Dante or
//! AES67 stream. No dither is applied (none is needed at 24 bits; 16-bit files are
//! plainly rounded and meant for reference copies, not masters).

use crate::format::SampleFormat;

const SCALE_24: f32 = 8_388_608.0; // 2^23
const SCALE_16: f32 = 32_768.0; // 2^15

/// Convert one sample to a 24-bit integer with rounding and saturation. NaN maps to 0.
#[inline]
pub fn f32_to_pcm24(s: f32) -> i32 {
    // `as i32` saturates and turns NaN into 0.
    ((s * SCALE_24).round() as i32).clamp(-8_388_608, 8_388_607)
}

/// Convert one sample to a 16-bit integer with rounding and saturation. NaN maps to 0.
#[inline]
pub fn f32_to_pcm16(s: f32) -> i16 {
    ((s * SCALE_16).round() as i32).clamp(-32_768, 32_767) as i16
}

/// Convert a 24-bit integer (sign-extended in an `i32`) to `f32`.
#[inline]
pub fn pcm24_to_f32(v: i32) -> f32 {
    v as f32 / SCALE_24
}

/// Convert a 16-bit integer to `f32`.
#[inline]
pub fn pcm16_to_f32(v: i16) -> f32 {
    v as f32 / SCALE_16
}

/// Append `samples` to `out` in the given on-disk encoding (little-endian).
pub fn encode_from_f32(format: SampleFormat, samples: &[f32], out: &mut Vec<u8>) {
    out.reserve(samples.len() * format.bytes());
    match format {
        SampleFormat::Pcm24 => {
            for &s in samples {
                let v = f32_to_pcm24(s);
                out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8]);
            }
        }
        SampleFormat::Pcm16 => {
            for &s in samples {
                out.extend_from_slice(&f32_to_pcm16(s).to_le_bytes());
            }
        }
        SampleFormat::Float32 => {
            for &s in samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
}

/// Decode on-disk bytes into `out`; returns the number of samples decoded
/// (`bytes.len() / bytes_per_sample`, limited by `out.len()`).
pub fn decode_to_f32(format: SampleFormat, bytes: &[u8], out: &mut [f32]) -> usize {
    let width = format.bytes();
    let n = (bytes.len() / width).min(out.len());
    match format {
        SampleFormat::Pcm24 => {
            for (o, b) in out[..n].iter_mut().zip(bytes.chunks_exact(3)) {
                // Assemble in the top three bytes, then shift down to sign-extend.
                let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                *o = pcm24_to_f32(v);
            }
        }
        SampleFormat::Pcm16 => {
            for (o, b) in out[..n].iter_mut().zip(bytes.chunks_exact(2)) {
                *o = pcm16_to_f32(i16::from_le_bytes([b[0], b[1]]));
            }
        }
        SampleFormat::Float32 => {
            for (o, b) in out[..n].iter_mut().zip(bytes.chunks_exact(4)) {
                *o = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm24_is_bit_transparent_for_every_boundary_value() {
        let interesting = [
            -8_388_608, -8_388_607, -4_194_305, -65_537, -257, -2, -1, 0, 1, 2, 255, 256, 65_535,
            4_194_303, 8_388_606, 8_388_607,
        ];
        for v in interesting {
            assert_eq!(f32_to_pcm24(pcm24_to_f32(v)), v);
        }
        // A deterministic sweep across the whole range.
        let mut v: i32 = -8_388_608;
        while v <= 8_388_607 {
            assert_eq!(f32_to_pcm24(pcm24_to_f32(v)), v);
            v += 4_099;
        }
    }

    #[test]
    fn pcm16_round_trips() {
        for v in [i16::MIN, -1, 0, 1, 12_345, i16::MAX] {
            assert_eq!(f32_to_pcm16(pcm16_to_f32(v)), v);
        }
    }

    #[test]
    fn out_of_range_and_nan_are_tamed() {
        assert_eq!(f32_to_pcm24(1.0), 8_388_607);
        assert_eq!(f32_to_pcm24(2.5), 8_388_607);
        assert_eq!(f32_to_pcm24(-1.0), -8_388_608);
        assert_eq!(f32_to_pcm24(-9.0), -8_388_608);
        assert_eq!(f32_to_pcm24(f32::NAN), 0);
        assert_eq!(f32_to_pcm24(f32::INFINITY), 8_388_607);
        assert_eq!(f32_to_pcm24(f32::NEG_INFINITY), -8_388_608);
        assert_eq!(f32_to_pcm16(1.0), 32_767);
        assert_eq!(f32_to_pcm16(f32::NAN), 0);
    }

    #[test]
    fn encode_decode_all_formats() {
        let src: Vec<f32> = [-1.0f32, -0.5, -1.0 / 8_388_608.0, 0.0, 0.25, 0.999_999]
            .into_iter()
            .collect();
        for format in [
            SampleFormat::Pcm16,
            SampleFormat::Pcm24,
            SampleFormat::Float32,
        ] {
            let mut bytes = Vec::new();
            encode_from_f32(format, &src, &mut bytes);
            assert_eq!(bytes.len(), src.len() * format.bytes());
            let mut back = vec![0f32; src.len()];
            assert_eq!(decode_to_f32(format, &bytes, &mut back), src.len());
            let tolerance = match format {
                SampleFormat::Pcm16 => 1.0 / 32_768.0,
                SampleFormat::Pcm24 => 1.0 / 8_388_608.0,
                SampleFormat::Float32 => 0.0,
            };
            for (a, b) in src.iter().zip(&back) {
                assert!((a - b).abs() <= tolerance, "{format:?}: {a} vs {b}");
            }
        }
        // Negative 24-bit values keep their sign through the 3-byte packing.
        let mut bytes = Vec::new();
        encode_from_f32(SampleFormat::Pcm24, &[-1.0 / 8_388_608.0], &mut bytes);
        assert_eq!(bytes, [0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn decode_stops_at_the_shorter_side() {
        let mut out = [0f32; 2];
        assert_eq!(
            decode_to_f32(SampleFormat::Pcm16, &[0, 0, 0, 0x40, 0xFF], &mut out),
            2
        );
        assert_eq!(out, [0.0, 0.5]);
        let mut one = [0f32; 1];
        assert_eq!(
            decode_to_f32(SampleFormat::Pcm16, &[0, 0, 0, 0x40], &mut one),
            1
        );
    }
}
