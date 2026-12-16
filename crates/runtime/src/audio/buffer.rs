//! Stereo audio ring buffer between the emulated SPU2 (48 kHz) and the host
//! audio callback (any sample rate, channel count, or sample format).

use std::sync::atomic::{
    AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

pub const INPUT_RATE: u32 = 48_000;
/// About 100 ms at 48 kHz: enough to absorb frame-time jitter without building
/// noticeable latency.
const MAX_FRAMES: usize = 4_800;
/// Gentle fade factor per output frame on underrun to avoid clicks.
const UNDERRUN_DECAY: f32 = 0.99;

/// One producer and one callback. Packed stereo frames remain atomic even
/// when the producer evicts old audio while the callback is reading it.
#[derive(Debug)]
pub struct AudioBuffer {
    ring: Box<[AtomicU32]>,
    head: AtomicUsize,
    tail: AtomicUsize,
    reset: AtomicUsize,
    // Only the callback uses the resampler. Atomic storage keeps the safe
    // shared API sound even if a host accidentally overlaps callbacks.
    history: [AtomicU32; 4],
    phase: AtomicU64,
    seen: AtomicUsize,
}

#[derive(Default)]
struct State {
    prev: [f32; 2],
    curr: [f32; 2],
    frac: f64,
    primed: bool,
}

impl Default for AudioBuffer {
    fn default() -> Self {
        Self {
            ring: (0..MAX_FRAMES).map(|_| AtomicU32::new(0)).collect(),
            head: 0.into(),
            tail: 0.into(),
            reset: 0.into(),
            seen: 0.into(),
            history: Default::default(),
            phase: f64::NAN.to_bits().into(),
        }
    }
}

impl AudioBuffer {
    pub fn push(&self, samples: &[[i16; 2]]) {
        let samples = &samples[samples.len().saturating_sub(MAX_FRAMES)..];
        let tail = self.tail.load(Relaxed);
        let end = tail.wrapping_add(samples.len());
        // Claim discarded frames before reusing their slots. A racing reader
        // validates its speculative load by advancing head with compare_exchange.
        let _ = self.head.try_update(AcqRel, Acquire, |head| {
            (end.wrapping_sub(head) > MAX_FRAMES).then_some(end.wrapping_sub(MAX_FRAMES))
        });
        for (i, &[l, r]) in samples.iter().enumerate() {
            self.ring[tail.wrapping_add(i) % MAX_FRAMES].store(l as u16 as u32 | ((r as u32) << 16), Relaxed);
        }
        self.tail.store(end, Release);
    }
    fn pop(&self) -> Option<[i16; 2]> {
        let head = self.head.load(Acquire);
        if head == self.tail.load(Acquire) {
            return None;
        }
        let pair = self.ring[head % MAX_FRAMES].load(Relaxed);
        self.head.compare_exchange(head, head.wrapping_add(1), AcqRel, Acquire).ok()?;
        Some([pair as i16, (pair >> 16) as i16])
    }
    pub fn len(&self) -> usize {
        self.tail.load(Acquire).wrapping_sub(self.head.load(Acquire)).min(MAX_FRAMES)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        let head = self.head.load(Acquire);
        let tail = self.tail.load(Acquire);
        let _ =
            self.head.try_update(AcqRel, Acquire, |h| (h.wrapping_sub(head) < tail.wrapping_sub(head)).then_some(tail));
        self.reset.fetch_add(1, Release);
    }
    pub fn fill_f32(&self, out: &mut [f32], channels: usize, sample_rate: u32) {
        self.fill(out, channels, sample_rate, |sample| sample);
    }

    pub fn fill_i16(&self, out: &mut [i16], channels: usize, sample_rate: u32) {
        self.fill(out, channels, sample_rate, |sample| (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16);
    }

    pub fn fill_u16(&self, out: &mut [u16], channels: usize, sample_rate: u32) {
        self.fill(out, channels, sample_rate, |sample| {
            ((sample.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0).round() as u16
        });
    }

    fn fill<T: Copy + Default>(&self, out: &mut [T], channels: usize, sample_rate: u32, convert: impl Fn(f32) -> T) {
        if channels == 0 || sample_rate == 0 || out.is_empty() {
            return;
        }
        let reset = self.reset.load(Acquire);
        let mut s = if reset == self.seen.load(Relaxed) {
            let [a, b, c, d] = self.history.each_ref().map(|v| f32::from_bits(v.load(Relaxed)));
            let frac = f64::from_bits(self.phase.load(Relaxed));
            State { prev: [a, b], curr: [c, d], frac: frac.max(0.0), primed: !frac.is_nan() }
        } else {
            State::default()
        };
        let step = f64::from(INPUT_RATE) / f64::from(sample_rate);
        let direct = sample_rate == INPUT_RATE;

        for frame in out.chunks_mut(channels) {
            let [l, r] = if direct { s.next_direct(self) } else { s.next_resampled(self, step) };
            match frame.len() {
                1 => frame[0] = convert((l + r) * 0.5),
                _ => {
                    frame[0] = convert(l);
                    frame[1] = convert(r);
                    for extra in &mut frame[2..] {
                        *extra = convert(0.0);
                    }
                }
            }
        }
        for (dst, value) in self.history.iter().zip(s.prev.into_iter().chain(s.curr)) {
            dst.store(value.to_bits(), Relaxed);
        }
        self.phase.store(if s.primed { s.frac } else { f64::NAN }.to_bits(), Relaxed);
        self.seen.store(reset, Relaxed);
    }
}

impl State {
    fn next_direct(&mut self, buffer: &AudioBuffer) -> [f32; 2] {
        if let Some(sample) = buffer.pop() {
            let pair = to_f32(sample);
            self.curr = pair;
            self.prev = pair;
            self.primed = true;
            pair
        } else {
            self.fade_underrun()
        }
    }

    fn next_resampled(&mut self, buffer: &AudioBuffer, step: f64) -> [f32; 2] {
        if !self.primed {
            let Some(first) = buffer.pop() else { return self.fade_underrun() };
            let pair = to_f32(first);
            self.prev = pair;
            self.curr = buffer.pop().map_or(pair, to_f32);
            self.frac = 0.0;
            self.primed = true;
        }

        while self.frac >= 1.0 {
            let Some(next) = buffer.pop() else {
                self.primed = false;
                self.frac = 0.0;
                return self.fade_underrun();
            };
            self.prev = self.curr;
            self.curr = to_f32(next);
            self.frac -= 1.0;
        }

        let t = self.frac as f32;
        let out = [self.prev[0] + (self.curr[0] - self.prev[0]) * t, self.prev[1] + (self.curr[1] - self.prev[1]) * t];
        self.frac += step;
        out
    }

    fn fade_underrun(&mut self) -> [f32; 2] {
        self.curr = [self.curr[0] * UNDERRUN_DECAY, self.curr[1] * UNDERRUN_DECAY];
        self.prev = self.curr;
        if self.curr[0].abs() < 1e-6 && self.curr[1].abs() < 1e-6 {
            self.curr = [0.0; 2];
            self.prev = [0.0; 2];
        }
        self.curr
    }
}

fn to_f32(sample: [i16; 2]) -> [f32; 2] {
    [f32::from(sample[0]) / 32768.0, f32::from(sample[1]) / 32768.0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_48khz_stereo_passthrough() {
        let buf = AudioBuffer::default();
        buf.push(&[[16384, -16384], [8192, -8192]]);
        let mut out = [0.0f32; 4];
        buf.fill_f32(&mut out, 2, 48_000);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25]);
        assert!(buf.is_empty());
    }

    #[test]
    fn mono_and_multichannel_layout() {
        let buf = AudioBuffer::default();
        buf.push(&[[16384, 0], [16384, -16384]]);
        let mut mono = [0.0f32; 1];
        buf.fill_f32(&mut mono, 1, 48_000);
        assert_eq!(mono, [0.25]);

        let mut quad = [1.0f32; 4];
        buf.fill_f32(&mut quad, 4, 48_000);
        assert_eq!(quad, [0.5, -0.5, 0.0, 0.0]);
    }

    #[test]
    fn resamples_to_96khz_linearly() {
        let buf = AudioBuffer::default();
        buf.push(&[[0, 0], [16384, -16384], [32767, -32767]]);
        let mut out = [0.0f32; 6];
        buf.fill_f32(&mut out, 2, 96_000);
        assert!((out[0] - 0.0).abs() < 1e-5);
        assert!((out[2] - 0.25).abs() < 1e-5);
        assert!((out[3] + 0.25).abs() < 1e-5);
        assert!((out[4] - 0.5).abs() < 1e-5);
        assert!((out[5] + 0.5).abs() < 1e-5);
    }

    #[test]
    fn overflow_wrap_and_clear_reset_history() {
        let b = AudioBuffer::default();
        b.push(&[[1, -1]; MAX_FRAMES]);
        b.push(&[[2, -2]; 3]);
        for _ in 3..MAX_FRAMES {
            assert_eq!(b.pop(), Some([1, -1]));
        }
        assert_eq!(b.pop(), Some([2, -2]));
        let mut frame = [0.; 2];
        b.fill_f32(&mut frame, 2, 96000);
        b.clear();
        b.fill_f32(&mut frame, 2, 96000);
        assert_eq!(frame, [0.; 2]);
    }
    #[test]
    fn overflow_keeps_newest_frames() {
        let buf = AudioBuffer::default();
        let data: Vec<[i16; 2]> = (0..(MAX_FRAMES + 100) as i16).map(|i| [i, -i]).collect();
        buf.push(&data);
        assert_eq!(buf.len(), MAX_FRAMES);
        let mut out = [0i16; 2];
        buf.fill_i16(&mut out, 2, 48_000);
        assert!((out[0] - 100).abs() <= 1);
    }

    #[test]
    fn underrun_decays_to_silence() {
        let buf = AudioBuffer::default();
        buf.push(&[[16384, 16384]]);
        let mut first = [0.0f32; 2];
        buf.fill_f32(&mut first, 2, 48_000);
        assert_eq!(first, [0.5, 0.5]);

        let mut tail = [0.0f32; 2];
        buf.fill_f32(&mut tail, 2, 48_000);
        assert!(tail[0] > 0.0 && tail[0] < 0.5);
    }

    #[test]
    fn clear_empties_pending_frames() {
        let buf = AudioBuffer::default();
        buf.push(&[[16384, -16384], [8192, -8192]]);
        buf.clear();
        assert!(buf.is_empty());
        let mut out = [1.0f32; 2];
        buf.fill_f32(&mut out, 2, 48_000);
        assert_eq!(out, [0.0, 0.0]);
    }
}
