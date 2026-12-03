//! The PS2 environment that the recompiled game code runs inside.
//!
//! The generated C code holds no state of its own: every register lives in
//! [`Ctx`], and anything that is not plain RAM access goes through the
//! `rt_*` functions in [`ffi`]. This crate implements those functions.

pub mod audio;
pub mod ctx;
pub mod disc;
pub mod dmac;
pub mod ffi;
pub mod fmv;
pub mod gif;
pub mod gs;
pub mod hooks;
pub mod intc;
pub mod kernel;
pub mod mem;
mod registers;
pub mod sif;
pub mod tty;
pub mod video;
pub mod vif;
pub mod vu;

pub use ctx::Ctx;

use anyhow::{Context, Result};
use mem::Memory;
use std::collections::VecDeque;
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

/// One entry of the generated hook table: a game function the runtime replaces.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HookEntry {
    pub addr: u32,
    /// NUL-terminated name of the runtime's implementation ([`hooks::find`]).
    pub name: *const core::ffi::c_char,
}

/// A game function the runtime calls with one argument when a hook returns,
/// as the kernel calls an interrupt handler: SIF RPC end functions, and
/// library setup a hook leaves to the game's own code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Callback {
    pub func: u32,
    pub arg: u32,
}

pub struct Runtime {
    pub mem: Memory,
    funcs: Vec<FuncEntry>,
    /// By index in the generated hook table.
    hooks: Vec<hooks::Hook>,
    pub kernel: kernel::Kernel,
    pub intc: intc::Intc,
    pub video: video::Video,
    pub sif: sif::Sif,
    pub tty: tty::Tty,
    /// Queued by hooks; run when the hook returns.
    callbacks: VecDeque<Callback>,
    started: Instant,
}

impl Runtime {
    /// `hooks` are the generated table's `(address, name)` pairs, in its
    /// order. `boot_path` is the game's `argv[0]`: the BOOT2 path from SYSTEM.CNF.
    pub fn new(funcs: &[FuncEntry], hooks: &[(u32, &str)], boot_path: &str) -> Result<Self> {
        let mut funcs = funcs.to_vec();
        funcs.sort_by_key(|f| f.addr);
        let hooks = hooks
            .iter()
            .map(|&(addr, name)| {
                hooks::find(name).with_context(|| {
                    format!("the config hooks 0x{addr:08X} to `{name}`, which the runtime does not implement")
                })
            })
            .collect::<Result<_>>()?;
        Ok(Runtime {
            mem: Memory::new(),
            funcs,
            hooks,
            kernel: kernel::Kernel::new(boot_path),
            intc: intc::Intc::default(),
            video: video::Video::default(),
            sif: sif::Sif::default(),
            tty: tty::Tty::default(),
            callbacks: VecDeque::new(),
            started: Instant::now(),
        })
    }

    pub fn hook(&self, index: u32) -> Option<hooks::Hook> {
        self.hooks.get(index as usize).copied()
    }

    /// Calls `func(arg)` when the running hook returns, before the game goes on.
    pub fn queue_callback(&mut self, func: u32, arg: u32) {
        self.callbacks.push_back(Callback { func, arg });
    }

    pub fn next_callback(&mut self) -> Option<Callback> {
        self.callbacks.pop_front()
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
