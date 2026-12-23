//! SIF: the link between the EE and the IOP (the I/O processor).
//!
//! The game reaches the IOP through SIF RPC calls into these modules:
//!
//! | Module             | Replacement                                    |
//! |--------------------|------------------------------------------------|
//! | cdvdman (kernel)   | reads from the extracted files in `game/`      |
//! | PADMAN + SIO2MAN   | a DualShock 2: keyboard, or a rumbling gamepad |
//! | MCMAN + MCSERV     | memory card as files in `saves/mc0/`           |
//! | LOADFILE, IOP heap | load modules and hand out memory on [`Iop`]    |
//! | FSIOPSND, LIBSD, SDRDRV, MODHSYN, MODMIDI | run on [`Iop`]       |
//!
//! Everything except sound is replaced by plain Rust, so no IOP code runs
//! for it. The sound modules are the game's own, run on the emulated IOP.

pub mod cdvd;
mod dma;
mod iop;
pub mod mc;
pub mod pad;
pub mod rpc;
pub mod save_gate;

use crate::audio::buffer::AudioBuffer;
use crate::iop::Iop;
use std::sync::Arc;

/// `SifGetReg`/`SifSetReg` numbers of the hardware registers (0x1000_F200...).
const MSCOM: u32 = 1;
const SMCOM: u32 = 2;
const MSFLAG: u32 = 3;
const SMFLAG: u32 = 4;
/// Numbers with this bit set name one of the kernel's own registers.
const SYSTEM: u32 = 0x8000_0000;
const SYSTEM_COUNT: usize = 32;

/// SMFLAG bits the IOP sets while it boots: SIF ready, SIF commands ready, boot done.
const SIFINIT: u32 = 0x1_0000;
const CMDINIT: u32 = 0x2_0000;
const BOOTEND: u32 = 0x4_0000;
const BOOTED: u32 = SIFINIT | CMDINIT | BOOTEND;

/// Where the IOP says it receives SIF commands (SMCOM), in its own 2 MB of
/// RAM. The EE's command library sends there; nothing on the IOP side reads
/// that memory: commands are answered here.
pub const IOP_CMD_BUFFER: u32 = 0x000F_0000;

/// The SIF registers, as the EE reads and writes them through the kernel.
///
/// The IOP has always finished booting, and reboots instantly when the game
/// resets it: the boot bits of SMFLAG stay set.
#[derive(Debug)]
pub struct Sif {
    /// EE to IOP: where the EE receives commands.
    mscom: u32,
    /// EE to IOP flags.
    msflag: u32,
    /// IOP to EE flags.
    smflag: u32,
    /// The kernel's registers (`0x8000_0000 | n`): the command and RPC
    /// libraries keep their state here, so it survives a reinitialisation.
    system: [u32; SYSTEM_COUNT],
    dma: dma::Dma,
    pub rpc: rpc::Rpc,
    pub cdvd: cdvd::Cdvd,
    pub mc: mc::Mc,
    pub pad: pad::Pad,
    pub iop: Iop,
    audio: Option<Arc<AudioBuffer>>,
}

impl Default for Sif {
    fn default() -> Self {
        Sif {
            mscom: 0,
            msflag: 0,
            smflag: BOOTED,
            system: [0; SYSTEM_COUNT],
            dma: dma::Dma::default(),
            rpc: rpc::Rpc::default(),
            cdvd: cdvd::Cdvd::default(),
            mc: mc::Mc::default(),
            pad: pad::Pad::default(),
            iop: Iop::default(),
            audio: None,
        }
    }
}

impl Sif {
    pub fn insert_disc(&mut self, disc: crate::disc::Disc) {
        self.cdvd.insert(disc);
        self.iop.insert_disc(self.cdvd.disc().clone());
    }

    pub fn set_audio_buffer(&mut self, buffer: Arc<AudioBuffer>) {
        self.iop.set_audio_buffer(buffer.clone());
        self.audio = Some(buffer);
    }

    /// `SifGetReg(reg)`. Registers that do not exist read as 0.
    pub fn get_reg(&self, reg: u32) -> u32 {
        match reg {
            MSCOM => self.mscom,
            SMCOM => IOP_CMD_BUFFER,
            MSFLAG => self.msflag,
            SMFLAG => self.smflag,
            _ => self.system_reg(reg).map_or(0, |i| self.system[i]),
        }
    }

    /// `SifSetReg(reg, value)`. SMCOM belongs to the IOP and ignores writes.
    pub fn set_reg(&mut self, reg: u32, value: u32) {
        match reg {
            MSCOM => self.mscom = value,
            // Writing a 1 sets an MSFLAG bit and clears an SMFLAG bit.
            MSFLAG => self.msflag |= value,
            SMFLAG => self.smflag = (self.smflag & !value) | BOOTED,
            _ => {
                if let Some(i) = self.system_reg(reg) {
                    self.system[i] = value;
                }
            }
        }
    }

    fn system_reg(&self, reg: u32) -> Option<usize> {
        let i = (reg & !SYSTEM) as usize;
        (reg & SYSTEM != 0 && i < SYSTEM_COUNT).then_some(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iop_has_booted() {
        // What `sceSifInitCmd` waits for, then reads.
        let sif = Sif::default();
        assert_ne!(sif.get_reg(SMFLAG) & CMDINIT, 0);
        assert_eq!(sif.get_reg(SMCOM), IOP_CMD_BUFFER);
    }

    #[test]
    fn iop_reboots_instantly() {
        // `sceSifResetIop` clears BOOTEND; `sceSifSyncIop` waits for it again.
        let mut sif = Sif::default();
        sif.set_reg(SMFLAG, BOOTEND | 1);
        assert_eq!(sif.get_reg(SMFLAG), BOOTED);
    }

    #[test]
    fn system_registers() {
        let mut sif = Sif::default();
        assert_eq!(sif.get_reg(0x8000_0000), 0, "command library not initialised yet");
        sif.set_reg(0x8000_0000, IOP_CMD_BUFFER);
        sif.set_reg(0x8000_001F, 7);
        sif.set_reg(0x8000_0020, 9);
        assert_eq!(sif.get_reg(0x8000_0000), IOP_CMD_BUFFER);
        assert_eq!(sif.get_reg(0x8000_001F), 7);
        assert_eq!(sif.get_reg(0x8000_0020), 0, "no such register");
        assert_eq!(sif.get_reg(0x20), 0, "no such register");
    }

    #[test]
    fn hardware_registers() {
        let mut sif = Sif::default();
        sif.set_reg(MSCOM, 0x0036_1000);
        sif.set_reg(MSFLAG, 0x10);
        sif.set_reg(MSFLAG, 0x01);
        sif.set_reg(SMCOM, 0);
        assert_eq!(sif.get_reg(MSCOM), 0x0036_1000);
        assert_eq!(sif.get_reg(MSFLAG), 0x11);
        assert_eq!(sif.get_reg(SMCOM), IOP_CMD_BUFFER);
    }
}
