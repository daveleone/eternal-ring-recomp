//! VIF1 codes. The VUs do not run yet: DIRECT data goes on to the GIF and the
//! rest is skipped at its size.

use crate::gif::{Gif, Path};
use crate::gs::Gs;
use std::collections::BTreeSet;

/// VIF0's registers; VIF1's are at `+ 0x400`.
const REGISTERS: u32 = 0x1000_3800;
const REGISTERS_END: u32 = 0x1000_4000;
const STAT: u32 = 0x00;
pub const VIF1_STAT: u32 = 0x1000_3C00;
pub const VIF1_FIFO: u32 = 0x1000_5000;
/// VIF1_STAT: the FIFO runs from the GS to the EE.
const FDR: u32 = 1 << 23;

#[derive(Debug)]
pub struct Vif {
    regs: [u32; 128],
    vif1: Stream,
}

impl Default for Vif {
    fn default() -> Self {
        Vif { regs: [0; 128], vif1: Stream::default() }
    }
}

#[derive(Debug, Default)]
struct Stream {
    skip: u32,
    direct: u32,
    partial: Vec<u32>,
    /// CL and WL, from STCYCL: how UNPACK spreads its data.
    cycle: u32,
    logged: BTreeSet<u32>,
}

impl Vif {
    pub fn owns(addr: u32) -> bool {
        (REGISTERS..REGISTERS_END).contains(&addr) && addr.is_multiple_of(16)
    }

    pub fn read(&self, addr: u32) -> u32 {
        let offset = addr - REGISTERS;
        if offset & 0x3F0 == STAT { 0 } else { self.regs[(offset / 16) as usize] }
    }

    /// While FDR is set, FQC counts the quadwords of a download waiting in
    /// the FIFO, which holds 16.
    pub fn vif1_stat(&self, waiting: usize) -> u32 {
        let fdr = self.regs[((VIF1_STAT - REGISTERS) / 16) as usize] & FDR;
        if fdr == 0 { 0 } else { fdr | (waiting.min(16) as u32) << 24 }
    }

    pub fn write_register(&mut self, addr: u32, value: u32) {
        self.regs[((addr - REGISTERS) / 16) as usize] = value;
    }

    pub fn vif1(&mut self, gif: &mut Gif, gs: &mut Gs, words: &[u32]) {
        let s = &mut self.vif1;
        for &w in words {
            if s.skip > 0 {
                s.skip -= 1;
            } else if s.direct > 0 {
                s.partial.push(w);
                if let [a, b, c, d] = s.partial[..] {
                    let q = u128::from(a) | u128::from(b) << 32 | u128::from(c) << 64 | u128::from(d) << 96;
                    gif.write(Path::Two, gs, &[q]);
                    s.partial.clear();
                    s.direct -= 1;
                }
            } else {
                s.code(w);
            }
        }
    }
}

impl Stream {
    fn code(&mut self, code: u32) {
        let cmd = (code >> 24) & 0x7F;
        let imm = code & 0xFFFF;
        let num = (code >> 16) & 0xFF;
        if code & (1 << 31) != 0 {
            self.log_once(0x80, "a code asks for an interrupt: not raised");
        }
        match cmd {
            // NOP, OFFSET, BASE, ITOP, STMOD, MSKPATH3, MARK, FLUSHE, FLUSH, FLUSHA
            0x00 | 0x02..=0x07 | 0x10 | 0x11 | 0x13 => {}
            0x01 => self.cycle = imm,
            0x14 | 0x15 | 0x17 => self.log_once(cmd, "VU1 programs are not run"),
            0x20 => self.skip = 1,
            0x30 | 0x31 => self.skip = 4,
            0x4A => {
                self.log_once(cmd, "MPG: VU1 code is not loaded");
                self.skip = if num == 0 { 512 } else { num * 2 };
            }
            0x50 | 0x51 => self.direct = if imm == 0 { 0x1_0000 } else { imm },
            0x60..=0x7F => {
                self.log_once(0x60, "UNPACK: VU1 data is not stored");
                self.skip = unpack_words(cmd, num, self.cycle);
            }
            _ => self.log_once(cmd, "unknown code: the stream may be out of step from here"),
        }
    }

    fn log_once(&mut self, key: u32, message: &str) {
        if self.logged.insert(key) {
            eprintln!("[vif] VIF1 code 0x{key:02X}: {message}");
        }
    }
}

/// Fewer vectors are read than written when WL > CL.
fn unpack_words(cmd: u32, num: u32, cycle: u32) -> u32 {
    let (vn, vl) = ((cmd >> 2) & 3, cmd & 3);
    let num = if num == 0 { 256 } else { num };
    let (cl, wl) = (cycle & 0xFF, (cycle >> 8) & 0xFF);
    let vectors = if wl <= cl || wl == 0 { num } else { num / wl * cl + (num % wl).min(cl) };
    // V4-5 packs a vector in 16 bits.
    let bits = if vn == 3 && vl == 3 { 16 } else { (32 >> vl) * (vn + 1) };
    (vectors * bits).div_ceil(32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::reg;

    #[test]
    fn unpack_sizes() {
        // V4-32, 4 vectors.
        assert_eq!(unpack_words(0x6C, 4, 0x0404), 16);
        // V3-8, 3 vectors: 9 bytes, rounded up to words.
        assert_eq!(unpack_words(0x6A, 3, 0x0404), 3);
        // V4-5, 256 vectors.
        assert_eq!(unpack_words(0x6F, 0, 0x0101), 128);
        // S-32 filling: WL 4, CL 1, 8 written, 2 read.
        assert_eq!(unpack_words(0x60, 8, 0x0401), 2);
    }

    /// What libgraph's `sceGsResetPath` writes to the FIFO, then a DIRECT packet.
    #[test]
    fn direct_reaches_the_gif_after_skipped_codes() {
        let (mut vif, mut gif, mut gs) = (Vif::default(), Gif::default(), Gs::default());
        let reset = [0x0600_0000, 0x0300_0000, 0x0200_0000, 0x0400_0000, 0x0100_0404, 0x2000_0000, 0, 0x0500_0000];
        vif.vif1(&mut gif, &mut gs, &reset);
        // DIRECT 2: a GIFtag with one A+D, then FOG = 5.
        let tag = [1 | 1 << 15, 1 << 28, 0xE, 0];
        let data = [5, 0, u32::from(reg::FOG), 0];
        vif.vif1(&mut gif, &mut gs, &[0, 0, 0, 0x5000_0002]);
        vif.vif1(&mut gif, &mut gs, &tag);
        vif.vif1(&mut gif, &mut gs, &data);
        assert_eq!(gs.reg(reg::FOG), 5);
        assert_eq!(vif.vif1.cycle, 0x0404);
    }

    #[test]
    fn stat_counts_a_download_only_with_fdr() {
        let mut vif = Vif::default();
        vif.write_register(0x1000_3C00, 0xFF);
        vif.write_register(0x1000_3C10, 1);
        assert_eq!(vif.read(0x1000_3C00), 0);
        assert_eq!(vif.vif1_stat(3), 0);
        assert_eq!(vif.read(0x1000_3C10), 1);
        vif.write_register(VIF1_STAT, FDR);
        assert_eq!(vif.vif1_stat(3), FDR | 3 << 24);
        assert_eq!(vif.vif1_stat(40), FDR | 16 << 24);
        assert!(Vif::owns(0x1000_3800) && !Vif::owns(0x1000_4000) && !Vif::owns(0x1000_3C04));
    }
}
