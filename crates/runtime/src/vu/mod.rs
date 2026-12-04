//! Vector units.
//!
//! * **VU0** is only used in macro mode (COP2 instructions inline in EE code,
//!   about 1,700 of them). The recompiler translates those directly against
//!   `Ctx::vf`/`Ctx::vi`, so nothing lives here for VU0 yet.
//! * **VU1** runs the game's 4 microprograms, linked into the executable as
//!   `.DVP.overlay..*` sections at VU addresses 0x0000, 0x1000, 0x2000 and
//!   0x3000 (about 680 instructions in total). VIF1 loads them and their data
//!   into [`Vu1`], which interprets them when VIF1 starts one.
//!
//! Instructions run one after the other, with no pipeline: every result is
//! there for the next instruction. The game's programs read Q, P and the clip
//! flag no sooner than the hardware latency after writing them, so this gives
//! what the PS2 gives.

mod lower;
mod upper;

use crate::gif::{Gif, Path};
use crate::gs::Gs;
use std::collections::BTreeSet;

/// In 64-bit instructions.
pub const CODE_SIZE: usize = 2048;
/// In quadwords.
pub const DATA_SIZE: usize = 1024;

/// Upper-word bits: the lower word is a value for I; the program ends after
/// the next instruction.
const I_BIT: u32 = 1 << 31;
const E_BIT: u32 = 1 << 30;
/// A program that runs longer is stopped.
const LIMIT: u32 = 1 << 24;
const ONE: u32 = 0x3F80_0000;

pub struct Vu1 {
    pub code: Box<[u64; CODE_SIZE]>,
    pub data: Box<[[u32; 4]; DATA_SIZE]>,
    vf: [[u32; 4]; 32],
    vi: [u16; 16],
    acc: [u32; 4],
    i: u32,
    q: u32,
    p: u32,
    r: u32,
    mac: u32,
    status: u32,
    clip: u32,
    /// Set by VIF1 when it starts a program, for XTOP and XITOP.
    top: u16,
    itop: u16,
    /// Where MSCNT continues: after the last program's end.
    tpc: usize,
    logged: BTreeSet<u32>,
}

impl Default for Vu1 {
    fn default() -> Self {
        let mut vf = [[0; 4]; 32];
        vf[0][3] = ONE;
        Vu1 {
            code: Box::new([0; CODE_SIZE]),
            data: Box::new([[0; 4]; DATA_SIZE]),
            vf,
            vi: [0; 16],
            acc: [0; 4],
            i: 0,
            q: 0,
            p: 0,
            r: ONE,
            mac: 0,
            status: 0,
            clip: 0,
            top: 0,
            itop: 0,
            tpc: 0,
            logged: BTreeSet::new(),
        }
    }
}

impl Vu1 {
    /// Runs from `start`, in instructions, or from where the last program
    /// ended. XGKICK sends packets down GIF path 1 as they are kicked.
    pub fn run(&mut self, start: Option<u32>, top: u32, itop: u32, gif: &mut Gif, gs: &mut Gs) {
        self.top = top as u16;
        self.itop = itop as u16;
        let mut pc = start.map_or(self.tpc, |s| s as usize % CODE_SIZE);
        let mut branch = None;
        let mut ending = false;
        for _ in 0..LIMIT {
            let instr = self.code[pc];
            let (lower, upper) = (instr as u32, (instr >> 32) as u32);
            // Both halves read the registers as they were before the pair; when
            // both write one, the upper's result stays.
            let write = self.upper(upper);
            let jump = if upper & I_BIT == 0 { self.lower(lower, pc, gif, gs) } else { None };
            if let Some(w) = write {
                self.commit(w);
            }
            if upper & I_BIT != 0 {
                self.i = lower;
            }
            let next: usize = std::mem::replace(&mut branch, jump).unwrap_or(pc + 1) % CODE_SIZE;
            if ending {
                self.tpc = next;
                return;
            }
            ending = upper & E_BIT != 0;
            pc = next;
        }
        self.tpc = pc;
        self.log_once(u32::MAX, "a program ran for 16M instructions without ending: stopped");
    }

    fn log_once(&mut self, key: u32, message: &str) {
        if self.logged.insert(key) {
            eprintln!("[vu1] {message}");
        }
    }

    fn vi(&self, r: usize) -> u16 {
        self.vi[r & 0xF]
    }

    fn set_vi(&mut self, r: usize, value: u16) {
        if r & 0xF != 0 {
            self.vi[r & 0xF] = value;
        }
    }

    fn set_vf(&mut self, r: usize, dest: u32, value: [u32; 4]) {
        if r != 0 {
            set(&mut self.vf[r], dest, value);
        }
    }

    fn load(&self, addr: u16) -> [u32; 4] {
        self.data[addr as usize % DATA_SIZE]
    }

    fn store(&mut self, addr: u16, dest: u32, value: [u32; 4]) {
        set(&mut self.data[addr as usize % DATA_SIZE], dest, value);
    }

    /// Sends the packet at `addr`, tag after tag, up to the one with EOP.
    fn xgkick(&mut self, addr: u16, gif: &mut Gif, gs: &mut Gs) {
        let quad = |q: [u32; 4]| q.iter().rev().fold(0, |acc, &w| acc << 32 | u128::from(w));
        let mut at = addr as usize;
        let mut packet = Vec::new();
        loop {
            let tag = quad(self.data[at % DATA_SIZE]) as u64;
            let nloop = (tag & 0x7FFF) as usize;
            let nreg = match (tag >> 60) as usize {
                0 => 16,
                n => n,
            };
            let len = match (tag >> 58) & 3 {
                0 => nloop * nreg,
                1 => (nloop * nreg).div_ceil(2),
                _ => nloop,
            };
            packet.extend((at..=at + len).map(|a| quad(self.data[a % DATA_SIZE])));
            at += len + 1;
            if tag & (1 << 15) != 0 {
                break;
            }
            if packet.len() > DATA_SIZE {
                self.log_once(u32::MAX - 1, "XGKICK: a packet longer than VU1 memory, cut short");
                break;
            }
        }
        gif.write(Path::One, gs, &packet);
    }
}

/// Writes the fields `dest` selects: x is bit 3, w bit 0.
fn set(to: &mut [u32; 4], dest: u32, value: [u32; 4]) {
    for (i, (t, v)) in to.iter_mut().zip(value).enumerate() {
        if dest & (8 >> i) != 0 {
            *t = v;
        }
    }
}

/// A 5-bit register field.
fn reg(w: u32, at: u32) -> usize {
    ((w >> at) & 0x1F) as usize
}

/// The dest field, xyzw in bits 24 to 21.
fn dest(w: u32) -> u32 {
    (w >> 21) & 0xF
}

/// A VU float as an `f32`: no denormals, and exponent 255 is a number,
/// read here as the largest `f32`.
fn float(x: u32) -> f32 {
    match x & 0x7F80_0000 {
        0 => f32::from_bits(x & 0x8000_0000),
        0x7F80_0000 => f32::from_bits((x & 0x8000_0000) | 0x7F7F_FFFF),
        _ => f32::from_bits(x),
    }
}

/// An `f32` result as a VU float, with its MAC flag bits for field x (shift
/// them right for the others): zero, sign, underflow, overflow.
fn result(r: f32) -> (u32, u32) {
    let bits = r.to_bits();
    let sign = bits & 0x8000_0000;
    let s = if sign != 0 { 0x80 } else { 0 };
    match bits & 0x7F80_0000 {
        0x7F80_0000 => (sign | 0x7FFF_FFFF, s | 0x8000),
        0 if bits & 0x7F_FFFF != 0 => (sign, s | 0x808),
        0 => (sign, s | 0x8),
        _ => (bits, s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assembles instruction pairs at `at`, ending the last one.
    pub(super) fn program(vu: &mut Vu1, at: usize, pairs: &[(u32, u32)]) {
        for (k, &(upper, lower)) in pairs.iter().enumerate() {
            let e = if k + 1 == pairs.len() { E_BIT } else { 0 };
            vu.code[at + k] = u64::from(lower) | u64::from(upper | e) << 32;
        }
    }

    pub(super) fn run(vu: &mut Vu1, start: u32) {
        vu.run(Some(start), 0, 0, &mut Gif::default(), &mut Gs::default());
    }

    pub(super) fn f(x: f32) -> u32 {
        x.to_bits()
    }

    pub(super) const NOP: u32 = 0x2FF;
    pub(super) const LNOP: u32 = 0x8000_033C;

    #[test]
    fn vu_floats_have_no_infinities_or_denormals() {
        assert_eq!(float(0x7F80_0000), f32::MAX);
        assert_eq!(float(0xFFFF_FFFF), -f32::MAX);
        assert_eq!(float(1), 0.0);
        assert_eq!(result(f32::INFINITY), (0x7FFF_FFFF, 0x8000));
        assert_eq!(result(-1e-40), (0x8000_0000, 0x888));
        assert_eq!(result(-0.0), (0x8000_0000, 0x88));
        assert_eq!(result(2.0), (f(2.0), 0));
    }

    #[test]
    fn the_instruction_after_the_end_runs_and_mscnt_continues_after_it() {
        let mut vu = Vu1::default();
        // IADDIU vi1, vi0, 1 with E; IADDIU vi2, vi0, 2; then IADDIU vi3, vi0, 3 with E; NOP.
        let iaddiu = |t: u32, imm: u32| 0x1000_0000 | t << 16 | imm;
        vu.code[0] = u64::from(iaddiu(1, 1)) | u64::from(NOP | E_BIT) << 32;
        vu.code[1] = u64::from(iaddiu(2, 2)) | u64::from(NOP) << 32;
        vu.code[2] = u64::from(iaddiu(3, 3)) | u64::from(NOP | E_BIT) << 32;
        vu.code[3] = u64::from(LNOP) | u64::from(NOP) << 32;
        run(&mut vu, 0);
        assert_eq!(vu.vi[1..4], [1, 2, 0]);
        vu.run(None, 0, 0, &mut Gif::default(), &mut Gs::default());
        assert_eq!(vu.vi[3], 3);
        assert_eq!(vu.tpc, 4);
    }

    #[test]
    fn upper_sees_i_from_before_its_own_loi() {
        let mut vu = Vu1::default();
        // ADDi.x vf1, vf0, I with LOI 2.0, twice.
        let addi = 0x0100_0022 | 1 << 6 | I_BIT;
        vu.code[0] = u64::from(f(5.0)) | u64::from(NOP | I_BIT) << 32;
        vu.code[1] = u64::from(f(2.0)) | u64::from(addi) << 32;
        vu.code[2] = u64::from(f(3.0)) | u64::from(addi | E_BIT) << 32;
        vu.code[3] = u64::from(LNOP) | u64::from(NOP) << 32;
        run(&mut vu, 0);
        assert_eq!(vu.vf[1][0], f(2.0));
        assert_eq!(vu.i, f(3.0));
    }

    #[test]
    fn xgkick_sends_tags_until_eop() {
        use crate::gs::reg;
        let mut vu = Vu1::default();
        // A PACKED tag with one A+D (FOG = 7), then an EOP tag with one more (FOG = 9).
        vu.data[0x10] = [1, 1 << 28, 0xE, 0];
        vu.data[0x11] = [0, 7 << 24, u32::from(reg::FOG), 0];
        vu.data[0x12] = [1 | 1 << 15, 1 << 28, 0xE, 0];
        vu.data[0x13] = [0, 9 << 24, u32::from(reg::FOG), 0];
        let mut gs = Gs::default();
        vu.xgkick(0x10, &mut Gif::default(), &mut gs);
        assert_eq!(gs.reg(reg::FOG), 9 << 56);
    }
}
