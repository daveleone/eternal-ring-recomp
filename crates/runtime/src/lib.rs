//! The PS2 environment that the recompiled game code runs inside.
//!
//! The generated C code holds no state of its own: every register lives in
//! [`Ctx`], and anything that is not plain RAM access goes through the
//! `rt_*` functions in [`ffi`]. This crate implements those functions.

pub mod audio;
pub mod ctx;
pub mod dmac;
pub mod ffi;
pub mod fmv;
pub mod gif;
pub mod gs;
pub mod kernel;
pub mod mem;
pub mod sif;
pub mod vif;
pub mod vu;

pub use ctx::Ctx;

use anyhow::{Context, Result};
use mem::Memory;
use std::time::{Duration, Instant};

/// EE core clock.
const EE_CLOCK_HZ: u128 = 294_912_000;

/// A translated function: takes the CPU context, returns when the original returned.
pub type RecompFn = unsafe extern "C" fn(*mut Ctx);

/// One entry of the function table the generated code exports, sorted by address.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FuncEntry {
    pub addr: u32,
    pub func: RecompFn,
}

pub struct Runtime {
    pub mem: Memory,
    funcs: Vec<FuncEntry>,
    pub kernel: kernel::Kernel,
    pub sif: sif::Sif,
    started: Instant,
}

impl Runtime {
    /// `boot_path` is the game's `argv[0]`: the BOOT2 path from SYSTEM.CNF.
    pub fn new(funcs: &[FuncEntry], boot_path: &str) -> Self {
        let mut funcs = funcs.to_vec();
        funcs.sort_by_key(|f| f.addr);
        Runtime {
            mem: Memory::new(),
            funcs,
            kernel: kernel::Kernel::new(boot_path),
            sif: sif::Sif::default(),
            started: Instant::now(),
        }
    }

    /// Load the executable's segments into RAM. Code is already translated;
    /// data and .bss still have to be in memory exactly as on the PS2.
    pub fn load_elf(&mut self, elf: &formats::elf::Elf) -> Result<()> {
        for seg in &elf.segments {
            self.mem.load(seg.vaddr, &seg.data, seg.mem_size).context("loading ELF segment")?;
        }
        Ok(())
    }

    pub fn lookup(&self, addr: u32) -> Option<RecompFn> {
        self.funcs.binary_search_by_key(&addr, |f| f.addr).ok().map(|i| self.funcs[i].func)
    }

    /// EE cycles since the runtime was created, wrapping like the 32-bit Count register.
    pub fn cycles(&self) -> u32 {
        cycles_in(self.started.elapsed())
    }

    /// Run the game from `entry`. Returns only if the game exits.
    pub fn run(&mut self, entry: u32) -> Result<()> {
        let func =
            self.lookup(entry).with_context(|| format!("no translated function at entry point 0x{entry:08X}"))?;
        let mut ctx = Box::new(Ctx::new());
        ctx.ram = self.mem.ram_ptr();
        ctx.scratchpad = self.mem.scratchpad_ptr();
        ctx.rt = self as *mut Runtime as *mut core::ffi::c_void;
        ctx.pc = entry;
        // SAFETY: `ctx` is a valid, exclusively owned context whose pointers
        // stay valid for the whole call (self outlives it).
        unsafe { func(&mut *ctx) };
        Ok(())
    }
}

fn cycles_in(elapsed: Duration) -> u32 {
    (elapsed.as_nanos() * EE_CLOCK_HZ / 1_000_000_000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_count_at_the_ee_clock_and_wrap() {
        assert_eq!(cycles_in(Duration::from_millis(1)), 294_912);
        assert_eq!(cycles_in(Duration::from_secs(1)), 294_912_000);
        // 2^32 cycles take about 14.56 s.
        assert_eq!(cycles_in(Duration::from_secs(15)), (15 * 294_912_000u64 - (1 << 32)) as u32);
    }
}
