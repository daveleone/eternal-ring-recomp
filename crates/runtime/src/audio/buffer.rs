//! Stereo audio ring buffer between the emulated SPU2 (48 kHz) and the host
//! audio callback (any sample rate, channel count, or sample format).

use std::collections::VecDeque;
use std::sync::Mutex;

pub const INPUT_RATE: u32 = 48_000;
/// About 100 ms at 48 kHz: enough to absorb frame-time jitter without building
/// noticeable latency.
const MAX_FRAMES: usize = 4_800;
/// Gentle fade factor per output frame on underrun to avoid clicks.
const UNDERRUN_DECAY: f32 = 0.99;

#[derive(Debug)]
pub struct AudioBuffer {
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    ring: VecDeque<[i16; 2]>,
    prev: [f32; 2],
    curr: [f32; 2],
    frac: f64,
    primed: bool,
}

impl Default for AudioBuffer {
    fn default() -> Self {
        AudioBuffer {
            state: Mutex::new(State {
                ring: VecDeque::with_capacity(MAX_FRAMES),
                prev: [0.0; 2],
                curr: [0.0; 2],
                frac: 0.0,
                primed: false,
            }),
        }
    }
}

impl AudioBuffer {
    pub fn push(&self, samples: &[[i16; 2]]) {
        if samples.is_empty() {
            return;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let total = s.ring.len() + samples.len();
        if total > MAX_FRAMES {
            let drop = (total - MAX_FRAMES).min(s.ring.len());
            s.ring.drain(..drop);
        }
        let skip = samples.len().saturating_sub(MAX_FRAMES);
        s.ring.extend(&samples[skip..]);
    }

    pub fn len(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.ring.clear();
        s.prev = [0.0; 2];
        s.curr = [0.0; 2];
        s.frac = 0.0;
        s.primed = false;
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
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let step = f64::from(INPUT_RATE) / f64::from(sample_rate);
        let direct = sample_rate == INPUT_RATE;

        for frame in out.chunks_mut(channels) {
            let [l, r] = if direct { s.next_direct() } else { s.next_resampled(step) };
            match channels {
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
    }
}

impl State {
    fn next_direct(&mut self) -> [f32; 2] {
        if let Some(sample) = self.ring.pop_front() {
            let pair = to_f32(sample);
            self.curr = pair;
            self.prev = pair;
            self.primed = true;
            pair
        } else {
            self.fade_underrun()
        }
    }

    fn next_resampled(&mut self, step: f64) -> [f32; 2] {
        if !self.primed {
            let Some(first) = self.ring.pop_front() else { return self.fade_underrun() };
            let pair = to_f32(first);
            self.prev = pair;
            self.curr = self.ring.pop_front().map_or(pair, to_f32);
            self.frac = 0.0;
            self.primed = true;
        }

        while self.frac >= 1.0 {
            let Some(next) = self.ring.pop_front() else {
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
