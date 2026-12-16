//! IOP memory: 2 MB of RAM, the 1 KB scratchpad, and hardware registers.
//! SPU2 registers (0x1F90_0000..0x1F90_0800) go straight to [`Spu2`]; other
//! hardware registers keep what was written to them, a word at a time, so
//! halves written apart read back together.

use crate::audio::Spu2;
use std::collections::{BTreeMap, BTreeSet};

pub const RAM_SIZE: usize = 2 << 20;
const SCRATCH: u32 = 0x1F80_0000;
const SCRATCH_SIZE: usize = 1024;
/// DMA channel registers: channels 0 to 6, then 7 to 13. MADR, BCR, CHCR.
const DMA_LOW: u32 = 0x1F80_1080;
const DMA_HIGH: u32 = 0x1F80_1500;
const BCR: u32 = 4;
const CHCR: u32 = 8;
/// CHCR: the transfer is running, and direction (1 = RAM to device).
const START: u32 = 1 << 24;
const TO_DEVICE: u32 = 1;
/// SPU2 register window (2 KB); LIBSD's out-of-range writes at 0x1F90_0B60+
/// fall outside this window and must not alias core 0.
const SPU2_START: u32 = 0x1F90_0000;
const SPU2_END: u32 = 0x1F90_0800;
/// The SPU2 cores' DMA channels.
const SPU2_DMA: [u32; 2] = [4, 7];

pub struct Memory {
    ram: Box<[u8]>,
    scratch: [u8; SCRATCH_SIZE],
    pub spu2: Spu2,
    /// Hardware registers by the physical address of their word.
    registers: BTreeMap<u32, u32>,
    /// DMA channels started, as bits.
    pub(super) dma_started: u32,
    logged: BTreeSet<u32>,
}

impl Default for Memory {
    fn default() -> Self {
        Memory {
            ram: vec![0; RAM_SIZE].into_boxed_slice(),
            scratch: [0; SCRATCH_SIZE],
            spu2: Spu2::default(),
            registers: BTreeMap::new(),
            dma_started: 0,
            logged: BTreeSet::new(),
        }
    }
}

/// Where an address goes, with the segment bits dropped.
enum At {
    Ram(usize),
    Scratch(usize),
    Register(u32),
}

/// The DMA channel whose CHCR is at `r`.
fn dma_channel(r: u32) -> Option<u32> {
    let (base, first) = if r >= DMA_HIGH { (DMA_HIGH, 7) } else { (DMA_LOW, 0) };
    let off = r.checked_sub(base)?;
    (off % 16 == CHCR && off / 16 < 7).then_some(first + off / 16)
}

fn dma_registers(ch: u32) -> u32 {
    if ch < 7 { DMA_LOW + 16 * ch } else { DMA_HIGH + 16 * (ch - 7) }
}

fn at(addr: u32) -> At {
    let phys = addr & 0x1FFF_FFFF;
    if phys < 0x0080_0000 {
        At::Ram(phys as usize % RAM_SIZE)
    } else if (SCRATCH..SCRATCH + SCRATCH_SIZE as u32).contains(&phys) {
        At::Scratch((phys - SCRATCH) as usize)
    } else {
        At::Register(phys)
    }
}

impl Memory {
    /// The instruction at `addr`, which is in RAM.
    pub fn fetch(&self, addr: u32) -> u32 {
        let a = (addr & 0x1F_FFFC) as usize;
        u32::from_le_bytes(self.ram[a..a + 4].try_into().unwrap())
    }

    pub fn read<const N: usize>(&mut self, addr: u32) -> u32 {
        let mut bytes = [0; 4];
        match at(addr) {
            At::Ram(a) if a + N <= RAM_SIZE => bytes[..N].copy_from_slice(&self.ram[a..a + N]),
            At::Scratch(a) if a + N <= SCRATCH_SIZE => bytes[..N].copy_from_slice(&self.scratch[a..a + N]),
            At::Register(r) => return self.register(r, N, None),
            _ => {}
        }
        u32::from_le_bytes(bytes)
    }

    pub fn write<const N: usize>(&mut self, addr: u32, value: u32) {
        let bytes = value.to_le_bytes();
        match at(addr) {
            At::Ram(a) if a + N <= RAM_SIZE => self.ram[a..a + N].copy_from_slice(&bytes[..N]),
            At::Scratch(a) if a + N <= SCRATCH_SIZE => self.scratch[a..a + N].copy_from_slice(&bytes[..N]),
            At::Register(r) => {
                self.register(r, N, Some(value));
            }
            _ => {}
        }
    }

    /// DMA channels started since the last call, as bits.
    pub fn take_dma_started(&mut self) -> u32 {
        std::mem::take(&mut self.dma_started)
    }

    /// The SPU2 core (0 or 1) that DMA channel `ch` serves, if any.
    pub fn spu2_core(ch: u32) -> Option<usize> {
        SPU2_DMA.iter().position(|&c| c == ch)
    }

    /// IOP RAM address for DMA channel `ch` (MADR).
    pub fn dma_addr(&self, ch: u32) -> u32 {
        self.load(dma_registers(ch), 4) & 0x1F_FFFF
    }

    /// Direction of DMA channel `ch`: true for RAM -> device, false for device -> RAM.
    pub fn dma_to_device(&self, ch: u32) -> bool {
        self.load(dma_registers(ch) + CHCR, 4) & TO_DEVICE != 0
    }

    /// What channel `ch` moves: BCR's block size, in words, times its count.
    pub fn dma_bytes(&self, ch: u32) -> u32 {
        let bcr = self.load(dma_registers(ch) + BCR, 4);
        4 * (bcr & 0xFFFF).max(1) * (bcr >> 16).max(1)
    }

    /// Channel `ch` feeds an SPU2 core that plays what it sends as it comes.
    pub fn spu2_auto_dma(&self, ch: u32) -> bool {
        Self::spu2_core(ch).is_some_and(|core| self.spu2.is_auto_dma(core))
    }

    /// Channel `ch` has not been stopped since it started.
    pub fn dma_running(&self, ch: u32) -> bool {
        self.load(dma_registers(ch) + CHCR, 4) & START != 0
    }

    pub fn end_dma(&mut self, ch: u32) {
        let chcr = dma_registers(ch) + CHCR;
        self.store(chcr, 4, self.load(chcr, 4) & !START);
        if let Some(core) = Self::spu2_core(ch) {
            self.spu2.end_dma(core);
        }
    }

    fn register(&mut self, r: u32, n: usize, write: Option<u32>) -> u32 {
        if (SPU2_START..SPU2_END).contains(&r) {
            return self.spu2_register(r - SPU2_START, n, write);
        }
        if self.logged.insert(r) {
            let what = if write.is_some() { "written" } else { "read" };
            eprintln!("[iop] hardware register 0x{r:08X} first {what}");
        }
        let Some(v) = write else { return self.load(r, n) };
        self.store(r, n, v);
        if let Some(ch) = dma_channel(r).filter(|_| v & START != 0) {
            self.dma_started |= 1 << ch;
        }
        v
    }

    fn spu2_register(&mut self, off: u32, n: usize, write: Option<u32>) -> u32 {
        match (write, n) {
            (None, 2) => u32::from(self.spu2.read16(off)),
            (None, 4) => u32::from(self.spu2.read16(off)) | (u32::from(self.spu2.read16(off + 2)) << 16),
            (None, 1) => (u32::from(self.spu2.read16(off & !1)) >> (8 * (off & 1))) & 0xFF,
            (Some(v), 2) => {
                self.spu2.write16(off, v as u16);
                v
            }
            (Some(v), 4) => {
                self.spu2.write16(off, v as u16);
                self.spu2.write16(off + 2, (v >> 16) as u16);
                v
            }
            (Some(v), 1) => {
                let shift = 8 * (off & 1);
                let cur = self.spu2.read16(off & !1);
                let next = (cur & !(0xFF << shift)) | (((v & 0xFF) as u16) << shift);
                self.spu2.write16(off & !1, next);
                v
            }
            _ => 0,
        }
    }

    fn load(&self, r: u32, n: usize) -> u32 {
        let word = self.registers.get(&(r & !3)).copied().unwrap_or(0);
        (word >> (8 * (r & 3))) & mask(n)
    }

    fn store(&mut self, r: u32, n: usize, v: u32) {
        let shift = 8 * (r & 3);
        let m = mask(n) << shift;
        let word = self.registers.entry(r & !3).or_default();
        *word = (*word & !m) | ((v << shift) & m);
    }

    pub fn read_bytes(&self, addr: u32, len: usize) -> Vec<u8> {
        (0..len as u32).map(|k| self.ram[((addr + k) & 0x1F_FFFF) as usize]).collect()
    }

    pub fn write_bytes(&mut self, addr: u32, data: &[u8]) {
        for (k, &b) in data.iter().enumerate() {
            self.ram[((addr as usize) + k) & (RAM_SIZE - 1)] = b;
        }
    }

    /// The NUL-terminated string at `addr`, at most `max` bytes.
    pub fn string(&self, addr: u32, max: usize) -> String {
        let bytes: Vec<u8> =
            (0..max as u32).map(|k| self.ram[((addr + k) & 0x1F_FFFF) as usize]).take_while(|&b| b != 0).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn read32(&self, addr: u32) -> u32 {
        let a = (addr & 0x1F_FFFC) as usize;
        u32::from_le_bytes(self.ram[a..a + 4].try_into().unwrap())
    }

    pub fn write32(&mut self, addr: u32, value: u32) {
        let a = (addr & 0x1F_FFFC) as usize;
        self.ram[a..a + 4].copy_from_slice(&value.to_le_bytes());
    }
}

fn mask(n: usize) -> u32 {
    if n >= 4 { u32::MAX } else { (1 << (8 * n)) - 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_written_apart_read_back_together() {
        let mut mem = Memory::default();
        mem.write::<2>(0x1F80_1504, 0x10);
        mem.write::<2>(0x1F80_1506, 0x8);
        assert_eq!(mem.read::<4>(0x1F80_1504), 0x0008_0010);
        assert_eq!(mem.read::<2>(0x1F80_1506), 0x8);
        assert_eq!(mem.dma_bytes(7), 4 * 0x10 * 8);
    }

    #[test]
    fn dma_runs_until_it_ends() {
        let mut mem = Memory::default();
        mem.write::<4>(0x1F80_10C0, 0x1000);
        mem.write::<4>(0xBF80_10C8, 0x0100_0201);
        mem.write::<4>(0x1F80_1508, 0x0100_0201);
        assert_eq!(mem.take_dma_started(), 1 << 4 | 1 << 7);
        assert_eq!(mem.take_dma_started(), 0);
        assert_eq!(mem.read::<4>(0x1F80_10C8), 0x0100_0201, "running");
        assert!(mem.dma_running(4));
        mem.end_dma(4);
        assert!(!mem.dma_running(4));
        assert_eq!(mem.read::<4>(0x1F80_10C8), 0x0000_0201);
        mem.write::<4>(0x1F80_10C8, 0x201);
        assert_eq!(mem.take_dma_started(), 0, "not started");
    }

    #[test]
    fn spu2_cores_say_when_their_transfer_is_done() {
        let mut mem = Memory::default();
        mem.write::<2>(0x1F90_059A, 0x20);
        assert_eq!(mem.read::<2>(0x1F90_0744), 0x20);
        mem.end_dma(7);
        assert_eq!(mem.read::<2>(0x1F90_0744), 0xA0);
        assert_eq!(mem.read::<2>(0x1F90_0344), 0, "the other core");
        mem.write::<2>(0x1F90_059A, 0);
        assert_eq!(mem.read::<2>(0x1F90_0744), 0);
        assert!(!mem.spu2_auto_dma(7));
        mem.write::<2>(0x1F90_05B0, 2);
        assert!(mem.spu2_auto_dma(7));
        assert!(!mem.spu2_auto_dma(4), "core 0's bit is clear");
    }
}
