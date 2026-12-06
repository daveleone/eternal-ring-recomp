//! Lower instructions: integer registers, memory, branches, Q and P, the
//! flags and XGKICK.

use super::{CODE_SIZE, ONE, Vu1, dest, float, reg, result};
use crate::gif::Gif;
use crate::gs::Gs;

/// Status flag bits DIV, SQRT and RSQRT set: invalid, and division by zero.
const INVALID: u32 = 0x10;
const DIVIDE: u32 = 0x20;

#[derive(Debug, Clone, Copy)]
pub(super) enum Int {
    Add,
    Sub,
    And,
    Or,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Cond {
    Always,
    Eq,
    Ne,
    Ltz,
    Gtz,
    Lez,
    Gez,
}

/// A lower instruction, decoded when VIF1 loads it: VI register numbers
/// are 0 to 15, and branches know their target.
#[derive(Debug, Clone, Copy)]
pub(super) enum Lower {
    Nop,
    /// The lower word is a value for I.
    Loi(u32),
    Lq {
        ft: u8,
        is: u8,
        imm: u16,
        dest: u32,
    },
    Lqi {
        ft: u8,
        is: u8,
        dest: u32,
    },
    Lqd {
        ft: u8,
        is: u8,
        dest: u32,
    },
    Sq {
        fs: u8,
        it: u8,
        imm: u16,
        dest: u32,
    },
    Sqi {
        fs: u8,
        it: u8,
        dest: u32,
    },
    Sqd {
        fs: u8,
        it: u8,
        dest: u32,
    },
    /// ILW and ILWR, ISW and ISWR.
    Ilw {
        it: u8,
        is: u8,
        imm: u16,
        dest: u32,
    },
    Isw {
        it: u8,
        is: u8,
        imm: u16,
        dest: u32,
    },
    /// IADDIU, ISUBIU and IADDI.
    AddImm {
        it: u8,
        is: u8,
        imm: u16,
    },
    Int {
        op: Int,
        id: u8,
        is: u8,
        it: u8,
    },
    FcEq(u32),
    FcSet(u32),
    FcAnd(u32),
    FcOr(u32),
    FcGet(u8),
    FsEq {
        it: u8,
        imm: u32,
    },
    FsSet(u32),
    FsAnd {
        it: u8,
        imm: u32,
    },
    FsOr {
        it: u8,
        imm: u32,
    },
    FmEq {
        it: u8,
        is: u8,
    },
    FmAnd {
        it: u8,
        is: u8,
    },
    FmOr {
        it: u8,
        is: u8,
    },
    Branch {
        cond: Cond,
        is: u8,
        it: u8,
        target: u16,
    },
    Bal {
        it: u8,
        link: u16,
        target: u16,
    },
    Jr {
        is: u8,
    },
    Jalr {
        it: u8,
        is: u8,
        link: u16,
    },
    Move {
        ft: u8,
        fs: u8,
        dest: u32,
    },
    Mr32 {
        ft: u8,
        fs: u8,
        dest: u32,
    },
    /// DIV and RSQRT: fs.fsf over ft.ftf.
    Div {
        fs: u8,
        fsf: u8,
        ft: u8,
        ftf: u8,
        root: bool,
    },
    Sqrt {
        ft: u8,
        ftf: u8,
    },
    Mtir {
        it: u8,
        fs: u8,
        fsf: u8,
    },
    Mfir {
        ft: u8,
        is: u8,
        dest: u32,
    },
    Rnext {
        ft: u8,
        dest: u32,
    },
    Rget {
        ft: u8,
        dest: u32,
    },
    Rinit {
        fs: u8,
        fsf: u8,
    },
    Rxor {
        fs: u8,
        fsf: u8,
    },
    Mfp {
        ft: u8,
        dest: u32,
    },
    Xtop {
        it: u8,
    },
    Xitop {
        it: u8,
    },
    Xgkick {
        is: u8,
    },
    /// ESADD to EEXP, by their opcode.
    Efu {
        code: u8,
        fs: u8,
        fsf: u8,
    },
    Invalid {
        key: u32,
        w: u32,
    },
}

pub(super) const fn decode(w: u32, pc: usize) -> Lower {
    use Lower::*;
    let (ft, fs) = (reg(w, 16) as u8, reg(w, 11) as u8);
    let (it, is) = (ft & 0xF, fs & 0xF);
    let d = dest(w);
    let imm11 = (((w << 21) as i32) >> 21) as u16;
    let imm15 = (((w >> 10) & 0x7800) | (w & 0x7FF)) as u16;
    let imm12 = ((w >> 10) & 0x800) | (w & 0x7FF);
    let imm24 = w & 0xFF_FFFF;
    let target = (pc as isize + 1 + imm11 as i16 as isize).rem_euclid(CODE_SIZE as isize) as u16;
    let link = (pc + 2) as u16;
    let cond = match w >> 25 {
        0x20 => Some(Cond::Always),
        0x28 => Some(Cond::Eq),
        0x29 => Some(Cond::Ne),
        0x2C => Some(Cond::Ltz),
        0x2D => Some(Cond::Gtz),
        0x2E => Some(Cond::Lez),
        0x2F => Some(Cond::Gez),
        _ => None,
    };
    if let Some(cond) = cond {
        return Branch { cond, is, it, target };
    }
    match w >> 25 {
        0x00 => Lq { ft, is, imm: imm11, dest: d },
        0x01 => Sq { fs, it, imm: imm11, dest: d },
        0x04 => Ilw { it, is, imm: imm11, dest: d },
        0x05 => Isw { it, is, imm: imm11, dest: d },
        0x08 => AddImm { it, is, imm: imm15 },
        0x09 => AddImm { it, is, imm: imm15.wrapping_neg() },
        0x10 => FcEq(imm24),
        0x11 => FcSet(imm24),
        0x12 => FcAnd(imm24),
        0x13 => FcOr(imm24),
        0x14 => FsEq { it, imm: imm12 },
        0x15 => FsSet(imm12),
        0x16 => FsAnd { it, imm: imm12 },
        0x17 => FsOr { it, imm: imm12 },
        0x18 => FmEq { it, is },
        0x1A => FmAnd { it, is },
        0x1B => FmOr { it, is },
        0x1C => FcGet(it),
        0x21 => Bal { it, link, target },
        0x24 => Jr { is },
        0x25 => Jalr { it, is, link },
        0x40 => decode_op(w, ft, fs, d),
        op => Invalid { key: 0x100 | op, w },
    }
}

/// Opcode 0x40: integer arithmetic, and a second opcode in bits 10-6 and
/// 1-0 when bits 5-2 are all set.
const fn decode_op(w: u32, ft: u8, fs: u8, d: u32) -> Lower {
    use Lower::*;
    let (it, is, id) = (ft & 0xF, fs & 0xF, reg(w, 6) as u8 & 0xF);
    let (fsf, ftf) = (((w >> 21) & 3) as u8, ((w >> 23) & 3) as u8);
    let code = ((w >> 4) & 0x7C) | (w & 3);
    let op = match w & 0x3F {
        0x30 => Some(self::Int::Add),
        0x31 => Some(self::Int::Sub),
        0x32 => return AddImm { it, is, imm: ((((w >> 6) as i32) << 27) >> 27) as u16 },
        0x34 => Some(self::Int::And),
        0x35 => Some(self::Int::Or),
        0x3C..=0x3F => None,
        _ => return Invalid { key: 0x300 | code, w },
    };
    if let Some(op) = op {
        return Int { op, id, is, it };
    }
    match code {
        // LNOP is a MOVE that writes nothing.
        0x30 if ft == 0 || d == 0 => Nop,
        0x30 => Move { ft, fs, dest: d },
        0x31 => Mr32 { ft, fs, dest: d },
        0x34 => Lqi { ft, is, dest: d },
        0x35 => Sqi { fs, it, dest: d },
        0x36 => Lqd { ft, is, dest: d },
        0x37 => Sqd { fs, it, dest: d },
        0x38 => Div { fs, fsf, ft, ftf, root: false },
        0x39 => Sqrt { ft, ftf },
        0x3A => Div { fs, fsf, ft, ftf, root: true },
        // WAITQ and WAITP: results are always there.
        0x3B | 0x7B => Nop,
        0x3C => Mtir { it, fs, fsf },
        0x3D => Mfir { ft, is, dest: d },
        0x3E => Ilw { it, is, imm: 0, dest: d },
        0x3F => Isw { it, is, imm: 0, dest: d },
        0x40 => Rnext { ft, dest: d },
        0x41 => Rget { ft, dest: d },
        0x42 => Rinit { fs, fsf },
        0x43 => Rxor { fs, fsf },
        0x64 => Mfp { ft, dest: d },
        0x68 => Xtop { it },
        0x69 => Xitop { it },
        0x6C => Xgkick { is },
        0x70..=0x76 | 0x78..=0x7A | 0x7C..=0x7E => Efu { code: code as u8, fs, fsf },
        _ => Invalid { key: 0x300 | code, w },
    }
}

impl Vu1 {
    /// Returns where the instruction branches to, after its delay slot.
    #[inline(always)]
    pub(super) fn lower(&mut self, l: Lower, gif: &mut Gif, gs: &mut Gs) -> Option<usize> {
        use Lower::*;
        match l {
            Nop => {}
            Loi(value) => self.i = value,
            Lq { ft, is, imm, dest } => self.set_vf(ft, dest, self.load(self.vi(is).wrapping_add(imm))),
            Lqi { ft, is, dest } => {
                let at = self.vi(is);
                self.set_vf(ft, dest, self.load(at));
                self.set_vi(is, at.wrapping_add(1));
            }
            Lqd { ft, is, dest } => {
                let at = self.vi(is).wrapping_sub(1);
                self.set_vi(is, at);
                self.set_vf(ft, dest, self.load(at));
            }
            Sq { fs, it, imm, dest } => self.store(self.vi(it).wrapping_add(imm), dest, self.vf(fs)),
            Sqi { fs, it, dest } => {
                let at = self.vi(it);
                self.store(at, dest, self.vf(fs));
                self.set_vi(it, at.wrapping_add(1));
            }
            Sqd { fs, it, dest } => {
                let at = self.vi(it).wrapping_sub(1);
                self.set_vi(it, at);
                self.store(at, dest, self.vf(fs));
            }
            Ilw { it, is, imm, dest } => self.set_vi(it, field(self.load(self.vi(is).wrapping_add(imm)), dest) as u16),
            Isw { it, is, imm, dest } => self.store(self.vi(is).wrapping_add(imm), dest, [u32::from(self.vi(it)); 4]),
            AddImm { it, is, imm } => self.set_vi(it, self.vi(is).wrapping_add(imm)),
            Int { op, id, is, it } => {
                let (s, t) = (self.vi(is), self.vi(it));
                self.set_vi(
                    id,
                    match op {
                        self::Int::Add => s.wrapping_add(t),
                        self::Int::Sub => s.wrapping_sub(t),
                        self::Int::And => s & t,
                        self::Int::Or => s | t,
                    },
                );
            }
            FcEq(imm) => self.set_vi(1, u16::from(self.clip == imm)),
            FcSet(imm) => self.clip = imm,
            FcAnd(imm) => self.set_vi(1, u16::from(self.clip & imm != 0)),
            FcOr(imm) => self.set_vi(1, u16::from(self.clip | imm == 0xFF_FFFF)),
            FcGet(it) => self.set_vi(it, (self.clip & 0xFFF) as u16),
            FsEq { it, imm } => self.set_vi(it, u16::from(self.status & 0xFFF == imm)),
            FsSet(imm) => self.status = (self.status & 0x3F) | (imm & 0xFC0),
            FsAnd { it, imm } => self.set_vi(it, (self.status & imm) as u16),
            FsOr { it, imm } => self.set_vi(it, u16::from((self.status | imm) & 0xFFF == 0xFFF)),
            FmEq { it, is } => self.set_vi(it, u16::from(self.mac as u16 == self.vi(is))),
            FmAnd { it, is } => self.set_vi(it, self.mac as u16 & self.vi(is)),
            FmOr { it, is } => self.set_vi(it, u16::from(self.mac as u16 | self.vi(is) == 0xFFFF)),
            Branch { cond, is, it, target } => {
                let (s, t) = (self.vi(is), self.vi(it));
                let taken = match cond {
                    Cond::Always => true,
                    Cond::Eq => t == s,
                    Cond::Ne => t != s,
                    Cond::Ltz => (s as i16) < 0,
                    Cond::Gtz => (s as i16) > 0,
                    Cond::Lez => (s as i16) <= 0,
                    Cond::Gez => (s as i16) >= 0,
                };
                return taken.then_some(usize::from(target));
            }
            Bal { it, link, target } => {
                self.set_vi(it, link);
                return Some(usize::from(target));
            }
            Jr { is } => return Some(usize::from(self.vi(is)) % CODE_SIZE),
            Jalr { it, is, link } => {
                let to = self.vi(is);
                self.set_vi(it, link);
                return Some(usize::from(to) % CODE_SIZE);
            }
            Move { ft, fs, dest } => self.set_vf(ft, dest, self.vf(fs)),
            Mr32 { ft, fs, dest } => {
                let s = self.vf(fs);
                self.set_vf(ft, dest, [s[1], s[2], s[3], s[0]]);
            }
            Div { fs, fsf, ft, ftf, root } => self.divide(self.element(fs, fsf), self.element(ft, ftf), root),
            Sqrt { ft, ftf } => self.square_root(self.element(ft, ftf)),
            Mtir { it, fs, fsf } => self.set_vi(it, self.element(fs, fsf) as u16),
            Mfir { ft, is, dest } => self.set_vf(ft, dest, [self.vi(is) as i16 as u32; 4]),
            Rnext { ft, dest } => {
                self.r = next_random(self.r);
                self.set_vf(ft, dest, [self.r; 4]);
            }
            Rget { ft, dest } => self.set_vf(ft, dest, [self.r; 4]),
            Rinit { fs, fsf } => self.r = ONE | (self.element(fs, fsf) & 0x7F_FFFF),
            Rxor { fs, fsf } => self.r = ONE | ((self.r ^ self.element(fs, fsf)) & 0x7F_FFFF),
            Mfp { ft, dest } => self.set_vf(ft, dest, [self.p; 4]),
            Xtop { it } => self.set_vi(it, self.top),
            Xitop { it } => self.set_vi(it, self.itop),
            Xgkick { is } => self.xgkick(self.vi(is), gif, gs),
            Efu { code, fs, fsf } => self.efu(code, self.vf(fs), self.element(fs, fsf)),
            Invalid { key, w } => self.invalid(key, "lower", w),
        }
        None
    }

    /// The EFU's functions of fs or fs.fsf, into P.
    #[inline(never)]
    fn efu(&mut self, code: u8, v: [u32; 4], element: u32) {
        let [x, y, z, w] = v.map(float);
        let (e, sq) = (float(element), x * x + y * y + z * z);
        let p = match code {
            0x70 => sq,
            0x71 => 1.0 / sq,
            0x72 => sq.sqrt(),
            0x73 => 1.0 / sq.sqrt(),
            0x74 => y.atan2(x),
            0x75 => z.atan2(x),
            0x76 => x + y + z + w,
            0x78 => e.sqrt(),
            0x79 => 1.0 / e.sqrt(),
            0x7A => 1.0 / e,
            0x7C => e.sin(),
            0x7D => e.atan(),
            _ => (-e).exp(),
        };
        self.p = result(p);
    }

    /// DIV and RSQRT: Q = n / d, or n / sqrt(|d|). Dividing by zero gives the
    /// largest float, signed like the result would be.
    #[inline(always)]
    fn divide(&mut self, n: u32, d: u32, root: bool) {
        let (x, y) = (float(n), float(d));
        let mut flags = if root && y < 0.0 { INVALID } else { 0 };
        let divisor = if root { y.abs().sqrt() } else { y };
        self.q = if divisor == 0.0 {
            flags |= if x == 0.0 { INVALID } else { DIVIDE };
            (if root { n } else { n ^ d } & 0x8000_0000) | 0x7FFF_FFFF
        } else {
            result(x / divisor)
        };
        self.division_flags(flags);
    }

    #[inline(always)]
    fn square_root(&mut self, d: u32) {
        let y = float(d);
        self.q = result(y.abs().sqrt());
        self.division_flags(if y < 0.0 { INVALID } else { 0 });
    }

    #[inline(always)]
    fn division_flags(&mut self, flags: u32) {
        self.status = (self.status & !(INVALID | DIVIDE)) | flags | flags << 6;
    }
}

/// ILW and ILWR read the first field dest selects.
#[inline(always)]
fn field(q: [u32; 4], dest: u32) -> u32 {
    (0..4).find(|k| dest & (8 >> k) != 0).map_or(0, |k| q[k])
}

/// RNEXT's generator, as PCSX2 has it.
#[inline(always)]
fn next_random(r: u32) -> u32 {
    let bit = ((r >> 4) ^ (r >> 22)) & 1;
    ONE | (((r << 1) | bit) & 0x7F_FFFF)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{LNOP, NOP, f, program, run};
    use super::*;

    const XYZW: u32 = 0xF;

    fn imm(op: u32, t: u32, s: u32, imm11: i32) -> u32 {
        op << 25 | t << 16 | s << 11 | (imm11 as u32 & 0x7FF)
    }

    fn imm15(op: u32, t: u32, s: u32, imm15: u32) -> u32 {
        op << 25 | t << 16 | s << 11 | (imm15 & 0x7800) << 10 | (imm15 & 0x7FF)
    }

    fn iaddiu(t: u32, s: u32, imm: u32) -> u32 {
        imm15(0x08, t, s, imm)
    }

    fn op(code: u32, t: u32, s: u32, d: u32) -> u32 {
        0x40 << 25 | t << 16 | s << 11 | d << 6 | code
    }

    fn special(code: u32, dest: u32, t: u32, s: u32) -> u32 {
        0x40 << 25 | dest << 21 | t << 16 | s << 11 | (code >> 2) << 6 | 0x3C | (code & 3)
    }

    fn exec(vu: &mut Vu1, w: u32) -> Option<usize> {
        vu.lower(decode(w, 0x100), &mut Gif::default(), &mut Gs::default())
    }

    #[test]
    fn integer_arithmetic_wraps_at_16_bits() {
        let mut vu = Vu1::default();
        exec(&mut vu, iaddiu(1, 0, 0x7FFF));
        exec(&mut vu, iaddiu(2, 1, 2));
        assert_eq!(vu.vi[1..3], [0x7FFF, 0x8001]);
        // IADD, ISUB, IADDI -3, IAND, IOR, ISUBIU.
        exec(&mut vu, op(0x30, 2, 1, 3));
        exec(&mut vu, op(0x31, 2, 1, 4));
        exec(&mut vu, op(0x32, 5, 1, 0x1D));
        exec(&mut vu, op(0x34, 2, 1, 6));
        exec(&mut vu, op(0x35, 2, 1, 7));
        exec(&mut vu, imm15(0x09, 8, 1, 0x7FFF));
        assert_eq!(vu.vi[3..9], [0x0000, 0xFFFE, 0x7FFC, 0x0001, 0xFFFF, 0]);
        // vi0 stays 0.
        exec(&mut vu, iaddiu(0, 1, 1));
        assert_eq!(vu.vi[0], 0);
    }

    #[test]
    fn loads_and_stores() {
        let mut vu = Vu1::default();
        vu.data[0x12] = [1, 2, 3, 4];
        vu.vi[1] = 0x10;
        // LQ.xz vf1, 2(vi1); SQ.yw vf1, -1(vi1) after setting vf1.y.
        exec(&mut vu, imm(0x00, 1, 1, 2) | 0xA << 21);
        assert_eq!(vu.vf[1], [1, 0, 3, 0]);
        vu.vf[1][1] = 9;
        exec(&mut vu, imm(0x01, 1, 1, -1) | 0x5 << 21);
        assert_eq!(vu.data[0xF], [0, 9, 0, 0]);
        // LQI, SQI, LQD and SQD move their address register.
        exec(&mut vu, special(0x34, XYZW, 2, 1));
        exec(&mut vu, special(0x35, XYZW, 3, 2));
        assert_eq!(vu.vi[1..4], [0x11, 0, 1]);
        assert_eq!(vu.data[0], [0; 4]);
        vu.vi[1] = 0x13;
        exec(&mut vu, special(0x36, XYZW, 4, 1));
        assert_eq!((vu.vi[1], vu.vf[4]), (0x12, [1, 2, 3, 4]));
        vu.vi[3] = 0x21;
        exec(&mut vu, special(0x37, XYZW, 3, 4));
        assert_eq!((vu.vi[3], vu.data[0x20]), (0x20, [1, 2, 3, 4]));
        // ISW.yz vi1 at 0x30, then ILW.z and ILWR.y read it back.
        vu.vi[2] = 0x2F;
        exec(&mut vu, imm(0x05, 1, 2, 1) | 0x6 << 21);
        assert_eq!(vu.data[0x30], [0, 0x12, 0x12, 0]);
        exec(&mut vu, imm(0x04, 5, 2, 1) | 0x2 << 21);
        vu.vi[6] = 0x30;
        exec(&mut vu, special(0x3E, 0x4, 7, 6));
        assert_eq!(vu.vi[5..8], [0x12, 0x30, 0x12]);
    }

    #[test]
    fn moves_between_registers() {
        let mut vu = Vu1::default();
        vu.vf[1] = [1, 2, 3, 0xFFFF_8000];
        // MOVE.xy, MR32.xyzw, MTIR from w, MFIR.
        exec(&mut vu, special(0x30, 0xC, 2, 1));
        exec(&mut vu, special(0x31, XYZW, 3, 1));
        exec(&mut vu, special(0x3C, 0x3, 4, 1));
        exec(&mut vu, special(0x3D, XYZW, 5, 4));
        assert_eq!(vu.vf[2], [1, 2, 0, 0]);
        assert_eq!(vu.vf[3], [2, 3, 0xFFFF_8000, 1]);
        assert_eq!(vu.vi[4], 0x8000);
        assert_eq!(vu.vf[5], [0xFFFF_8000; 4]);
        vu.top = 0x123;
        vu.itop = 7;
        exec(&mut vu, special(0x68, 0, 6, 0));
        exec(&mut vu, special(0x69, 0, 7, 0));
        assert_eq!(vu.vi[6..8], [0x123, 7]);
    }

    #[test]
    fn division_sets_q_and_its_flags() {
        let mut vu = Vu1::default();
        vu.vf[1] = [f(1.0), f(-8.0), 0, f(16.0)];
        // DIV Q, vf1x, vf1w; then by zero; 0/0; SQRT of -16; RSQRT 1/sqrt(16).
        let div = |code, fsf: u32, ftf: u32| special(code, ftf << 2 | fsf, 1, 1);
        exec(&mut vu, div(0x38, 0, 3));
        assert_eq!((vu.q, vu.status), (f(0.0625), 0));
        exec(&mut vu, div(0x38, 1, 2));
        assert_eq!((vu.q, vu.status), (0xFFFF_FFFF, DIVIDE | DIVIDE << 6));
        exec(&mut vu, div(0x38, 2, 2));
        assert_eq!((vu.q, vu.status), (0x7FFF_FFFF, INVALID | (INVALID | DIVIDE) << 6));
        vu.vf[1][3] = f(-16.0);
        exec(&mut vu, div(0x39, 0, 3));
        assert_eq!(vu.q, f(4.0));
        exec(&mut vu, div(0x3A, 0, 3));
        assert_eq!((vu.q, vu.status & 0x30), (f(0.25), INVALID));
    }

    #[test]
    fn efu_results_go_to_p() {
        let mut vu = Vu1::default();
        vu.vf[1] = [f(3.0), f(4.0), 0, f(2.0)];
        // ELENG, then MFP.xyzw; ERCPR of w.
        exec(&mut vu, special(0x72, 0, 0, 1));
        exec(&mut vu, special(0x64, XYZW, 2, 0));
        assert_eq!(vu.vf[2], [f(5.0); 4]);
        exec(&mut vu, special(0x7A, 0x3, 0, 1));
        assert_eq!(vu.p, f(0.5));
    }

    #[test]
    fn flag_tests_write_vi() {
        let mut vu = Vu1::default();
        // FCSET, then FCAND and FCEQ; FCGET.
        exec(&mut vu, 0x11 << 25 | 0x00_F810);
        exec(&mut vu, 0x12 << 25 | 0x00_0010);
        assert_eq!(vu.vi[1], 1);
        exec(&mut vu, 0x10 << 25 | 0x00_F811);
        assert_eq!(vu.vi[1], 0);
        exec(&mut vu, 0x1C << 25 | 2 << 16);
        assert_eq!(vu.vi[2], 0x810);
        // FMAND and FSAND.
        vu.mac = 0x00F0;
        vu.vi[3] = 0x0030;
        exec(&mut vu, 0x1A << 25 | 4 << 16 | 3 << 11);
        assert_eq!(vu.vi[4], 0x30);
        vu.status = 0x0C2;
        exec(&mut vu, 0x16 << 25 | 5 << 16 | 0x002);
        assert_eq!(vu.vi[5], 2);
    }

    /// A loop with its branch's delay slot, and a call through BAL and JR
    /// placed after the end.
    #[test]
    fn branches_run_their_delay_slot() {
        let mut vu = Vu1::default();
        program(
            &mut vu,
            0x10,
            &[
                (NOP, iaddiu(1, 0, 3)),
                (NOP, iaddiu(2, 2, 1)),
                (NOP, imm15(0x09, 1, 1, 1)),
                (NOP, imm(0x29, 1, 0, -3)),
                (NOP, iaddiu(3, 3, 1)),
                (NOP, imm(0x21, 15, 0, 4)),
                (NOP, iaddiu(4, 4, 1)),
                (NOP, LNOP),
            ],
        );
        vu.write_code(0x18, u64::from(LNOP) | u64::from(NOP) << 32);
        vu.write_code(0x1A, u64::from(0x24u32 << 25 | 15 << 11) | u64::from(NOP) << 32);
        vu.write_code(0x1B, u64::from(iaddiu(5, 5, 10)) | u64::from(NOP) << 32);
        run(&mut vu, 0x10);
        assert_eq!(vu.vi[1..6], [0, 3, 3, 1, 10]);
        assert_eq!((vu.vi[15], vu.tpc), (0x17, 0x19));
    }
}
