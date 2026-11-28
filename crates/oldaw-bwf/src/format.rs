//! RIFF/WAVE, Broadcast WAV (`bext`) and RF64 (`ds64`) structures: building the
//! header, parsing it back and patching the size fields.

use crate::sys;
use crate::{BwfError, Result};
use std::fs::File;
use std::path::Path;

pub(crate) const WAVE_FORMAT_PCM: u16 = 0x0001;
pub(crate) const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
pub(crate) const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Tail shared by the PCM and IEEE-float sub-format GUIDs of WAVE_FORMAT_EXTENSIBLE.
const SUBFORMAT_TAIL: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Size of the fixed part of a `bext` chunk (EBU Tech 3285 v2).
pub(crate) const BEXT_FIXED: usize = 602;
/// Size of a `ds64` chunk body with an empty table.
pub(crate) const DS64_BODY: u32 = 28;
/// Offset of the chunk that directly follows `WAVE` (the ds64 slot).
pub(crate) const DS64_SLOT: u64 = 12;
/// Largest value a 32-bit RIFF size field can hold.
pub(crate) const U32_LIMIT: u64 = u32::MAX as u64;
/// Do not read metadata chunks larger than this into memory.
const MAX_META: u64 = 4 << 20;

/// On-disk sample encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    /// 16-bit signed integer PCM.
    Pcm16,
    /// 24-bit signed integer PCM, three bytes per sample.
    Pcm24,
    /// 32-bit IEEE float.
    Float32,
}

impl SampleFormat {
    /// Bits per sample.
    pub const fn bits(self) -> u16 {
        match self {
            SampleFormat::Pcm16 => 16,
            SampleFormat::Pcm24 => 24,
            SampleFormat::Float32 => 32,
        }
    }

    /// Bytes per sample.
    pub const fn bytes(self) -> usize {
        self.bits() as usize / 8
    }

    /// Whether the encoding is floating point.
    pub const fn is_float(self) -> bool {
        matches!(self, SampleFormat::Float32)
    }
}

/// Basic audio parameters of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WavSpec {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: SampleFormat,
}

impl WavSpec {
    /// A mono file, the normal case for a multitrack recorder.
    pub const fn mono(sample_rate: u32, format: SampleFormat) -> Self {
        WavSpec {
            sample_rate,
            channels: 1,
            format,
        }
    }

    /// Bytes per frame (all channels).
    pub const fn block_align(&self) -> usize {
        self.channels as usize * self.format.bytes()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.channels == 0 {
            return Err(BwfError::InvalidArgument("channel count is zero".into()));
        }
        if self.sample_rate == 0 {
            return Err(BwfError::InvalidArgument("sample rate is zero".into()));
        }
        if self.block_align() > u16::MAX as usize {
            return Err(BwfError::InvalidArgument(
                "too many channels for a WAV file".into(),
            ));
        }
        Ok(())
    }
}

/// Broadcast Audio Extension (`bext`) metadata.
///
/// Text fields are ASCII and silently truncated to the field size; non-ASCII
/// characters are replaced by `_` (the standard requires ASCII; track names with
/// accents also go into the iXML chunk, which is UTF-8).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct BextInfo {
    /// Free description, up to 256 characters.
    pub description: String,
    /// Producing application, up to 32 characters.
    pub originator: String,
    /// Unique reference for the recording, up to 32 characters.
    pub originator_reference: String,
    /// `yyyy-mm-dd`.
    pub origination_date: String,
    /// `hh:mm:ss`.
    pub origination_time: String,
    /// Position of the first sample in samples since midnight. DAWs use this for
    /// "spot to original time stamp".
    pub time_reference: u64,
    /// Encoding history, e.g. `A=PCM,F=48000,W=24,M=mono,T=OpenLiveDAW`.
    pub coding_history: String,
}

impl BextInfo {
    /// The conventional coding-history line for a linear PCM recording.
    pub fn coding_history_for(spec: &WavSpec, originator: &str) -> String {
        let mode = match spec.channels {
            1 => "mono".to_string(),
            2 => "stereo".to_string(),
            n => format!("{n}ch"),
        };
        format!(
            "A=PCM,F={},W={},M={},T={}\r\n",
            spec.sample_rate,
            spec.format.bits(),
            mode,
            originator
        )
    }

    fn to_bytes(&self) -> Vec<u8> {
        fn field(out: &mut Vec<u8>, text: &str, len: usize) {
            let start = out.len();
            out.extend(text.chars().take(len).map(|c| {
                if c.is_ascii() && !c.is_ascii_control() {
                    c as u8
                } else {
                    b'_'
                }
            }));
            out.resize(start + len, 0);
        }
        let mut out = Vec::with_capacity(BEXT_FIXED + self.coding_history.len() + 1);
        field(&mut out, &self.description, 256);
        field(&mut out, &self.originator, 32);
        field(&mut out, &self.originator_reference, 32);
        field(&mut out, &self.origination_date, 10);
        field(&mut out, &self.origination_time, 8);
        out.extend_from_slice(&(self.time_reference as u32).to_le_bytes());
        out.extend_from_slice(&((self.time_reference >> 32) as u32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // version 1: UMID field present
        out.resize(out.len() + 64, 0); // UMID (not used)
        out.resize(out.len() + 10, 0); // loudness fields (version 2; unused)
        out.resize(out.len() + 180, 0); // reserved
        debug_assert_eq!(out.len(), BEXT_FIXED);
        // Coding history keeps CR/LF, so it is copied as ASCII without the control
        // character filter.
        out.extend(
            self.coding_history
                .bytes()
                .map(|b| if b.is_ascii() { b } else { b'_' }),
        );
        out
    }

    fn from_bytes(b: &[u8]) -> Option<BextInfo> {
        if b.len() < 256 + 32 + 32 + 10 + 8 + 8 {
            return None;
        }
        fn text(b: &[u8]) -> String {
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            String::from_utf8_lossy(&b[..end]).trim_end().to_string()
        }
        let lo = u32::from_le_bytes(b[338..342].try_into().ok()?) as u64;
        let hi = u32::from_le_bytes(b[342..346].try_into().ok()?) as u64;
        Some(BextInfo {
            description: text(&b[0..256]),
            originator: text(&b[256..288]),
            originator_reference: text(&b[288..320]),
            origination_date: text(&b[320..330]),
            origination_time: text(&b[330..338]),
            time_reference: (hi << 32) | lo,
            coding_history: if b.len() > BEXT_FIXED {
                text(&b[BEXT_FIXED..])
            } else {
                String::new()
            },
        })
    }
}

/// Where the size fields live in a particular file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// A 28-byte `JUNK` or `ds64` chunk sits at offset 12 and can hold ds64.
    pub has_ds64_slot: bool,
    /// Offset of the 32-bit sample count inside the `fact` chunk, if present.
    pub fact_pos: Option<u64>,
    /// Offset of the `data` chunk's 32-bit size field.
    pub data_size_pos: u64,
    /// Offset of the first audio byte.
    pub data_offset: u64,
    /// Bytes per frame.
    pub block_align: u64,
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

fn fmt_body(spec: &WavSpec) -> Vec<u8> {
    let block_align = spec.block_align() as u16;
    let byte_rate = spec.sample_rate.saturating_mul(block_align as u32);
    let base_tag = if spec.format.is_float() {
        WAVE_FORMAT_IEEE_FLOAT
    } else {
        WAVE_FORMAT_PCM
    };
    // Mono and stereo use the plain tags every reader understands; more channels
    // need WAVE_FORMAT_EXTENSIBLE.
    let extensible = spec.channels > 2;
    let mut b = Vec::with_capacity(40);
    b.extend_from_slice(
        &(if extensible {
            WAVE_FORMAT_EXTENSIBLE
        } else {
            base_tag
        })
        .to_le_bytes(),
    );
    b.extend_from_slice(&spec.channels.to_le_bytes());
    b.extend_from_slice(&spec.sample_rate.to_le_bytes());
    b.extend_from_slice(&byte_rate.to_le_bytes());
    b.extend_from_slice(&block_align.to_le_bytes());
    b.extend_from_slice(&spec.format.bits().to_le_bytes());
    if extensible {
        b.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        b.extend_from_slice(&spec.format.bits().to_le_bytes()); // valid bits
        b.extend_from_slice(&0u32.to_le_bytes()); // channel mask: unspecified
        b.extend_from_slice(&base_tag.to_le_bytes());
        b.extend_from_slice(&SUBFORMAT_TAIL);
    }
    b
}

/// Build the complete header (everything before the first audio byte) for an empty
/// file, plus the positions of its size fields.
pub(crate) fn build_header(
    spec: &WavSpec,
    bext: Option<&BextInfo>,
    ixml: Option<&str>,
    data_alignment: u32,
    start_as_rf64: bool,
) -> (Vec<u8>, Layout) {
    let mut h = Vec::with_capacity(4096);
    h.extend_from_slice(if start_as_rf64 { b"RF64" } else { b"RIFF" });
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(b"WAVE");
    debug_assert_eq!(h.len() as u64, DS64_SLOT);
    chunk(
        &mut h,
        if start_as_rf64 { b"ds64" } else { b"JUNK" },
        &[0u8; DS64_BODY as usize],
    );
    if let Some(bext) = bext {
        chunk(&mut h, b"bext", &bext.to_bytes());
    }
    if let Some(ixml) = ixml {
        chunk(&mut h, b"iXML", ixml.as_bytes());
    }
    chunk(&mut h, b"fmt ", &fmt_body(spec));
    let fact_pos = if spec.format.is_float() {
        let pos = h.len() as u64 + 8;
        chunk(&mut h, b"fact", &0u32.to_le_bytes());
        Some(pos)
    } else {
        None
    };
    // Pad so that the audio starts on an alignment boundary. The filler chunk needs
    // 8 bytes of header itself, as does the data chunk.
    let align = data_alignment as usize;
    if align > 1 && (h.len() + 8) % align != 0 {
        let target = (h.len() + 16).div_ceil(align) * align;
        let fill = target - h.len() - 16;
        chunk(&mut h, b"PAD ", &vec![0u8; fill]);
    }
    h.extend_from_slice(b"data");
    let data_size_pos = h.len() as u64;
    h.extend_from_slice(&0u32.to_le_bytes());
    let layout = Layout {
        has_ds64_slot: true,
        fact_pos,
        data_size_pos,
        data_offset: h.len() as u64,
        block_align: spec.block_align() as u64,
    };
    // Give the empty file a correct RIFF size straight away.
    let riff = (h.len() as u64 - 8) as u32;
    if start_as_rf64 {
        h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        h[20..28].copy_from_slice(&(riff as u64).to_le_bytes());
        h[data_size_pos as usize..data_size_pos as usize + 4]
            .copy_from_slice(&u32::MAX.to_le_bytes());
    } else {
        h[4..8].copy_from_slice(&riff.to_le_bytes());
    }
    (h, layout)
}

/// Rewrite the size fields for `data_bytes` of audio. Switches the file to RF64 when
/// the sizes no longer fit 32 bits (or `force_rf64`), and returns whether the file is
/// RF64 afterwards. `rf64_threshold` is `U32_LIMIT` in production; tests lower it.
pub(crate) fn patch_sizes(
    file: &File,
    path: &Path,
    layout: &Layout,
    data_bytes: u64,
    rf64_threshold: u64,
    force_rf64: bool,
) -> Result<bool> {
    let io = |e| BwfError::io(path, e);
    let total = layout.data_offset + data_bytes + (data_bytes & 1);
    let riff_size = total - 8;
    let frames = data_bytes / layout.block_align;
    let rf64 = force_rf64 || riff_size > rf64_threshold || data_bytes > rf64_threshold;
    if rf64 {
        if !layout.has_ds64_slot {
            return Err(BwfError::CannotPromote {
                path: path.to_path_buf(),
            });
        }
        // Write the ds64 body first: until the chunk id flips it is still ignored
        // JUNK, so a crash between the steps leaves a consistent (if short) file.
        let mut body = [0u8; DS64_BODY as usize];
        body[0..8].copy_from_slice(&riff_size.to_le_bytes());
        body[8..16].copy_from_slice(&data_bytes.to_le_bytes());
        body[16..24].copy_from_slice(&frames.to_le_bytes());
        // body[24..28]: table length 0
        sys::write_all_at(file, &body, DS64_SLOT + 8).map_err(io)?;
        sys::write_all_at(file, &u32::MAX.to_le_bytes(), layout.data_size_pos).map_err(io)?;
        if let Some(pos) = layout.fact_pos {
            sys::write_all_at(file, &u32::MAX.to_le_bytes(), pos).map_err(io)?;
        }
        sys::write_all_at(file, b"ds64", DS64_SLOT).map_err(io)?;
        sys::write_all_at(file, &u32::MAX.to_le_bytes(), 4).map_err(io)?;
        sys::write_all_at(file, b"RF64", 0).map_err(io)?;
    } else {
        sys::write_all_at(
            file,
            &(data_bytes as u32).to_le_bytes(),
            layout.data_size_pos,
        )
        .map_err(io)?;
        if let Some(pos) = layout.fact_pos {
            sys::write_all_at(file, &(frames as u32).to_le_bytes(), pos).map_err(io)?;
        }
        sys::write_all_at(file, &(riff_size as u32).to_le_bytes(), 4).map_err(io)?;
    }
    Ok(rf64)
}

/// Everything learned from parsing a file's header.
#[derive(Clone, Debug)]
pub(crate) struct Parsed {
    pub spec: WavSpec,
    pub layout: Layout,
    pub is_rf64: bool,
    /// Total file size according to the header (RIFF size + 8).
    pub header_total: u64,
    /// Audio bytes according to the header.
    pub header_data_bytes: u64,
    pub bext: Option<BextInfo>,
    pub ixml: Option<String>,
    pub file_len: u64,
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn read_exact_at(file: &File, path: &Path, len: usize, offset: u64) -> Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; len];
    let n = sys::read_at(file, &mut buf, offset).map_err(|e| BwfError::io(path, e))?;
    Ok((n == len).then_some(buf))
}

fn parse_fmt(path: &Path, b: &[u8]) -> Result<WavSpec> {
    if b.len() < 16 {
        return Err(BwfError::malformed(
            path,
            "fmt chunk is shorter than 16 bytes",
        ));
    }
    let mut tag = le16(&b[0..2]);
    let channels = le16(&b[2..4]);
    let sample_rate = le32(&b[4..8]);
    let bits = le16(&b[14..16]);
    if tag == WAVE_FORMAT_EXTENSIBLE {
        if b.len() < 40 {
            return Err(BwfError::malformed(
                path,
                "extensible fmt chunk is shorter than 40 bytes",
            ));
        }
        tag = le16(&b[24..26]);
    }
    let format = match (tag, bits) {
        (WAVE_FORMAT_PCM, 16) => SampleFormat::Pcm16,
        (WAVE_FORMAT_PCM, 24) => SampleFormat::Pcm24,
        (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleFormat::Float32,
        _ => {
            return Err(BwfError::Unsupported {
                path: path.to_path_buf(),
                reason: format!("format tag {tag:#06x} with {bits} bits per sample"),
            });
        }
    };
    let spec = WavSpec {
        sample_rate,
        channels,
        format,
    };
    spec.validate()
        .map_err(|e| BwfError::malformed(path, e.to_string()))?;
    Ok(spec)
}

/// Parse the chunks up to and including the `data` chunk header.
pub(crate) fn parse(file: &File, path: &Path) -> Result<Parsed> {
    let file_len = file.metadata().map_err(|e| BwfError::io(path, e))?.len();
    let head = read_exact_at(file, path, 12, 0)?.ok_or_else(|| BwfError::NotWave {
        path: path.to_path_buf(),
    })?;
    let is_rf64 = match &head[0..4] {
        b"RIFF" => false,
        b"RF64" | b"BW64" => true,
        _ => {
            return Err(BwfError::NotWave {
                path: path.to_path_buf(),
            });
        }
    };
    if &head[8..12] != b"WAVE" {
        return Err(BwfError::NotWave {
            path: path.to_path_buf(),
        });
    }
    let riff_size32 = le32(&head[4..8]) as u64;

    let mut pos = 12u64;
    let mut spec = None;
    let mut bext = None;
    let mut ixml = None;
    let mut fact_pos = None;
    let mut has_ds64_slot = false;
    let mut ds64: Option<(u64, u64)> = None; // (riff size, data size)
    let mut data: Option<(u64, u64)> = None; // (size field position, raw 32-bit size)

    while let Some(hdr) = read_exact_at(file, path, 8, pos)? {
        let id: [u8; 4] = [hdr[0], hdr[1], hdr[2], hdr[3]];
        let size = le32(&hdr[4..8]) as u64;
        let body = pos + 8;
        match &id {
            b"data" => {
                data = Some((pos + 4, size));
                break;
            }
            b"ds64" => {
                if let Some(b) = read_exact_at(file, path, 16, body)? {
                    ds64 = Some((le64(&b[0..8]), le64(&b[8..16])));
                }
                if pos == DS64_SLOT && size == DS64_BODY as u64 {
                    has_ds64_slot = true;
                }
            }
            // Only a placeholder of exactly the ds64 size can be converted in place
            // without disturbing the chunks that follow it.
            b"JUNK" if pos == DS64_SLOT && size == DS64_BODY as u64 => has_ds64_slot = true,
            b"fmt " => {
                let len = size.min(64) as usize;
                let b = read_exact_at(file, path, len, body)?
                    .ok_or_else(|| BwfError::malformed(path, "truncated fmt chunk"))?;
                spec = Some(parse_fmt(path, &b)?);
            }
            b"fact" if size >= 4 => fact_pos = Some(body),
            b"bext" if size <= MAX_META => {
                if let Some(b) = read_exact_at(file, path, size as usize, body)? {
                    bext = BextInfo::from_bytes(&b);
                }
            }
            b"iXML" if size <= MAX_META => {
                if let Some(b) = read_exact_at(file, path, size as usize, body)? {
                    let text = String::from_utf8_lossy(&b);
                    ixml = Some(text.trim_end_matches('\0').to_string());
                }
            }
            _ => {}
        }
        // Chunks are word-aligned: an odd-sized body is followed by a pad byte.
        pos = match body.checked_add(size + (size & 1)) {
            Some(next) if next <= file_len => next,
            _ => break,
        };
    }

    let spec = spec.ok_or_else(|| BwfError::malformed(path, "no fmt chunk before the audio"))?;
    let (data_size_pos, raw_data_size) =
        data.ok_or_else(|| BwfError::malformed(path, "no data chunk"))?;
    let data_offset = data_size_pos + 4;
    let (header_total, header_data_bytes) = match (is_rf64, ds64) {
        (true, Some((riff, data_bytes))) => (riff.saturating_add(8), data_bytes),
        _ => (riff_size32 + 8, raw_data_size),
    };
    Ok(Parsed {
        spec,
        layout: Layout {
            has_ds64_slot,
            fact_pos,
            data_size_pos,
            data_offset,
            block_align: spec.block_align() as u64,
        },
        is_rf64,
        header_total,
        header_data_bytes,
        bext,
        ixml,
        file_len,
    })
}

impl Parsed {
    /// Audio bytes actually present after the data chunk header.
    pub fn available(&self) -> u64 {
        self.file_len.saturating_sub(self.layout.data_offset)
    }

    /// Audio bytes a reader should trust: the header value when it is plausible,
    /// otherwise whatever the file physically contains (recordings whose header was
    /// never finalized say 0 or 0xFFFFFFFF).
    pub fn readable_data_bytes(&self) -> (u64, bool) {
        let avail = self.available();
        let unset =
            self.header_data_bytes == 0 || (!self.is_rf64 && self.header_data_bytes == U32_LIMIT);
        if unset || self.header_data_bytes > avail {
            (avail - avail % self.layout.block_align, true)
        } else {
            (
                self.header_data_bytes - self.header_data_bytes % self.layout.block_align,
                false,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bext_layout_is_exact() {
        let info = BextInfo {
            description: "Kick In".into(),
            originator: "OpenLiveDAW".into(),
            originator_reference: "REF123".into(),
            origination_date: "2026-11-28".into(),
            origination_time: "20:30:15".into(),
            time_reference: 0x1_2345_6789,
            coding_history: "A=PCM,F=48000,W=24,M=mono,T=OpenLiveDAW\r\n".into(),
        };
        let b = info.to_bytes();
        assert_eq!(b.len(), BEXT_FIXED + info.coding_history.len());
        assert_eq!(&b[0..7], b"Kick In");
        assert_eq!(b[7], 0);
        assert_eq!(&b[256..267], b"OpenLiveDAW");
        assert_eq!(&b[320..330], b"2026-11-28");
        assert_eq!(&b[330..338], b"20:30:15");
        assert_eq!(le32(&b[338..342]), 0x2345_6789);
        assert_eq!(le32(&b[342..346]), 0x1);
        assert_eq!(le16(&b[346..348]), 1);
        assert_eq!(
            BextInfo::from_bytes(&b).unwrap(),
            BextInfo {
                coding_history: "A=PCM,F=48000,W=24,M=mono,T=OpenLiveDAW".into(),
                ..info
            }
        );
    }

    #[test]
    fn bext_text_is_ascii_and_truncated() {
        let info = BextInfo {
            description: "é".repeat(300),
            originator: "x".repeat(40),
            ..Default::default()
        };
        let b = info.to_bytes();
        assert_eq!(b.len(), BEXT_FIXED);
        assert!(b[0..256].iter().all(|&c| c == b'_'));
        assert!(b[256..288].iter().all(|&c| c == b'x'));
        assert_eq!(b[288], 0);
    }

    #[test]
    fn header_places_audio_on_the_alignment_boundary() {
        for (bext, ixml, fmt) in [
            (false, None, SampleFormat::Pcm24),
            (true, None, SampleFormat::Pcm24),
            (true, Some("<BWFXML/>"), SampleFormat::Float32),
            (true, Some("x"), SampleFormat::Pcm16), // odd-length chunk body
        ] {
            let spec = WavSpec::mono(48_000, fmt);
            let info = BextInfo::default();
            let (h, layout) = build_header(&spec, bext.then_some(&info), ixml, 4096, false);
            assert_eq!(h.len() as u64, layout.data_offset);
            assert_eq!(layout.data_offset % 4096, 0, "bext={bext} ixml={ixml:?}");
            assert_eq!(&h[0..4], b"RIFF");
            assert_eq!(&h[12..16], b"JUNK");
            assert_eq!(le32(&h[16..20]), 28);
            assert_eq!(le32(&h[4..8]) as usize, h.len() - 8);
            assert_eq!(&h[h.len() - 8..h.len() - 4], b"data");
            assert_eq!(layout.fact_pos.is_some(), fmt.is_float());
        }
        // A header that is longer than one block rounds up to the next boundary.
        let big = "x".repeat(5000);
        let (h, layout) = build_header(
            &WavSpec::mono(48_000, SampleFormat::Pcm24),
            None,
            Some(&big),
            4096,
            false,
        );
        assert_eq!(layout.data_offset, 8192);
        assert_eq!(h.len(), 8192);
        // Alignment can be switched off.
        let (h, _) = build_header(
            &WavSpec::mono(48_000, SampleFormat::Pcm24),
            None,
            None,
            0,
            false,
        );
        assert_eq!(h.len(), 12 + 36 + 24 + 8);
    }

    #[test]
    fn more_than_two_channels_use_extensible() {
        let spec = WavSpec {
            sample_rate: 96_000,
            channels: 6,
            format: SampleFormat::Float32,
        };
        let b = fmt_body(&spec);
        assert_eq!(b.len(), 40);
        assert_eq!(le16(&b[0..2]), WAVE_FORMAT_EXTENSIBLE);
        assert_eq!(le16(&b[24..26]), WAVE_FORMAT_IEEE_FLOAT);
        assert_eq!(parse_fmt(Path::new("x"), &b).unwrap(), spec);
        let mono = fmt_body(&WavSpec::mono(48_000, SampleFormat::Pcm24));
        assert_eq!(mono.len(), 16);
        assert_eq!(le16(&mono[0..2]), WAVE_FORMAT_PCM);
        assert_eq!(le16(&mono[12..14]), 3); // block align
        assert_eq!(le32(&mono[8..12]), 144_000); // byte rate
    }

    #[test]
    fn unsupported_formats_are_rejected() {
        let mut b = fmt_body(&WavSpec::mono(48_000, SampleFormat::Pcm16));
        b[14] = 8; // 8-bit
        assert!(matches!(
            parse_fmt(Path::new("x"), &b),
            Err(BwfError::Unsupported { .. })
        ));
        b[0] = 0x55; // MP3
        assert!(matches!(
            parse_fmt(Path::new("x"), &b),
            Err(BwfError::Unsupported { .. })
        ));
    }
}
