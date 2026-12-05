//! Vector units.
//!
//! * **VU0** is only used in macro mode (COP2 instructions inline in EE code,
//!   about 1,700 of them). The recompiler translates those directly against
//!   `Ctx::vf`/`Ctx::vi`, so nothing lives here for VU0 yet.
//! * **VU1** runs the game's 4 microprograms, linked into the executable as
//!   `.DVP.overlay..*` sections at VU addresses 0x0000, 0x1000, 0x2000 and
//!   0x3000 (about 680 instructions in total). VIF1 loads them and their data
//!   into [`Vu1`], which decodes each instruction pair as it is loaded and
//!   interprets them when VIF1 starts one.
//! * The recompiler also turns those programs into Rust ([`Program`]): each
//!   pair becomes a call of [`Vu1::exec`] on a [`Pair`] decoded at compile
//!   time, so the compiler leaves only what the pair does. VU1 runs that code
//!   where its code memory holds the program, and interprets the rest.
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
pub const LIMIT: u32 = 1 << 24;
const ONE: u32 = 0x3F80_0000;

pub struct Vu1 {
    code: Box<[u64; CODE_SIZE]>,
    pairs: Box<[Pair; CODE_SIZE]>,
    pub data: [[u32; 4]; DATA_SIZE],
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
    programs: &'static [Program],
    /// By instruction: 1 + the index in `programs` of the program with a
    /// block starting there, if code memory holds that program.
    entries: Box<[u8; CODE_SIZE]>,
    /// Code was written since `entries` was worked out.
    stale: bool,
    logged: BTreeSet<u32>,
    kick_buf: Vec<u128>,
}

/// A VU1 program the recompiler compiled.
pub struct Program {
    /// In instructions.
    pub addr: usize,
    pub code: &'static [u64],
    /// Where `run` can start: each is the start of a block.
    pub starts: &'static [u16],
    /// Runs blocks from `pc` while each fits in the instructions left.
    pub run: fn(vu: &mut Vu1, pc: usize, left: &mut u32, gif: &mut Gif, gs: &mut Gs) -> Exit,
}

pub enum Exit {
    /// The program ended: MSCNT continues there.
    End(usize),
    /// The interpreter goes on from there, with no branch pending.
    Interpret(usize),
}

impl Default for Vu1 {
    fn default() -> Self {
        let mut vf = [[0; 4]; 32];
        vf[0][3] = ONE;
        Vu1 {
            code: Box::new([0; CODE_SIZE]),
            pairs: (0..CODE_SIZE).map(|pc| Pair::decode(0, pc)).collect::<Box<_>>().try_into().unwrap(),
            data: [[0; 4]; DATA_SIZE],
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
            programs: &[],
            entries: Box::new([0; CODE_SIZE]),
            stale: false,
            logged: BTreeSet::new(),
            kick_buf: Vec::new(),
        }
    }
}

/// An instruction pair, decoded when it is written, or when compiled code is.
#[derive(Debug, Clone, Copy)]
pub struct Pair {
    upper: upper::Upper,
    lower: lower::Lower,
    end: bool,
}

impl Pair {
    pub const fn decode(instr: u64, pc: usize) -> Pair {
        let (lower, upper) = (instr as u32, (instr >> 32) as u32);
        let lower = if upper & I_BIT != 0 { lower::Lower::Loi(lower) } else { lower::decode(lower, pc) };
        Pair { upper: upper::decode(upper), lower, end: upper & E_BIT != 0 }
    }
}

impl Vu1 {
    pub fn code(&self) -> &[u64; CODE_SIZE] {
        &self.code
    }

    pub fn write_code(&mut self, addr: usize, instr: u64) {
        let addr = addr % CODE_SIZE;
        self.code[addr] = instr;
        self.pairs[addr] = Pair::decode(instr, addr);
        self.stale = true;
    }

    /// Compiled programs, run where code memory holds them.
    pub fn set_programs(&mut self, programs: &'static [Program]) {
        assert!(programs.len() < usize::from(u8::MAX), "too many VU1 programs");
        self.programs = programs;
        self.stale = true;
    }

    fn find_programs(&mut self) {
        self.stale = false;
        self.entries.fill(0);
        for (n, p) in self.programs.iter().enumerate() {
            if self.code.get(p.addr..p.addr + p.code.len()) == Some(p.code) {
                for &s in p.starts {
                    self.entries[usize::from(s)] = n as u8 + 1;
                }
            }
        }
    }

    /// Runs from `start`, in instructions, or from where the last program
    /// ended. XGKICK sends packets down GIF path 1 as they are kicked.
    pub fn run(&mut self, start: Option<u32>, top: u32, itop: u32, gif: &mut Gif, gs: &mut Gs) {
        self.top = top as u16;
        self.itop = itop as u16;
        if self.stale {
            self.find_programs();
        }
        let mut pc = start.map_or(self.tpc, |s| s as usize % CODE_SIZE);
        let mut branch = None;
        let mut ending = false;
        let mut left = LIMIT;
        // False for one instruction after compiled code gives up, so that the
        // interpreter gets past what stopped it.
        let mut compiled = true;
        while left > 0 {
            let program = self.entries[pc];
            if program != 0 && compiled && branch.is_none() && !ending {
                let run = self.programs[usize::from(program - 1)].run;
                match run(self, pc, &mut left, gif, gs) {
                    Exit::End(next) => {
                        self.tpc = next;
                        return;
                    }
                    Exit::Interpret(at) => {
                        pc = at;
                        compiled = false;
                        continue;
                    }
                }
            }
            compiled = true;
            left -= 1;
            let pair = self.pairs[pc];
            let jump = self.exec(pair, gif, gs);
            let next: usize = std::mem::replace(&mut branch, jump).unwrap_or(pc + 1) % CODE_SIZE;
            if ending {
                self.tpc = next;
                return;
            }
            ending = pair.end;
            pc = next;
        }
        self.tpc = pc;
        self.log_once(u32::MAX, "a program ran for 16M instructions without ending: stopped");
    }

    /// Runs one pair, and returns where its branch goes, after the delay slot.
    #[inline(always)]
    pub fn exec(&mut self, pair: Pair, gif: &mut Gif, gs: &mut Gs) -> Option<usize> {
        // Both halves read the registers as they were before the pair; when
        // both write one, the upper's result stays.
        let write = self.upper(pair.upper);
        let jump = self.lower(pair.lower, gif, gs);
        if let Some(w) = write {
            self.commit(w);
        }
        jump
    }

    /// Everything a program can change, for checking compiled programs
    /// against the interpreter.
    pub fn state(&self) -> State {
        State {
            vf: self.vf,
            vi: self.vi,
            acc: self.acc,
            i: self.i,
            q: self.q,
            p: self.p,
            r: self.r,
            mac: self.mac,
            status: self.status,
            clip: self.clip,
            tpc: self.tpc,
            data: self.data.to_vec(),
        }
    }

    pub fn set_state(&mut self, s: &State) {
        (self.vf, self.vi, self.acc) = (s.vf, s.vi, s.acc);
        (self.i, self.q, self.p, self.r) = (s.i, s.q, s.p, s.r);
        (self.mac, self.status, self.clip, self.tpc) = (s.mac, s.status, s.clip, s.tpc);
        self.data.copy_from_slice(&s.data);
    }

    fn log_once(&mut self, key: u32, message: &str) {
        if self.logged.insert(key) {
            eprintln!("[vu1] {message}");
        }
    }

    #[cold]
    fn invalid(&mut self, key: u32, half: &str, w: u32) {
        self.log_once(key, &format!("{half} instruction 0x{w:08X} does not exist: skipped"));
    }

    #[inline(always)]
    fn vi(&self, r: u8) -> u16 {
        self.vi[usize::from(r & 0xF)]
    }

    #[inline(always)]
    fn set_vi(&mut self, r: u8, value: u16) {
        if r & 0xF != 0 {
            self.vi[usize::from(r & 0xF)] = value;
        }
    }

    #[inline(always)]
    fn vf(&self, r: u8) -> [u32; 4] {
        self.vf[usize::from(r & 31)]
    }

    /// One field of a VF register: x is 0.
    #[inline(always)]
    fn element(&self, r: u8, field: u8) -> u32 {
        self.vf(r)[usize::from(field & 3)]
    }

    #[inline(always)]
    fn set_vf(&mut self, r: u8, dest: u32, value: [u32; 4]) {
        if r != 0 {
            set(&mut self.vf[usize::from(r & 31)], dest, value);
        }
    }

    #[inline(always)]
    fn load(&self, addr: u16) -> [u32; 4] {
        self.data[addr as usize % DATA_SIZE]
    }

    #[inline(always)]
    fn store(&mut self, addr: u16, dest: u32, value: [u32; 4]) {
        set(&mut self.data[addr as usize % DATA_SIZE], dest, value);
    }

    /// Sends the packet at `addr`, tag after tag, up to the one with EOP.
    fn xgkick(&mut self, addr: u16, gif: &mut Gif, gs: &mut Gs) {
        let quad =
            |q: [u32; 4]| u128::from(q[0]) | u128::from(q[1]) << 32 | u128::from(q[2]) << 64 | u128::from(q[3]) << 96;
        let mut at = addr as usize;
        let mut packet = std::mem::take(&mut self.kick_buf);
        packet.clear();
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
        self.kick_buf = packet;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub vf: [[u32; 4]; 32],
    pub vi: [u16; 16],
    pub acc: [u32; 4],
    pub i: u32,
    pub q: u32,
    pub p: u32,
    pub r: u32,
    pub mac: u32,
    pub status: u32,
    pub clip: u32,
    pub tpc: usize,
    pub data: Vec<[u32; 4]>,
}

/// Writes the fields `dest` selects: x is bit 3, w bit 0.
#[inline(always)]
fn set(to: &mut [u32; 4], dest: u32, value: [u32; 4]) {
    let mask: [u32; 4] = std::array::from_fn(|k| 0u32.wrapping_sub(dest >> (3 - k) & 1));
    for k in 0..4 {
        to[k] = to[k] & !mask[k] | value[k] & mask[k];
    }
}

/// A 5-bit register field.
const fn reg(w: u32, at: u32) -> usize {
    ((w >> at) & 0x1F) as usize
}

/// The dest field, xyzw in bits 24 to 21.
const fn dest(w: u32) -> u32 {
    (w >> 21) & 0xF
}

/// All ones where `b` holds, for selects without branches that work on the
/// four fields at once.
#[inline(always)]
fn mask(b: bool) -> u32 {
    0u32.wrapping_sub(u32::from(b))
}

const SIGN: u32 = 0x8000_0000;

/// A VU float as an `f32`: no denormals, and exponent 255 is a number,
/// read here as the largest `f32`.
#[inline(always)]
fn float(x: u32) -> f32 {
    let exp = x & 0x7F80_0000;
    let (zero, huge) = (mask(exp == 0), mask(exp == 0x7F80_0000));
    f32::from_bits(x & (!(zero | huge) | SIGN) | 0x7F7F_FFFF & huge)
}

/// `f32` results as VU floats, with their MAC flags: zero in bits 3 to 0
/// for fields x to w, then sign, underflow and overflow 4, 8 and 12 bits up.
#[inline(always)]
fn results(r: [f32; 4]) -> ([u32; 4], u32) {
    let bits = r.map(f32::to_bits);
    let exp = bits.map(|b| b & 0x7F80_0000);
    let (zero, over) = (exp.map(|e| mask(e == 0)), exp.map(|e| mask(e == 0x7F80_0000)));
    let value = std::array::from_fn(|k| bits[k] & (!(zero[k] | over[k]) | SIGN) | 0x7FFF_FFFF & over[k]);
    let under: [u32; 4] = std::array::from_fn(|k| zero[k] & mask(bits[k] & 0x7F_FFFF != 0));
    (value, top_bits(zero) | top_bits(bits) << 4 | top_bits(under) << 8 | top_bits(over) << 12)
}

/// Each field's top bit: x in bit 3, w in bit 0.
#[inline(always)]
fn top_bits(m: [u32; 4]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_mm_castsi128_ps, _mm_movemask_ps, _mm_set_epi32};
        let [x, y, z, w] = m.map(|f| f as i32);
        // SAFETY: every x86_64 CPU has SSE and SSE2.
        unsafe { _mm_movemask_ps(_mm_castsi128_ps(_mm_set_epi32(x, y, z, w))) as u32 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        (m[0] >> 31) << 3 | (m[1] >> 31) << 2 | (m[2] >> 31) << 1 | m[3] >> 31
    }
}

/// One result, for the instructions that work on a single field.
fn result(r: f32) -> u32 {
    results([r; 4]).0[0]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assembles instruction pairs at `at`, ending the last one.
    pub(super) fn program(vu: &mut Vu1, at: usize, pairs: &[(u32, u32)]) {
        for (k, &(upper, lower)) in pairs.iter().enumerate() {
            let e = if k + 1 == pairs.len() { E_BIT } else { 0 };
            vu.write_code(at + k, u64::from(lower) | u64::from(upper | e) << 32);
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
        let flags = |r: f32| results([r, 0.0, 0.0, 0.0]).1 & 0x8888;
        assert_eq!((result(f32::INFINITY), flags(f32::INFINITY)), (0x7FFF_FFFF, 0x8000));
        assert_eq!((result(-1e-40), flags(-1e-40)), (0x8000_0000, 0x888));
        assert_eq!((result(-0.0), flags(-0.0)), (0x8000_0000, 0x88));
        assert_eq!((result(2.0), flags(2.0)), (f(2.0), 0));
    }

    #[test]
    fn the_instruction_after_the_end_runs_and_mscnt_continues_after_it() {
        let mut vu = Vu1::default();
        // IADDIU vi1, vi0, 1 with E; IADDIU vi2, vi0, 2; then IADDIU vi3, vi0, 3 with E; NOP.
        let iaddiu = |t: u32, imm: u32| 0x1000_0000 | t << 16 | imm;
        vu.write_code(0, u64::from(iaddiu(1, 1)) | u64::from(NOP | E_BIT) << 32);
        vu.write_code(1, u64::from(iaddiu(2, 2)) | u64::from(NOP) << 32);
        vu.write_code(2, u64::from(iaddiu(3, 3)) | u64::from(NOP | E_BIT) << 32);
        vu.write_code(3, u64::from(LNOP) | u64::from(NOP) << 32);
        run(&mut vu, 0);
        assert_eq!(vu.vi[1..4], [1, 2, 0]);
        vu.run(None, 0, 0, &mut Gif::default(), &mut Gs::default());
        assert_eq!(vu.vi[3], 3);
        assert_eq!(vu.tpc, 4);
    }

    #[test]
    fn code_written_over_runs_as_written() {
        let mut vu = Vu1::default();
        let iaddiu = |imm: u32| u64::from(0x1001_0000 | imm) | u64::from(NOP | E_BIT) << 32;
        vu.write_code(0, iaddiu(1));
        run(&mut vu, 0);
        vu.write_code(0, iaddiu(7));
        run(&mut vu, 0);
        assert_eq!(vu.vi[1], 7);
    }

    #[test]
    fn upper_sees_i_from_before_its_own_loi() {
        let mut vu = Vu1::default();
        // ADDi.x vf1, vf0, I with LOI 2.0, twice.
        let addi = 0x0100_0022 | 1 << 6 | I_BIT;
        vu.write_code(0, u64::from(f(5.0)) | u64::from(NOP | I_BIT) << 32);
        vu.write_code(1, u64::from(f(2.0)) | u64::from(addi) << 32);
        vu.write_code(2, u64::from(f(3.0)) | u64::from(addi | E_BIT) << 32);
        vu.write_code(3, u64::from(LNOP) | u64::from(NOP) << 32);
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
