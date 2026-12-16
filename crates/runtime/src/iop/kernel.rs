//! The IOP kernel's libraries, as far as the sound modules call them. Each
//! function returns what goes back in v0, or None when the calling thread
//! waits.

use super::cpu::reg;
use super::heap::Place;
use super::threads::{Handler, State, TIMER_IRQ};
use super::{Iop, Server, printf};
use crate::disc::SECTOR_SIZE;

/// "Interrupts were already off."
const KE_CPUDI: u32 = -102i32 as u32;
const KE_ERROR: u32 = -1i32 as u32;

/// The kernel libraries' names, as the kernel keeps them.
const KERNEL: [&str; 13] = [
    "cdvdman", "intrman", "ioman", "loadcore", "sifcmd", "sifman", "stdio", "sysclib", "sysmem", "thbase", "thevent",
    "thsemap", "timrman",
];

/// The library's name as the kernel keeps it.
pub fn library(name: &str) -> &'static str {
    KERNEL.iter().find(|&&k| k == name).copied().unwrap_or_else(|| Box::leak(name.to_owned().into_boxed_str()))
}

fn name(library: &str, index: u16) -> &'static str {
    match (library, index) {
        ("intrman", 4) => "RegisterIntrHandler",
        ("intrman", 5) => "ReleaseIntrHandler",
        ("intrman", 6) => "EnableIntr",
        ("intrman", 7) => "DisableIntr",
        ("intrman", 8) => "CpuDisableIntr",
        ("intrman", 9) => "CpuEnableIntr",
        ("intrman", 17) => "CpuSuspendIntr",
        ("intrman", 18) => "CpuResumeIntr",
        ("loadcore", 4) => "FlushIcache",
        ("loadcore", 5) => "FlushDcache",
        ("loadcore", 6) => "RegisterLibraryEntries",
        ("sifman", 5) => "sceSifInit",
        ("sifman", 7) => "sceSifSetDma",
        ("sifman", 8) => "sceSifDmaStat",
        ("sifman", 29) => "sceSifCheckInit",
        ("sifcmd", 14) => "sceSifInitRpc",
        ("sifcmd", 15) => "sceSifBindRpc",
        ("sifcmd", 16) => "sceSifCallRpc",
        ("sifcmd", 17) => "sceSifRegisterRpc",
        ("sifcmd", 19) => "sceSifSetRpcQueue",
        ("sifcmd", 22) => "sceSifRpcLoop",
        ("stdio", 4) => "printf",
        ("sysclib", 23) => "strcpy",
        ("sysmem", 4) => "AllocSysMemory",
        ("sysmem", 5) => "FreeSysMemory",
        ("thbase", 4) => "CreateThread",
        ("thbase", 5) => "DeleteThread",
        ("thbase", 6) => "StartThread",
        ("thbase", 8) => "ExitThread",
        ("thbase", 14) => "ChangeThreadPriority",
        ("thbase", 20) => "GetThreadId",
        ("thbase", 24) => "SleepThread",
        ("thbase", 25) => "WakeupThread",
        ("thbase", 26) => "iWakeupThread",
        ("thbase", 27) => "CancelWakeupThread",
        ("thbase", 34) => "GetSystemTime",
        ("thbase", 40) => "SysClock2USec",
        ("timrman", 4) => "AllocHardTimer",
        ("timrman", 6) => "FreeHardTimer",
        ("timrman", 7) => "SetTimerMode",
        ("timrman", 8) => "GetTimerStatus",
        ("timrman", 11) => "SetTimerCompare",
        ("timrman", 16) => "GetHardTimerIntrCode",
        ("cdvdman", 6) => "sceCdRead",
        ("cdvdman", 11) => "sceCdSync",
        ("cdvdman", 13) => "sceCdDiskReady",
        ("ioman", 4) => "open",
        ("ioman", 5) => "close",
        ("ioman", 6) => "read",
        ("ioman", 8) => "lseek",
        ("ioman", 9) => "ioctl",
        _ => "?",
    }
}

impl Iop {
    /// Argument `n` of a kernel call: a0 to a3, then the caller's stack.
    fn arg(&self, n: usize) -> u32 {
        match n {
            0..4 => self.cpu.r[reg::A0 + n],
            _ => self.mem.read32(self.cpu.r[reg::SP] + 4 * n as u32),
        }
    }

    /// The thread an ID names; 0 is the caller.
    fn thread(&self, id: u32) -> Option<usize> {
        match id {
            0 => self.current,
            _ => Some(id as usize - 1).filter(|&t| t < self.threads.len() && self.threads[t].state != State::Deleted),
        }
    }

    /// The timer an ID from `AllocHardTimer` names.
    fn timer(&self, id: u32) -> Option<usize> {
        let k = id.wrapping_sub(1) as usize;
        (k < self.timers.len() && self.timers[k].allocated).then_some(k)
    }

    pub(super) fn kernel(&mut self, library: &'static str, index: u16) -> Option<u32> {
        let (a0, a1, a2) = (self.arg(0), self.arg(1), self.arg(2));
        let known = name(library, index) != "?";
        if self.logged.insert((library, index)) {
            let what = if known { name(library, index) } else { "not implemented: returns 0" };
            eprintln!("[iop] {} calls {library} #{index}: {what}", self.module_at(self.cpu.pc));
        }
        Some(match (library, index) {
            ("loadcore", 4 | 5) => 0,
            ("loadcore", 6) => {
                let at = a0;
                let name = self.mem.string(at + 12, 8);
                let functions = (0..).map(|k| self.mem.read32(at + 20 + 4 * k)).take_while(|&f| f != 0).collect();
                self.libraries.insert(name, functions);
                0
            }

            ("intrman", 4) => {
                eprintln!("[iop] {} handles interrupt {a0}", self.module_at(self.cpu.pc));
                let gp = self.cpu.r[28];
                self.irq.handlers.insert(a0, Handler { function: a2, arg: self.arg(3), gp });
                0
            }
            ("intrman", 5) => {
                self.irq.handlers.remove(&a0);
                0
            }
            ("intrman", 6) => {
                self.irq.enabled |= 1 << (a0 & 63);
                0
            }
            ("intrman", 7) => {
                self.irq.enabled &= !(1 << (a0 & 63));
                if a1 != 0 {
                    self.mem.write32(a1, a0);
                }
                0
            }
            ("intrman", 8) => self.interrupts_off(),
            ("intrman", 9) => {
                self.irq.on = true;
                0
            }
            ("intrman", 17) => {
                if a0 != 0 {
                    self.mem.write32(a0, u32::from(self.irq.on));
                }
                self.interrupts_off()
            }
            ("intrman", 18) => {
                self.irq.on = a0 != 0;
                0
            }

            ("sifman", 5) => 0,
            ("sifman", 29) => 1,
            ("sifman", 7) => {
                // sceSifDmaData: source (IOP), destination (EE), size, mode.
                for k in 0..a1 {
                    let entry = a0 + 16 * k;
                    let (src, dest, size) =
                        (self.mem.read32(entry), self.mem.read32(entry + 4), self.mem.read32(entry + 8));
                    let data = self.mem.read_bytes(src, size as usize);
                    self.ee_writes.push((dest, data));
                }
                self.dma_id = self.dma_id.wrapping_add(1).max(1);
                self.dma_id
            }
            // Every transfer is done.
            ("sifman", 8) => KE_ERROR,

            ("sifcmd", 14) => 0,
            ("sifcmd", 15) => {
                // Bound at once: the EE's servers are not reached yet.
                self.mem.write32(a0 + 36, 1);
                0
            }
            ("sifcmd", 16) => 0,
            ("sifcmd", 17) => {
                let server = Server { id: a1, function: a2, buffer: self.arg(3), queue: self.arg(6) };
                self.servers.retain(|s| s.id != server.id);
                self.servers.push(server);
                0
            }
            ("sifcmd", 19) => {
                if let Some(t) = self.thread(a1) {
                    self.queues.insert(a0, t);
                }
                0
            }
            ("sifcmd", 22) => {
                let t = self.current?;
                self.queues.insert(a0, t);
                self.threads[t].state = State::Rpc;
                return None;
            }

            ("stdio", 4) => {
                let fmt = self.mem.string(a0, 512);
                let text = printf::format(&self.mem, &fmt, (1..).map(|n| self.arg(n)));
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    eprintln!("[iop] {line}");
                }
                text.len() as u32
            }
            ("sysclib", 23) => {
                let s = self.mem.string(a1, 4096);
                self.mem.write_bytes(a0, s.as_bytes());
                self.mem.write_bytes(a0 + s.len() as u32, &[0]);
                a0
            }

            ("sysmem", 4) => {
                let place = match a0 {
                    0 => Place::Lowest,
                    1 => Place::Highest,
                    _ => Place::At(a2 & 0x1F_FFFF),
                };
                self.heap.alloc(place, a1, 0).unwrap_or(0)
            }
            ("sysmem", 5) => {
                if self.heap.free(a0 & 0x1F_FFFF) {
                    0
                } else {
                    KE_ERROR
                }
            }

            ("thbase", 4) => {
                let (entry, stack_size, priority) =
                    (self.mem.read32(a0 + 8), self.mem.read32(a0 + 12), self.mem.read32(a0 + 16));
                let gp = self.cpu.r[28];
                match self.new_thread(entry, priority, stack_size, gp) {
                    Ok(t) => t as u32 + 1,
                    Err(_) => KE_ERROR,
                }
            }
            ("thbase", 5) => match self.thread(a0) {
                Some(t) => {
                    self.threads[t].state = State::Deleted;
                    self.heap.free(self.threads[t].stack);
                    0
                }
                None => KE_ERROR,
            },
            ("thbase", 6) => match self.thread(a0) {
                Some(t) if self.threads[t].state == State::Dormant => {
                    self.reset_thread(t);
                    self.threads[t].cpu.r[reg::A0] = a1;
                    self.ready(t);
                    0
                }
                _ => KE_ERROR,
            },
            ("thbase", 8) => {
                let t = self.current?;
                self.threads[t].state = State::Dormant;
                return None;
            }
            ("thbase", 14) => match self.thread(a0) {
                Some(t) => {
                    self.threads[t].priority = a1;
                    0
                }
                None => KE_ERROR,
            },
            ("thbase", 20) => self.current.map_or(0, |t| t as u32 + 1),
            ("thbase", 24) => {
                let t = self.current?;
                if self.threads[t].wakeups > 0 {
                    self.threads[t].wakeups -= 1;
                    0
                } else {
                    self.threads[t].state = State::Sleeping;
                    return None;
                }
            }
            ("thbase", 25 | 26) => match self.thread(a0) {
                Some(t) => {
                    self.wake(t);
                    0
                }
                None => KE_ERROR,
            },
            ("thbase", 27) => match self.thread(a0) {
                Some(t) => std::mem::take(&mut self.threads[t].wakeups),
                None => KE_ERROR,
            },
            ("thbase", 34) => {
                self.mem.write32(a0, self.now as u32);
                self.mem.write32(a0 + 4, (self.now >> 32) as u32);
                0
            }
            ("thbase", 40) => {
                let clock = u64::from(self.mem.read32(a0)) | u64::from(self.mem.read32(a0 + 4)) << 32;
                let us = clock * 1_000_000 / super::CLOCK_HZ;
                self.mem.write32(a1, (us / 1_000_000) as u32);
                self.mem.write32(a2, (us % 1_000_000) as u32);
                0
            }

            ("timrman", 4) => {
                // Which timers count the source asked for: the pixel clock
                // (2) or horizontal blanks (4), else the system clock.
                let candidates: &[usize] = match (a1, a0) {
                    (32, 4) => &[3],
                    (32, _) => &[3, 4, 5],
                    (_, 2) => &[0],
                    (_, 4) => &[1],
                    _ => &[0, 1, 2],
                };
                match candidates.iter().copied().find(|&k| !self.timers[k].allocated) {
                    Some(k) => {
                        self.timers[k] = Default::default();
                        self.timers[k].allocated = true;
                        self.timers[k].prescale = a2.max(1);
                        k as u32 + 1
                    }
                    None => KE_ERROR,
                }
            }
            ("timrman", 6) => match self.timer(a0) {
                Some(k) => {
                    self.timers[k] = Default::default();
                    0
                }
                None => KE_ERROR,
            },
            ("timrman", 7) => match self.timer(a0) {
                Some(k) => {
                    self.set_timer_mode(k, a1);
                    0
                }
                None => KE_ERROR,
            },
            ("timrman", 8) => self.timer(a0).map_or(0, |k| self.timer_status(k)),
            ("timrman", 11) => match self.timer(a0) {
                Some(k) => {
                    self.timers[k].compare = a1;
                    0
                }
                None => KE_ERROR,
            },
            ("timrman", 16) => self.timer(a0).map_or(KE_ERROR, |k| TIMER_IRQ[k]),

            // sceCdRead(lsn, sectors, buffer, mode): done when it returns.
            ("cdvdman", 6) => {
                let mut data = vec![0; a1 as usize * SECTOR_SIZE];
                self.debug.cd_reads += 1;
                match self.disc.read(a0, &mut data) {
                    Ok(_) => {
                        self.mem.write_bytes(a2, &data);
                        1
                    }
                    Err(e) => {
                        self.debug.cd_errors += 1;
                        eprintln!("[iop] sceCdRead: {e:#}");
                        0
                    }
                }
            }
            // sceCdSync: no read is under way. sceCdDiskReady: ready.
            ("cdvdman", 11) => 0,
            ("cdvdman", 13) => 2,
            ("cdvdman", _) | ("ioman", _) => KE_ERROR,

            _ => 0,
        })
    }

    fn interrupts_off(&mut self) -> u32 {
        let was = std::mem::replace(&mut self.irq.on, false);
        if was { 0 } else { KE_CPUDI }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arguments_cross_into_stack() {
        let mut iop = Iop::default();
        iop.cpu.r[reg::SP] = 0x1000;
        iop.cpu.r[reg::A0 + 3] = 41;
        iop.mem.write32(0x1010, 42);
        assert_eq!((iop.arg(3), iop.arg(4)), (41, 42));
    }
    #[test]
    fn resolve_kernel_imports() {
        assert_eq!(name(library("cdvdman"), 6), "sceCdRead");
        assert_eq!(name(library("ioman"), u16::MAX), "?");
    }
}
