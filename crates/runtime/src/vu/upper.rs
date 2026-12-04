//! Upper instructions: the FMAC operations on VF registers and ACC.

use super::{Vu1, dest, float, reg, result, set};

#[derive(Debug, Clone, Copy)]
enum Op {
    Add,
    Sub,
    Mul,
    Madd,
    Msub,
    Max,
    Mini,
}

use Op::*;

/// By the opcode's top bits, for the forms that take a broadcast field.
const BROADCAST: [Op; 7] = [Add, Sub, Madd, Msub, Max, Mini, Mul];
/// Opcodes 0x20 to 0x27, and their ACC forms: Q, then I.
const Q_AND_I: [Op; 8] = [Add, Madd, Add, Madd, Sub, Msub, Sub, Msub];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum To {
    Vf(usize),
    Acc,
    Clip,
}

/// An upper instruction's result, written after the lower instruction runs.
#[derive(Debug)]
pub(super) struct Write {
    to: To,
    dest: u32,
    value: [u32; 4],
    mac: Option<u32>,
}

impl Vu1 {
    pub(super) fn upper(&mut self, w: u32) -> Option<Write> {
        let (ft, fs, fd) = (reg(w, 16), reg(w, 11), reg(w, 6));
        let (s, t) = (self.vf[fs], self.vf[ft]);
        let bc = [t[(w & 3) as usize]; 4];
        let qi = |o: u32| if o & 2 == 0 { [self.q; 4] } else { [self.i; 4] };
        let (op, b) = match w & 0x3F {
            o @ 0x00..=0x1B => (BROADCAST[o as usize >> 2], bc),
            0x1C => (Mul, [self.q; 4]),
            0x1D => (Max, [self.i; 4]),
            0x1E => (Mul, [self.i; 4]),
            0x1F => (Mini, [self.i; 4]),
            o @ 0x20..=0x27 => (Q_AND_I[o as usize - 0x20], qi(o)),
            0x28 => (Add, t),
            0x29 => (Madd, t),
            0x2A => (Mul, t),
            0x2B => (Max, t),
            0x2C => (Sub, t),
            0x2D => (Msub, t),
            0x2E => return Some(self.arith(Msub, To::Vf(fd), dest(w), yzx(s), zxy(t))),
            0x2F => (Mini, t),
            0x3C..=0x3F => return self.special(w, s, t, bc),
            o => {
                self.log_once(0x200 | o, &format!("upper instruction 0x{w:08X} does not exist: skipped"));
                return None;
            }
        };
        Some(self.arith(op, To::Vf(fd), dest(w), s, b))
    }

    /// Opcodes 0x3C to 0x3F, with 7 more opcode bits in the fd field: the ACC
    /// forms, conversions, ABS, CLIP and NOP.
    fn special(&mut self, w: u32, s: [u32; 4], t: [u32; 4], bc: [u32; 4]) -> Option<Write> {
        let (ft, d) = (reg(w, 16), dest(w));
        let code = ((w >> 4) & 0x7C) | (w & 3);
        let (op, b) = match code {
            0x00..=0x0F | 0x18..=0x1B => (BROADCAST[code as usize >> 2], bc),
            0x10..=0x13 => {
                let scale = (1u32 << [0, 4, 12, 15][(code & 3) as usize]) as f32;
                let value = s.map(|x| (x as i32 as f32 / scale).to_bits());
                return Some(Write { to: To::Vf(ft), dest: d, value, mac: None });
            }
            0x14..=0x17 => {
                let scale = (1u32 << [0, 4, 12, 15][(code & 3) as usize]) as f32;
                let value = s.map(|x| (float(x) * scale) as i32 as u32);
                return Some(Write { to: To::Vf(ft), dest: d, value, mac: None });
            }
            0x1C => (Mul, [self.q; 4]),
            0x1D => return Some(Write { to: To::Vf(ft), dest: d, value: s.map(|x| x & 0x7FFF_FFFF), mac: None }),
            0x1E => (Mul, [self.i; 4]),
            0x1F => return Some(clip(s, t)),
            0x20..=0x27 => (Q_AND_I[code as usize - 0x20], if code & 2 == 0 { [self.q; 4] } else { [self.i; 4] }),
            0x28 => (Add, t),
            0x29 => (Madd, t),
            0x2A => (Mul, t),
            0x2C => (Sub, t),
            0x2D => (Msub, t),
            0x2E => return Some(self.arith(Mul, To::Acc, d, yzx(s), zxy(t))),
            0x2F => return None,
            _ => {
                self.log_once(0x400 | code, &format!("upper instruction 0x{w:08X} does not exist: skipped"));
                return None;
            }
        };
        Some(self.arith(op, To::Acc, d, s, b))
    }

    fn arith(&self, op: Op, to: To, dest: u32, a: [u32; 4], b: [u32; 4]) -> Write {
        let mut value = [0; 4];
        let mut mac = 0;
        for k in (0..4).filter(|k| dest & (8 >> k) != 0) {
            let (x, y) = (float(a[k]), float(b[k]));
            let r = match op {
                Add => x + y,
                Sub => x - y,
                Mul => x * y,
                Madd => float(self.acc[k]) + x * y,
                Msub => float(self.acc[k]) - x * y,
                Max => {
                    value[k] = if x >= y { a[k] } else { b[k] };
                    continue;
                }
                Mini => {
                    value[k] = if x < y { a[k] } else { b[k] };
                    continue;
                }
            };
            let (bits, flags) = result(r);
            value[k] = bits;
            mac |= flags >> k;
        }
        Write { to, dest, value, mac: (!matches!(op, Max | Mini)).then_some(mac) }
    }

    pub(super) fn commit(&mut self, w: Write) {
        match w.to {
            To::Vf(r) => self.set_vf(r, w.dest, w.value),
            To::Acc => set(&mut self.acc, w.dest, w.value),
            To::Clip => self.clip = (self.clip << 6 | w.value[0]) & 0xFF_FFFF,
        }
        if let Some(mac) = w.mac {
            self.mac = mac;
            // Zero, sign, underflow and overflow in any field, and their sticky copies.
            let zsuo = (0..4).filter(|b| mac & (0xF << (4 * b)) != 0).fold(0, |s, b| s | 1 << b);
            self.status = (self.status & !0xF) | zsuo | zsuo << 6;
        }
    }
}

/// OPMULA and OPMSUB multiply fs.yzx by ft.zxy: half a cross product each.
fn yzx(v: [u32; 4]) -> [u32; 4] {
    [v[1], v[2], v[0], v[3]]
}

fn zxy(v: [u32; 4]) -> [u32; 4] {
    [v[2], v[0], v[1], v[3]]
}

/// Six new bits for the clip flag: x, y and z beyond +|w| or -|w|.
fn clip(s: [u32; 4], t: [u32; 4]) -> Write {
    let w = float(t[3]).abs();
    let bits = (0..3).fold(0, |bits, k| {
        let v = float(s[k]);
        bits | u32::from(v > w) << (2 * k) | u32::from(v < -w) << (2 * k + 1)
    });
    Write { to: To::Clip, dest: 0, value: [bits, 0, 0, 0], mac: None }
}

#[cfg(test)]
mod tests {
    use super::super::tests::f;
    use super::*;

    const XYZW: u32 = 0xF;

    fn op(code: u32, dest: u32, ft: u32, fs: u32, fd: u32) -> u32 {
        dest << 21 | ft << 16 | fs << 11 | fd << 6 | code
    }

    fn special(code: u32, dest: u32, ft: u32, fs: u32) -> u32 {
        dest << 21 | ft << 16 | fs << 11 | (code >> 2) << 6 | 0x3C | (code & 3)
    }

    fn exec(vu: &mut Vu1, w: u32) {
        if let Some(write) = vu.upper(w) {
            vu.commit(write);
        }
    }

    fn floats(v: [f32; 4]) -> [u32; 4] {
        v.map(f32::to_bits)
    }

    /// The game's transform: MULAx, MADDAy, MADDAz, then MADDw.
    #[test]
    fn a_matrix_times_a_vector_through_acc() {
        let mut vu = Vu1::default();
        vu.vf[1] = floats([1.0, 0.0, 0.0, 0.0]);
        vu.vf[2] = floats([0.0, 2.0, 0.0, 0.0]);
        vu.vf[3] = floats([0.0, 0.0, 3.0, 0.0]);
        vu.vf[4] = floats([10.0, 20.0, 30.0, 1.0]);
        vu.vf[5] = floats([1.0, 1.0, 1.0, 1.0]);
        exec(&mut vu, special(0x18, XYZW, 5, 1));
        exec(&mut vu, special(0x09, XYZW, 5, 2));
        exec(&mut vu, special(0x0A, XYZW, 5, 3));
        exec(&mut vu, op(0x0B, XYZW, 5, 4, 9));
        assert_eq!(vu.vf[9], floats([11.0, 22.0, 33.0, 1.0]));
    }

    #[test]
    fn flags_follow_each_field() {
        let mut vu = Vu1::default();
        vu.vf[2] = [f(1.0), f(1.0), 0x7F80_0000, f(3.0)];
        vu.vf[3] = [f(1.0), f(2.0), 0xFF80_0000, f(1.0)];
        // SUB.xyzw vf1, vf2, vf3: zero, negative, overflow, positive.
        exec(&mut vu, op(0x2C, XYZW, 3, 2, 1));
        assert_eq!(vu.vf[1], [0, f(-1.0), 0x7FFF_FFFF, f(2.0)]);
        assert_eq!(vu.mac, 0x8 | 0x40 | 0x2000);
        assert_eq!(vu.status, 0b1011 | 0b1011 << 6);
        // ADD.x only: the other fields keep their values and lose their flags.
        exec(&mut vu, op(0x28, 0x8, 3, 2, 1));
        assert_eq!(vu.vf[1], [f(2.0), f(-1.0), 0x7FFF_FFFF, f(2.0)]);
        assert_eq!(vu.mac, 0);
        assert_eq!(vu.status, 0b1011 << 6);
    }

    #[test]
    fn q_i_conversions_and_minmax() {
        let mut vu = Vu1 { q: f(0.5), i: f(100.0), ..Vu1::default() };
        vu.vf[1] = floats([2.0, -4.0, 1.5, 300.0]);
        // MULq, ADDi, MINIi, then FTOI4, ITOF0 and ABS.
        exec(&mut vu, op(0x1C, XYZW, 0, 1, 2));
        assert_eq!(vu.vf[2], floats([1.0, -2.0, 0.75, 150.0]));
        exec(&mut vu, op(0x22, XYZW, 0, 1, 3));
        assert_eq!(vu.vf[3], floats([102.0, 96.0, 101.5, 400.0]));
        exec(&mut vu, op(0x1F, XYZW, 0, 1, 4));
        assert_eq!(vu.vf[4], floats([2.0, -4.0, 1.5, 100.0]));
        exec(&mut vu, special(0x15, XYZW, 5, 1));
        assert_eq!(vu.vf[5], [32, -64i32 as u32, 24, 4800]);
        exec(&mut vu, special(0x10, XYZW, 6, 5));
        assert_eq!(vu.vf[6], floats([32.0, -64.0, 24.0, 4800.0]));
        exec(&mut vu, special(0x1D, XYZW, 7, 1));
        assert_eq!(vu.vf[7], floats([2.0, 4.0, 1.5, 300.0]));
    }

    #[test]
    fn opmula_and_opmsub_make_a_cross_product() {
        let mut vu = Vu1::default();
        vu.vf[1] = floats([1.0, 2.0, 3.0, 0.0]);
        vu.vf[2] = floats([4.0, 5.0, 6.0, 0.0]);
        exec(&mut vu, special(0x2E, 0xE, 2, 1));
        exec(&mut vu, op(0x2E, 0xE, 1, 2, 3));
        assert_eq!(vu.vf[3], floats([-3.0, 6.0, -3.0, 0.0]));
    }

    #[test]
    fn clip_shifts_six_bits_in() {
        let mut vu = Vu1::default();
        vu.vf[1] = floats([5.0, -5.0, 1.0, 0.0]);
        vu.vf[2] = floats([0.0, 0.0, 0.0, -2.0]);
        // CLIP.xyz vf1, vf2: +x and -y beyond |w| = 2.
        exec(&mut vu, special(0x1F, 0xE, 2, 1));
        assert_eq!(vu.clip, 0b00_1001);
        exec(&mut vu, special(0x1F, 0xE, 2, 1));
        assert_eq!(vu.clip, 0b001001_001001);
        assert_eq!(vu.mac, 0, "CLIP leaves MAC alone");
    }

    #[test]
    fn vf0_stays_0_0_0_1() {
        let mut vu = Vu1::default();
        vu.vf[1] = floats([1.0; 4]);
        exec(&mut vu, op(0x28, XYZW, 1, 1, 0));
        assert_eq!(vu.vf[0], floats([0.0, 0.0, 0.0, 1.0]));
    }
}
