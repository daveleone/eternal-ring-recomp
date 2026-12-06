//! Vertical blanks at the TV standard's field rate, kept in step with the
//! host clock, and the GS state they change.

use crate::gs;
use crate::intc::cause;
use crate::mem::Memory;
use std::time::Duration;

pub const GS_CSR: u32 = 0x1200_1000;
/// SIGNAL, FINISH, HSINT, VSINT, EDWINT: cleared by writing 1.
const CSR_EVENTS: u64 = 0x1F;
const CSR_VSINT: u64 = 1 << 3;
const CSR_RESET: u64 = 1 << 9;
const CSR_FIELD: u64 = 1 << 13;
/// FIFO empty, revision 0x1B, ID 0x55, as PCSX2 reports.
const CSR_FIXED: u64 = 0x551B_4000;

const IMR_SIGMSK: u32 = 1 << 8;
const IMR_FINISHMSK: u32 = 1 << 9;
const IMR_VSMSK: u32 = 1 << 11;
const IMR_RESET: u32 = 0x7F00;

const MODE_NTSC: u32 = 2;
const MODE_PAL: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standard {
    Ntsc,
    Pal,
}

impl Standard {
    /// Fields per nanosecond as `num / den`, and the blank's length (the
    /// lines a field does not show) where `den` is one field.
    fn timing(self) -> (u128, u128, u128) {
        match self {
            // 60000/1001 Hz; 22.5 of 262.5 lines.
            Standard::Ntsc => (60, 1_001_000_000, 85_800_000),
            // 50 Hz; 24.5 of 312.5 lines.
            Standard::Pal => (1, 20_000_000, 1_568_000),
        }
    }
}

#[derive(Debug)]
pub struct Video {
    standard: Standard,
    /// When the standard last changed, and the blanks counted before then.
    origin: Duration,
    starts_before: u64,
    ends_before: u64,
    starts: u64,
    ends: u64,
    now: Duration,
    csr_events: u64,
    pub imr: u32,
    vsync_flag: Option<(u32, u32)>,
}

impl Default for Video {
    fn default() -> Self {
        Video {
            standard: Standard::Ntsc,
            origin: Duration::ZERO,
            starts_before: 0,
            ends_before: 0,
            starts: 0,
            ends: 0,
            now: Duration::ZERO,
            csr_events: 0,
            imr: IMR_RESET,
            vsync_flag: None,
        }
    }
}

impl Video {
    /// Returns the INTC causes raised since the last update, one bit each.
    pub fn update(&mut self, now: Duration, mem: &mut Memory) -> u32 {
        self.now = now;
        let (num, den, blank) = self.standard.timing();
        let phase = now.saturating_sub(self.origin).as_nanos() * num;
        let starts = self.starts_before + (phase / den) as u64;
        let ends = self.ends_before + phase.checked_sub(blank).map_or(0, |p| (p / den) as u64);

        let mut raised = 0;
        if starts > self.starts {
            self.starts = starts;
            self.csr_events |= CSR_VSINT;
            raised |= 1 << cause::VBLANK_START;
            if self.imr & IMR_VSMSK == 0 {
                raised |= 1 << cause::GS;
            }
            if let Some((flag, csr)) = self.vsync_flag.take() {
                mem.write32(flag, 1);
                mem.write64(csr, self.csr());
            }
        }
        if ends > self.ends {
            self.ends = ends;
            raised |= 1 << cause::VBLANK_END;
        }
        raised
    }

    /// When the next blank starts or ends, after the last update.
    pub fn next_change(&self) -> Duration {
        let (num, den, blank) = self.standard.timing();
        let phase = self.now.saturating_sub(self.origin).as_nanos() * num;
        let start = (phase / den + 1) * den;
        let end = (phase.saturating_sub(blank) / den + 1) * den + blank;
        self.origin + Duration::from_nanos(start.min(end).div_ceil(num) as u64)
    }

    pub fn standard(&self) -> Standard {
        self.standard
    }

    /// `SetGsCrt`: only the mode changes the timing.
    pub fn set_crt(&mut self, mode: u32) {
        let standard = match mode {
            MODE_NTSC => Standard::Ntsc,
            MODE_PAL => Standard::Pal,
            _ => {
                eprintln!("[video] SetGsCrt mode 0x{mode:X} not supported, timing stays {:?}", self.standard);
                return;
            }
        };
        if standard != self.standard {
            self.standard = standard;
            self.origin = self.now;
            self.starts_before = self.starts;
            self.ends_before = self.ends;
        }
    }

    /// Written at the next blank start only: the game passes stack addresses.
    pub fn set_vsync_flag(&mut self, flag: u32, csr: u32) {
        self.vsync_flag = Some((flag, csr));
    }

    pub fn waiting_for_vsync(&self) -> bool {
        self.vsync_flag.is_some()
    }

    pub fn csr(&self) -> u64 {
        let field = if self.starts % 2 == 1 { CSR_FIELD } else { 0 };
        CSR_FIXED | field | self.csr_events
    }

    /// Returns the INTC causes raised.
    pub fn gs_events(&mut self, events: u64) -> u32 {
        self.csr_events |= events & CSR_EVENTS;
        let unmasked = (events & gs::event::SIGNAL != 0 && self.imr & IMR_SIGMSK == 0)
            || (events & gs::event::FINISH != 0 && self.imr & IMR_FINISHMSK == 0);
        if unmasked { 1 << cause::GS } else { 0 }
    }

    pub fn write_csr(&mut self, value: u64) {
        self.csr_events &= !(value & CSR_EVENTS);
        if value & CSR_RESET != 0 {
            self.csr_events = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u32 = 1 << cause::VBLANK_START;
    const END: u32 = 1 << cause::VBLANK_END;

    fn ms(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1000.0)
    }

    #[test]
    fn ntsc_blanks() {
        let (mut v, mut mem) = (Video::default(), Memory::new());
        // A field is 16.683 ms, its blank 1.430 ms.
        assert_eq!(v.update(ms(16.6), &mut mem), 0);
        assert_eq!(v.update(ms(16.7), &mut mem), START);
        assert_eq!(v.update(ms(18.0), &mut mem), 0);
        assert_eq!(v.update(ms(18.2), &mut mem), END);
        assert_eq!(v.update(ms(1000.0), &mut mem), START | END);
        assert_eq!((v.starts, v.ends), (59, 59));
    }

    #[test]
    fn next_change_is_the_next_start_or_end() {
        let (mut v, mut mem) = (Video::default(), Memory::new());
        let next = |v: &mut Video, mem: &mut Memory, at: f64| {
            v.update(ms(at), mem);
            v.next_change().as_nanos()
        };
        assert_eq!(next(&mut v, &mut mem, 10.0), 16_683_334);
        assert_eq!(next(&mut v, &mut mem, 17.0), 18_113_334);
        assert_eq!(next(&mut v, &mut mem, 18.2), 33_366_667);
        // The blank comes exactly then: the update at that time sees it.
        assert_eq!(v.update(Duration::from_nanos(33_366_667), &mut mem), START);
    }

    #[test]
    fn pal_blanks() {
        let (mut v, mut mem) = (Video::default(), Memory::new());
        v.update(ms(10.0), &mut mem);
        v.set_crt(MODE_PAL);
        assert_eq!(v.update(ms(29.9), &mut mem), 0);
        assert_eq!(v.update(ms(30.0), &mut mem), START);
        assert_eq!(v.update(ms(31.6), &mut mem), END);
        assert_eq!(v.standard(), Standard::Pal);
        v.set_crt(0x1A);
        assert_eq!(v.standard(), Standard::Pal);
    }

    #[test]
    fn blank_start_sets_vsint_and_flips_the_field() {
        let (mut v, mut mem) = (Video::default(), Memory::new());
        assert_eq!(v.csr(), CSR_FIXED);
        v.update(ms(17.0), &mut mem);
        assert_eq!(v.csr(), CSR_FIXED | CSR_FIELD | CSR_VSINT);
        v.write_csr(CSR_VSINT);
        assert_eq!(v.csr(), CSR_FIXED | CSR_FIELD);
        v.update(ms(34.0), &mut mem);
        assert_eq!(v.csr(), CSR_FIXED | CSR_VSINT);
        v.write_csr(CSR_RESET);
        assert_eq!(v.csr() & CSR_EVENTS, 0);
    }

    #[test]
    fn gs_interrupt_only_when_vsync_is_unmasked() {
        let (mut v, mut mem) = (Video::default(), Memory::new());
        assert_eq!(v.update(ms(17.0), &mut mem) & (1 << cause::GS), 0);
        v.imr = IMR_RESET & !IMR_VSMSK;
        assert_ne!(v.update(ms(34.0), &mut mem) & (1 << cause::GS), 0);
    }

    #[test]
    fn finish_sets_csr_and_interrupts_when_unmasked() {
        let mut v = Video::default();
        assert_eq!(v.gs_events(gs::event::FINISH), 0, "masked at reset");
        assert_eq!(v.csr() & CSR_EVENTS, gs::event::FINISH);
        v.imr &= !IMR_FINISHMSK;
        assert_eq!(v.gs_events(gs::event::FINISH), 1 << cause::GS);
        assert_eq!(v.gs_events(gs::event::SIGNAL), 0);
    }

    #[test]
    fn vsync_flag_is_written_once() {
        let (mut v, mut mem) = (Video::default(), Memory::new());
        v.set_vsync_flag(0x1000, 0x1008);
        v.update(ms(10.0), &mut mem);
        assert_eq!(mem.read32(0x1000), 0);
        v.update(ms(17.0), &mut mem);
        assert_eq!((mem.read32(0x1000), mem.read64(0x1008)), (1, CSR_FIXED | CSR_FIELD | CSR_VSINT));
        mem.write32(0x1000, 0);
        v.update(ms(34.0), &mut mem);
        assert_eq!(mem.read32(0x1000), 0);
    }
}
