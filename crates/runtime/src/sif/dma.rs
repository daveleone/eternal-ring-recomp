//! `SifSetDma`: copies from EE memory to IOP memory (SIF1).
//!
//! Commands from the SDK's command library land in the IOP's command buffer,
//! and are acted on at once. Anything else goes to IOP memory.

use super::{IOP_CMD_BUFFER, Sif};
use crate::iop::Iop;
use crate::mem::Memory;
use std::collections::BTreeSet;

/// One `sceSifDmaData` entry: source (EE), destination (IOP), size, mode.
const ENTRY_SIZE: u32 = 16;
/// Offset of the command number in a command's header (`sceSifCmdHdr`).
const HEADER_COMMAND: u32 = 8;
/// `sceSifResetIop`'s command: the IOP starts again with no modules.
const RESET: u32 = 0x8000_0003;

#[derive(Debug, Default)]
pub struct Dma {
    last_id: u32,
    /// Commands already logged.
    logged: BTreeSet<u32>,
}

impl Sif {
    /// `SifSetDma(list, count)`: every transfer is done when it returns.
    /// Returns the transfer's id, never 0 (0 means the queue was full).
    pub fn set_dma(&mut self, mem: &Memory, list: u32, count: u32) -> u32 {
        for i in 0..count {
            let entry = list + i * ENTRY_SIZE;
            let (src, dest, size) = (mem.read32(entry), mem.read32(entry + 4), mem.read32(entry + 8));
            if dest != IOP_CMD_BUFFER {
                self.iop.write(dest, &mem.read_bytes(src, size as usize));
                continue;
            }
            let command = mem.read32(src + HEADER_COMMAND);
            if command == RESET {
                self.iop = Iop::default();
                self.iop.insert_disc(self.cdvd.disc().clone());
                if let Some(audio) = &self.audio {
                    self.iop.set_audio_buffer(audio.clone());
                }
            }
            if self.dma.logged.insert(command) {
                eprintln!("[sif] IOP command 0x{command:08X} ({}): done", command_name(command));
            }
        }
        self.dma.last_id = self.dma.last_id.wrapping_add(1).max(1);
        self.dma.last_id
    }

    /// `SifDmaStat(id)`: negative once the transfer is done, which it always is.
    pub fn dma_stat(&self, _id: u32) -> i32 {
        -1
    }
}

fn command_name(command: u32) -> &'static str {
    match command {
        0x8000_0000 => "change EE buffer",
        0x8000_0001 => "set software register",
        0x8000_0002 => "init",
        0x8000_0003 => "reset",
        0x8000_0008 => "RPC end",
        0x8000_0009 => "RPC bind",
        0x8000_000A => "RPC call",
        0x8000_000C => "RPC get data",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfers_finish_at_once_with_nonzero_ids() {
        let mut mem = Memory::new();
        let mut sif = Sif::default();
        // `sceSifResetIop`: one transfer of the reset command.
        mem.write32(0x0001_0000, 0x01B7_65C0);
        mem.write32(0x0001_0004, IOP_CMD_BUFFER);
        mem.write32(0x0001_0008, 104);
        mem.write32(0x01B7_65C0 + HEADER_COMMAND, 0x8000_0003);
        let a = sif.set_dma(&mem, 0x0001_0000, 1);
        let b = sif.set_dma(&mem, 0x0001_0000, 1);
        assert!(a != 0 && b != 0 && a != b);
        assert!(sif.dma_stat(a) < 0);

        sif.dma.last_id = u32::MAX;
        assert_eq!(sif.set_dma(&mem, 0x0001_0000, 0), 1, "0 is skipped");
    }

    #[test]
    fn iop_reset_preserves_audio_buffer() {
        let mut mem = Memory::new();
        let mut sif = Sif::default();
        let buffer = std::sync::Arc::new(crate::audio::buffer::AudioBuffer::default());
        sif.set_audio_buffer(buffer.clone());
        mem.write32(0x0001_0000, 0x01B7_65C0);
        mem.write32(0x0001_0004, IOP_CMD_BUFFER);
        mem.write32(0x0001_0008, 104);
        mem.write32(0x01B7_65C0 + HEADER_COMMAND, RESET);
        sif.set_dma(&mem, 0x0001_0000, 1);
        sif.iop.run(crate::iop::CLOCK_HZ / 60);
        assert!(!buffer.is_empty(), "SPU2 output should still reach the audio buffer after IOP reset");
    }
}
