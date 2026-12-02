//! High-level replacement for the PS2 EE kernel.
//!
//! The game calls the kernel through SYSCALL with the call number in $v1 and
//! arguments in $a0-$a3. Instead of running Sony's kernel we implement the
//! calls the game actually uses: threads, semaphores, interrupt handlers
//! (notably the vsync handler), and memory setup.

use crate::{Ctx, mem::Memory};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Kernel {
    /// How many times each unimplemented syscall was hit, for the log.
    unknown: BTreeMap<i32, u64>,
}

const V0: usize = 2;
const V1: usize = 3;

impl Kernel {
    #[allow(clippy::match_single_binding)] // arms get added per syscall
    pub fn syscall(&mut self, ctx: &mut Ctx, _mem: &mut Memory) {
        // Syscall numbers are signed: negative numbers are the interrupt-safe "i" variants.
        let num = ctx.gpr[V1].lo as u32 as i32;
        let result: i64 = match num {
            // Filled in as the game reaches each call. See docs/progress.md.
            _ => {
                let count = self.unknown.entry(num).or_default();
                *count += 1;
                if *count == 1 {
                    eprintln!("[kernel] unimplemented syscall {num} (0x{:X}) at 0x{:08X}", num as u32, ctx.pc);
                }
                0
            }
        };
        ctx.gpr[V0].lo = result as u64;
    }
}
