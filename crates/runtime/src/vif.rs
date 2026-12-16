//! VIF1 codes: MPG and UNPACK fill VU1's memories, MSCAL runs VU1's programs,
//! and DIRECT data goes on to the GIF.

use crate::gif::{Gif, Path};
use crate::gs::Gs;
use crate::vu::{self, Vu1};
use std::collections::BTreeSet;

/// VIF0's registers; VIF1's are at `+ 0x400`.
const REGISTERS: u32 = 0x1000_3800;
const REGISTERS_END: u32 = 0x1000_4000;
const STAT: u32 = 0x00;
pub const VIF1_STAT: u32 = 0x1000_3C00;
const VIF1_FBRST: u32 = 0x1000_3C10;
const VIF1_MARK: u32 = 0x1000_3C30;
pub const VIF1_FIFO: u32 = 0x1000_5000;
/// VIF1_STAT: TOPS points at the second half of VU1's double buffer.
const DBF: u32 = 1 << 7;
/// VIF1_STAT: the FIFO runs from the GS to the EE.
const FDR: u32 = 1 << 23;
const MSCNT: u32 = 0x17;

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

#[derive(Debug)]
struct Stream {
    next: Next,
    cycle: u32,
    mode: u32,
    mask: u32,
    row: [u32; 4],
    col: [u32; 4],
    base: u32,
    ofst: u32,
    tops: u32,
    top: u32,
    itops: u32,
    itop: u32,
    dbf: bool,
    mark: u32,
    code: u32,
    /// Provenance tag attached to GS vertices produced by VU1 `XGKICK` draws.
    vu1_provenance: u32,
    logged: BTreeSet<u32>,
    /// MPG loads and program starts, already logged.
    programs: BTreeSet<(u32, u32)>,
}

impl Default for Stream {
    fn default() -> Self {
        Stream {
            next: Next::default(),
            cycle: 0,
            mode: 0,
            mask: 0,
            row: [0; 4],
            col: [0; 4],
            base: 0,
            ofst: 0,
            tops: 0,
            top: 0,
            itops: 0,
            itop: 0,
            dbf: false,
            mark: 0,
            code: 0,
            vu1_provenance: crate::interp::PROV_CAMERA,
            logged: BTreeSet::new(),
            programs: BTreeSet::new(),
        }
    }
}

/// What the stream's next word is.
#[derive(Debug, Default)]
enum Next {
    #[default]
    Code,
    Mask,
    Row(usize),
    Col(usize),
    Mpg {
        addr: u32,
        left: u32,
        low: Option<u32>,
    },
    Direct {
        left: u32,
        quad: [u32; 4],
        have: usize,
    },
    Unpack(Unpack),
}

#[derive(Debug)]
struct Unpack {
    addr: u32,
    written: u32,
    num: u32,
    vn: u32,
    vl: u32,
    unsigned: bool,
    masked: bool,
    /// Words of data still to come, the last one padded. The unpack ends
    /// when there are none.
    left: u32,
    /// Where the next vector starts: a byte of `carry`'s first word.
    phase: usize,
    /// Words received that hold a vector not complete yet.
    carry: Vec<u32>,
}

impl Vif {
    pub fn owns(addr: u32) -> bool {
        (REGISTERS..REGISTERS_END).contains(&addr) && addr.is_multiple_of(16)
    }

    pub fn read(&self, addr: u32) -> u32 {
        let offset = addr - REGISTERS;
        if offset & 0x3F0 == STAT {
            return 0;
        }
        let s = &self.vif1;
        match addr.checked_sub(VIF1_STAT) {
            Some(0x30) => s.mark,
            Some(0x40) => s.cycle,
            Some(0x50) => s.mode,
            Some(0x70) => s.mask,
            Some(0x80) => s.code,
            Some(0x90) => s.itops,
            Some(0xA0) => s.base,
            Some(0xB0) => s.ofst,
            Some(0xC0) => s.tops,
            Some(0xD0) => s.itop,
            Some(0xE0) => s.top,
            Some(r @ 0x100..=0x130) => s.row[(r as usize - 0x100) / 16],
            Some(c @ 0x140..=0x170) => s.col[(c as usize - 0x140) / 16],
            _ => self.regs[(offset / 16) as usize],
        }
    }

    /// While FDR is set, FQC counts the quadwords of a download waiting in
    /// the FIFO, which holds 16.
    pub fn vif1_stat(&self, waiting: usize) -> u32 {
        let fdr = self.regs[((VIF1_STAT - REGISTERS) / 16) as usize] & FDR;
        let dbf = if self.vif1.dbf { DBF } else { 0 };
        if fdr == 0 { dbf } else { dbf | fdr | (waiting.min(16) as u32) << 24 }
    }

    pub fn write_register(&mut self, addr: u32, value: u32) {
        match addr {
            VIF1_FBRST if value & 1 != 0 => {
                let logged = std::mem::take(&mut self.vif1.logged);
                let programs = std::mem::take(&mut self.vif1.programs);
                self.vif1 = Stream { logged, programs, ..Stream::default() };
            }
            VIF1_MARK => self.vif1.mark = value & 0xFFFF,
            _ => {}
        }
        self.regs[((addr - REGISTERS) / 16) as usize] = value;
    }

    pub fn set_vu1_provenance(&mut self, provenance: u32) {
        self.vif1.vu1_provenance = provenance;
    }

    pub fn vif1(&mut self, gif: &mut Gif, gs: &mut Gs, vu1: &mut Vu1, mut words: &[u32]) {
        while !words.is_empty() {
            let used = self.vif1.take(words, gif, gs, vu1);
            words = &words[used..];
        }
    }
}

impl Stream {
    /// Reads a code, or as much of the current code's data as `words` holds.
    /// Returns how many words it read: at least one.
    fn take(&mut self, words: &[u32], gif: &mut Gif, gs: &mut Gs, vu1: &mut Vu1) -> usize {
        let w = words[0];
        let (next, used) = match std::mem::take(&mut self.next) {
            Next::Code => (self.code(w, gif, gs, vu1), 1),
            Next::Mask => {
                self.mask = w;
                (Next::Code, 1)
            }
            Next::Row(i) => {
                self.row[i] = w;
                (if i < 3 { Next::Row(i + 1) } else { Next::Code }, 1)
            }
            Next::Col(i) => {
                self.col[i] = w;
                (if i < 3 { Next::Col(i + 1) } else { Next::Code }, 1)
            }
            Next::Mpg { mut addr, mut left, mut low } => {
                let mut used = 0;
                for &w in words {
                    used += 1;
                    match low.take() {
                        None => low = Some(w),
                        Some(l) => {
                            vu1.write_code(addr as usize, u64::from(l) | u64::from(w) << 32);
                            (addr, left) = (addr + 1, left - 1);
                            if left == 0 {
                                break;
                            }
                        }
                    }
                }
                (if left == 0 { Next::Code } else { Next::Mpg { addr, left, low } }, used)
            }
            Next::Direct { mut left, mut quad, mut have } => {
                let used = words.len().min(left as usize * 4 - have);
                let mut batch = [0u128; 64];
                let mut count = 0;
                for &w in &words[..used] {
                    quad[have] = w;
                    have += 1;
                    if have == 4 {
                        let q = quad.iter().rev().fold(0, |q, &w| q << 32 | u128::from(w));
                        batch[count] = q;
                        count += 1;
                        if count == batch.len() {
                            gif.write(Path::Two, gs, &batch);
                            count = 0;
                        }
                        (left, have) = (left - 1, 0);
                    }
                }
                if count != 0 {
                    gif.write(Path::Two, gs, &batch[..count]);
                }
                (if left == 0 { Next::Code } else { Next::Direct { left, quad, have } }, used)
            }
            Next::Unpack(mut u) => {
                let t0 = crate::gs::stats_enabled().then(std::time::Instant::now);
                let used = self.unpack(&mut u, words, vu1);
                if let Some(t0) = t0 {
                    crate::fibers::add_vif_unpack_ns(t0.elapsed().as_nanos() as u64);
                }
                (if u.left > 0 { Next::Unpack(u) } else { Next::Code }, used)
            }
        };
        self.next = next;
        used
    }

    fn code(&mut self, code: u32, gif: &mut Gif, gs: &mut Gs, vu1: &mut Vu1) -> Next {
        let cmd = (code >> 24) & 0x7F;
        let num = (code >> 16) & 0xFF;
        let imm = code & 0xFFFF;
        self.code = code;
        if code & (1 << 31) != 0 {
            self.log_once(0x80, "a code asks for an interrupt: not raised");
        }
        match cmd {
            // NOP, MSKPATH3, FLUSHE, FLUSH, FLUSHA
            0x00 | 0x06 | 0x10 | 0x11 | 0x13 => {}
            0x01 => self.cycle = imm,
            0x02 => {
                self.ofst = imm & 0x3FF;
                self.dbf = false;
                self.tops = self.base;
            }
            0x03 => self.base = imm & 0x3FF,
            0x04 => self.itops = imm & 0x3FF,
            0x05 => self.mode = imm & 3,
            0x07 => self.mark = imm,
            0x14 | 0x15 | MSCNT => self.start(cmd, imm, gif, gs, vu1),
            0x20 => return Next::Mask,
            0x30 => return Next::Row(0),
            0x31 => return Next::Col(0),
            0x4A => {
                let left = if num == 0 { 256 } else { num };
                if self.programs.insert((cmd, imm << 9 | left)) {
                    eprintln!("[vif] MPG: {left} VU1 instructions at 0x{:04X}", imm * 8);
                }
                return Next::Mpg { addr: imm, left, low: None };
            }
            0x50 | 0x51 => return Next::Direct { left: if imm == 0 { 0x1_0000 } else { imm }, quad: [0; 4], have: 0 },
            0x60..=0x7F => {
                let (vn, vl) = ((cmd >> 2) & 3, cmd & 3);
                if vl == 3 && vn != 3 {
                    self.log_once(cmd & 0x6F, "UNPACK in a format that does not exist: read as V4-5");
                }
                let mut u = Unpack {
                    addr: (imm & 0x3FF) + if imm & 0x8000 != 0 { self.tops } else { 0 },
                    written: 0,
                    num: if num == 0 { 256 } else { num },
                    vn,
                    vl,
                    unsigned: imm & 0x4000 != 0,
                    masked: cmd & 0x10 != 0,
                    left: 0,
                    phase: 0,
                    carry: Vec::new(),
                };
                let (cl, wl) = self.cycle();
                u.left = u.data_words(cl, wl);
                self.unpack(&mut u, &[], vu1);
                if u.left > 0 {
                    return Next::Unpack(u);
                }
            }
            _ => self.log_once(cmd, "unknown code: the stream may be out of step from here"),
        }
        Next::Code
    }

    /// CYCLE's CL and WL, where a WL of 0 means 256.
    fn cycle(&self) -> (u32, u32) {
        let wl = (self.cycle >> 8) & 0xFF;
        (self.cycle & 0xFF, if wl == 0 { 256 } else { wl })
    }

    /// Writes the vectors that `words` completes, after what is left from
    /// earlier words. Returns how many of `words` are the unpack's data.
    fn unpack(&mut self, u: &mut Unpack, words: &[u32], vu1: &mut Vu1) -> usize {
        let used = words.len().min(u.left as usize);
        u.left -= used as u32;
        let words = &words[..used];
        let end = if u.carry.is_empty() {
            let end = self.vectors(u, words, vu1);
            if u.left > 0 {
                u.carry.extend_from_slice(&words[end / 4..]);
            }
            end
        } else {
            let mut carry = std::mem::take(&mut u.carry);
            carry.extend_from_slice(words);
            let end = self.vectors(u, &carry, vu1);
            carry.drain(..end / 4);
            u.carry = carry;
            end
        };
        u.phase = end % 4;
        used
    }

    /// Writes the vectors `words` holds from byte `u.phase` on, and returns
    /// the byte after the last one read. CL < WL fills the last WL - CL
    /// vectors of each cycle without reading data: there the elements MASK
    /// leaves to data keep their value.
    fn vectors(&mut self, u: &mut Unpack, words: &[u32], vu1: &mut Vu1) -> usize {
        let (cl, wl) = self.cycle();
        let mut pos = u.written % wl;
        let mut addr = if cl >= wl { u.addr + u.written / wl * cl + pos } else { u.addr + u.written };
        if u.vn == 3 && u.vl == 0 && !u.masked && self.mode == 0 && cl == wl {
            // Whole quadwords as they are: nearly all the data a game sends.
            let quads = &words.as_chunks::<4>().0[..(words.len() / 4).min((u.num - u.written) as usize)];
            // NUM is at most 256, so a transfer can wrap VU memory only once.
            let start = addr as usize % vu::DATA_SIZE;
            let first = quads.len().min(vu::DATA_SIZE - start);
            vu1.data[start..start + first].copy_from_slice(&quads[..first]);
            vu1.data[..quads.len() - first].copy_from_slice(&quads[first..]);
            u.written += quads.len() as u32;
            return quads.len() * 16;
        }
        let size = u.size();
        let mut at = u.phase;
        while u.written < u.num {
            let data = if pos < cl {
                if at + size > words.len() * 4 {
                    break;
                }
                at += size;
                Some(u.vector(words, at - size))
            } else {
                None
            };
            self.write(vu1, addr, pos, data, u.masked);
            u.written += 1;
            (pos, addr) = (pos + 1, addr + 1);
            if pos == wl {
                pos = 0;
                addr += cl.saturating_sub(wl);
            }
        }
        at
    }

    fn write(&mut self, vu1: &mut Vu1, addr: u32, pos: u32, data: Option<[u32; 4]>, masked: bool) {
        let cycle = pos.min(3);
        let q = &mut vu1.data[addr as usize % vu::DATA_SIZE];
        for (i, element) in q.iter_mut().enumerate() {
            let m = if masked { (self.mask >> (cycle * 8 + i as u32 * 2)) & 3 } else { 0 };
            *element = match (m, data) {
                (0, Some(v)) => match self.mode {
                    1 => v[i].wrapping_add(self.row[i]),
                    2 => {
                        self.row[i] = self.row[i].wrapping_add(v[i]);
                        self.row[i]
                    }
                    _ => v[i],
                },
                (0, None) => continue,
                (1, _) => self.row[i],
                (2, _) => self.col[cycle as usize],
                _ => continue,
            };
        }
    }

    /// MSCAL, MSCALF and MSCNT. The program reads its data at TOP; the next
    /// batch is unpacked at TOPS, in the other half of the buffer. It runs to
    /// its end at once, so VIF1 never waits for it.
    fn start(&mut self, cmd: u32, imm: u32, gif: &mut Gif, gs: &mut Gs, vu1: &mut Vu1) {
        self.top = self.tops;
        self.itop = self.itops;
        self.dbf = !self.dbf;
        self.tops = if self.dbf { self.base + self.ofst } else { self.base } & 0x3FF;
        let start = (cmd != MSCNT).then_some(imm & 0x7FF);
        if let Some(addr) = start
            && self.programs.insert((0x14, addr))
        {
            eprintln!("[vif] VU1 runs the program at 0x{:04X}", addr * 8);
        }
        let t0 = crate::gs::stats_enabled().then(std::time::Instant::now);
        gs.set_gpu_provenance(self.vu1_provenance);
        vu1.run(start, self.top, self.itop, gif, gs);
        gs.set_gpu_provenance(crate::interp::PROV_2D);
        if let Some(t0) = t0 {
            crate::fibers::add_vu1_ns(t0.elapsed().as_nanos() as u64);
        }
    }

    fn log_once(&mut self, key: u32, message: &str) {
        if self.logged.insert(key) {
            eprintln!("[vif] VIF1 code 0x{key:02X}: {message}");
        }
    }
}

impl Unpack {
    /// In bytes; V4-5 packs a vector in 16 bits.
    fn size(&self) -> usize {
        if self.vl == 3 { 2 } else { (4 >> self.vl) * (self.vn as usize + 1) }
    }

    /// The words of data it reads: its vectors' bytes, padded to a word.
    fn data_words(&self, cl: u32, wl: u32) -> u32 {
        let vectors = if cl >= wl { self.num } else { self.num / wl * cl + (self.num % wl).min(cl) };
        (vectors * self.size() as u32).div_ceil(4)
    }

    /// The vector at byte `at` of `words`. No element crosses a word, as
    /// each starts at a multiple of its width. V2 repeats as x, y, x, y.
    /// V3's w is undefined on the PS2; here it is 0.
    fn vector(&self, words: &[u32], at: usize) -> [u32; 4] {
        let bits = |b: usize| words[b / 4] >> (b % 4 * 8);
        if self.vl == 3 {
            let d = bits(at) & 0xFFFF;
            return [(d & 0x1F) << 3, (d >> 5 & 0x1F) << 3, (d >> 10 & 0x1F) << 3, d >> 8 & 0x80];
        }
        let width = 4 >> self.vl;
        let e = |i: usize| {
            let b = bits(at + i * width);
            match (self.vl, self.unsigned) {
                (0, _) => b,
                (1, true) => b & 0xFFFF,
                (1, false) => b as i16 as u32,
                (_, true) => b & 0xFF,
                (_, false) => b as i8 as u32,
            }
        };
        match self.vn {
            0 => [e(0); 4],
            1 => [e(0), e(1), e(0), e(1)],
            2 => [e(0), e(1), e(2), 0],
            _ => [e(0), e(1), e(2), e(3)],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::reg;

    const CYCLE: u32 = 0x1000_3C40;
    const R0: u32 = 0x1000_3D00;

    #[derive(Default)]
    struct Rig {
        vif: Vif,
        gif: Gif,
        gs: Gs,
        vu1: Vu1,
    }

    impl Rig {
        fn send(&mut self, words: &[u32]) {
            self.vif.vif1(&mut self.gif, &mut self.gs, &mut self.vu1, words);
        }
    }

    /// What libgraph's `sceGsResetPath` writes to the FIFO, then a DIRECT packet.
    #[test]
    fn direct_reaches_the_gif_after_other_codes() {
        let mut r = Rig::default();
        r.send(&[0x0600_0000, 0x0300_0000, 0x0200_0000, 0x0400_0000, 0x0100_0404, 0x2000_0000, 0, 0x0500_0000]);
        // DIRECT 2: a GIFtag with one A+D, then FOG = 5.
        r.send(&[0, 0, 0, 0x5000_0002]);
        r.send(&[1 | 1 << 15, 1 << 28, 0xE, 0]);
        r.send(&[5, 0, u32::from(reg::FOG), 0]);
        assert_eq!(r.gs.reg(reg::FOG), 5);
        assert_eq!(r.vif.read(CYCLE), 0x0404);
    }

    #[test]
    fn v4_32_wraps_at_end_of_vu_memory() {
        let mut r = Rig::default();
        r.send(&[0x0100_0101, 0x6C02_03FF, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(r.vu1.data[1023], [1, 2, 3, 4]);
        assert_eq!(r.vu1.data[0], [5, 6, 7, 8]);
    }

    #[test]
    fn unpack_formats() {
        let mut r = Rig::default();
        r.send(&[0x0100_0404]);
        // V4-32, then V3-16 signed and unsigned, V2-8, S-32 and V4-5.
        r.send(&[0x6C01_0000, 1, 2, 3, 4]);
        r.send(&[0x6902_0001, 0x0002_FFFF, 0x0004_8000, 0x0006_0005]);
        r.send(&[0x6901_4003, 0x0002_FFFF, 0x8000]);
        r.send(&[0x6601_0004, 0x7F80]);
        r.send(&[0x6001_0005, 7]);
        r.send(&[0x6F01_0006, 0x8000 | 31 << 10 | 1 << 5 | 2]);
        r.send(&[0x0100_0202]);
        assert_eq!(
            r.vu1.data[..7],
            [
                [1, 2, 3, 4],
                [0xFFFF_FFFF, 2, 0xFFFF_8000, 0],
                [4, 5, 6, 0],
                [0xFFFF, 2, 0x8000, 0],
                [0xFFFF_FF80, 0x7F, 0xFFFF_FF80, 0x7F],
                [7; 4],
                [16, 8, 248, 0x80],
            ]
        );
        assert_eq!(r.vif.read(CYCLE), 0x0202, "the stream is in step after the data");
    }

    #[test]
    fn write_cycles() {
        let mut r = Rig::default();
        // Skipping: CL 4, WL 2.
        r.send(&[0x0100_0204, 0x6004_0010, 1, 2, 3, 4]);
        let x = |r: &Rig, a: usize| r.vu1.data[a][0];
        assert_eq!([0x10, 0x11, 0x12, 0x13, 0x14, 0x15].map(|a| x(&r, a)), [1, 2, 0, 0, 3, 4]);

        // Filling: CL 1, WL 3. The second and third writes of each cycle
        // take x from ROW, y from COL, keep z and have no data for w.
        r.vu1.data[0x21] = [9; 4];
        r.send(&[0x3000_0000, 10, 11, 12, 13, 0x3100_0000, 20, 21, 22, 23]);
        r.send(&[0x2000_0000, 0x0039_3900, 0x0100_0301, 0x7006_0020, 100, 200, 0x0100_0404]);
        assert_eq!(
            r.vu1.data[0x20..0x26],
            [[100; 4], [10, 21, 9, 9], [10, 22, 0, 0], [200; 4], [10, 21, 0, 0], [10, 22, 0, 0]]
        );
        assert_eq!(r.vif.read(CYCLE), 0x0404);
    }

    #[test]
    fn offset_and_difference_modes_add_row() {
        let mut r = Rig::default();
        r.send(&[0x0100_0404, 0x3000_0000, 1, 2, 3, 4]);
        r.send(&[0x0500_0001, 0x6C01_0030, 10, 20, 30, 40]);
        r.send(&[0x0500_0002, 0x6C02_0031, 1, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(r.vu1.data[0x30..0x33], [[11, 22, 33, 44], [2, 3, 4, 5], [3, 4, 5, 6]]);
        assert_eq!([0, 0x10, 0x20, 0x30].map(|o| r.vif.read(R0 + o)), [3, 4, 5, 6]);
    }

    #[test]
    fn program_starts_swap_the_double_buffer() {
        let (top, tops, itop) = (0x1000_3CE0, 0x1000_3CC0, 0x1000_3CD0);
        let mut r = Rig::default();
        // Programs that end at once.
        (0..vu::CODE_SIZE).for_each(|a| r.vu1.write_code(a, 0x4000_02FF_8000_033C));
        // BASE 0x20, OFFSET 0x40, ITOP 7; then unpacks at TOPS + 1 around MSCAL and MSCNT.
        r.send(&[0x0100_0404, 0x0300_0020, 0x0200_0040, 0x0400_0007]);
        r.send(&[0x6C01_8001, 1, 1, 1, 1, 0x1400_0200]);
        assert_eq!([top, tops, itop].map(|a| r.vif.read(a)), [0x20, 0x60, 7]);
        assert_eq!(r.vif.vif1_stat(0), DBF);
        r.send(&[0x6C01_8001, 2, 2, 2, 2, 0x1700_0000]);
        assert_eq!([top, tops].map(|a| r.vif.read(a)), [0x60, 0x20]);
        assert_eq!(r.vif.vif1_stat(0), 0);
        assert_eq!([r.vu1.data[0x21][0], r.vu1.data[0x61][0]], [1, 2]);

        r.send(&[0x1400_0000]);
        r.vif.write_register(VIF1_FBRST, 1);
        assert_eq!([top, tops].map(|a| r.vif.read(a)), [0, 0]);
        assert_eq!(r.vif.vif1_stat(0), 0);
    }

    #[test]
    fn mscal_runs_a_program_that_kicks_a_packet_to_the_gs() {
        let mut r = Rig::default();
        // XTOP vi1; XGKICK vi1, ending; and the instruction after the end.
        r.send(&[0x4A03_0000, 0x8001_06BC, 0x2FF, 0x8000_0EFC, 0x4000_02FF, 0x8000_033C, 0x2FF]);
        // BASE 0x10, OFFSET 0x20, then a packet unpacked at TOPS that sets FOG.
        r.send(&[0x0100_0404, 0x0300_0010, 0x0200_0020, 0x6C02_8000]);
        r.send(&[1 | 1 << 15, 1 << 28, 0xE, 0, 0, 3 << 24, u32::from(reg::FOG), 0]);
        r.send(&[0x1400_0000]);
        assert_eq!(r.gs.reg(reg::FOG), 3 << 56);
    }

    /// DMA may cut the stream anywhere, even inside a vector.
    #[test]
    fn data_may_arrive_cut_anywhere() {
        // V3-8, V3-16 unsigned and V4-32; V2-16 masked, filling with CL 1 and
        // WL 3; V4-5; then MPG 2; each with its words of data.
        let codes = [
            (0x0100_0404, 0),
            (0x6A05_0000, 4),
            (0x6903_4010, 5),
            (0x6C06_0020, 24),
            (0x0100_0301, 0),
            (0x2000_0000, 1),
            (0x7507_0040, 3),
            (0x0100_0404, 0),
            (0x6F03_0050, 2),
            (0x4A02_0010, 4),
        ];
        let mut s = Vec::new();
        for (code, data) in codes {
            s.push(code);
            (0..data).for_each(|_| s.push((s.len() as u32).wrapping_mul(0x9E37_79B9)));
        }
        // DIRECT 2 sets FOG; a last code shows the stream is in step.
        s.extend([0x5000_0002, 1 | 1 << 15, 1 << 28, 0xE, 0, 0, 7 << 24, u32::from(reg::FOG), 0, 0x0100_0202]);
        let run = |pieces: &[&[u32]]| {
            let mut r = Rig::default();
            pieces.iter().for_each(|p| r.send(p));
            (r.vu1.data[..0x60].to_vec(), r.vu1.code()[0x10..0x12].to_vec(), r.vif.read(CYCLE), r.gs.reg(reg::FOG))
        };
        let whole = run(&[&s]);
        let v4 = s.iter().position(|&w| w == 0x6C06_0020).unwrap() + 1;
        assert_eq!(whole.0[0x25], s[v4 + 20..v4 + 24], "the last V4-32 vector");
        assert_eq!((whole.2, whole.3), (0x0202, 7 << 56));
        for k in 1..s.len() {
            assert_eq!(run(&[&s[..k], &s[k..]]), whole, "cut after word {k}");
        }
        assert_eq!(run(&s.chunks(1).collect::<Vec<_>>()), whole, "one word at a time");
    }

    #[test]
    fn mpg_loads_code() {
        let mut r = Rig::default();
        r.send(&[0x4A02_0010, 0x8000_033C, 0x2FF, 0x4000_0001, 0x1FF, 0x0100_0101]);
        assert_eq!(r.vu1.code()[0x10..0x12], [0x2FF_8000_033C, 0x1FF_4000_0001]);
        assert_eq!(r.vif.read(CYCLE), 0x0101);
    }

    #[test]
    fn stat_counts_a_download_only_with_fdr() {
        let mut vif = Vif::default();
        vif.write_register(0x1000_3C00, 0xFF);
        vif.write_register(0x1000_3C10, 2);
        assert_eq!(vif.read(0x1000_3C00), 0);
        assert_eq!(vif.vif1_stat(3), 0);
        assert_eq!(vif.read(0x1000_3C10), 2);
        vif.write_register(VIF1_STAT, FDR);
        assert_eq!(vif.vif1_stat(3), FDR | 3 << 24);
        assert_eq!(vif.vif1_stat(40), FDR | 16 << 24);
        assert!(Vif::owns(0x1000_3800) && !Vif::owns(0x1000_4000) && !Vif::owns(0x1000_3C04));
    }
}
