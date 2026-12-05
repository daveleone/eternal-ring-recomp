//! Threads, interrupts, hardware timers and DMA transfers' ends.
//!
//! The ready thread with the best priority (the lowest number) runs; among
//! equals the running one keeps going, then the one ready longest. A thread
//! that waits keeps its registers here, with the pc where its kernel call
//! returns. Interrupt handlers run on a stack of their own, between two
//! instructions of whatever was running, and threads they wake get the CPU
//! once the handler returns.

use super::cpu::{Cpu, reg};
use super::heap::Place;
use super::memory::Memory;
use super::{INTERRUPT_RETURN, Iop, SPU2_IRQ, THREAD_EXIT};
use anyhow::{Context, Result};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Dormant,
    Ready,
    Sleeping,
    /// In `sceSifRpcLoop`, waiting for a request.
    Rpc,
    Deleted,
}

#[derive(Debug, Clone)]
pub struct Thread {
    pub entry: u32,
    pub priority: u32,
    pub stack: u32,
    pub stack_size: u32,
    pub gp: u32,
    pub state: State,
    pub cpu: Cpu,
    pub wakeups: u32,
    /// When it last became ready.
    since: u64,
    /// Its registers in `sceSifRpcLoop`, while a request's function runs on it.
    pub rpc: Option<Cpu>,
}

#[derive(Debug, Clone, Copy)]
pub struct Handler {
    pub function: u32,
    pub arg: u32,
    pub gp: u32,
}

#[derive(Debug)]
pub struct Interrupts {
    pub handlers: BTreeMap<u32, Handler>,
    pub enabled: u64,
    pub pending: u64,
    /// The CPU takes interrupts (`CpuEnableIntr`).
    pub on: bool,
    /// What a running handler interrupted.
    pub running: Option<Cpu>,
    stack: u32,
}

impl Interrupts {
    pub fn new(stack: u32) -> Self {
        Interrupts { handlers: BTreeMap::new(), enabled: 0, pending: 0, on: true, running: None, stack }
    }
}

/// One of the six hardware timers, as timrman hands them out.
#[derive(Debug, Default, Clone, Copy)]
pub struct Timer {
    pub allocated: bool,
    pub prescale: u32,
    pub compare: u32,
    pub mode: u32,
    /// Bits the status read clears: it reached its compare value, it interrupted.
    reached: u32,
    /// When it next reaches its compare value, if it interrupts then.
    pub next: Option<u64>,
}

/// The interrupt line of each timer.
pub const TIMER_IRQ: [u32; 6] = [4, 5, 6, 14, 15, 16];

/// The interrupt line of a DMA channel's end, as intrman numbers them.
fn dma_irq(channel: u32) -> u32 {
    if channel < 7 { 32 + channel } else { 33 + channel }
}
/// Timer mode bits.
const RESET_AT_COMPARE: u32 = 1 << 3;
const IRQ_AT_COMPARE: u32 = 1 << 4;
const REPEAT: u32 = 1 << 6;
/// Counts the timer's own signal, not the system clock.
const EXTERNAL: u32 = 1 << 8;
/// Status bits: an interrupt was raised, the compare value was reached.
const IRQ_RAISED: u32 = 1 << 10;
const COMPARE_REACHED: u32 = 1 << 11;
/// Rates of the signals timers count: NTSC pixels and lines.
const PIXEL_HZ: u64 = 13_500_000;
const LINE_HZ: u64 = 15_734;
/// The SPU2's output rate.
const SAMPLE_HZ: u64 = 48_000;

impl Iop {
    /// A dormant thread with a stack of its own.
    pub(super) fn new_thread(&mut self, entry: u32, priority: u32, stack_size: u32, gp: u32) -> Result<usize> {
        let stack =
            self.heap.alloc(Place::Highest, stack_size, 0).context("no IOP memory left for a thread's stack")?;
        let thread = Thread {
            entry,
            priority,
            stack,
            stack_size,
            gp,
            state: State::Dormant,
            cpu: Cpu::default(),
            wakeups: 0,
            since: 0,
            rpc: None,
        };
        self.threads.push(thread);
        let t = self.threads.len() - 1;
        self.reset_thread(t);
        Ok(t)
    }

    /// Registers as when the thread starts.
    pub(super) fn reset_thread(&mut self, t: usize) {
        let th = &mut self.threads[t];
        th.cpu = Cpu::default();
        th.cpu.jump(th.entry);
        th.cpu.r[reg::SP] = th.stack + th.stack_size - 16;
        th.cpu.r[28] = th.gp;
        th.cpu.r[reg::RA] = THREAD_EXIT;
        th.wakeups = 0;
    }

    pub(super) fn ready(&mut self, t: usize) {
        self.threads[t].state = State::Ready;
        self.threads[t].since = self.now;
    }

    /// Gives the CPU to the ready thread that should have it.
    pub(super) fn schedule(&mut self) {
        if self.irq.running.is_some() {
            return;
        }
        let best = (self.threads.iter().enumerate())
            .filter(|(_, t)| t.state == State::Ready)
            .min_by_key(|&(k, t)| (t.priority, Some(k) != self.current, t.since))
            .map(|(k, _)| k);
        if best != self.current {
            if let Some(c) = self.current {
                self.threads[c].cpu = self.cpu.clone();
            }
            if let Some(t) = best {
                self.cpu = self.threads[t].cpu.clone();
            }
            self.current = best;
        }
    }

    pub(super) fn exit_thread(&mut self) {
        if let Some(t) = self.current {
            self.threads[t].state = State::Dormant;
        }
        self.schedule();
    }

    /// Wakes a sleeping thread, or counts the wakeup for its next sleep.
    pub(super) fn wake(&mut self, t: usize) {
        if self.threads[t].state == State::Sleeping {
            self.threads[t].cpu.r[reg::V0] = 0;
            self.ready(t);
        } else {
            self.threads[t].wakeups += 1;
        }
    }

    /// Starts the handler of the first pending interrupt, if it can run.
    pub(super) fn take_interrupt(&mut self) {
        if self.irq.running.is_some() || !self.irq.on {
            return;
        }
        let ready = self.irq.pending & self.irq.enabled;
        if ready == 0 {
            return;
        }
        let line = ready.trailing_zeros();
        self.irq.pending &= !(1 << line);
        let Some(&h) = self.irq.handlers.get(&line) else { return };
        self.irq.running = Some(std::mem::take(&mut self.cpu));
        self.cpu.jump(h.function);
        self.cpu.r[reg::A0] = h.arg;
        self.cpu.r[reg::RA] = INTERRUPT_RETURN;
        self.cpu.r[reg::SP] = self.irq.stack;
        self.cpu.r[28] = h.gp;
    }

    pub(super) fn interrupt_return(&mut self) {
        if let Some(cpu) = self.irq.running.take() {
            self.cpu = cpu;
        }
        self.schedule();
    }

    /// Works out when the transfers that started end, and moves SPU2 DMA data
    /// between IOP RAM and the SPU2. An SPU2 core in auto-DMA takes its data
    /// as it plays it, a stereo sample of 4 bytes at 48 kHz; anything else
    /// moves a word a cycle.
    pub(super) fn start_dma(&mut self) {
        let mut started = self.mem.take_dma_started();
        while started != 0 {
            let ch = started.trailing_zeros();
            started &= started - 1;
            let bytes = self.mem.dma_bytes(ch);
            if let Some(core) = Memory::spu2_core(ch) {
                let addr = self.mem.dma_addr(ch);
                if self.mem.dma_to_device(ch) {
                    let data = self.mem.read_bytes(addr, bytes as usize);
                    self.mem.spu2.dma_write(core, &data);
                } else {
                    let mut data = vec![0; bytes as usize];
                    self.mem.spu2.dma_read(core, &mut data);
                    self.mem.write_bytes(addr, &data);
                }
                if self.mem.spu2.take_irq() {
                    self.irq.pending |= 1 << SPU2_IRQ;
                }
            }
            let words = u64::from(bytes) / 4;
            let cycles = match self.mem.spu2_auto_dma(ch) {
                true => words * super::CLOCK_HZ / SAMPLE_HZ,
                false => words,
            };
            self.dma_end[ch as usize] = Some(self.now + cycles);
        }
    }

    /// Ends the transfers whose time came, and raises their interrupts.
    /// One stopped on the way ends without interrupting.
    pub(super) fn finish_dma(&mut self) {
        for ch in 0..self.dma_end.len() {
            if self.dma_end[ch].is_some_and(|at| at <= self.now) {
                self.dma_end[ch] = None;
                if self.mem.dma_running(ch as u32) {
                    self.mem.end_dma(ch as u32);
                    self.irq.pending |= 1 << dma_irq(ch as u32);
                }
            }
        }
    }

    /// When a timer or a DMA transfer next needs the IOP.
    pub(super) fn next_event(&self) -> Option<u64> {
        self.timers.iter().map(|t| t.next).chain(self.dma_end).flatten().min()
    }

    /// Raises the interrupts of timers that reached their compare value.
    pub(super) fn fire_timers(&mut self) {
        for (k, t) in self.timers.iter_mut().enumerate() {
            let Some(at) = t.next.filter(|&at| at <= self.now) else { continue };
            self.irq.pending |= 1 << TIMER_IRQ[k];
            t.reached |= IRQ_RAISED | COMPARE_REACHED;
            t.next = (t.mode & REPEAT != 0 && t.mode & RESET_AT_COMPARE != 0).then(|| at + t.period(k));
        }
    }

    /// Starts a timer counting from 0 in `mode`.
    pub(super) fn set_timer_mode(&mut self, k: usize, mode: u32) {
        let now = self.now;
        let t = &mut self.timers[k];
        t.mode = mode;
        t.reached = 0;
        t.next = (mode & IRQ_AT_COMPARE != 0 && t.compare != 0).then(|| now + t.period(k));
    }

    /// The mode, with what happened since the last read.
    pub(super) fn timer_status(&mut self, k: usize) -> u32 {
        let t = &mut self.timers[k];
        t.mode | std::mem::take(&mut t.reached)
    }
}

impl Timer {
    /// IOP cycles from 0 to the compare value. Timer `k`'s own signal is the
    /// pixel clock for 0, lines for 1 and 3, an eighth of the clock for 2.
    fn period(&self, k: usize) -> u64 {
        let ticks = u64::from(self.compare.max(1)) * u64::from(self.prescale.max(1));
        let hz = match k {
            _ if self.mode & EXTERNAL == 0 => super::CLOCK_HZ,
            0 => PIXEL_HZ,
            1 | 3 => LINE_HZ,
            2 => super::CLOCK_HZ / 8,
            _ => super::CLOCK_HZ,
        };
        ticks * super::CLOCK_HZ / hz
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iop::CLOCK_HZ;

    #[test]
    fn a_line_timer_interrupts_at_its_rate() {
        // FSIOPSND's tick: every 66 lines, repeating.
        let mut iop = Iop::default();
        iop.timers[1] = Timer { allocated: true, prescale: 1, compare: 66, ..Default::default() };
        iop.set_timer_mode(1, 0x158);
        let period = 66 * CLOCK_HZ / LINE_HZ;
        assert_eq!(iop.next_event(), Some(period));
        iop.now = period;
        iop.fire_timers();
        assert_eq!(iop.irq.pending, 1 << 5);
        assert_eq!(iop.timer_status(1), 0x158 | COMPARE_REACHED | IRQ_RAISED);
        assert_eq!(iop.timer_status(1), 0x158, "reading clears what happened");
        assert_eq!(iop.next_event(), Some(2 * period));
    }

    #[test]
    fn spu2_auto_dma_ends_as_the_data_plays() {
        let mut iop = Iop { now: 1000, ..Default::default() };
        iop.mem.write::<2>(0x1F90_05B0, 2);
        iop.mem.write::<4>(0x1F80_1504, 0x0004_0010);
        iop.mem.write::<4>(0x1F80_1508, 0x0100_0201);
        iop.mem.write::<4>(0x1F80_10C8, 0x0100_0201);
        iop.start_dma();
        // 256 bytes: 64 stereo samples. Channel 4 moves one word.
        let end = 1000 + 64 * CLOCK_HZ / SAMPLE_HZ;
        assert_eq!((iop.dma_end[4], iop.dma_end[7]), (Some(1001), Some(end)), "core 0 is not in auto-DMA");
        iop.now = 1001;
        iop.finish_dma();
        assert_eq!(iop.irq.pending, 1 << 36);
        assert_eq!(iop.next_event(), Some(end));
        iop.now = end;
        iop.finish_dma();
        assert_eq!(iop.irq.pending, 1 << 36 | 1 << 40);
        assert_eq!(iop.mem.read::<4>(0x1F80_1508), 0x201, "ended");
        assert_eq!(iop.next_event(), None);
    }

    #[test]
    fn a_stopped_transfer_does_not_interrupt() {
        let mut iop = Iop::default();
        iop.mem.write::<4>(0x1F80_1508, 0x0100_0201);
        iop.start_dma();
        iop.mem.write::<4>(0x1F80_1508, 0x201);
        iop.now = 100;
        iop.finish_dma();
        assert_eq!((iop.irq.pending, iop.next_event()), (0, None));
    }

    #[test]
    fn spu2_dma_moves_data_into_sound_ram_and_reads_it_back() {
        let mut iop = Iop::default();
        iop.mem.write_bytes(0x2000, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
        // Set core 0 TSA = 0x1000 halfwords, then DMA 8 bytes (2 words) from IOP 0x2000.
        iop.mem.write::<2>(0x1F90_01A8, 0);
        iop.mem.write::<2>(0x1F90_01AA, 0x1000);
        iop.mem.write::<4>(0x1F80_10C0, 0x2000);
        iop.mem.write::<4>(0x1F80_10C4, 0x0001_0002);
        iop.mem.write::<4>(0x1F80_10C8, 0x0100_0201);
        iop.start_dma();
        assert_eq!(iop.mem.spu2.ram()[0x1000..0x1004], [0x2211, 0x4433, 0x6655, 0x8877]);

        // Reset TSA and DMA read back into IOP 0x3000 (CHCR bit 0 = 0).
        iop.mem.write::<2>(0x1F90_01A8, 0);
        iop.mem.write::<2>(0x1F90_01AA, 0x1000);
        iop.mem.write::<4>(0x1F80_10C0, 0x3000);
        iop.mem.write::<4>(0x1F80_10C4, 0x0001_0002);
        iop.mem.write::<4>(0x1F80_10C8, 0x0100_0200);
        iop.start_dma();
        assert_eq!(iop.mem.read_bytes(0x3000, 8), [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
    }
}
