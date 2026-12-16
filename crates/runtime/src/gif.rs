//! GIF: turns packets into GS register writes and image data. Each path keeps
//! its own place in a packet, so a packet can span DMA transfers.

use crate::gs::{Gs, reg};

pub const CTRL: u32 = 0x1000_3000;
pub const MODE: u32 = 0x1000_3010;
pub const STAT: u32 = 0x1000_3020;
pub const FIFO: u32 = 0x1000_6000;

const CTRL_RESET: u32 = 1;
const CTRL_PAUSE: u32 = 1 << 3;
/// M3R and IMT: STAT shows them where MODE has them.
const MODE_BITS: u32 = 0b101;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// VU1's XGKICK.
    One = 0,
    /// VIF1's DIRECT and DIRECTHL codes.
    Two = 1,
    /// DMA channel 2, and the FIFO.
    Three = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Packed,
    Reglist,
    Image,
}

#[derive(Debug, Default, Clone, Copy)]
struct Packet {
    /// Loops of the register list (or quadwords of image data) still to come.
    loops: u32,
    format: Option<Format>,
    regs: u64,
    nreg: u32,
    reg: u32,
}

#[derive(Debug, Default)]
pub struct Gif {
    paths: [Packet; 3],
    ctrl: u32,
    mode: u32,
}

impl Gif {
    pub fn read(&self, addr: u32) -> Option<u32> {
        Some(match addr {
            STAT => self.mode & MODE_BITS | self.ctrl & CTRL_PAUSE,
            CTRL => self.ctrl,
            MODE => self.mode,
            _ => return None,
        })
    }

    pub fn write_register(&mut self, addr: u32, value: u32) -> bool {
        match addr {
            CTRL => {
                if value & CTRL_RESET != 0 {
                    self.paths = Default::default();
                }
                self.ctrl = value & CTRL_PAUSE;
            }
            MODE => self.mode = value & MODE_BITS,
            _ => return false,
        }
        true
    }

    pub fn write(&mut self, path: Path, gs: &mut Gs, data: &[u128]) {
        let mut i = 0;
        while i < data.len() {
            let p = &mut self.paths[path as usize];
            if p.loops > 0 {
                match p.format {
                    Some(Format::Image) => {
                        let take = (p.loops as usize).min(data.len() - i);
                        #[cfg(target_endian = "little")]
                        // SAFETY: u128 has no padding and the byte view stays within the borrowed slice.
                        gs.image(unsafe { std::slice::from_raw_parts(data[i..].as_ptr().cast(), take * 16) });
                        #[cfg(target_endian = "big")]
                        for q in &data[i..i + take] {
                            gs.image(&q.to_le_bytes());
                        }
                        p.loops -= take as u32;
                        i += take;
                        continue;
                    }
                    // Fast path for the standard 3D vertex packet: ST (0x2), RGBAQ (0x1), XYZF2 (0x4).
                    Some(Format::Packed) if p.nreg == 3 && p.reg == 0 && (p.regs & 0xFFF) == 0x412 => {
                        let loops = (p.loops as usize).min((data.len() - i) / 3);
                        if loops > 0 {
                            let chunks = data[i..i + loops * 3].as_chunks::<3>().0;
                            let mut idx = 0;
                            while idx < chunks.len() {
                                let taken = gs.write_st_rgbaq_xyzf_strip(&chunks[idx..]);
                                if taken > 0 {
                                    idx += taken;
                                    continue;
                                }
                                let chunk = chunks[idx];
                                let q_st = chunk[0];
                                let q_rgba = chunk[1];
                                let q_xyzf = chunk[2];
                                let q_bits = (q_st >> 64) as u32;
                                gs.q = q_bits;
                                let rgba = ((q_rgba as u32) & 0xFF)
                                    | (((q_rgba >> 32) as u32) & 0xFF) << 8
                                    | (((q_rgba >> 64) as u32) & 0xFF) << 16
                                    | (((q_rgba >> 96) as u32) & 0xFF) << 24;
                                let w0 = q_xyzf as u32;
                                let w1 = (q_xyzf >> 32) as u32;
                                let w2 = (q_xyzf >> 64) as u32;
                                let w3 = (q_xyzf >> 96) as u32;
                                let no_kick = w3 & (1 << 15) != 0;
                                let xyzf = u64::from(w0 & 0xFFFF)
                                    | u64::from(w1 & 0xFFFF) << 16
                                    | u64::from((w2 >> 4) & 0xFF_FFFF) << 32
                                    | u64::from((w3 >> 4) & 0xFF) << 56;
                                gs.write_st_rgbaq_xyzf(
                                    q_st as u64,
                                    u64::from(rgba) | u64::from(q_bits) << 32,
                                    no_kick,
                                    xyzf,
                                );
                                idx += 1;
                            }
                            p.loops -= loops as u32;
                            i += loops * 3;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            self.quadword(path, gs, data[i]);
            i += 1;
        }
    }

    /// Feeds 16-byte-aligned quadwords directly from a byte slice, passing
    /// `Format::Image` payloads straight to the GS without copying.
    pub fn write_bytes(&mut self, path: Path, gs: &mut Gs, data: &[u8]) {
        let quads = data.as_chunks::<16>().0;
        let mut i = 0;
        while i < quads.len() {
            let p = &mut self.paths[path as usize];
            if p.format == Some(Format::Image) && p.loops > 0 {
                let take = (p.loops as usize).min(quads.len() - i);
                gs.image(&data[i * 16..(i + take) * 16]);
                p.loops -= take as u32;
                i += take;
                continue;
            }
            self.quadword(path, gs, u128::from_le_bytes(quads[i]));
            i += 1;
        }
    }

    fn quadword(&mut self, path: Path, gs: &mut Gs, q: u128) {
        let p = &mut self.paths[path as usize];
        let Some(format) = p.format.filter(|_| p.loops > 0) else {
            *p = tag(gs, q);
            return;
        };
        match format {
            Format::Packed => {
                packed(gs, p.next_reg(), q);
                p.advance();
            }
            Format::Reglist => {
                for half in [q as u64, (q >> 64) as u64] {
                    // An odd count leaves the last half empty.
                    if p.loops == 0 {
                        break;
                    }
                    let r = p.next_reg();
                    if r < 0xE {
                        gs.write(r, half);
                    }
                    p.advance();
                }
            }
            Format::Image => {
                gs.image(&q.to_le_bytes());
                p.loops -= 1;
            }
        }
    }
}

impl Packet {
    fn next_reg(&self) -> u8 {
        (self.regs >> (4 * self.reg)) as u8 & 0xF
    }

    fn advance(&mut self) {
        self.reg += 1;
        if self.reg == self.nreg {
            self.reg = 0;
            self.loops -= 1;
        }
    }
}

fn tag(gs: &mut Gs, q: u128) -> Packet {
    let lo = q as u64;
    let format = match (lo >> 58) & 3 {
        0 => Format::Packed,
        1 => Format::Reglist,
        _ => Format::Image,
    };
    // PRE only counts in PACKED packets.
    if format == Format::Packed && lo & (1 << 46) != 0 {
        gs.write(reg::PRIM, (lo >> 47) & 0x7FF);
    }
    let nreg = match (lo >> 60) as u32 {
        0 => 16,
        n => n,
    };
    Packet { loops: lo as u32 & 0x7FFF, format: Some(format), regs: (q >> 64) as u64, nreg, reg: 0 }
}

fn packed(gs: &mut Gs, r: u8, q: u128) {
    let word = |i: u32| (q >> (32 * i)) as u32;
    let lo = q as u64;
    match r {
        0x0 => gs.write(reg::PRIM, lo & 0x7FF),
        0x1 => {
            let rgba = (0..4).fold(0, |acc, i| acc | u64::from(word(i) & 0xFF) << (8 * i));
            gs.write(reg::RGBAQ, rgba | u64::from(gs.q) << 32);
        }
        0x2 => {
            gs.q = word(2);
            gs.write(reg::ST, lo);
        }
        0x3 => gs.write(reg::UV, u64::from(word(0) & 0x3FFF) | u64::from(word(1) & 0x3FFF) << 16),
        0x4 | 0xC => {
            let no_kick = r == 0xC || word(3) & (1 << 15) != 0;
            let value = u64::from(word(0) & 0xFFFF)
                | u64::from(word(1) & 0xFFFF) << 16
                | u64::from((word(2) >> 4) & 0xFF_FFFF) << 32
                | u64::from((word(3) >> 4) & 0xFF) << 56;
            gs.write(if no_kick { reg::XYZF3 } else { reg::XYZF2 }, value);
        }
        0x5 | 0xD => {
            let no_kick = r == 0xD || word(3) & (1 << 15) != 0;
            let value = u64::from(word(0) & 0xFFFF) | u64::from(word(1) & 0xFFFF) << 16 | u64::from(word(2)) << 32;
            gs.write(if no_kick { reg::XYZ3 } else { reg::XYZ2 }, value);
        }
        0x6..=0x9 => gs.write(r, lo),
        0xA => gs.write(reg::FOG, u64::from((word(3) >> 4) & 0xFF) << 56),
        0xE => gs.write((q >> 64) as u8, lo),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::memory::psm;

    fn giftag(nloop: u32, eop: bool, flg: u64, nreg: u64, regs: u64) -> u128 {
        let lo = u64::from(nloop) | u64::from(eop) << 15 | flg << 58 | nreg << 60;
        u128::from(lo) | u128::from(regs) << 64
    }

    fn a_d(r: u8, value: u64) -> u128 {
        u128::from(value) | u128::from(r) << 64
    }

    /// A PSMCT32 upload of `width` x 1 pixels at (0, 0), set up with A+D.
    fn upload_header(width: u64) -> Vec<u128> {
        vec![
            giftag(4, false, 0, 1, 0xE),
            a_d(reg::BITBLTBUF, 1 << 48),
            a_d(reg::TRXPOS, 0),
            a_d(reg::TRXREG, width | 1 << 32),
            a_d(reg::TRXDIR, 0),
            giftag(width as u32 / 4, true, 2, 0, 0),
        ]
    }

    #[test]
    fn image_packet_spans_transfers() {
        let (mut gif, mut gs) = (Gif::default(), Gs::default());
        gif.write(Path::Three, &mut gs, &upload_header(8));
        gif.write(Path::Three, &mut gs, &[0x4444_4444_3333_3333_2222_2222_1111_1111]);
        gif.write(Path::Three, &mut gs, &[0x8888_8888_7777_7777_6666_6666_5555_5555]);
        let row: Vec<u32> = (0..8).map(|x| gs.mem.read(psm::CT32, 0, 1, x, 0)).collect();
        assert_eq!(row, (1..=8).map(|i| i * 0x1111_1111).collect::<Vec<_>>());
    }

    #[test]
    fn packed_registers_are_converted() {
        let (mut gif, mut gs) = (Gif::default(), Gs::default());
        // PRIM (0) sprite, ST with Q = 2.0, RGBAQ, UV.
        let regs = 0x2 << 4 | 0x1 << 8 | 0x3 << 12;
        let st = u128::from(1.5f32.to_bits()) | u128::from(2.0f32.to_bits()) << 64;
        let rgba = 0x10 | 0x20 << 32 | 0x30 << 64 | 0x80 << 96;
        let uv = 0x1234 | 0x0567 << 32;
        gif.write(Path::Three, &mut gs, &[giftag(1, true, 0, 4, regs), 6, st, rgba, uv]);
        assert_eq!(gs.reg(reg::PRIM), 6);
        assert_eq!(gs.reg(reg::ST), u64::from(1.5f32.to_bits()));
        assert_eq!(gs.reg(reg::RGBAQ), 0x8030_2010 | u64::from(2.0f32.to_bits()) << 32);
        assert_eq!(gs.reg(reg::UV), 0x0567_1234);
    }

    #[test]
    fn packed_xyz_with_adc_does_not_kick() {
        let (mut gif, mut gs) = (Gif::default(), Gs::default());
        let xyz = |adc: u128| 0x10 | 0x20 << 32 | 0x30 << 64 | adc << 111;
        gif.write(Path::Three, &mut gs, &[giftag(2, true, 0, 1, 0x5), xyz(1), xyz(0)]);
        assert_eq!(gs.reg(reg::XYZ3), 0x30_0020_0010);
        assert_eq!(gs.reg(reg::XYZ2), 0x30_0020_0010);
    }

    #[test]
    fn reglist_drops_the_padding_half() {
        let (mut gif, mut gs) = (Gif::default(), Gs::default());
        // Three registers in one loop: two quadwords, the last half padding.
        let regs = u64::from(reg::RGBAQ) | u64::from(reg::UV) << 4 | u64::from(reg::FOG) << 8;
        gif.write(Path::Three, &mut gs, &[giftag(1, true, 1, 3, regs), 0x2222 << 64 | 0x1111, 0xAAAA << 64 | 0x3333]);
        assert_eq!([gs.reg(reg::RGBAQ), gs.reg(reg::UV), gs.reg(reg::FOG)], [0x1111, 0x2222, 0x3333]);
        // The next quadword is a new tag, not data.
        gif.write(Path::Three, &mut gs, &[giftag(1, true, 1, 1, u64::from(reg::UV)), 0x9]);
        assert_eq!(gs.reg(reg::UV), 0x9);
    }

    #[test]
    fn pre_sets_prim_from_the_tag() {
        let (mut gif, mut gs) = (Gif::default(), Gs::default());
        gif.write(Path::Three, &mut gs, &[giftag(0, true, 0, 1, 0xF) | 1 << 46 | 3 << 47]);
        assert_eq!(gs.reg(reg::PRIM), 3);
    }

    #[test]
    fn paths_keep_their_own_place() {
        let (mut gif, mut gs) = (Gif::default(), Gs::default());
        gif.write(Path::Three, &mut gs, &[giftag(2, true, 0, 1, 0xE), a_d(reg::FOG, 1)]);
        gif.write(Path::Two, &mut gs, &[giftag(1, true, 0, 1, 0xE), a_d(reg::UV, 2)]);
        gif.write(Path::Three, &mut gs, &[a_d(reg::FOG, 3)]);
        assert_eq!((gs.reg(reg::UV), gs.reg(reg::FOG)), (2, 3));
    }

    #[test]
    fn registers() {
        let mut gif = Gif::default();
        gif.write_register(MODE, 0b101);
        gif.write_register(CTRL, CTRL_PAUSE);
        assert_eq!(gif.read(STAT), Some(0b1101));
        gif.write_register(CTRL, CTRL_RESET);
        assert_eq!(gif.read(STAT), Some(0b101));
    }
}
