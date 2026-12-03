//! High-level replacement for the PS2 EE kernel.
//!
//! The game calls the kernel through SYSCALL with the call number in $v1 and
//! arguments in $a0-$a3 (and $t0). Instead of running Sony's kernel we
//! implement the calls the game actually uses: threads, semaphores,
//! interrupt handlers (notably the vsync handler), and memory setup.
//! Negative call numbers are the variants interrupt handlers use.

mod interrupts;
mod names;
mod startup;
pub mod threads;

pub use interrupts::{Handler, Handlers};
pub use names::name;
pub use startup::MainThread;

use crate::Ctx;
use crate::ctx::reg::{A0, V1};
use crate::mem::{Memory, RAM_SIZE};
use crate::sif::Sif;
use crate::video::Video;
use std::collections::BTreeMap;

pub struct Kernel {
    /// The game's `argv`: the BOOT2 path from SYSTEM.CNF, as when booted from disc.
    argv: Vec<String>,
    /// Set up by the startup code (`SetupThread`).
    pub main_thread: Option<MainThread>,
    pub threads: threads::Threads,
    /// Handlers by INTC cause.
    pub intc: Handlers,
    /// Handlers by DMA channel.
    pub dmac: Handlers,
    /// How many times each unimplemented syscall was hit, for the log.
    unknown: BTreeMap<i32, u64>,
}

impl Kernel {
    pub fn new(boot_path: &str) -> Self {
        Kernel {
            argv: vec![boot_path.to_string()],
            main_thread: None,
            threads: threads::Threads::default(),
            intc: Handlers::default(),
            dmac: Handlers::default(),
            unknown: BTreeMap::new(),
        }
    }

    pub fn syscall(&mut self, ctx: &mut Ctx, mem: &mut Memory, sif: &mut Sif, video: &mut Video) {
        let num = ctx.gpr[V1].lo as u32 as i32;
        // $a0-$a3, then $t0.
        let arg: [u32; 5] = std::array::from_fn(|i| ctx.gpr[A0 + i].lo as u32);
        let result: i32 = match num {
            2 => {
                video.set_crt(arg[1]);
                0
            }
            16 => {
                eprintln!("[kernel] INTC handler 0x{:08X} for {}", arg[1], crate::intc::cause_name(arg[0]));
                self.intc.add(arg[0], arg[1], arg[2], arg[3])
            }
            17 => self.intc.remove(arg[0], arg[1] as i32),
            18 => {
                eprintln!("[kernel] DMAC handler 0x{:08X} for {}", arg[1], crate::dmac::channel_name(arg[0]));
                self.dmac.add(arg[0], arg[1], arg[2], arg[3])
            }
            19 => self.dmac.remove(arg[0], arg[1] as i32),
            20 | -26 => self.intc.enable(arg[0]),
            21 | -27 => self.intc.disable(arg[0]),
            22 | -28 => self.dmac.enable(arg[0]),
            23 | -29 => self.dmac.disable(arg[0]),
            32 => self.threads.create(mem, arg[0]),
            33 => self.threads.delete(arg[0]),
            34 => {
                let started = self.threads.start(arg[0], arg[1]);
                if let Some(t) = self.threads.get(arg[0]).filter(|_| started > 0) {
                    eprintln!("[kernel] thread {} starts at 0x{:08X}, priority {}", arg[0], t.entry, t.priority);
                }
                started
            }
            35 => self.threads.exit_current(false),
            36 => self.threads.exit_current(true),
            37 | -38 => self.threads.terminate(arg[0]),
            41 | -42 => self.threads.change_priority(arg[0], arg[1]),
            43 | -44 => self.threads.rotate(arg[0]),
            45 | -46 => self.threads.release_wait(arg[0]),
            47 | -47 => self.threads.id(),
            48 | -49 => self.threads.refer(mem, arg[0], arg[1]),
            50 => self.threads.sleep(),
            51 | -52 => self.threads.wakeup(arg[0]),
            53 | -54 => self.threads.cancel_wakeup(arg[0]),
            55 | -56 => self.threads.suspend(arg[0]),
            57 | -58 => self.threads.resume(arg[0]),
            60 => {
                let argv: Vec<&str> = self.argv.iter().map(String::as_str).collect();
                let (main, sp) = startup::setup(mem, arg, &argv);
                self.threads.set_main_stack(main.gp, main.stack_base, main.stack_top - main.stack_base);
                self.main_thread = Some(main);
                sp as i32
            }
            61 => startup::setup_heap(self.main_thread_or_default(), arg[0], arg[1]) as i32,
            62 => self.main_thread_or_default().heap_end as i32,
            64 => self.threads.create_sema(mem, arg[0]),
            65 => self.threads.delete_sema(arg[0]),
            66 | -67 => self.threads.signal_sema(arg[0]),
            68 => self.threads.wait_sema(arg[0]),
            69 | -70 => self.threads.poll_sema(arg[0]),
            71 | -72 => self.threads.refer_sema(mem, arg[0], arg[1]),
            // The caches are not emulated.
            100 | -104 => 0,
            // SifStopDma, SifSetDChain: stop the SIF0 DMA channel, point it at
            // the EE's command buffer. The IOP's modules are replaced, so
            // nothing arrives by DMA.
            107 | 120 | -120 => 0,
            112 | -112 => video.imr as i32,
            113 | -113 => std::mem::replace(&mut video.imr, arg[0]) as i32,
            115 => {
                video.set_vsync_flag(arg[0], arg[1]);
                0
            }
            118 | -118 => sif.dma_stat(arg[0]),
            119 | -119 => sif.set_dma(mem, arg[0], arg[1]) as i32,
            121 => {
                sif.set_reg(arg[0], arg[1]);
                0
            }
            122 => sif.get_reg(arg[0]) as i32,
            127 => RAM_SIZE as i32,
            _ => {
                let count = self.unknown.entry(num).or_default();
                *count += 1;
                if *count == 1 {
                    eprintln!(
                        "[kernel] unimplemented syscall {num} (0x{:X}, {}) at 0x{:08X}",
                        num as u32,
                        name(num),
                        ctx.pc
                    );
                }
                0
            }
        };
        ctx.set_return(result);
    }

    /// A game that calls `SetupHeap` first gets a stack-less main thread.
    fn main_thread_or_default(&mut self) -> &mut MainThread {
        self.main_thread.get_or_insert(MainThread {
            gp: 0,
            stack_base: RAM_SIZE as u32,
            stack_top: RAM_SIZE as u32,
            root: 0,
            heap_start: 0,
            heap_end: RAM_SIZE as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::reg::{T0, V0};

    struct Machine {
        kernel: Kernel,
        ctx: Ctx,
        mem: Memory,
        sif: Sif,
        video: Video,
    }

    impl Machine {
        fn new() -> Self {
            Machine {
                kernel: Kernel::new(r"cdrom0:\SLUS_200.15;1"),
                ctx: Ctx::new(),
                mem: Memory::new(),
                sif: Sif::default(),
                video: Video::default(),
            }
        }

        /// Returns $v0 as the game sees it (64 bits).
        fn syscall(&mut self, num: i32, args: &[u32]) -> u64 {
            self.ctx.gpr[V1].lo = num as u64;
            for (i, &a) in args.iter().enumerate() {
                self.ctx.gpr[A0 + i].lo = u64::from(a);
            }
            self.kernel.syscall(&mut self.ctx, &mut self.mem, &mut self.sif, &mut self.video);
            self.ctx.gpr[V0].lo
        }
    }

    #[test]
    fn startup_code_gets_a_stack_heap_and_arguments() {
        // What this game's crt0 passes.
        let mut m = Machine::new();
        let sp = m.syscall(60, &[0x0036_0B70, u32::MAX, 0x0010_0000, 0x0035_C580, 0x0010_00B8]);
        assert!(sp > 0x01F0_0000 && sp < RAM_SIZE as u64, "sp 0x{sp:X}");
        assert_eq!(m.mem.read32(0x0035_C580), 1, "argc");

        let heap_end = m.syscall(61, &[0x01B7_BAA0, u32::MAX]);
        assert_eq!(heap_end, 0x01F0_0000);
        assert_eq!(m.syscall(62, &[]), heap_end);
        let main = m.kernel.main_thread.as_ref().unwrap();
        assert_eq!((main.gp, main.root, main.heap_start), (0x0036_0B70, 0x0010_00B8, 0x01B7_BAA0));
    }

    #[test]
    fn fifth_argument_is_t0() {
        let mut m = Machine::new();
        m.ctx.gpr[T0].lo = 0x0010_00B8;
        m.syscall(60, &[0, u32::MAX, 0x1000, 0]);
        assert_eq!(m.kernel.main_thread.unwrap().root, 0x0010_00B8);
    }

    #[test]
    fn dma_handlers() {
        let mut m = Machine::new();
        let id = m.syscall(18, &[5, 0x001C_0000, 0, 0x1234]);
        assert!(id > 0);
        assert_eq!(m.syscall(22, &[5]), 1);
        assert_eq!(m.syscall(-28, &[5]), 0, "already enabled");
        assert!(m.kernel.dmac.is_enabled(5));
        assert_eq!(m.kernel.dmac.list[0].arg, 0x1234);
        assert_eq!(m.syscall(19, &[5, id as u32]), id);
        assert!(m.kernel.intc.list.is_empty());
    }

    #[test]
    fn sif_registers() {
        let mut m = Machine::new();
        assert_eq!(m.syscall(122, &[4]) & 0x2_0000, 0x2_0000, "IOP commands ready");
        m.syscall(121, &[0x8000_0001, 0x01B7_6758]);
        assert_eq!(m.syscall(122, &[0x8000_0001]), 0x01B7_6758);
        assert_eq!(m.syscall(120, &[]), 0);
    }

    #[test]
    fn sif_dma_is_done_at_once() {
        let mut m = Machine::new();
        let id = m.syscall(119, &[0x0001_0000, 0]);
        assert_ne!(id, 0);
        assert_eq!(m.syscall(118, &[id as u32]), u64::MAX);
    }

    #[test]
    fn video_calls() {
        let mut m = Machine::new();
        assert_eq!(m.syscall(113, &[0xFF00]), 0x7F00);
        assert_eq!(m.syscall(112, &[]), 0xFF00);
        assert_eq!(m.syscall(-113, &[0xFD00]), 0xFF00);
        m.syscall(2, &[1, 3, 0]);
        assert_eq!(m.video.standard(), crate::video::Standard::Pal);
        m.syscall(115, &[0x1000, 0x1008]);
        m.video.update(std::time::Duration::from_millis(25), &mut m.mem);
        assert_eq!(m.mem.read32(0x1000), 1);
    }

    /// Each call and its interrupt variant reach the same code.
    #[test]
    fn thread_and_semaphore_calls() {
        let mut m = Machine::new();
        m.kernel.threads.set_current(Some(threads::MAIN));
        assert_eq!(m.syscall(47, &[]), 1, "GetThreadId");
        assert_eq!(m.syscall(-47, &[]), 1);
        m.mem.write32(0x1000 + 8, 0);
        let sema = m.syscall(64, &[0x1000]) as u32;
        assert_eq!(m.syscall(-67, &[sema]), u64::from(sema), "iSignalSema");
        assert_eq!(m.syscall(-70, &[sema]), u64::from(sema), "iPollSema");
        assert_eq!(m.syscall(69, &[sema]), u64::MAX, "count used up");
        m.syscall(66, &[sema]);
        assert_eq!(m.syscall(68, &[sema]), u64::from(sema), "WaitSema without waiting");
        assert!(!m.kernel.threads.must_switch());
        assert_eq!(m.syscall(-49, &[0, 0]), 1, "iReferThreadStatus: running");
        assert_eq!(m.syscall(41, &[0, 5]), 0, "ChangeThreadPriority returns the old one");
        assert_eq!(m.syscall(43, &[5]), 5);
        assert_eq!(m.syscall(65, &[sema]), u64::from(sema));
        assert_eq!(m.syscall(66, &[sema]), u64::MAX, "deleted");
    }

    #[test]
    fn failures_are_negative_64_bit_values() {
        let mut m = Machine::new();
        assert_eq!(m.syscall(16, &[99, 0x0010_0000, 0, 0]), u64::MAX);
    }

    #[test]
    fn unimplemented_syscalls_return_zero() {
        let mut m = Machine::new();
        m.ctx.gpr[V0].lo = 5;
        assert_eq!(m.syscall(1, &[]), 0);
    }
}
