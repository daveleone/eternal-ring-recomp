//! Graphics Synthesizer.
//!
//! The GS has privileged registers the EE writes directly (display setup),
//! general registers that arrive through the GIF (drawing setup, vertices,
//! transfers) and 4 MB of local memory holding framebuffers and textures.
//! Uploads land in local memory, and [`Gs::display`] reads the displayed
//! buffer back out. Primitives are not drawn yet: each new kind is logged
//! once, which shows what the renderer will need.

mod display;
pub mod memory;
mod transfer;

pub use display::Frame;

use memory::{LocalMemory, psm};
use std::collections::BTreeSet;
use transfer::Transfer;

pub const PRIVILEGED: u32 = 0x1200_0000;
const PRIVILEGED_COUNT: usize = 15;

/// General register numbers, as GIF packets address them.
pub mod reg {
    pub const PRIM: u8 = 0x00;
    pub const RGBAQ: u8 = 0x01;
    pub const ST: u8 = 0x02;
    pub const UV: u8 = 0x03;
    pub const XYZF2: u8 = 0x04;
    pub const XYZ2: u8 = 0x05;
    pub const TEX0_1: u8 = 0x06;
    pub const FOG: u8 = 0x0A;
    pub const XYZF3: u8 = 0x0C;
    pub const XYZ3: u8 = 0x0D;
    pub const PRMODECONT: u8 = 0x1A;
    pub const PRMODE: u8 = 0x1B;
    pub const ALPHA_1: u8 = 0x42;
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

/// CSR bits that drawing raises.
pub mod event {
    pub const SIGNAL: u64 = 1;
    pub const FINISH: u64 = 1 << 1;
}

pub struct Gs {
    pub mem: LocalMemory,
    /// PMODE..BGCOLOR, by `(address - PRIVILEGED) / 16`.
    privileged: [u64; PRIVILEGED_COUNT],
    regs: [u64; reg::COUNT],
    /// Set by ST in a PACKED GIF packet, used by the next RGBAQ.
    pub q: u32,
    /// Vertices since PRIM was last written.
    vertices: u32,
    transfer: Transfer,
    /// CSR bits raised since the runtime last took them.
    events: u64,
    /// Messages already logged.
    logged: BTreeSet<String>,
    /// Primitive kinds already logged: shape and attributes, TEX0 and ALPHA bits.
    primitives: BTreeSet<(u64, u64, u64)>,
}

impl Default for Gs {
    fn default() -> Self {
        Gs {
            mem: LocalMemory::default(),
            privileged: [0; PRIVILEGED_COUNT],
            regs: [0; reg::COUNT],
            q: 1.0f32.to_bits(),
            vertices: 0,
            transfer: Transfer::default(),
            events: 0,
            logged: BTreeSet::new(),
            primitives: BTreeSet::new(),
        }
    }
}

impl Gs {
    /// PMODE (0x1200_0000) to BGCOLOR (0x1200_00E0). Returns false for other addresses.
    pub fn write_privileged(&mut self, addr: u32, value: u64) -> bool {
        match privileged_index(addr) {
            Some(i) => {
                self.privileged[i] = value;
                true
            }
            None => false,
        }
    }

    pub fn read_privileged(&self, addr: u32) -> Option<u64> {
        privileged_index(addr).map(|i| self.privileged[i])
    }

    fn privileged(&self, addr: u32) -> u64 {
        self.privileged[privileged_index(addr).expect("a privileged register")]
    }

    pub fn reg(&self, r: u8) -> u64 {
        self.regs[usize::from(r)]
    }

    /// A general register write, as a GIF packet makes it.
    pub fn write(&mut self, r: u8, value: u64) {
        let Some(slot) = self.regs.get_mut(usize::from(r)) else {
            self.log_once(format!("write to GS register 0x{r:02X}, which does not exist"));
            return;
        };
        *slot = value;
        match r {
            reg::PRIM => self.vertices = 0,
            reg::XYZ2 | reg::XYZF2 => self.kick(),
            reg::XYZ3 | reg::XYZF3 => self.vertices += 1,
            reg::TRXDIR => self.start_transfer(),
            reg::HWREG => self.image(&value.to_le_bytes()),
            reg::SIGNAL => self.events |= event::SIGNAL,
            reg::FINISH => self.events |= event::FINISH,
            _ => {}
        }
    }

    /// Image data for the transfer TRXDIR started: IMAGE packets and HWREG.
    pub fn image(&mut self, data: &[u8]) {
        if !self.transfer.push(&mut self.mem, data) {
            self.log_once("image data with no transfer to take it".into());
        }
    }

    /// CSR event bits raised since the last call.
    pub fn take_events(&mut self) -> u64 {
        std::mem::take(&mut self.events)
    }

    fn start_transfer(&mut self) {
        let (buf, pos, size) = (self.reg(reg::BITBLTBUF), self.reg(reg::TRXPOS), self.reg(reg::TRXREG));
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
            1 => self.log_once("GS to EE transfer: not supported".into()),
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

    /// A vertex that may complete a primitive.
    fn kick(&mut self) {
        self.vertices += 1;
        let prim = self.reg(reg::PRIM);
        let needed = match prim & 7 {
            0 => 1,
            1 | 6 => 2,
            2 => 2,
            3 => 3,
            4 | 5 => 3,
            _ => return self.log_once("primitive of type 7, which does not exist".into()),
        };
        if self.vertices < needed {
            return;
        }
        if matches!(prim & 7, 0 | 1 | 3 | 6) {
            self.vertices = 0;
        }
        let attributes = if self.reg(reg::PRMODECONT) & 1 != 0 { prim } else { self.reg(reg::PRMODE) };
        let context = (attributes >> 9) as u8 & 1;
        let textured = attributes & (1 << 4) != 0;
        let blended = attributes & (1 << 6) != 0;
        let key = (
            prim & 7 | attributes & 0x1F8,
            if textured { self.reg(reg::TEX0_1 + context) >> 20 } else { 0 },
            if blended { self.reg(reg::ALPHA_1 + context) } else { 0 },
        );
        if self.primitives.insert(key) {
            let kind = describe_primitive(prim & 7, attributes, self);
            eprintln!("[gs] first {kind}");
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

/// What a primitive needs from the renderer: shape, texture, blending.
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
