//! The EE memory map.
//!
//! | Address              | What                                  |
//! |----------------------|---------------------------------------|
//! | 0x0000_0000 (32 MB)  | Main RAM (also mirrored via KSEG0/1)   |
//! | 0x1000_0000          | EE hardware registers (DMAC, VIF, GIF, timers, INTC) |
//! | 0x1200_0000          | GS privileged registers               |
//! | 0x7000_0000 (16 KB)  | Scratchpad RAM                        |

use anyhow::{Result, ensure};
use std::sync::atomic::{AtomicU32, Ordering};

pub const RAM_SIZE: usize = 32 * 1024 * 1024;
pub const SCRATCHPAD_SIZE: usize = 16 * 1024;

pub struct Memory {
    ram: Box<[u8]>,
    scratchpad: Box<[u8]>,
}

/// Only the first ones: a game polling a register would fill the log.
fn log_unhandled(what: std::fmt::Arguments) {
    const MAX: u32 = 100;
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if LOGGED.load(Ordering::Relaxed) < MAX {
        let last = LOGGED.fetch_add(1, Ordering::Relaxed) + 1 == MAX;
        eprintln!("[mem] unhandled {what}{}", if last { " (further ones are not logged)" } else { "" });
    }
}

enum Region {
    Ram(usize),
    Scratchpad(usize),
    Hardware(u32),
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

impl Memory {
    pub fn new() -> Self {
        Memory { ram: vec![0; RAM_SIZE].into_boxed_slice(), scratchpad: vec![0; SCRATCHPAD_SIZE].into_boxed_slice() }
    }

    pub fn ram_ptr(&mut self) -> *mut u8 {
        self.ram.as_mut_ptr()
    }

    pub fn scratchpad_ptr(&mut self) -> *mut u8 {
        self.scratchpad.as_mut_ptr()
    }

    pub fn scratchpad_mut(&mut self) -> &mut [u8] {
        &mut self.scratchpad
    }

    /// Copy a segment into RAM and zero the rest of its in-memory size (.bss).
    pub fn load(&mut self, addr: u32, data: &[u8], mem_size: u32) -> Result<()> {
        let start = (addr & 0x1FFF_FFFF) as usize;
        let end = start + (mem_size as usize).max(data.len());
        ensure!(end <= RAM_SIZE, "segment 0x{addr:08X}+0x{mem_size:X} does not fit in RAM");
        self.ram[start..start + data.len()].copy_from_slice(data);
        self.ram[start + data.len()..end].fill(0);
        Ok(())
    }

    pub fn is_hardware(addr: u32) -> bool {
        matches!(Self::region(addr), Region::Hardware(_))
    }

    fn region(addr: u32) -> Region {
        if addr & 0xF000_0000 == 0x7000_0000 {
            return Region::Scratchpad((addr & 0x3FFF) as usize);
        }
        let phys = addr & 0x1FFF_FFFF; // strip KSEG0/KSEG1
        if (phys as usize) < RAM_SIZE { Region::Ram(phys as usize) } else { Region::Hardware(phys) }
    }

    fn bytes<const N: usize>(&self, addr: u32) -> [u8; N] {
        match Self::region(addr) {
            Region::Ram(o) if N <= RAM_SIZE - o => self.ram[o..o + N].try_into().unwrap(),
            Region::Scratchpad(o) if N <= SCRATCHPAD_SIZE - o => self.scratchpad[o..o + N].try_into().unwrap(),
            Region::Ram(_) | Region::Scratchpad(_) => [0; N],
            Region::Hardware(p) => {
                // TODO: route to dmac/vif/gif/timers/intc/gs.
                log_unhandled(format_args!("{N}-byte hardware read at 0x{p:08X}"));
                [0; N]
            }
        }
    }

    fn store<const N: usize>(&mut self, addr: u32, v: [u8; N]) {
        match Self::region(addr) {
            Region::Ram(o) if N <= RAM_SIZE - o => self.ram[o..o + N].copy_from_slice(&v),
            Region::Scratchpad(o) if N <= SCRATCHPAD_SIZE - o => self.scratchpad[o..o + N].copy_from_slice(&v),
            Region::Ram(_) | Region::Scratchpad(_) => {}
            Region::Hardware(p) => {
                // TODO: route to dmac/vif/gif/timers/intc/gs.
                log_unhandled(format_args!("{N}-byte hardware write at 0x{p:08X} = {v:02X?}"));
            }
        }
    }

    /// Direct borrow of `len` bytes when the range lies wholly in RAM or scratchpad.
    pub fn slice(&self, addr: u32, len: usize) -> Option<&[u8]> {
        match Self::region(addr) {
            Region::Ram(o) if len <= RAM_SIZE - o => Some(&self.ram[o..o + len]),
            Region::Scratchpad(o) if len <= SCRATCHPAD_SIZE - o => Some(&self.scratchpad[o..o + len]),
            _ => None,
        }
    }

    /// `len` bytes from `addr` on.
    pub fn read_bytes(&self, addr: u32, len: usize) -> Vec<u8> {
        match Self::region(addr) {
            Region::Ram(o) if len <= RAM_SIZE - o => self.ram[o..o + len].to_vec(),
            _ => (0..len as u32).map(|i| self.read8(addr.wrapping_add(i))).collect(),
        }
    }

    /// Stores `data` from `addr` on, as DMA into RAM would.
    pub fn write_bytes(&mut self, addr: u32, data: &[u8]) {
        match Self::region(addr) {
            Region::Ram(o) if data.len() <= RAM_SIZE - o => self.ram[o..o + data.len()].copy_from_slice(data),
            _ => {
                for (i, &b) in data.iter().enumerate() {
                    self.write8(addr.wrapping_add(i as u32), b);
                }
            }
        }
    }

    pub fn read8(&self, a: u32) -> u8 {
        u8::from_le_bytes(self.bytes(a))
    }
    pub fn read16(&self, a: u32) -> u16 {
        u16::from_le_bytes(self.bytes(a))
    }
    pub fn read32(&self, a: u32) -> u32 {
        u32::from_le_bytes(self.bytes(a))
    }
    pub fn read64(&self, a: u32) -> u64 {
        u64::from_le_bytes(self.bytes(a))
    }
    pub fn read128(&self, a: u32) -> u128 {
        u128::from_le_bytes(self.bytes(a))
    }
    pub fn write8(&mut self, a: u32, v: u8) {
        self.store(a, v.to_le_bytes())
    }
    pub fn write16(&mut self, a: u32, v: u16) {
        self.store(a, v.to_le_bytes())
    }
    pub fn write32(&mut self, a: u32, v: u32) {
        self.store(a, v.to_le_bytes())
    }
    pub fn write64(&mut self, a: u32, v: u64) {
        self.store(a, v.to_le_bytes())
    }
    pub fn write128(&mut self, a: u32, v: u128) {
        self.store(a, v.to_le_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kseg_mirrors_hit_same_ram() {
        let mut m = Memory::new();
        m.write32(0x0010_0000, 0xDEAD_BEEF);
        assert_eq!(m.read32(0x8010_0000), 0xDEAD_BEEF);
        assert_eq!(m.read32(0xA010_0000), 0xDEAD_BEEF);
    }

    #[test]
    fn scratchpad_is_separate() {
        let mut m = Memory::new();
        m.write32(0x7000_0010, 7);
        assert_eq!(m.read32(0x0000_0010), 0);
        assert_eq!(m.read32(0x7000_0010), 7);
    }

    #[test]
    fn quadwords_are_little_endian() {
        let mut m = Memory::new();
        m.write128(0x7000_0020, 0x0F0E_0D0C_0B0A_0908_0706_0504_0302_0100);
        assert_eq!(m.read64(0x7000_0020), 0x0706_0504_0302_0100);
        assert_eq!(m.read64(0x7000_0028), 0x0F0E_0D0C_0B0A_0908);
        assert_eq!(m.read128(0x7000_0020) >> 64, 0x0F0E_0D0C_0B0A_0908);
    }

    #[test]
    fn byte_runs_through_the_uncached_mirror() {
        let mut m = Memory::new();
        m.write_bytes(0x2010_0001, b"abc");
        assert_eq!(m.read_bytes(0x0010_0000, 5), b"\0abc\0");
        // Past the end of RAM: byte by byte, into hardware space.
        assert_eq!(m.read_bytes(RAM_SIZE as u32 - 1, 2), [0, 0]);
    }

    #[test]
    fn load_zeroes_bss() {
        let mut m = Memory::new();
        m.write8(0x0010_0004, 0xFF);
        m.load(0x0010_0000, &[1, 2, 3, 4], 8).unwrap();
        assert_eq!(m.read32(0x0010_0000), 0x0403_0201);
        assert_eq!(m.read8(0x0010_0004), 0);
    }
}

#[test]
fn crossing_memory_boundary_is_an_unmapped_access() {
    let mut m = Memory::new();
    for end in [RAM_SIZE as u32, 0x7000_4000, 0x8200_0000] {
        m.write32(end - 4, 123);
        m.write16(end - 1, 42);
        assert_eq!(m.read16(end - 1), 0);
        assert_eq!(m.read32(end - 4), 123);
        assert!(m.slice(end - 1, usize::MAX).is_none());
    }
}
