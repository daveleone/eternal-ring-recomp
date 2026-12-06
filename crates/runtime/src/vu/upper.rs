//! Upper instructions: the FMAC operations on VF registers and ACC.

#[cfg(not(target_arch = "x86_64"))]
use super::results;
use super::{StickyFlags, Vu1, dest, float, reg, set};
#[cfg(target_arch = "x86_64")]
use super::{load_vu_f32x4, store_vu_results_sse2, store_vu_results_sse2_deferred};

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
        self.upper_inner(u, None)
    }

    #[inline(always)]
    pub(super) fn upper_deferred(&mut self, u: Upper, sticky: &mut StickyFlags) -> Option<Write> {
        self.upper_inner(u, Some(sticky))
    }

    #[inline(always)]
    fn upper_inner(&mut self, u: Upper, sticky: Option<&mut StickyFlags>) -> Option<Write> {
        let vf = |r: u8| self.vf(r);
        Some(match u {
            Upper::Fmac { op, to, dest, fs, b } => self.fmac(op, to, dest, fs, b, sticky),
            Upper::ToFloat { ft, fs, dest, scale } => {
                let src = vf(fs);
                #[cfg(target_arch = "x86_64")]
                let value = {
                    use std::arch::x86_64::*;
                    // SAFETY: SSE2 is guaranteed on x86_64. `scale` is always an exact power of 2 (1, 16, 4096, 32768).
                    unsafe {
                        let iv = _mm_loadu_si128(src.as_ptr().cast::<__m128i>());
                        let fv = _mm_mul_ps(_mm_cvtepi32_ps(iv), _mm_set1_ps(1.0 / scale));
                        let mut out = [0u32; 4];
                        _mm_storeu_si128(out.as_mut_ptr().cast::<__m128i>(), _mm_castps_si128(fv));
                        out
                    }
                };
                #[cfg(not(target_arch = "x86_64"))]
                let value = src.map(|x| (x as i32 as f32 / scale).to_bits());
                Write { to: To::Vf(ft), dest, value, mac: None }
            }
            Upper::ToInt { ft, fs, dest, scale } => {
                let src = vf(fs);
                #[cfg(target_arch = "x86_64")]
                let value = {
                    use std::arch::x86_64::*;
                    // SAFETY: SSE2 is guaranteed on x86_64. `load_vu_f32x4` never produces NaN, so
                    // `_mm_cvttps_epi32` only differs from Rust's saturating `as i32` when `v >= 2^31`,
                    // where it yields `0x8000_0000` instead of `0x7FFF_FFFF` (`^ 0xFFFF_FFFF`).
                    unsafe {
                        let v = _mm_mul_ps(load_vu_f32x4(src), _mm_set1_ps(scale));
                        let raw = _mm_cvttps_epi32(v);
                        let ovf = _mm_castps_si128(_mm_cmpge_ps(v, _mm_set1_ps(2_147_483_648.0f32)));
                        let sat = _mm_xor_si128(raw, ovf);
                        let mut out = [0u32; 4];
                        _mm_storeu_si128(out.as_mut_ptr().cast::<__m128i>(), sat);
                        out
                    }
                };
                #[cfg(not(target_arch = "x86_64"))]
                let value = src.map(|x| (float(x) * scale) as i32 as u32);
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
    fn fmac(&self, op: Op, to: To, dest: u32, fs: u8, b: B, sticky: Option<&mut StickyFlags>) -> Write {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::*;
            // SAFETY: SSE2 is guaranteed on x86_64.
            unsafe {
                let (a_raw, x) = match b {
                    B::Cross(_) => {
                        let a = self.vf(fs);
                        let rot = [a[1], a[2], a[0], a[3]];
                        (rot, load_vu_f32x4(rot))
                    }
                    _ => {
                        let a = self.vf(fs);
                        (a, load_vu_f32x4(a))
                    }
                };
                let y = match b {
                    B::Field(ft, k) => {
                        let v = load_vu_f32x4(self.vf(ft));
                        match k {
                            0 => _mm_shuffle_ps::<0x00>(v, v),
                            1 => _mm_shuffle_ps::<0x55>(v, v),
                            2 => _mm_shuffle_ps::<0xAA>(v, v),
                            _ => _mm_shuffle_ps::<0xFF>(v, v),
                        }
                    }
                    B::Q => _mm_set1_ps(float(self.q)),
                    B::I => _mm_set1_ps(float(self.i)),
                    B::Vf(ft) => load_vu_f32x4(self.vf(ft)),
                    B::Cross(ft) => {
                        let t = self.vf(ft);
                        load_vu_f32x4([t[2], t[0], t[1], t[3]])
                    }
                };
                let r = match op {
                    Add => _mm_add_ps(x, y),
                    Sub => _mm_sub_ps(x, y),
                    Mul => _mm_mul_ps(x, y),
                    Madd => _mm_add_ps(load_vu_f32x4(self.acc), _mm_mul_ps(x, y)),
                    Msub => _mm_sub_ps(load_vu_f32x4(self.acc), _mm_mul_ps(x, y)),
                    Max | Mini => {
                        let cmp =
                            _mm_castps_si128(if matches!(op, Max) { _mm_cmpge_ps(x, y) } else { _mm_cmplt_ps(x, y) });
                        let av = _mm_loadu_si128(a_raw.as_ptr().cast::<__m128i>());
                        let bv = match b {
                            B::Field(ft, k) => {
                                let tv = _mm_loadu_si128(self.vf(ft).as_ptr().cast::<__m128i>());
                                match k {
                                    0 => _mm_shuffle_epi32::<0x00>(tv),
                                    1 => _mm_shuffle_epi32::<0x55>(tv),
                                    2 => _mm_shuffle_epi32::<0xAA>(tv),
                                    _ => _mm_shuffle_epi32::<0xFF>(tv),
                                }
                            }
                            B::Q => _mm_set1_epi32(self.q as i32),
                            B::I => _mm_set1_epi32(self.i as i32),
                            B::Vf(ft) => _mm_loadu_si128(self.vf(ft).as_ptr().cast::<__m128i>()),
                            B::Cross(ft) => {
                                let t = self.vf(ft);
                                let rot = [t[2], t[0], t[1], t[3]];
                                _mm_loadu_si128(rot.as_ptr().cast::<__m128i>())
                            }
                        };
                        let sel = _mm_or_si128(_mm_and_si128(cmp, av), _mm_andnot_si128(cmp, bv));
                        let mut value = [0u32; 4];
                        _mm_storeu_si128(value.as_mut_ptr().cast::<__m128i>(), sel);
                        return Write { to, dest, value, mac: None };
                    }
                };
                if let Some(sticky) = sticky {
                    let value = store_vu_results_sse2_deferred(r, dest, sticky);
                    Write { to, dest, value, mac: None }
                } else {
                    let (value, mac) = store_vu_results_sse2(r);
                    Write { to, dest, value, mac: Some(mac & (dest * 0x1111)) }
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let mut a = self.vf(fs);
            let b = match b {
                B::Field(ft, k) => [self.element(ft, k); 4],
                B::Q => [self.q; 4],
                B::I => [self.i; 4],
                B::Vf(ft) => self.vf(ft),
                B::Cross(ft) => {
                    a = [a[1], a[2], a[0], a[3]];
                    let t = self.vf(ft);
                    [t[2], t[0], t[1], t[3]]
                }
            };
            let (x, y) = (a.map(float), b.map(float));
            let r = match op {
                Add => std::array::from_fn(|k| x[k] + y[k]),
                Sub => std::array::from_fn(|k| x[k] - y[k]),
                Mul => std::array::from_fn(|k| x[k] * y[k]),
                Madd => {
                    let acc = self.acc.map(float);
                    std::array::from_fn(|k| acc[k] + x[k] * y[k])
                }
                Msub => {
                    let acc = self.acc.map(float);
                    std::array::from_fn(|k| acc[k] - x[k] * y[k])
                }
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
            let masked = mac & (dest * 0x1111);
            if let Some(sticky) = sticky {
                let any = |b: u32| u32::from(masked & (0xF << (4 * b)) != 0) << b;
                sticky.bits |= any(0) | any(1) | any(2) | any(3);
                Write { to, dest, value, mac: None }
            } else {
                // dest's bits sit where the zero flags do.
                Write { to, dest, value, mac: Some(masked) }
            }
        }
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

/// Six new bits for the clip flag: x, y and z beyond +|w| or -|w|.
#[inline(always)]
fn clip(s: [u32; 4], t: [u32; 4]) -> Write {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        let w = float(t[3]).abs();
        let v = load_vu_f32x4(s);
        // SAFETY: SSE2 is guaranteed on x86_64.
        let bits = unsafe {
            let wp = _mm_set1_ps(w);
            let wn = _mm_set1_ps(-w);
            let gt = _mm_movemask_ps(_mm_cmpgt_ps(v, wp)) as u32;
            let lt = _mm_movemask_ps(_mm_cmplt_ps(v, wn)) as u32;
            (gt & 1) | ((lt & 1) << 1) | ((gt & 2) << 1) | ((lt & 2) << 2) | ((gt & 4) << 2) | ((lt & 4) << 3)
        };
        Write { to: To::Clip, dest: 0, value: [bits, 0, 0, 0], mac: None }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let w = float(t[3]).abs();
        let bits = (0..3).fold(0, |bits, k| {
            let v = float(s[k]);
            bits | u32::from(v > w) << (2 * k) | u32::from(v < -w) << (2 * k + 1)
        });
        Write { to: To::Clip, dest: 0, value: [bits, 0, 0, 0], mac: None }
    }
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

    #[test]
    fn to_int_to_float_and_deferred_sticky_match_scalar() {
        let cases: &[u32] = &[
            0x0000_0000,
            0x8000_0000,
            0x0000_0001,
            0x3F80_0000,
            0xBF80_0000,
            0x4EFF_FFFF, // 2147483520.0 (largest f32 < 2^31)
            0x4F00_0000, // 2147483648.0 (exact 2^31 -> saturates to i32::MAX)
            0xCF00_0000, // -2147483648.0 (exact -2^31 -> i32::MIN)
            0xCF80_0000, // -4294967296.0 (< -2^31 -> i32::MIN)
            0x7F7F_FFFF, // +f32::MAX
            0xFF7F_FFFF, // -f32::MAX
            0x7F80_0000, // VU +max
            0xFFFF_FFFF, // VU -max
        ];
        for (si, &scale) in SCALES.iter().enumerate() {
            for chunk in cases.chunks(4) {
                let mut src = [0u32; 4];
                for (i, &c) in chunk.iter().enumerate() {
                    src[i] = c;
                }
                let mut vu = Vu1::default();
                vu.vf[1] = src;
                exec(&mut vu, special(0x14 + si as u32, XYZW, 2, 1));
                let want_int = src.map(|x| (float(x) * scale) as i32 as u32);
                assert_eq!(vu.vf[2], want_int, "FTOI scale={scale} src={src:08X?}");

                exec(&mut vu, special(0x10 + si as u32, XYZW, 3, 2));
                let want_flt = want_int.map(|x| (x as i32 as f32 / scale).to_bits());
                assert_eq!(vu.vf[3], want_flt, "ITOF scale={scale} src={want_int:08X?}");
            }
        }

        // Verify deferred sticky flags + final exact FMAC match sequential execution.
        let mut seq = Vu1::default();
        let mut def = Vu1::default();
        seq.vf[1] = floats([0.0, -2.0, 1e-30, f32::MAX]);
        seq.vf[2] = floats([0.0, 1.0, 1e-15, 2.0]);
        seq.vf[3] = floats([3.0, 4.0, 5.0, 6.0]);
        def.set_state(&seq.state());

        let w1 = op(0x2A, 0xD, 2, 1, 4); // MUL.xyw vf4, vf1, vf2 (zero, sign, overflow)
        let w2 = op(0x2A, 0x2, 2, 1, 5); // MUL.z vf5, vf1, vf2 (underflow)
        let w3 = op(0x28, XYZW, 3, 4, 6); // ADD.xyzw vf6, vf4, vf3 (overwrites mac/low status)

        for w in [w1, w2, w3] {
            exec(&mut seq, w);
        }
        let mut sticky = StickyFlags::new();
        for w in [w1, w2] {
            if let Some(wr) = def.upper_deferred(decode(w), &mut sticky) {
                def.commit(wr);
            }
        }
        exec(&mut def, w3);
        sticky.flush(&mut def);
        assert_eq!(def.vf, seq.vf);
        assert_eq!(def.mac, seq.mac);
        assert_eq!(def.status, seq.status);
    }
}
