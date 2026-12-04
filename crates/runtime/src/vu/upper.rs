//! Upper instructions: the FMAC operations on VF registers and ACC.

use super::{Vu1, dest, float, reg, results, set};

#[derive(Debug, Clone, Copy)]
pub(super) enum Op {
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
/// ITOF and FTOI 0, 4, 12 and 15.
const SCALES: [f32; 4] = [1.0, 16.0, 4096.0, 32768.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum To {
    Vf(u8),
    Acc,
    Clip,
}

/// The second operand.
#[derive(Debug, Clone, Copy)]
pub(super) enum B {
    /// One field of ft, in every field.
    Field(u8, u8),
    Q,
    I,
    Vf(u8),
    /// OPMULA and OPMSUB multiply fs.yzx by ft.zxy: half a cross product each.
    Cross(u8),
}

/// An upper instruction, decoded when VIF1 loads it.
#[derive(Debug, Clone, Copy)]
pub(super) enum Upper {
    Fmac { op: Op, to: To, dest: u32, fs: u8, b: B },
    ToFloat { ft: u8, fs: u8, dest: u32, scale: f32 },
    ToInt { ft: u8, fs: u8, dest: u32, scale: f32 },
    Abs { ft: u8, fs: u8, dest: u32 },
    Clip { fs: u8, ft: u8 },
    Nop,
    Invalid(u32),
}

/// An upper instruction's result, written after the lower instruction runs.
#[derive(Debug)]
pub(super) struct Write {
    to: To,
    dest: u32,
    value: [u32; 4],
    mac: Option<u32>,
}

pub(super) const fn decode(w: u32) -> Upper {
    let (ft, fs, fd) = (reg(w, 16) as u8, reg(w, 11) as u8, reg(w, 6) as u8);
    let bc = B::Field(ft, (w & 3) as u8);
    let (op, b) = match w & 0x3F {
        o @ 0x00..=0x1B => (BROADCAST[o as usize >> 2], bc),
        0x1C => (Mul, B::Q),
        0x1D => (Max, B::I),
        0x1E => (Mul, B::I),
        0x1F => (Mini, B::I),
        o @ 0x20..=0x27 => (Q_AND_I[o as usize - 0x20], if o & 2 == 0 { B::Q } else { B::I }),
        0x28 => (Add, B::Vf(ft)),
        0x29 => (Madd, B::Vf(ft)),
        0x2A => (Mul, B::Vf(ft)),
        0x2B => (Max, B::Vf(ft)),
        0x2C => (Sub, B::Vf(ft)),
        0x2D => (Msub, B::Vf(ft)),
        0x2E => (Msub, B::Cross(ft)),
        0x2F => (Mini, B::Vf(ft)),
        0x3C..=0x3F => return special(w, ft, fs, bc),
        _ => return Upper::Invalid(w),
    };
    Upper::Fmac { op, to: To::Vf(fd), dest: dest(w), fs, b }
}

/// Opcodes 0x3C to 0x3F, with 7 more opcode bits in the fd field: the ACC
/// forms, conversions, ABS, CLIP and NOP.
const fn special(w: u32, ft: u8, fs: u8, bc: B) -> Upper {
    let (d, code) = (dest(w), ((w >> 4) & 0x7C) | (w & 3));
    let (op, b) = match code {
        0x00..=0x0F | 0x18..=0x1B => (BROADCAST[code as usize >> 2], bc),
        0x10..=0x13 => return Upper::ToFloat { ft, fs, dest: d, scale: SCALES[(code & 3) as usize] },
        0x14..=0x17 => return Upper::ToInt { ft, fs, dest: d, scale: SCALES[(code & 3) as usize] },
        0x1C => (Mul, B::Q),
        0x1D => return Upper::Abs { ft, fs, dest: d },
        0x1E => (Mul, B::I),
        0x1F => return Upper::Clip { fs, ft },
        0x20..=0x27 => (Q_AND_I[code as usize - 0x20], if code & 2 == 0 { B::Q } else { B::I }),
        0x28 => (Add, B::Vf(ft)),
        0x29 => (Madd, B::Vf(ft)),
        0x2A => (Mul, B::Vf(ft)),
        0x2C => (Sub, B::Vf(ft)),
        0x2D => (Msub, B::Vf(ft)),
        0x2E => (Mul, B::Cross(ft)),
        0x2F => return Upper::Nop,
        _ => return Upper::Invalid(w),
    };
    Upper::Fmac { op, to: To::Acc, dest: d, fs, b }
}

impl Vu1 {
    #[inline(always)]
    pub(super) fn upper(&mut self, u: Upper) -> Option<Write> {
        let vf = |r: u8| self.vf(r);
        Some(match u {
            Upper::Fmac { op, to, dest, fs, b } => {
                let mut a = vf(fs);
                let b = match b {
                    B::Field(ft, k) => [self.element(ft, k); 4],
                    B::Q => [self.q; 4],
                    B::I => [self.i; 4],
                    B::Vf(ft) => vf(ft),
                    B::Cross(ft) => {
                        a = [a[1], a[2], a[0], a[3]];
                        let t = vf(ft);
                        [t[2], t[0], t[1], t[3]]
                    }
                };
                self.fmac(op, to, dest, a, b)
            }
            Upper::ToFloat { ft, fs, dest, scale } => {
                let value = vf(fs).map(|x| (x as i32 as f32 / scale).to_bits());
                Write { to: To::Vf(ft), dest, value, mac: None }
            }
            Upper::ToInt { ft, fs, dest, scale } => {
                let value = vf(fs).map(|x| (float(x) * scale) as i32 as u32);
                Write { to: To::Vf(ft), dest, value, mac: None }
            }
            Upper::Abs { ft, fs, dest } => {
                Write { to: To::Vf(ft), dest, value: vf(fs).map(|x| x & 0x7FFF_FFFF), mac: None }
            }
            Upper::Clip { fs, ft } => clip(vf(fs), vf(ft)),
            Upper::Nop => return None,
            Upper::Invalid(w) => {
                let key = if w & 0x3C == 0x3C { 0x400 | ((w >> 4) & 0x7C) | (w & 3) } else { 0x200 | (w & 0x3F) };
                self.invalid(key, "upper", w);
                return None;
            }
        })
    }

    /// All four fields are worked out; `dest` picks the ones written and flagged.
    #[inline(always)]
    fn fmac(&self, op: Op, to: To, dest: u32, a: [u32; 4], b: [u32; 4]) -> Write {
        let (x, y) = (a.map(float), b.map(float));
        let acc = self.acc;
        let r = match op {
            Add => lanes(acc, x, y, |_, x, y| x + y),
            Sub => lanes(acc, x, y, |_, x, y| x - y),
            Mul => lanes(acc, x, y, |_, x, y| x * y),
            Madd => lanes(acc, x, y, |acc, x, y| acc + x * y),
            Msub => lanes(acc, x, y, |acc, x, y| acc - x * y),
            Max => {
                let value = std::array::from_fn(|k| if x[k] >= y[k] { a[k] } else { b[k] });
                return Write { to, dest, value, mac: None };
            }
            Mini => {
                let value = std::array::from_fn(|k| if x[k] < y[k] { a[k] } else { b[k] });
                return Write { to, dest, value, mac: None };
            }
        };
        let (value, mac) = results(r);
        // dest's bits sit where the zero flags do.
        Write { to, dest, value, mac: Some(mac & (dest * 0x1111)) }
    }

    #[inline(always)]
    pub(super) fn commit(&mut self, w: Write) {
        match w.to {
            To::Vf(r) => self.set_vf(r, w.dest, w.value),
            To::Acc => set(&mut self.acc, w.dest, w.value),
            To::Clip => self.clip = (self.clip << 6 | w.value[0]) & 0xFF_FFFF,
        }
        if let Some(mac) = w.mac {
            self.mac = mac;
            // Zero, sign, underflow and overflow in any field, and their sticky copies.
            let any = |b: u32| u32::from(mac & (0xF << (4 * b)) != 0) << b;
            let zsuo = any(0) | any(1) | any(2) | any(3);
            self.status = (self.status & !0xF) | zsuo | zsuo << 6;
        }
    }
}

#[inline(always)]
fn lanes(acc: [u32; 4], x: [f32; 4], y: [f32; 4], f: impl Fn(f32, f32, f32) -> f32) -> [f32; 4] {
    let acc = acc.map(float);
    std::array::from_fn(|k| f(acc[k], x[k], y[k]))
}

/// Six new bits for the clip flag: x, y and z beyond +|w| or -|w|.
#[inline(always)]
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
        if let Some(write) = vu.upper(decode(w)) {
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
