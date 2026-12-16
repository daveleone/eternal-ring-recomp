//! Stereo audio ring buffer between the emulated SPU2 (48 kHz) and the host
//! audio callback (any sample rate, channel count, or sample format).

use std::sync::atomic::{
    AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

pub const INPUT_RATE: u32 = 48_000;
/// About 682 ms at 48 kHz (power of two): enough headroom to absorb loading
/// and sound-bank RPC bursts without evicting queued samples, while dynamic
/// rate control keeps steady-state latency centered around [`TARGET_FRAMES`].
const MAX_FRAMES: usize = 32_768;
const RING_MASK: usize = MAX_FRAMES - 1;
/// Steady-state target fill level (~67 ms at 48 kHz): absorbs frame hitches
/// and shader compilation stalls without noticeable latency.
const TARGET_FRAMES: f64 = 3_200.0;
/// Deadband around [`TARGET_FRAMES`] (±10 ms) where playback runs at exact
/// nominal rate with zero pitch adjustment.
const DRC_DEADBAND: f64 = 480.0;
/// Maximum rate skew (±0.5%, ~8 cents — imperceptible) used to absorb
/// host/DAC crystal clock drift and return to [`TARGET_FRAMES`] after bursts.
const DRC_MAX_SKEW: f64 = 0.005;
/// Proportional gain mapping frames outside the deadband to rate skew.
const DRC_GAIN: f64 = 1.0 / 240_000.0;
/// Time constant (seconds) for smoothing observed ring-buffer fill level.
const DRC_TAU_SECS: f64 = 1.0;
/// Gentle fade factor per output frame on underrun to avoid clicks.
const UNDERRUN_DECAY: f32 = 0.99;

/// Diagnostic counters reported by `ER_AUDIO_DEBUG=1`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AudioStats {
    pub underrun_events: usize,
    pub underrun_frames: usize,
    pub eviction_events: usize,
    pub evicted_frames: usize,
    pub min_ring: usize,
    pub max_ring: usize,
    /// Last rate skew in parts per million (positive = draining faster).
    pub skew_ppm: i32,
}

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
    history: [AtomicU32; 6],
    expected_head: AtomicUsize,
    recovery: AtomicUsize,
    phase: AtomicU64,
    avg_fill: AtomicU64,
    seen: AtomicUsize,
    underrun_events: AtomicUsize,
    underrun_frames: AtomicUsize,
    eviction_events: AtomicUsize,
    evicted_frames: AtomicUsize,
    min_ring: AtomicUsize,
    max_ring: AtomicUsize,
    last_skew_ppm: AtomicU32,
}

struct State {
    prev: [f32; 2],
    curr: [f32; 2],
    frac: f64,
    primed: bool,
    last: [f32; 2],
    expected_head: usize,
    recovery: usize,
    avg_fill: f64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            prev: [0.0; 2],
            curr: [0.0; 2],
            frac: 1.0,
            primed: false,
            last: [0.0; 2],
            expected_head: 0,
            recovery: 0,
            avg_fill: TARGET_FRAMES,
        }
    }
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
            expected_head: 0.into(),
            recovery: 0.into(),
            phase: f64::NAN.to_bits().into(),
            avg_fill: TARGET_FRAMES.to_bits().into(),
            underrun_events: 0.into(),
            underrun_frames: 0.into(),
            eviction_events: 0.into(),
            evicted_frames: 0.into(),
            min_ring: usize::MAX.into(),
            max_ring: 0.into(),
            last_skew_ppm: 0.into(),
        }
    }
}

impl AudioBuffer {
    pub fn push(&self, samples: &[[i16; 2]]) {
        let truncated = samples.len().saturating_sub(MAX_FRAMES);
        let samples = &samples[truncated..];
        let tail = self.tail.load(Relaxed);
        let end = tail.wrapping_add(samples.len());
        let mut evicted = truncated;
        // Claim discarded frames before reusing their slots. A racing reader
        // validates its speculative load by advancing head with compare_exchange.
        let _ = self.head.try_update(AcqRel, Acquire, |head| {
            let excess = end.wrapping_sub(head).saturating_sub(MAX_FRAMES);
            if excess > 0 {
                evicted = truncated + excess;
                Some(end.wrapping_sub(MAX_FRAMES))
            } else {
                None
            }
        });
        if evicted > 0 {
            self.eviction_events.fetch_add(1, Relaxed);
            self.evicted_frames.fetch_add(evicted, Relaxed);
        }
        for (i, &[l, r]) in samples.iter().enumerate() {
            self.ring[tail.wrapping_add(i) & RING_MASK].store(l as u16 as u32 | ((r as u32) << 16), Relaxed);
        }
        self.tail.store(end, Release);
        self.record_level(self.len());
    }
    fn pop(&self) -> Option<(usize, [i16; 2])> {
        loop {
            let head = self.head.load(Acquire);
            if head == self.tail.load(Acquire) {
                return None;
            }
            let pair = self.ring[head & RING_MASK].load(Relaxed);
            if self.head.compare_exchange_weak(head, head.wrapping_add(1), AcqRel, Acquire).is_ok() {
                return Some((head, [pair as i16, (pair >> 16) as i16]));
            }
        }
    }
    pub fn len(&self) -> usize {
        self.tail.load(Acquire).wrapping_sub(self.head.load(Acquire)).min(MAX_FRAMES)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns and resets accumulated diagnostic counters since the last call.
    pub fn take_stats(&self) -> AudioStats {
        let len = self.len();
        let min_ring = self.min_ring.swap(len, Relaxed);
        let max_ring = self.max_ring.swap(len, Relaxed);
        AudioStats {
            underrun_events: self.underrun_events.swap(0, Relaxed),
            underrun_frames: self.underrun_frames.swap(0, Relaxed),
            eviction_events: self.eviction_events.swap(0, Relaxed),
            evicted_frames: self.evicted_frames.swap(0, Relaxed),
            min_ring: if min_ring == usize::MAX { len } else { min_ring },
            max_ring,
            skew_ppm: self.last_skew_ppm.load(Relaxed) as i32,
        }
    }

    fn record_level(&self, len: usize) {
        self.min_ring.fetch_min(len, Relaxed);
        self.max_ring.fetch_max(len, Relaxed);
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
            let [a, b, c, d, l, r] = self.history.each_ref().map(|v| f32::from_bits(v.load(Relaxed)));
            let frac = f64::from_bits(self.phase.load(Relaxed));
            State {
                prev: [a, b],
                curr: [c, d],
                frac: if frac.is_nan() { 1.0 } else { frac.clamp(0.0, 1.0) },
                primed: !frac.is_nan(),
                last: [l, r],
                expected_head: self.expected_head.load(Relaxed),
                recovery: self.recovery.load(Relaxed),
                avg_fill: f64::from_bits(self.avg_fill.load(Relaxed)),
            }
        } else {
            State::default()
        };
        let avail = self.len();
        self.record_level(avail);
        let frames = out.len() / channels;
        let mid_fill = avail.saturating_sub(frames / 2) as f64;
        let dt = frames as f64 / f64::from(sample_rate);
        let alpha = (dt / DRC_TAU_SECS).min(0.25);
        s.avg_fill += (mid_fill - s.avg_fill) * alpha;
        let diff = s.avg_fill - TARGET_FRAMES;
        let skew = if diff.abs() <= DRC_DEADBAND {
            0.0
        } else {
            let err = diff.signum() * (diff.abs() - DRC_DEADBAND);
            (err * DRC_GAIN).clamp(-DRC_MAX_SKEW, DRC_MAX_SKEW)
        };
        self.last_skew_ppm.store((skew * 1_000_000.0).round() as i32 as u32, Relaxed);
        let step = (f64::from(INPUT_RATE) / f64::from(sample_rate)) * (1.0 + skew);

        // Blend from the actual last output across a two-millisecond
        // window. Carry the remaining ramp across callback boundaries.
        let ramp = (sample_rate as usize / 500).max(1);
        for frame in out.chunks_mut(channels) {
            let mut pair = s.next_sample(self, step);
            if s.recovery != 0 && s.primed {
                let left = s.recovery.min(ramp);
                let gain = 1.0 / left as f32;
                for (v, last) in pair.iter_mut().zip(s.last) {
                    *v = last + (*v - last) * gain;
                }
                s.recovery = left - 1;
            }
            s.last = pair;
            let [l, r] = pair;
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
        self.record_level(self.len());
        for (dst, value) in self.history.iter().zip(s.prev.into_iter().chain(s.curr).chain(s.last)) {
            dst.store(value.to_bits(), Relaxed);
        }
        self.expected_head.store(s.expected_head, Relaxed);
        self.recovery.store(s.recovery, Relaxed);
        self.avg_fill.store(s.avg_fill.to_bits(), Relaxed);
        self.phase.store(if s.primed { s.frac } else { f64::NAN }.to_bits(), Relaxed);
        self.seen.store(reset, Relaxed);
    }
}

impl State {
    fn read(&mut self, buffer: &AudioBuffer) -> Option<[i16; 2]> {
        let (head, sample) = buffer.pop()?;
        if self.primed && head != self.expected_head {
            // The producer had to evict queued samples.
            self.recovery = usize::MAX;
        }
        self.expected_head = head.wrapping_add(1);
        Some(sample)
    }

    fn next_sample(&mut self, buffer: &AudioBuffer, step: f64) -> [f32; 2] {
        if !self.primed {
            let Some(first) = self.read(buffer) else {
                return self.fade_underrun(buffer);
            };
            let pair = to_f32(first);
            self.prev = pair;
            self.curr = pair;
            self.frac = 1.0;
            self.primed = true;
            return pair;
        }

        self.frac += step;
        while self.frac > 1.0 {
            let Some(next) = self.read(buffer) else {
                self.frac = 1.0;
                return self.fade_underrun(buffer);
            };
            self.prev = self.curr;
            self.curr = to_f32(next);
            self.frac -= 1.0;
        }

        if self.frac == 1.0 {
            self.curr
        } else {
            let t = self.frac as f32;
            [self.prev[0] + (self.curr[0] - self.prev[0]) * t, self.prev[1] + (self.curr[1] - self.prev[1]) * t]
        }
    }

    fn fade_underrun(&mut self, buffer: &AudioBuffer) -> [f32; 2] {
        if self.primed {
            self.recovery = usize::MAX;
            buffer.underrun_events.fetch_add(1, Relaxed);
        }
        if self.primed || self.last != [0.0; 2] {
            buffer.underrun_frames.fetch_add(1, Relaxed);
        }
        self.primed = false;
        self.curr = self.last.map(|v| v * UNDERRUN_DECAY);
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
            assert_eq!(b.pop().map(|(_, pair)| pair), Some([1, -1]));
        }
        assert_eq!(b.pop().map(|(_, pair)| pair), Some([2, -2]));
        let mut frame = [0.; 2];
        b.fill_f32(&mut frame, 2, 96000);
        b.clear();
        b.fill_f32(&mut frame, 2, 96000);
        assert_eq!(frame, [0.; 2]);
    }
    #[test]
    fn overflow_keeps_newest_frames() {
        let buf = AudioBuffer::default();
        let data: Vec<[i16; 2]> = (0..MAX_FRAMES + 100)
            .map(|i| {
                let v = (i & 0x3FFF) as i16;
                [v, -v]
            })
            .collect();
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
    fn recovery_spans_callbacks_without_a_step_or_permanent_attenuation() {
        for rate in [44_100, 48_000, 96_000] {
            for overrun in [false, true] {
                let b = AudioBuffer::default();
                b.push(&[[24576; 2]; 8]);
                let mut start = [0.; 4];
                b.fill_f32(&mut start, 1, rate);
                assert_eq!(start, [0.75; 4]);
                let mut last = 0.75;
                if !overrun {
                    let mut gap = [0.; 64];
                    b.fill_f32(&mut gap, 1, rate);
                    last = gap[63];
                    assert!(last > 0.0 && last < 0.75);
                }
                b.push(&[[-24576; 2]; MAX_FRAMES]);
                let mut output = [0.; 224];
                for chunk in output.chunks_mut(17) {
                    b.fill_f32(chunk, 1, rate);
                }
                for v in output {
                    assert!((v - last).abs() < 0.025, "{rate} Hz, overrun={overrun}: {last} -> {v}");
                    last = v;
                }
                assert_eq!(last, -0.75);
            }
        }
    }

    #[test]
    fn underrun_fades_the_last_output_without_dropping_the_final_sample() {
        let b = AudioBuffer::default();
        b.push(&[[24576; 2], [-24576; 2]]);
        let mut out = [0.; 4];
        b.fill_f32(&mut out, 1, 96_000);
        assert_eq!(out[..3], [0.75, 0.0, -0.75]);
        assert!((out[3] - (-0.75 * UNDERRUN_DECAY)).abs() < 1e-6);
    }

    #[test]
    fn dynamic_rate_control_steers_high_and_low_levels_smoothly_toward_target() {
        for initial in [400usize, 6_000] {
            let b = AudioBuffer::default();
            // Feed a smooth 440 Hz sine wave while matching nominal 48 kHz rate.
            let mut phase = 0.0f64;
            let freq = 440.0 * std::f64::consts::TAU / f64::from(INPUT_RATE);
            let mut synth = |n: usize| -> Vec<[i16; 2]> {
                (0..n)
                    .map(|_| {
                        let v = (phase.sin() * 16000.0).round() as i16;
                        phase += freq;
                        [v, v]
                    })
                    .collect()
            };
            b.push(&synth(initial));
            let mut out = vec![0.0f32; 480 * 2];
            let mut prev = 0.0f32;
            let mut max_step = 0.0f32;
            // Simulate 20 seconds of 10 ms callbacks at nominal 48 kHz.
            for cb in 0..2000 {
                b.push(&synth(480));
                b.fill_f32(&mut out, 2, 48_000);
                for frame in out.as_chunks::<2>().0 {
                    if cb > 0 {
                        max_step = max_step.max((frame[0] - prev).abs());
                    }
                    prev = frame[0];
                }
            }
            let stats = b.take_stats();
            assert_eq!(stats.underrun_events, 0, "initial={initial}: unexpected underrun");
            assert_eq!(stats.eviction_events, 0, "initial={initial}: unexpected eviction");
            assert!(
                (b.len() as f64 - TARGET_FRAMES).abs() < 800.0,
                "initial={initial}: expected fill near {TARGET_FRAMES}, got {}",
                b.len()
            );
            // A 440 Hz sine at 0.5 amplitude has max sample-to-sample step ~0.03.
            assert!(max_step < 0.06, "initial={initial}: click detected, max_step={max_step}");
        }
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
