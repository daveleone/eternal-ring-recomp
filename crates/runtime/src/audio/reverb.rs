//! PS2 SPU2 hardware reverb unit.
//!
//! Each SPU2 core has a 24 kHz Schroeder reverb processor operating directly in
//! SPU2 RAM between `ESA` and `EEA`, bracketed by a 39-tap symmetric FIR
//! downsampler/upsampler to convert between 48 kHz and 24 kHz.

/// Power-of-two ring buffer holding the 39-tap symmetric PSX/SPU2 FIR history.
const FIR_BUF: usize = 64;
const FIR_MASK: usize = FIR_BUF - 1;

/// Per-core SPU2 reverb registers and state.
#[derive(Debug, Clone)]
pub struct Reverb {
    /// Work area start address (20-bit halfword address, `0x2E0`/`0x2E2`).
    pub esa: u32,
    /// Work area end address high register (`0x33C`); low 16 bits are fixed to `0xFFFF`.
    pub eea: u16,
    /// 22 reverb buffer offsets (`0x2E4..=0x33A`), each a 20-bit halfword offset.
    pub offsets: [u32; 22],
    /// 10 signed reverb coefficients (`0x774..=0x786` core 0, `0x79C..=0x7AE` core 1).
    pub coefs: [i16; 10],
    /// Current write/read position relative to `esa`, in halfwords.
    pos: u32,
    /// Toggles every 48 kHz sample so reverb runs at 24 kHz.
    odd_tick: bool,
    in_buf: [[i16; FIR_BUF]; 2],
    out_buf: [[i16; FIR_BUF]; 2],
    fir_idx: usize,
}

impl Default for Reverb {
    fn default() -> Self {
        Reverb {
            esa: 0,
            eea: 0x000F,
            offsets: [0; 22],
            coefs: [0; 10],
            pos: 0,
            odd_tick: false,
            in_buf: [[0; FIR_BUF]; 2],
            out_buf: [[0; FIR_BUF]; 2],
            fir_idx: 0,
        }
    }
}

/// Indices into [`Reverb::offsets`] (`0x2E4 + 4 * i`).
mod off {
    pub const FB_SRC_A: usize = 0;
    pub const FB_SRC_B: usize = 1;
    pub const IIR_DEST_A0: usize = 2;
    pub const IIR_DEST_A1: usize = 3;
    pub const ACC_SRC_A0: usize = 4;
    pub const ACC_SRC_A1: usize = 5;
    pub const ACC_SRC_B0: usize = 6;
    pub const ACC_SRC_B1: usize = 7;
    pub const IIR_SRC_A0: usize = 8;
    pub const IIR_SRC_A1: usize = 9;
    pub const IIR_DEST_B0: usize = 10;
    pub const IIR_DEST_B1: usize = 11;
    pub const ACC_SRC_C0: usize = 12;
    pub const ACC_SRC_C1: usize = 13;
    pub const ACC_SRC_D0: usize = 14;
    pub const ACC_SRC_D1: usize = 15;
    pub const IIR_SRC_B0: usize = 16;
    pub const IIR_SRC_B1: usize = 17;
    pub const MIX_DEST_A0: usize = 18;
    pub const MIX_DEST_A1: usize = 19;
    pub const MIX_DEST_B0: usize = 20;
    pub const MIX_DEST_B1: usize = 21;
}

/// Indices into [`Reverb::coefs`] (`0x774 + 2 * i` for core 0, `0x79C + 2 * i` for core 1).
mod coef {
    pub const IIR_ALPHA: usize = 0;
    pub const ACC_A: usize = 1;
    pub const ACC_B: usize = 2;
    pub const ACC_C: usize = 3;
    pub const ACC_D: usize = 4;
    pub const IIR_COEF: usize = 5;
    pub const FB_ALPHA: usize = 6;
    pub const FB_X: usize = 7;
    pub const IN_L: usize = 8;
    pub const IN_R: usize = 9;
}

impl Reverb {
    /// Reads a core-local reverb address register (`0x2E0..=0x33E`).
    pub fn read_addr_reg(&self, reg: u32) -> u16 {
        match reg {
            0x2E0 => ((self.esa >> 16) & 0xF) as u16,
            0x2E2 => (self.esa & 0xFFFF) as u16,
            0x2E4..=0x33A => {
                let idx = ((reg - 0x2E4) / 4) as usize;
                let v = self.offsets[idx];
                if reg & 2 == 0 { ((v >> 16) & 0xF) as u16 } else { (v & 0xFFFF) as u16 }
            }
            0x33C => self.eea,
            _ => 0,
        }
    }

    /// Writes a core-local reverb address register (`0x2E0..=0x33E`).
    pub fn write_addr_reg(&mut self, reg: u32, value: u16) {
        match reg {
            0x2E0 => {
                self.esa = (self.esa & 0xFFFF) | ((u32::from(value) & 0xF) << 16);
                self.pos = 0;
            }
            0x2E2 => {
                self.esa = (self.esa & 0xF_0000) | u32::from(value);
                self.pos = 0;
            }
            0x2E4..=0x33A => {
                let idx = ((reg - 0x2E4) / 4) as usize;
                let v = &mut self.offsets[idx];
                if reg & 2 == 0 {
                    *v = (*v & 0xFFFF) | ((u32::from(value) & 0xF) << 16);
                } else {
                    *v = (*v & 0xF_0000) | u32::from(value);
                }
            }
            0x33C => self.eea = value & 0xF,
            _ => {}
        }
    }

    /// Reads one of the 10 reverb coefficient registers (index `0..10`).
    pub fn read_coef(&self, index: usize) -> u16 {
        self.coefs.get(index).copied().unwrap_or(0) as u16
    }

    /// Writes one of the 10 reverb coefficient registers (index `0..10`).
    pub fn write_coef(&mut self, index: usize, value: u16) {
        if let Some(slot) = self.coefs.get_mut(index) {
            *slot = value as i16;
        }
    }

    /// Steps the reverb unit by one 48 kHz stereo sample.
    ///
    /// When `write_enable` (`ATTR` bit 7) is false, SPU2 RAM is read without
    /// writing so an existing reverb tail can decay cleanly.
    pub fn step(&mut self, ram: &mut [u16], input: [i32; 2], write_enable: bool) -> [i32; 2] {
        self.in_buf[0][self.fir_idx] = clamp_i16(input[0]);
        self.in_buf[1][self.fir_idx] = clamp_i16(input[1]);

        let out_24k = if !self.odd_tick {
            let down_l = fir(&self.in_buf[0], self.fir_idx) >> 15;
            let down_r = fir(&self.in_buf[1], self.fir_idx) >> 15;
            self.step_24k(ram, [down_l, down_r], write_enable)
        } else {
            [0, 0]
        };

        self.out_buf[0][self.fir_idx] = out_24k[0];
        self.out_buf[1][self.fir_idx] = out_24k[1];

        // On odd ticks only the center tap sees a nonzero sample.
        let up = |buf: &[i16; FIR_BUF]| {
            if self.odd_tick {
                buf[self.fir_idx.wrapping_sub(19) & FIR_MASK]
            } else {
                clamp_i16(side_taps(buf, self.fir_idx) >> 14)
            }
        };
        let [up_l, up_r] = self.out_buf.each_ref().map(up);
        self.fir_idx = (self.fir_idx + 1) & FIR_MASK;
        self.odd_tick = !self.odd_tick;
        [i32::from(up_l), i32::from(up_r)]
    }

    fn step_24k(&mut self, ram: &mut [u16], input: [i32; 2], write_enable: bool) -> [i16; 2] {
        let start = self.esa & 0xF_FFFF;
        let end = ((u32::from(self.eea) & 0xF) << 16) | 0xFFFF;
        if end <= start || (end as usize) >= ram.len() {
            return [0, 0];
        }
        let size = end - start + 1;
        // Reciprocal reduction needs at most one correction for a u32 dividend.
        let reciprocal = (1u64 << 32) / u64::from(size);
        let reduce = |v: u32| v.wrapping_sub(size & 0u32.wrapping_sub(u32::from(v >= size)));
        let wrap = |v: u32| reduce(v - ((u64::from(v) * reciprocal) >> 32) as u32 * size);
        let pos = wrap(self.pos);

        let addr = |offset: u32| -> usize { (start + reduce(pos + wrap(offset))) as usize };
        let sub_off = |a: u32, b: u32| -> u32 {
            let (a, b) = (wrap(a), wrap(b));
            reduce(a + size - b)
        };
        let read = |ram: &[u16], offset: u32| -> i32 { i32::from(ram[addr(offset)] as i16) };
        let write = |ram: &mut [u16], offset: u32, val: i32| {
            if write_enable {
                ram[addr(offset)] = clamp_i16(val) as u16;
            }
        };

        let iir_alpha = i32::from(self.coefs[coef::IIR_ALPHA]);
        let acc_a = i32::from(self.coefs[coef::ACC_A]);
        let acc_b = i32::from(self.coefs[coef::ACC_B]);
        let acc_c = i32::from(self.coefs[coef::ACC_C]);
        let acc_d = i32::from(self.coefs[coef::ACC_D]);
        let iir_coef = i32::from(self.coefs[coef::IIR_COEF]);
        let fb_alpha = i32::from(self.coefs[coef::FB_ALPHA]);
        let fb_x = i32::from(self.coefs[coef::FB_X]);

        let lin = mul(input[0], i32::from(self.coefs[coef::IN_L]));
        let rin = mul(input[1], i32::from(self.coefs[coef::IN_R]));

        let a0_prev = read(ram, sub_off(self.offsets[off::IIR_DEST_A0], 1));
        let l_same = mul(lin + mul(read(ram, self.offsets[off::IIR_SRC_A0]), iir_coef) - a0_prev, iir_alpha) + a0_prev;
        write(ram, self.offsets[off::IIR_DEST_A0], l_same);

        let a1_prev = read(ram, sub_off(self.offsets[off::IIR_DEST_A1], 1));
        let r_same = mul(rin + mul(read(ram, self.offsets[off::IIR_SRC_A1]), iir_coef) - a1_prev, iir_alpha) + a1_prev;
        write(ram, self.offsets[off::IIR_DEST_A1], r_same);

        let b0_prev = read(ram, sub_off(self.offsets[off::IIR_DEST_B0], 1));
        let l_diff = mul(lin + mul(read(ram, self.offsets[off::IIR_SRC_B0]), iir_coef) - b0_prev, iir_alpha) + b0_prev;
        write(ram, self.offsets[off::IIR_DEST_B0], l_diff);

        let b1_prev = read(ram, sub_off(self.offsets[off::IIR_DEST_B1], 1));
        let r_diff = mul(rin + mul(read(ram, self.offsets[off::IIR_SRC_B1]), iir_coef) - b1_prev, iir_alpha) + b1_prev;
        write(ram, self.offsets[off::IIR_DEST_B1], r_diff);

        let mut out_l = clamp_i32(
            mul(acc_a, read(ram, self.offsets[off::ACC_SRC_A0]))
                + mul(acc_b, read(ram, self.offsets[off::ACC_SRC_B0]))
                + mul(acc_c, read(ram, self.offsets[off::ACC_SRC_C0]))
                + mul(acc_d, read(ram, self.offsets[off::ACC_SRC_D0])),
        );
        let mut out_r = clamp_i32(
            mul(acc_a, read(ram, self.offsets[off::ACC_SRC_A1]))
                + mul(acc_b, read(ram, self.offsets[off::ACC_SRC_B1]))
                + mul(acc_c, read(ram, self.offsets[off::ACC_SRC_C1]))
                + mul(acc_d, read(ram, self.offsets[off::ACC_SRC_D1])),
        );

        let apf1_l = read(ram, sub_off(self.offsets[off::MIX_DEST_A0], self.offsets[off::FB_SRC_A]));
        out_l = clamp_i32(out_l - mul(fb_alpha, apf1_l));
        write(ram, self.offsets[off::MIX_DEST_A0], out_l);
        out_l = clamp_i32(mul(out_l, fb_alpha) + apf1_l);

        let apf1_r = read(ram, sub_off(self.offsets[off::MIX_DEST_A1], self.offsets[off::FB_SRC_A]));
        out_r = clamp_i32(out_r - mul(fb_alpha, apf1_r));
        write(ram, self.offsets[off::MIX_DEST_A1], out_r);
        out_r = clamp_i32(mul(out_r, fb_alpha) + apf1_r);

        let apf2_l = read(ram, sub_off(self.offsets[off::MIX_DEST_B0], self.offsets[off::FB_SRC_B]));
        out_l = clamp_i32(out_l - mul(fb_x, apf2_l));
        write(ram, self.offsets[off::MIX_DEST_B0], out_l);
        out_l = clamp_i32(mul(out_l, fb_x) + apf2_l);

        let apf2_r = read(ram, sub_off(self.offsets[off::MIX_DEST_B1], self.offsets[off::FB_SRC_B]));
        out_r = clamp_i32(out_r - mul(fb_x, apf2_r));
        write(ram, self.offsets[off::MIX_DEST_B1], out_r);
        out_r = clamp_i32(mul(out_r, fb_x) + apf2_r);

        self.pos = reduce(pos + 1);
        [clamp_i16(out_l), clamp_i16(out_r)]
    }
}

/// Symmetric 39-tap PSX/SPU2 FIR filter (only the 11 non-zero half-taps; sum = 32768).
#[inline(always)]
fn fir(buf: &[i16; FIR_BUF], newest: usize) -> i32 {
    i32::from(buf[newest.wrapping_sub(19) & FIR_MASK]) * 16384 + side_taps(buf, newest)
}
fn side_taps(buf: &[i16; FIR_BUF], newest: usize) -> i32 {
    let pair = |dist: usize, coeff: i32| -> i32 {
        let a = buf[newest.wrapping_sub(19 - dist) & FIR_MASK];
        let b = buf[newest.wrapping_sub(19 + dist) & FIR_MASK];
        (i32::from(a) + i32::from(b)) * coeff
    };
    pair(1, 10246)
        + pair(3, -2960)
        + pair(5, 1332)
        + pair(7, -616)
        + pair(9, 266)
        + pair(11, -103)
        + pair(13, 35)
        + pair(15, -10)
        + pair(17, 2)
        + pair(19, -1)
}

fn mul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 15) as i32
}

fn clamp_i32(v: i32) -> i32 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX))
}

fn clamp_i16(v: i32) -> i16 {
    clamp_i32(v) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_and_coef_registers_round_trip() {
        let mut r = Reverb::default();
        r.write_addr_reg(0x2E0, 0x000E);
        r.write_addr_reg(0x2E2, 0x1234);
        assert_eq!(r.esa, 0xE_1234);
        assert_eq!((r.read_addr_reg(0x2E0), r.read_addr_reg(0x2E2)), (0x000E, 0x1234));

        r.write_addr_reg(0x2EC, 0x0001);
        r.write_addr_reg(0x2EE, 0x0400);
        assert_eq!(r.offsets[off::IIR_DEST_A0], 0x1_0400);
        assert_eq!((r.read_addr_reg(0x2EC), r.read_addr_reg(0x2EE)), (0x0001, 0x0400));

        r.write_addr_reg(0x33C, 0x000F);
        assert_eq!(r.read_addr_reg(0x33C), 0x000F);

        r.write_coef(coef::IIR_ALPHA, 0x5000);
        assert_eq!(r.read_coef(coef::IIR_ALPHA), 0x5000);
    }

    #[test]
    fn reverb_produces_delayed_tail_and_respects_write_enable() {
        let mut ram = vec![0u16; 1 << 20];
        let mut r = Reverb::default();
        r.write_addr_reg(0x2E0, 0x000E);
        r.write_addr_reg(0x2E2, 0x0000);
        r.write_addr_reg(0x33C, 0x000F);

        // Simple delay line: write input at offset 64, read comb A at offset 16.
        r.offsets[off::IIR_DEST_A0] = 64;
        r.offsets[off::IIR_DEST_A1] = 64;
        r.offsets[off::ACC_SRC_A0] = 16;
        r.offsets[off::ACC_SRC_A1] = 16;
        r.offsets[off::MIX_DEST_A0] = 128;
        r.offsets[off::MIX_DEST_A1] = 128;
        r.offsets[off::MIX_DEST_B0] = 160;
        r.offsets[off::MIX_DEST_B1] = 160;
        r.coefs[coef::IN_L] = 0x7FFF;
        r.coefs[coef::IN_R] = 0x7FFF;
        r.coefs[coef::IIR_ALPHA] = 0x7FFF;
        r.coefs[coef::ACC_A] = 0x7FFF;

        let mut peak = 0i32;
        for i in 0..300 {
            let input = if i < 20 { [16000, -16000] } else { [0, 0] };
            let out = r.step(&mut ram, input, true);
            peak = peak.max(out[0].abs()).max(out[1].abs());
        }
        assert!(peak > 1000, "expected audible delayed reverb output, got peak {peak}");

        // With write_enable = false, RAM stays untouched.
        let snapshot = ram[0xE_0000..0xE_0200].to_vec();
        for _ in 0..10 {
            r.step(&mut ram, [20000, 20000], false);
        }
        assert_eq!(&ram[0xE_0000..0xE_0200], &snapshot[..]);
    }
}
