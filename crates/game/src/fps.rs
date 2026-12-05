//! The game's frame rate: how often it shows a new buffer, not the vblank rate.

use runtime::gs::Gs;
use std::time::{Duration, Instant};

const DISPFB1: u32 = 0x1200_0070;
const DISPFB2: u32 = 0x1200_0090;
const WINDOW: Duration = Duration::from_millis(500);

/// Watches the display registers at every vblank.
#[derive(Default)]
pub struct FlipDetector {
    shown: Option<(u64, u64)>,
}

impl FlipDetector {
    pub fn flipped(&mut self, gs: &Gs) -> bool {
        let read = |addr| gs.read_privileged(addr).unwrap_or(0);
        self.changed((read(DISPFB1), read(DISPFB2)))
    }

    fn changed(&mut self, shown: (u64, u64)) -> bool {
        self.shown.replace(shown).is_some_and(|last| last != shown)
    }
}

/// Turns a running flip count into frames per second, over half-second windows.
pub struct FpsMeter {
    since: Instant,
    flips_then: u32,
    fps: Option<f32>,
}

impl FpsMeter {
    pub fn new(now: Instant, flips: u32) -> Self {
        FpsMeter { since: now, flips_then: flips, fps: None }
    }

    pub fn sample(&mut self, now: Instant, flips: u32) -> Option<f32> {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed >= WINDOW {
            self.fps = Some(flips.wrapping_sub(self.flips_then) as f32 / elapsed.as_secs_f32());
            (self.since, self.flips_then) = (now, flips);
        }
        self.fps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_buffer_is_a_flip() {
        let mut detector = FlipDetector::default();
        assert!(!detector.changed((1, 0)), "the first look is not a flip");
        assert!(!detector.changed((1, 0)));
        assert!(detector.changed((1, 0x1400)));
        assert!(detector.changed((1, 0)));
        assert!(!detector.changed((1, 0)));
    }

    #[test]
    fn rate_is_flips_over_each_half_second() {
        let start = Instant::now();
        let mut meter = FpsMeter::new(start, 10);
        assert_eq!(meter.sample(start + Duration::from_millis(100), 13), None);
        assert_eq!(meter.sample(start + Duration::from_millis(500), 25), Some(30.0));
        assert_eq!(meter.sample(start + Duration::from_millis(700), 31), Some(30.0), "held until the next window");
        assert_eq!(meter.sample(start + Duration::from_millis(1000), 35), Some(20.0));
        assert_eq!(meter.sample(start + Duration::from_millis(1500), 35), Some(0.0));
    }
}
