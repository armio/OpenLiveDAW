//! The pre-record buffer: the last few seconds of every input channel, kept in
//! memory while idle so that a take can start before Record was pressed.

/// Upper bound for the pre-record buffer.
pub(crate) const MAX_PRERECORD_BYTES: usize = 1 << 30;

/// A circular buffer of interleaved `f32` frames that keeps the newest
/// `capacity_frames` frames.
pub(crate) struct PreRecord {
    buf: Vec<f32>,
    channels: usize,
    /// Capacity in frames.
    cap: usize,
    /// Frame index of the oldest frame held.
    start: usize,
    /// Frames held.
    len: usize,
}

impl PreRecord {
    /// Frames needed for `secs` seconds, limited by [`MAX_PRERECORD_BYTES`].
    pub fn frames_for(channels: usize, sample_rate: u32, secs: u32) -> usize {
        let channels = channels.max(1);
        let max = MAX_PRERECORD_BYTES / std::mem::size_of::<f32>() / channels;
        (secs as usize)
            .saturating_mul(sample_rate as usize)
            .min(max)
    }

    pub fn new(channels: usize, sample_rate: u32, secs: u32) -> Self {
        Self::with_capacity_frames(channels, Self::frames_for(channels, sample_rate, secs))
    }

    pub fn with_capacity_frames(channels: usize, cap: usize) -> Self {
        let channels = channels.max(1);
        PreRecord {
            // Zeroed allocations are lazily committed, so an idle engine does not
            // pay for the whole buffer up front.
            buf: vec![0.0; cap * channels],
            channels,
            cap,
            start: 0,
            len: 0,
        }
    }

    #[cfg(test)]
    pub fn capacity_frames(&self) -> usize {
        self.cap
    }

    pub fn len_frames(&self) -> usize {
        self.len
    }

    pub fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }

    fn advance(&mut self, frames: usize) {
        let total = self.len + frames;
        if total > self.cap {
            self.start = (self.start + (total - self.cap)) % self.cap;
            self.len = self.cap;
        } else {
            self.len = total;
        }
    }

    /// Append whole frames of interleaved audio, discarding the oldest frames when
    /// full. With zero capacity everything is discarded.
    pub fn push(&mut self, data: &[f32]) {
        let ch = self.channels;
        let mut frames = data.len() / ch;
        if self.cap == 0 || frames == 0 {
            return;
        }
        let mut data = &data[..frames * ch];
        if frames > self.cap {
            // Only the newest `cap` frames can survive.
            data = &data[(frames - self.cap) * ch..];
            frames = self.cap;
            self.clear();
        }
        let write = (self.start + self.len) % self.cap;
        let first = frames.min(self.cap - write);
        self.buf[write * ch..(write + first) * ch].copy_from_slice(&data[..first * ch]);
        self.buf[..(frames - first) * ch].copy_from_slice(&data[first * ch..]);
        self.advance(frames);
    }

    /// Append `frames` frames of silence (a dropout that happened while idle).
    pub fn push_silence(&mut self, frames: u64) {
        let ch = self.channels;
        if self.cap == 0 || frames == 0 {
            return;
        }
        if frames >= self.cap as u64 {
            self.buf.fill(0.0);
            self.start = 0;
            self.len = self.cap;
            return;
        }
        let frames = frames as usize;
        let write = (self.start + self.len) % self.cap;
        let first = frames.min(self.cap - write);
        self.buf[write * ch..(write + first) * ch].fill(0.0);
        self.buf[..(frames - first) * ch].fill(0.0);
        self.advance(frames);
    }

    /// Remove everything, oldest first, handing it out in slices of at most
    /// `max_frames` frames.
    pub fn drain(&mut self, max_frames: usize, mut f: impl FnMut(&[f32])) {
        let ch = self.channels;
        let max_frames = max_frames.max(1);
        while self.len > 0 {
            let n = self.len.min(self.cap - self.start).min(max_frames);
            f(&self.buf[self.start * ch..(self.start + n) * ch]);
            self.start = (self.start + n) % self.cap;
            self.len -= n;
        }
        self.start = 0;
    }

    /// Change the capacity, keeping the newest frames that still fit.
    pub fn resize(&mut self, cap: usize) {
        if cap == self.cap {
            return;
        }
        let mut next = PreRecord::with_capacity_frames(self.channels, cap);
        self.drain(usize::MAX, |chunk| next.push(chunk));
        *self = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(range: std::ops::Range<u32>, ch: usize) -> Vec<f32> {
        range
            .flat_map(|i| (0..ch).map(move |c| (i * 10 + c as u32) as f32))
            .collect()
    }

    fn contents(p: &mut PreRecord, max: usize) -> Vec<f32> {
        let mut out = Vec::new();
        p.drain(max, |c| out.extend_from_slice(c));
        out
    }

    #[test]
    fn keeps_the_newest_frames_in_order() {
        let mut p = PreRecord::with_capacity_frames(2, 10);
        p.push(&frames(0..4, 2));
        assert_eq!(p.len_frames(), 4);
        p.push(&frames(4..9, 2));
        p.push(&frames(9..17, 2)); // wraps and evicts 0..7
        assert_eq!(p.len_frames(), 10);
        assert_eq!(contents(&mut p, 3), frames(7..17, 2));
        assert_eq!(p.len_frames(), 0);
        // Reusable after a drain.
        p.push(&frames(20..23, 2));
        assert_eq!(contents(&mut p, 100), frames(20..23, 2));
    }

    #[test]
    fn oversized_pushes_keep_only_the_tail() {
        let mut p = PreRecord::with_capacity_frames(3, 5);
        p.push(&frames(0..2, 3));
        p.push(&frames(2..40, 3));
        assert_eq!(p.len_frames(), 5);
        assert_eq!(contents(&mut p, 2), frames(35..40, 3));
    }

    #[test]
    fn silence_takes_its_place_in_time() {
        let mut p = PreRecord::with_capacity_frames(1, 8);
        p.push(&frames(0..6, 1));
        p.push_silence(4);
        p.push(&frames(6..8, 1));
        // 12 frames went in: the oldest four fell out.
        let mut want = frames(4..6, 1);
        want.extend([0.0; 4]);
        want.extend(frames(6..8, 1));
        assert_eq!(contents(&mut p, 5), want);

        p.push(&frames(0..3, 1));
        p.push_silence(1_000_000);
        assert_eq!(contents(&mut p, 100), vec![0.0; 8]);
    }

    #[test]
    fn zero_capacity_discards_everything() {
        let mut p = PreRecord::new(4, 48_000, 0);
        p.push(&frames(0..100, 4));
        p.push_silence(10);
        assert_eq!(p.len_frames(), 0);
        assert!(contents(&mut p, 10).is_empty());
    }

    #[test]
    fn capacity_is_seconds_capped_by_memory() {
        assert_eq!(PreRecord::frames_for(8, 48_000, 10), 480_000);
        // 128 channels at 192 kHz: 1 GiB holds about 10.9 s.
        let cap = PreRecord::frames_for(128, 192_000, 60);
        assert_eq!(cap, MAX_PRERECORD_BYTES / 4 / 128);
        assert!(cap < 60 * 192_000);
    }

    #[test]
    fn resize_keeps_the_newest_frames() {
        let mut p = PreRecord::with_capacity_frames(2, 10);
        p.push(&frames(0..13, 2));
        p.resize(4);
        assert_eq!(p.capacity_frames(), 4);
        assert_eq!(contents(&mut p, 10), frames(9..13, 2));
        p.push(&frames(0..3, 2));
        p.resize(8);
        p.push(&frames(3..6, 2));
        assert_eq!(contents(&mut p, 10), frames(0..6, 2));
    }
}
