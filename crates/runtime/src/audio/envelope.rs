//! What scales a voice's samples: the ADSR envelope its ADSR1 and ADSR2
//! registers describe, and the volume registers, which either hold a level
//! or sweep towards one.

/// Levels run from 0 to this; a volume's sweep may also go as far negative.
const MAX: i32 = 0x7FFF;
/// Where an exponential increase slows down to a quarter of its rate.
const KNEE: i32 = 0x6000;

/// A volume register holds a sweep, not a level.
const SWEEP: u16 = 1 << 15;

/// Which part of its envelope a voice is in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Attack,
    Decay,
    Sustain,
    Release,
    #[default]
    Off,
}

/// A voice's envelope.
#[derive(Debug, Default, Clone, Copy)]
pub struct Adsr {
    adsr1: u16,
    adsr2: u16,
    phase: Phase,
    level: i32,
    /// Ticks left before the level moves again.
    wait: u32,
}

impl Adsr {
    pub fn set(&mut self, adsr1: u16, adsr2: u16) {
        self.adsr1 = adsr1;
        self.adsr2 = adsr2;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn on(&self) -> bool {
        self.phase != Phase::Off
    }

    pub fn level(&self) -> i32 {
        self.level
    }

    /// Writing ENVX forces the level the envelope goes on from.
    pub fn set_level(&mut self, level: i32) {
        self.level = level.clamp(0, MAX);
    }

    pub fn key_on(&mut self) {
        self.phase = Phase::Attack;
        self.level = 0;
        self.wait = 0;
    }

    pub fn key_off(&mut self) {
        if self.on() {
            self.phase = Phase::Release;
            self.wait = 0;
        }
    }

    /// Silences the voice at once, as its data ending without a loop does.
    pub fn stop(&mut self) {
        self.phase = Phase::Off;
        self.level = 0;
        self.wait = 0;
    }

    /// One sample's worth of the envelope: the level to scale it by.
    pub fn step(&mut self) -> i32 {
        if !self.on() {
            return 0;
        }
        match self.wait.checked_sub(1) {
            Some(left) => self.wait = left,
            None => self.advance(),
        }
        self.level
    }

    /// Where the decay gives way to the sustain.
    fn sustain_level(&self) -> i32 {
        ((i32::from(self.adsr1 & 0xF) + 1) * 0x800).min(MAX)
    }

    /// How the level moves in the phase the voice is in. Decay always falls
    /// exponentially by 8; a release falls by 8 either way.
    fn rate(&self) -> (i32, u32, bool) {
        match self.phase {
            Phase::Attack => {
                (7 - i32::from(self.adsr1 >> 8 & 3), u32::from(self.adsr1 >> 10 & 0x1F), self.adsr1 & 0x8000 != 0)
            }
            Phase::Decay => (-8, u32::from(self.adsr1 >> 4 & 0xF), true),
            Phase::Sustain => {
                let step = i32::from(self.adsr2 >> 6 & 3);
                let step = if self.adsr2 & 0x4000 != 0 { -8 + step } else { 7 - step };
                (step, u32::from(self.adsr2 >> 8 & 0x1F), self.adsr2 & 0x8000 != 0)
            }
            _ => (-8, u32::from(self.adsr2 & 0x1F), self.adsr2 & 0x20 != 0),
        }
    }

    fn advance(&mut self) {
        let (step, _) = self.stepping();
        self.level = (self.level + step).clamp(0, MAX);
        self.phase = match self.phase {
            Phase::Attack if self.level >= MAX => Phase::Decay,
            Phase::Decay if self.level <= self.sustain_level() => Phase::Sustain,
            Phase::Release if self.level == 0 => Phase::Off,
            phase => phase,
        };
        // The wait before the next step is as long as the phase the envelope
        // has moved on to asks for.
        let (_, wait) = self.stepping();
        self.wait = wait - 1;
    }

    fn stepping(&self) -> (i32, u32) {
        let (step, shift, exponential) = self.rate();
        stepping(step, shift, exponential, self.level)
    }
}

/// A volume register: either the level the game set, or a sweep running
/// towards one end of its range.
#[derive(Debug, Default, Clone, Copy)]
pub struct Volume {
    reg: u16,
    level: i32,
    wait: u32,
}

impl Volume {
    pub fn set(&mut self, value: u16) {
        self.reg = value;
        self.wait = 0;
        if value & SWEEP == 0 {
            // A level is signed, in halves.
            self.level = i32::from((value << 1) as i16);
        }
    }

    pub fn level(&self) -> i32 {
        self.level
    }

    pub fn is_sweeping(&self) -> bool {
        self.reg & SWEEP != 0
    }

    /// One sample's worth of a sweep: the level to scale by.
    pub fn step(&mut self) -> i32 {
        if self.reg & SWEEP == 0 {
            return self.level;
        }
        match self.wait.checked_sub(1) {
            Some(left) => self.wait = left,
            None => self.sweep(),
        }
        self.level
    }

    fn sweep(&mut self) {
        let negative = self.reg & 0x1000 != 0;
        let step = i32::from(self.reg & 3);
        let step = if self.reg & 0x2000 != 0 { -8 + step } else { 7 - step };
        let shift = u32::from(self.reg >> 2 & 0x1F);
        let (step, wait) = stepping(step, shift, self.reg & 0x4000 != 0, self.level.abs());
        let level = (self.level.abs() + step).clamp(0, MAX);
        self.level = if negative { -level } else { level };
        self.wait = wait - 1;
    }
}

/// How far a level moves at a time, and the ticks between moves: envelopes
/// and sweeps both step this way.
fn stepping(step: i32, shift: u32, exponential: bool, level: i32) -> (i32, u32) {
    let mut wait = 1 << shift.saturating_sub(11);
    let mut step = step << 11u32.saturating_sub(shift);
    if exponential && step < 0 {
        // Shifting, rather than dividing, keeps the step from rounding away
        // to nothing: a level on its way down always reaches zero.
        step = (step * level) >> 15;
    } else if exponential && level > KNEE {
        wait *= 4;
    }
    (step, wait)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Steps until the phase changes, at most `limit` times.
    fn until_phase(adsr: &mut Adsr, phase: Phase, limit: u32) -> u32 {
        for tick in 1..=limit {
            adsr.step();
            if adsr.phase() == phase {
                return tick;
            }
        }
        panic!("{:?} did not reach {phase:?} in {limit} ticks", adsr.phase());
    }

    #[test]
    fn a_linear_attack_climbs_by_a_fixed_step() {
        let mut adsr = Adsr::default();
        // Attack step +7, shift 0, linear; sustain level 0x800.
        adsr.set(0, 0);
        adsr.key_on();
        assert_eq!(adsr.step(), 7 << 11);
        assert_eq!(adsr.step(), 2 * (7 << 11));
        assert_eq!(adsr.step(), MAX, "saturated");
        assert_eq!(adsr.phase(), Phase::Decay);
    }

    #[test]
    fn a_slower_shift_waits_between_steps() {
        let mut adsr = Adsr::default();
        // Attack shift 12: a step of 7, every other tick.
        adsr.set(12 << 10, 0);
        adsr.key_on();
        assert_eq!(adsr.step(), 7);
        assert_eq!(adsr.step(), 7);
        assert_eq!(adsr.step(), 14);
    }

    #[test]
    fn an_exponential_attack_slows_down_past_the_knee() {
        let mut linear = Adsr::default();
        linear.set(2 << 10, 0);
        linear.key_on();
        let mut exponential = Adsr::default();
        exponential.set(0x8000 | 2 << 10, 0);
        exponential.key_on();
        assert!(until_phase(&mut exponential, Phase::Decay, 64) > until_phase(&mut linear, Phase::Decay, 64));
    }

    #[test]
    fn the_decay_falls_exponentially_to_the_sustain_level() {
        let mut adsr = Adsr::default();
        adsr.set(3, 0);
        adsr.key_on();
        until_phase(&mut adsr, Phase::Decay, 8);
        let mut last = adsr.level();
        let mut steps = vec![];
        while adsr.phase() == Phase::Decay {
            let level = adsr.step();
            steps.push(last - level);
            assert!(level < last, "the level has to keep falling");
            last = level;
        }
        assert_eq!(adsr.phase(), Phase::Sustain);
        assert!(adsr.level() <= 4 * 0x800, "(Sl + 1) * 0x800");
        assert!(steps[0] > *steps.last().unwrap(), "exponentially: {steps:?}");
    }

    #[test]
    fn the_decay_stops_at_the_sustain_level() {
        for sl in [0, 3, 7, 0xF] {
            let mut adsr = Adsr::default();
            // The sustain holds where the decay leaves the level.
            adsr.set(sl, 0x1F << 8);
            adsr.key_on();
            until_phase(&mut adsr, Phase::Sustain, 1 << 10);
            let sustain = ((i32::from(sl) + 1) * 0x800).min(MAX);
            let level = adsr.level();
            assert!(level <= sustain, "Sl {sl:#X}: {level:#X} is above {sustain:#X}");
            assert!(2 * (level + 1) >= sustain, "Sl {sl:#X}: {level:#X} is far below {sustain:#X}");
        }
    }

    #[test]
    fn the_sustain_holds_until_the_voice_is_keyed_off() {
        let mut adsr = Adsr::default();
        // Sustain increase, the slowest shift: it stays where it is.
        adsr.set(0xF, 0x1F << 8);
        adsr.key_on();
        until_phase(&mut adsr, Phase::Sustain, 16);
        let level = adsr.level();
        for _ in 0..100 {
            assert_eq!(adsr.step(), level);
        }
        adsr.key_off();
        assert_eq!(adsr.phase(), Phase::Release);
        assert!(adsr.step() < level);
    }

    #[test]
    fn a_release_ends_with_the_voice_off() {
        for adsr2 in [0, 0x20] {
            let mut adsr = Adsr::default();
            adsr.set(0xF, adsr2);
            adsr.key_on();
            until_phase(&mut adsr, Phase::Sustain, 16);
            adsr.key_off();
            until_phase(&mut adsr, Phase::Off, 1 << 16);
            assert_eq!(adsr.level(), 0);
            assert_eq!(adsr.step(), 0, "an off voice is silent");
        }
    }

    #[test]
    fn keying_off_a_voice_that_is_off_leaves_it_off() {
        let mut adsr = Adsr::default();
        adsr.key_off();
        assert_eq!(adsr.phase(), Phase::Off);
        assert!(!adsr.on());
    }

    #[test]
    fn writing_envx_moves_the_level() {
        let mut adsr = Adsr::default();
        adsr.set(0xF, 0x1F << 8);
        adsr.key_on();
        adsr.set_level(0x1234);
        assert_eq!(adsr.level(), 0x1234);
        adsr.set_level(0x9999);
        assert_eq!(adsr.level(), MAX, "saturated");
    }

    #[test]
    fn a_fixed_volume_is_signed_and_halved() {
        let mut volume = Volume::default();
        volume.set(0x3FFF);
        assert_eq!(volume.step(), 0x7FFE);
        volume.set(0x4000);
        assert_eq!(volume.step(), -0x8000);
        volume.set(0x7FFF);
        assert_eq!(volume.step(), -2);
        for _ in 0..10 {
            assert_eq!(volume.step(), -2, "a level does not move");
        }
    }

    #[test]
    fn a_sweep_climbs_from_where_the_volume_was() {
        let mut volume = Volume::default();
        volume.set(SWEEP);
        assert_eq!(volume.step(), 7 << 11);
        assert_eq!(volume.step(), 2 * (7 << 11));
        // A negative phase sweeps the other way.
        let mut volume = Volume::default();
        volume.set(SWEEP | 0x1000);
        assert_eq!(volume.step(), -(7 << 11));
    }

    #[test]
    fn a_sweep_down_falls_to_nothing() {
        let mut volume = Volume::default();
        volume.set(0x3FFF);
        volume.set(SWEEP | 0x2000);
        let mut last = volume.level();
        for _ in 0..8 {
            let level = volume.step();
            assert!(level < last || level == 0);
            last = level;
        }
        assert_eq!(last, 0);
    }

    #[test]
    fn an_exponential_sweep_down_slows_as_it_falls() {
        let mut volume = Volume::default();
        volume.set(0x3FFF);
        volume.set(SWEEP | 0x6000);
        let first = volume.level() - volume.step();
        let mut last = volume.level();
        for _ in 0..4 {
            last = volume.step();
        }
        assert!(first > volume.level() - volume.step(), "the step shrinks with the level");
        assert!(last > 0);
    }
}
