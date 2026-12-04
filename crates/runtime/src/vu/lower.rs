//! Lower instructions: integer registers, memory, branches, Q and P, the
//! flags and XGKICK.

use super::{CODE_SIZE, ONE, Vu1, dest, float, reg, result};
use crate::gif::Gif;
use crate::gs::Gs;

/// Status flag bits DIV, SQRT and RSQRT set: invalid, and division by zero.
const INVALID: u32 = 0x10;
const DIVIDE: u32 = 0x20;

impl Vu1 {
    /// Returns where the instruction branches to, after its delay slot.
    pub(super) fn lower(&mut self, w: u32, pc: usize, gif: &mut Gif, gs: &mut Gs) -> Option<usize> {
        let (it, is) = (reg(w, 16), reg(w, 11));
        let d = dest(w);
        let imm11 = (((w << 21) as i32) >> 21) as u16;
        let imm15 = (((w >> 10) & 0x7800) | (w & 0x7FF)) as u16;
        let imm12 = ((w >> 10) & 0x800) | (w & 0x7FF);
        let imm24 = w & 0xFF_FFFF;
        let target = (pc as isize + 1 + isize::from(imm11 as i16)).rem_euclid(CODE_SIZE as isize) as usize;
        let (vs, vt) = (self.vi(is), self.vi(it));
        match w >> 25 {
            0x00 => self.set_vf(it, d, self.load(vs.wrapping_add(imm11))),
            0x01 => self.store(vt.wrapping_add(imm11), d, self.vf[is]),
            0x04 => self.set_vi(it, field(self.load(vs.wrapping_add(imm11)), d) as u16),
            0x05 => self.store(vs.wrapping_add(imm11), d, [u32::from(vt); 4]),
            0x08 => self.set_vi(it, vs.wrapping_add(imm15)),
            0x09 => self.set_vi(it, vs.wrapping_sub(imm15)),
            0x10 => self.set_vi(1, u16::from(self.clip == imm24)),
            0x11 => self.clip = imm24,
            0x12 => self.set_vi(1, u16::from(self.clip & imm24 != 0)),
            0x13 => self.set_vi(1, u16::from(self.clip | imm24 == 0xFF_FFFF)),
            0x14 => self.set_vi(it, u16::from(self.status & 0xFFF == imm12)),
            0x15 => self.status = (self.status & 0x3F) | (imm12 & 0xFC0),
            0x16 => self.set_vi(it, (self.status & imm12) as u16),
            0x17 => self.set_vi(it, u16::from((self.status | imm12) & 0xFFF == 0xFFF)),
            0x18 => self.set_vi(it, u16::from(self.mac as u16 == vs)),
            0x1A => self.set_vi(it, self.mac as u16 & vs),
            0x1B => self.set_vi(it, u16::from(self.mac as u16 | vs == 0xFFFF)),
            0x1C => self.set_vi(it, (self.clip & 0xFFF) as u16),
            0x20 => return Some(target),
            0x21 => {
                self.set_vi(it, (pc + 2) as u16);
                return Some(target);
            }
            0x24 => return Some(usize::from(vs) % CODE_SIZE),
            0x25 => {
                self.set_vi(it, (pc + 2) as u16);
                return Some(usize::from(vs) % CODE_SIZE);
            }
            0x28 => return (vt == vs).then_some(target),
            0x29 => return (vt != vs).then_some(target),
            0x2C => return ((vs as i16) < 0).then_some(target),
            0x2D => return ((vs as i16) > 0).then_some(target),
            0x2E => return ((vs as i16) <= 0).then_some(target),
            0x2F => return ((vs as i16) >= 0).then_some(target),
            0x40 => self.lower_op(w, gif, gs),
            op => self.log_once(0x100 | op, &format!("lower instruction 0x{w:08X} does not exist: skipped")),
        }
        None
    }

    /// Opcode 0x40: integer arithmetic, and a second opcode in bits 10-6
    /// and 1-0 when bits 5-2 are all set.
    fn lower_op(&mut self, w: u32, gif: &mut Gif, gs: &mut Gs) {
        let (it, is, id) = (reg(w, 16), reg(w, 11), reg(w, 6));
        let d = dest(w);
        let (vs, vt) = (self.vi(is), self.vi(it));
        let code = ((w >> 4) & 0x7C) | (w & 3);
        // fs.fsf and ft.ftf, for the instructions that take one field.
        let element = self.vf[is][((w >> 21) & 3) as usize];
        let other = self.vf[it][((w >> 23) & 3) as usize];
        match w & 0x3F {
            0x30 => return self.set_vi(id, vs.wrapping_add(vt)),
            0x31 => return self.set_vi(id, vs.wrapping_sub(vt)),
            0x32 => return self.set_vi(it, vs.wrapping_add(((((w >> 6) as i32) << 27) >> 27) as u16)),
            0x34 => return self.set_vi(id, vs & vt),
            0x35 => return self.set_vi(id, vs | vt),
            0x3C..=0x3F => {}
            _ => return self.log_once(0x300 | code, &format!("lower instruction 0x{w:08X} does not exist: skipped")),
        }
        match code {
            0x30 => self.set_vf(it, d, self.vf[is]),
            0x31 => {
                let s = self.vf[is];
                self.set_vf(it, d, [s[1], s[2], s[3], s[0]]);
            }
            0x34 => {
                self.set_vf(it, d, self.load(vs));
                self.set_vi(is, vs.wrapping_add(1));
            }
            0x35 => {
                self.store(vt, d, self.vf[is]);
                self.set_vi(it, vt.wrapping_add(1));
            }
            0x36 => {
                self.set_vi(is, vs.wrapping_sub(1));
                self.set_vf(it, d, self.load(vs.wrapping_sub(1)));
            }
            0x37 => {
                self.set_vi(it, vt.wrapping_sub(1));
                self.store(vt.wrapping_sub(1), d, self.vf[is]);
            }
            0x38 => self.divide(element, other, false),
            0x39 => self.square_root(other),
            0x3A => self.divide(element, other, true),
            // WAITQ and WAITP: results are always there.
            0x3B | 0x7B => {}
            0x3C => self.set_vi(it, element as u16),
            0x3D => self.set_vf(it, d, [vs as i16 as u32; 4]),
            0x3E => self.set_vi(it, field(self.load(vs), d) as u16),
            0x3F => self.store(vs, d, [u32::from(vt); 4]),
            0x40 => {
                self.r = next_random(self.r);
                self.set_vf(it, d, [self.r; 4]);
            }
            0x41 => self.set_vf(it, d, [self.r; 4]),
            0x42 => self.r = ONE | (element & 0x7F_FFFF),
            0x43 => self.r = ONE | ((self.r ^ element) & 0x7F_FFFF),
            0x64 => self.set_vf(it, d, [self.p; 4]),
            0x68 => self.set_vi(it, self.top),
            0x69 => self.set_vi(it, self.itop),
            0x6C => self.xgkick(vs, gif, gs),
            0x70..=0x7E => {
                let [x, y, z, w4] = self.vf[is].map(float);
                let (e, sq) = (float(element), x * x + y * y + z * z);
                let p = match code {
                    0x70 => sq,
                    0x71 => 1.0 / sq,
                    0x72 => sq.sqrt(),
                    0x73 => 1.0 / sq.sqrt(),
                    0x74 => y.atan2(x),
                    0x75 => z.atan2(x),
                    0x76 => x + y + z + w4,
                    0x78 => e.sqrt(),
                    0x79 => 1.0 / e.sqrt(),
                    0x7A => 1.0 / e,
                    0x7C => e.sin(),
                    0x7D => e.atan(),
                    0x7E => (-e).exp(),
                    _ => {
                        return self
                            .log_once(0x300 | code, &format!("lower instruction 0x{w:08X} does not exist: skipped"));
                    }
                };
                self.p = result(p).0;
            }
            _ => self.log_once(0x300 | code, &format!("lower instruction 0x{w:08X} does not exist: skipped")),
        }
    }
}

impl Vu1 {
    /// DIV and RSQRT: Q = n / d, or n / sqrt(|d|). Dividing by zero gives the
    /// largest float, signed like the result would be.
    fn divide(&mut self, n: u32, d: u32, root: bool) {
        let (x, y) = (float(n), float(d));
        let mut flags = if root && y < 0.0 { INVALID } else { 0 };
        let divisor = if root { y.abs().sqrt() } else { y };
        self.q = if divisor == 0.0 {
            flags |= if x == 0.0 { INVALID } else { DIVIDE };
            (if root { n } else { n ^ d } & 0x8000_0000) | 0x7FFF_FFFF
        } else {
            result(x / divisor).0
        };
        self.division_flags(flags);
    }

    fn square_root(&mut self, d: u32) {
        let y = float(d);
        self.q = result(y.abs().sqrt()).0;
        self.division_flags(if y < 0.0 { INVALID } else { 0 });
    }

    fn division_flags(&mut self, flags: u32) {
        self.status = (self.status & !(INVALID | DIVIDE)) | flags | flags << 6;
    }
}

/// ILW and ILWR read the first field dest selects.
fn field(q: [u32; 4], dest: u32) -> u32 {
    (0..4).find(|k| dest & (8 >> k) != 0).map_or(0, |k| q[k])
}

/// RNEXT's generator, as PCSX2 has it.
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
        vu.lower(w, 0x100, &mut Gif::default(), &mut Gs::default())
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
        vu.code[0x18] = u64::from(LNOP) | u64::from(NOP) << 32;
        vu.code[0x1A] = u64::from(0x24u32 << 25 | 15 << 11) | u64::from(NOP) << 32;
        vu.code[0x1B] = u64::from(iaddiu(5, 5, 10)) | u64::from(NOP) << 32;
        run(&mut vu, 0x10);
        assert_eq!(vu.vi[1..6], [0, 3, 3, 1, 10]);
        assert_eq!((vu.vi[15], vu.tpc), (0x17, 0x19));
    }
}
