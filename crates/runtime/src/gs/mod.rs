//! Graphics Synthesizer. Each new kind of primitive is logged once.

mod display;
mod draw;
pub mod memory;
mod texture;
mod transfer;

pub use display::Frame;

use draw::{Draw, Vertex};
use memory::{LocalMemory, psm};
use std::collections::{BTreeSet, VecDeque};
use texture::Clut;
use transfer::Transfer;

pub const PRIVILEGED: u32 = 0x1200_0000;
const PRIVILEGED_COUNT: usize = 15;
/// Which way the GIF FIFO runs: 1 while the EE reads GS memory back.
const BUSDIR: u32 = 0x1200_1040;

pub mod reg {
    pub const PRIM: u8 = 0x00;
    pub const RGBAQ: u8 = 0x01;
    pub const ST: u8 = 0x02;
    pub const UV: u8 = 0x03;
    pub const XYZF2: u8 = 0x04;
    pub const XYZ2: u8 = 0x05;
    pub const TEX0_1: u8 = 0x06;
    pub const TEX0_2: u8 = 0x07;
    pub const CLAMP_1: u8 = 0x08;
    pub const FOG: u8 = 0x0A;
    pub const XYZF3: u8 = 0x0C;
    pub const XYZ3: u8 = 0x0D;
    pub const TEX1_1: u8 = 0x14;
    pub const TEX2_1: u8 = 0x16;
    pub const TEX2_2: u8 = 0x17;
    pub const XYOFFSET_1: u8 = 0x18;
    pub const PRMODECONT: u8 = 0x1A;
    pub const PRMODE: u8 = 0x1B;
    pub const TEXCLUT: u8 = 0x1C;
    pub const TEXA: u8 = 0x3B;
    pub const FOGCOL: u8 = 0x3D;
    pub const SCISSOR_1: u8 = 0x40;
    pub const ALPHA_1: u8 = 0x42;
    pub const COLCLAMP: u8 = 0x46;
    pub const TEST_1: u8 = 0x47;
    pub const PABE: u8 = 0x49;
    pub const FBA_1: u8 = 0x4A;
    pub const FRAME_1: u8 = 0x4C;
    pub const ZBUF_1: u8 = 0x4E;
    pub const BITBLTBUF: u8 = 0x50;
    pub const TRXPOS: u8 = 0x51;
    pub const TRXREG: u8 = 0x52;
    pub const TRXDIR: u8 = 0x53;
    pub const HWREG: u8 = 0x54;
    pub const SIGNAL: u8 = 0x60;
    pub const FINISH: u8 = 0x61;
    pub const LABEL: u8 = 0x62;
    pub const COUNT: usize = 0x63;
}

pub mod event {
    pub const SIGNAL: u64 = 1;
    pub const FINISH: u64 = 1 << 1;
}

pub struct Gs {
    pub mem: LocalMemory,
    privileged: [u64; PRIVILEGED_COUNT],
    busdir: u64,
    regs: [u64; reg::COUNT],
    /// Set by ST in a PACKED GIF packet, used by the next RGBAQ.
    pub q: u32,
    queue: [Vertex; 3],
    queued: usize,
    clut: Clut,
    transfer: Transfer,
    /// What a local-to-host transfer has left for the EE to read.
    download: VecDeque<u128>,
    events: u64,
    logged: BTreeSet<String>,
    primitives: BTreeSet<(u64, u64, u64)>,
}

impl Default for Gs {
    fn default() -> Self {
        Gs {
            mem: LocalMemory::default(),
            privileged: [0; PRIVILEGED_COUNT],
            busdir: 0,
            regs: [0; reg::COUNT],
            q: 1.0f32.to_bits(),
            queue: [Vertex::default(); 3],
            queued: 0,
            clut: Clut::default(),
            transfer: Transfer::default(),
            download: VecDeque::new(),
            events: 0,
            logged: BTreeSet::new(),
            primitives: BTreeSet::new(),
        }
    }
}

impl Gs {
    pub fn write_privileged(&mut self, addr: u32, value: u64) -> bool {
        if addr & 0x1FFF_FFFF == BUSDIR {
            self.busdir = value;
            return true;
        }
        match privileged_index(addr) {
            Some(i) => {
                self.privileged[i] = value;
                true
            }
            None => false,
        }
    }

    pub fn read_privileged(&self, addr: u32) -> Option<u64> {
        if addr & 0x1FFF_FFFF == BUSDIR {
            return Some(self.busdir);
        }
        privileged_index(addr).map(|i| self.privileged[i])
    }

    fn privileged(&self, addr: u32) -> u64 {
        self.privileged[privileged_index(addr).expect("a privileged register")]
    }

    pub fn reg(&self, r: u8) -> u64 {
        self.regs[usize::from(r)]
    }

    pub fn write(&mut self, r: u8, value: u64) {
        let Some(slot) = self.regs.get_mut(usize::from(r)) else {
            self.log_once(format!("write to GS register 0x{r:02X}, which does not exist"));
            return;
        };
        *slot = value;
        match r {
            reg::PRIM => self.queued = 0,
            reg::XYZ2 | reg::XYZF2 | reg::XYZ3 | reg::XYZF3 => self.vertex(r, value),
            reg::TEX0_1 | reg::TEX0_2 => self.clut.load(&self.mem, value, self.reg(reg::TEXCLUT)),
            reg::TEX2_1 | reg::TEX2_2 => {
                // TEX2 sets TEX0's format and CLUT fields.
                const FIELDS: u64 = 0x3F << 20 | !0 << 37;
                let tex0 = &mut self.regs[usize::from(r - reg::TEX2_1 + reg::TEX0_1)];
                *tex0 = *tex0 & !FIELDS | value & FIELDS;
                let tex0 = *tex0;
                self.clut.load(&self.mem, tex0, self.reg(reg::TEXCLUT));
            }
            reg::TRXDIR => self.start_transfer(),
            reg::HWREG => self.image(&value.to_le_bytes()),
            reg::SIGNAL => self.events |= event::SIGNAL,
            reg::FINISH => self.events |= event::FINISH,
            _ => {}
        }
    }

    pub fn image(&mut self, data: &[u8]) {
        if !self.transfer.push(&mut self.mem, data) {
            self.log_once("image data with no transfer to take it".into());
        }
    }

    /// The next quadword of a download, as the VIF1 FIFO hands it out.
    pub fn read_fifo(&mut self) -> Option<u128> {
        self.download.pop_front()
    }

    pub fn download_len(&self) -> usize {
        self.download.len()
    }

    pub fn take_events(&mut self) -> u64 {
        std::mem::take(&mut self.events)
    }

    fn start_transfer(&mut self) {
        let (buf, pos, size) = (self.reg(reg::BITBLTBUF), self.reg(reg::TRXPOS), self.reg(reg::TRXREG));
        self.download.clear();
        match self.reg(reg::TRXDIR) & 3 {
            0 => {
                let t = Transfer::host_to_local(buf, pos, size);
                if psm::bits(t.psm()) == 0 {
                    self.log_once(format!("upload in PSM 0x{:02X}, which does not exist", t.psm()));
                    return;
                }
                self.log_once(format!("first upload in {}", psm::name(t.psm())));
                self.transfer = t;
            }
            1 => {
                let spsm = (buf >> 24) as u32 & 0x3F;
                if psm::bits(spsm) == 0 {
                    self.log_once(format!("download in PSM 0x{spsm:02X}, which does not exist"));
                    return;
                }
                self.log_once(format!("first download in {}", psm::name(spsm)));
                self.download = transfer::local_to_host(&self.mem, buf, pos, size).into();
            }
            2 => {
                let (spsm, dpsm) = ((buf >> 24) as u32 & 0x3F, (buf >> 56) as u32 & 0x3F);
                if spsm != dpsm {
                    self.log_once(format!("copy from {} to {}", psm::name(spsm), psm::name(dpsm)));
                }
                transfer::local_to_local(&mut self.mem, buf, pos, size);
            }
            _ => self.transfer = Transfer::default(),
        }
    }

    /// XYZ2 and XYZF2 draw when the queue is full; XYZ3 and XYZF3 only queue.
    fn vertex(&mut self, r: u8, value: u64) {
        let (z, fog) = if matches!(r, reg::XYZF2 | reg::XYZF3) {
            ((value >> 32) as u32 & 0xFF_FFFF, (value >> 56) as u8)
        } else {
            ((value >> 32) as u32, (self.reg(reg::FOG) >> 56) as u8)
        };
        let (rgbaq, st, uv) = (self.reg(reg::RGBAQ), self.reg(reg::ST), self.reg(reg::UV));
        let prim = self.reg(reg::PRIM);
        let kind = prim & 7;
        let needed = match kind {
            0 => 1,
            1 | 2 | 6 => 2,
            3..=5 => 3,
            _ => return self.log_once("primitive of type 7, which does not exist".into()),
        };
        self.queue[self.queued] = Vertex {
            x: value as i32 & 0xFFFF,
            y: (value >> 16) as i32 & 0xFFFF,
            z,
            rgba: rgbaq as u32,
            q: f32::from_bits((rgbaq >> 32) as u32),
            s: f32::from_bits(st as u32),
            t: f32::from_bits((st >> 32) as u32),
            u: (uv & 0x3FFF) as f32 / 16.0,
            v: ((uv >> 16) & 0x3FFF) as f32 / 16.0,
            fog,
        };
        self.queued += 1;
        if self.queued < needed {
            return;
        }
        if matches!(r, reg::XYZ2 | reg::XYZF2) {
            let attributes = if self.reg(reg::PRMODECONT) & 1 != 0 { prim } else { self.reg(reg::PRMODE) };
            self.log_primitive(kind, attributes);
            let q = self.queue[needed - 1].q;
            Draw::new(&self.regs, &self.clut, attributes, q).primitive(&mut self.mem, kind, &self.queue[..needed]);
        }
        match kind {
            2 => (self.queue[0], self.queued) = (self.queue[1], 1),
            4 => (self.queue[0], self.queue[1], self.queued) = (self.queue[1], self.queue[2], 2),
            5 => (self.queue[1], self.queued) = (self.queue[2], 2),
            _ => self.queued = 0,
        }
    }

    fn log_primitive(&mut self, kind: u64, attributes: u64) {
        let context = (attributes >> 9) as u8 & 1;
        let textured = attributes & (1 << 4) != 0;
        let blended = attributes & (1 << 6) != 0;
        let key = (
            kind | attributes & 0x1F8,
            if textured { self.reg(reg::TEX0_1 + context) >> 20 } else { 0 },
            if blended { self.reg(reg::ALPHA_1 + context) } else { 0 },
        );
        if self.primitives.insert(key) {
            eprintln!("[gs] first {}", describe_primitive(kind, attributes, self));
        }
    }

    fn log_once(&mut self, message: String) {
        if !self.logged.contains(&message) {
            eprintln!("[gs] {message}");
            self.logged.insert(message);
        }
    }
}

fn privileged_index(addr: u32) -> Option<usize> {
    let offset = (addr & 0x1FFF_FFFF).checked_sub(PRIVILEGED)?;
    let i = (offset / 16) as usize;
    (offset % 16 == 0 && i < PRIVILEGED_COUNT).then_some(i)
}

fn describe_primitive(kind: u64, attributes: u64, gs: &Gs) -> String {
    let shape = ["point", "line", "line strip", "triangle", "triangle strip", "triangle fan", "sprite"][kind as usize];
    let context = ((attributes >> 9) & 1) as u8;
    let mut parts = vec![shape.to_string()];
    if attributes & (1 << 3) != 0 {
        parts.push("gouraud".into());
    }
    if attributes & (1 << 4) != 0 {
        let tex0 = gs.reg(reg::TEX0_1 + context);
        let format = (tex0 >> 20) as u32 & 0x3F;
        let mut texture = format!("textured {}", psm::name(format));
        if matches!(format, psm::T8 | psm::T4 | psm::T8H | psm::T4HL | psm::T4HH) {
            texture += &format!(" (CLUT {})", psm::name((tex0 >> 51) as u32 & 0xF));
        }
        texture += ["", " decal", " highlight", " highlight2"][(tex0 >> 35) as usize & 3];
        texture += if attributes & (1 << 8) != 0 { " uv" } else { " stq" };
        parts.push(texture);
    }
    if attributes & (1 << 5) != 0 {
        parts.push("fogged".into());
    }
    if attributes & (1 << 6) != 0 {
        let alpha = gs.reg(reg::ALPHA_1 + context);
        let colour = |sel: u64| ["Cs", "Cd", "0", "?"][sel as usize & 3];
        let factor = ["As", "Ad", "FIX", "?"][(alpha >> 4) as usize & 3];
        parts.push(format!("blended ({}-{})*{factor}+{}", colour(alpha), colour(alpha >> 2), colour(alpha >> 6)));
    }
    if attributes & (1 << 7) != 0 {
        parts.push("antialiased".into());
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privileged_registers_by_address() {
        let mut gs = Gs::default();
        assert!(gs.write_privileged(0x1200_0090, 0x1400));
        assert!(gs.write_privileged(0xB200_00E0, 7), "uncached mirror");
        assert!(!gs.write_privileged(0x1200_00F0, 1));
        assert!(!gs.write_privileged(0x1200_0098, 1));
        assert_eq!(gs.read_privileged(0x1200_0090), Some(0x1400));
        assert_eq!(gs.privileged(0x1200_00E0), 7);
        assert!(gs.write_privileged(0x1200_1040, 1), "BUSDIR");
        assert_eq!(gs.read_privileged(0x1200_1040), Some(1));
    }

    #[test]
    fn signal_and_finish_raise_events_once() {
        let mut gs = Gs::default();
        gs.write(reg::FINISH, 0);
        gs.write(reg::SIGNAL, 0);
        assert_eq!(gs.take_events(), event::SIGNAL | event::FINISH);
        assert_eq!(gs.take_events(), 0);
    }

    #[test]
    fn hwreg_feeds_the_upload() {
        let mut gs = Gs::default();
        // 2x1 PSMCT32 at block 0, width 64, to (4, 0).
        gs.write(reg::BITBLTBUF, 1 << 48);
        gs.write(reg::TRXPOS, 4 << 32);
        gs.write(reg::TRXREG, 2 | 1 << 32);
        gs.write(reg::TRXDIR, 0);
        gs.write(reg::HWREG, 0x2222_2222_1111_1111);
        assert_eq!(gs.mem.read(psm::CT32, 0, 1, 4, 0), 0x1111_1111);
        assert_eq!(gs.mem.read(psm::CT32, 0, 1, 5, 0), 0x2222_2222);
    }

    #[test]
    fn primitive_descriptions() {
        let mut gs = Gs::default();
        gs.write(reg::TEX0_1, (psm::T8 as u64) << 20 | 1 << 35);
        gs.write(reg::ALPHA_1, 0x44);
        let sprite = 6 | 1 << 4 | 1 << 6 | 1 << 8;
        assert_eq!(
            describe_primitive(6, sprite, &gs),
            "sprite, textured PSMT8 (CLUT PSMCT32) decal uv, blended (Cs-Cd)*As+Cd"
        );
    }
}
