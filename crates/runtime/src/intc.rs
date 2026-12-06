//! INTC, the EE's interrupt controller, and taking its interrupts as the kernel does.
//!
//! Translated code cannot be stopped between any two instructions, so
//! interrupts are only taken when it enters the runtime (hardware register
//! access, syscall, hook). Handler return values are ignored: this game adds
//! one handler per cause.

use crate::Runtime;
use crate::ctx::{STATUS_EIE, STATUS_ERL, STATUS_EXL, STATUS_IE, STATUS_IM_INT0, STATUS_IM_INT1};
use crate::dmac;
use crate::kernel::Handler;
use std::collections::VecDeque;

pub const STAT: u32 = 0x1000_F000;
pub const MASK: u32 = 0x1000_F010;
pub const CAUSES: u32 = 0x7FFF;

pub mod cause {
    pub const GS: u32 = 0;
    pub const VBLANK_START: u32 = 2;
    pub const VBLANK_END: u32 = 3;
}

const CAUSE_NAMES: [&str; 15] = [
    "GS",
    "SBUS",
    "VBLANK_START",
    "VBLANK_END",
    "VIF0",
    "VIF1",
    "VU0",
    "VU1",
    "IPU",
    "TIMER0",
    "TIMER1",
    "TIMER2",
    "TIMER3",
    "SFIFO",
    "VU0_WATCHDOG",
];

pub fn cause_name(cause: u32) -> &'static str {
    CAUSE_NAMES.get(cause as usize).copied().unwrap_or("unknown")
}

/// Top of the kernel's 512 KB, which the game never touches.
pub const HANDLER_STACK: u32 = 0x0008_0000;

#[derive(Debug, Default)]
pub struct Intc {
    pub stat: u32,
    queue: VecDeque<Handler>,
    /// A handler or RPC end function is running.
    pub busy: bool,
    /// Consecutive polls of `INTC_STAT` while `VBLANK_START` is clear (detects tight
    /// spin loops like `sceGsSyncV` that wait on `INTC_STAT` without `SetVSyncFlag`).
    pub vblank_poll_streak: u8,
}

fn accepts(status: u32, line: u32) -> bool {
    let on = STATUS_IE | STATUS_EIE | line;
    status & on == on && status & (STATUS_EXL | STATUS_ERL) == 0
}

impl Runtime {
    /// Catches the devices up with the host clock, then returns the next
    /// handler to call: the INTC's (INT0) first, then the DMAC's (INT1).
    pub(crate) fn next_interrupt(&mut self, status: u32) -> Option<Handler> {
        let now = self.started.elapsed();
        let raised = self.video.update(now, &mut self.mem);
        if raised & (1 << cause::VBLANK_START) != 0 {
            self.vblank(now);
        }
        self.intc.stat |= raised;
        if self.intc.busy {
            return None;
        }
        while self.intc.queue.is_empty() {
            let intc = self.intc.stat & self.kernel.intc.enabled & CAUSES;
            let dmac = self.dmac.stat & self.kernel.dmac.enabled & dmac::CHANNEL_BITS;
            let (source, handlers) = if intc != 0 && accepts(status, STATUS_IM_INT0) {
                let cause = intc.trailing_zeros();
                self.intc.stat &= !(1 << cause);
                (cause, &self.kernel.intc)
            } else if dmac != 0 && accepts(status, STATUS_IM_INT1) {
                let channel = dmac.trailing_zeros();
                self.dmac.stat &= !(1 << channel);
                (channel, &self.kernel.dmac)
            } else {
                break;
            };
            self.intc.queue.extend(handlers.list.iter().filter(|h| h.source == source).cloned());
        }
        self.intc.queue.pop_front()
    }

    pub(crate) fn gs_events(&mut self) {
        let events = self.gs.take_events();
        if events != 0 {
            self.intc.stat |= self.video.gs_events(events);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::STATUS_AT_ENTRY;
    use std::time::Duration;

    const ENABLED: u32 = STATUS_AT_ENTRY | STATUS_EIE;

    fn runtime(ms: u64) -> Runtime {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.started -= Duration::from_millis(ms);
        rt
    }

    #[test]
    fn blanks_latch_in_stat_while_masked() {
        // The first blank starts at 16.7 ms and ends at 18.1 ms.
        let mut rt = runtime(17);
        assert_eq!(rt.next_interrupt(ENABLED), None);
        assert_eq!(rt.intc.stat, 1 << cause::VBLANK_START);
    }

    #[test]
    fn handlers_run_lowest_cause_first_in_the_order_added() {
        let mut rt = runtime(20);
        rt.kernel.intc.add(cause::VBLANK_START, 0x0010_0000, 0, 1);
        rt.kernel.intc.add(cause::VBLANK_START, 0x0010_0100, 0, 2);
        rt.kernel.intc.add(cause::VBLANK_END, 0x0010_0200, 0, 3);
        rt.kernel.intc.enable(cause::VBLANK_START);
        rt.kernel.intc.enable(cause::VBLANK_END);
        let funcs: Vec<u32> = std::iter::from_fn(|| rt.next_interrupt(ENABLED).map(|h| h.func)).collect();
        assert_eq!(funcs, [0x0010_0000, 0x0010_0100, 0x0010_0200]);
        assert_eq!(rt.intc.stat, 0);
    }

    #[test]
    fn interrupts_wait_for_ei_and_for_the_running_handler() {
        let mut rt = runtime(20);
        rt.kernel.intc.add(cause::VBLANK_START, 0x0010_0000, 0, 0);
        rt.kernel.intc.enable(cause::VBLANK_START);
        assert_eq!(rt.next_interrupt(STATUS_AT_ENTRY), None);
        assert_eq!(rt.next_interrupt(ENABLED | STATUS_EXL), None);
        rt.intc.busy = true;
        assert_eq!(rt.next_interrupt(ENABLED), None);
        rt.intc.busy = false;
        assert_eq!(rt.next_interrupt(ENABLED).map(|h| h.func), Some(0x0010_0000));
        assert_eq!(rt.next_interrupt(ENABLED), None);
    }

    #[test]
    fn dma_handlers_run_after_intc_ones_and_clear_their_channel() {
        let mut rt = runtime(20);
        rt.kernel.intc.add(cause::VBLANK_START, 0x0010_0000, 0, 0);
        rt.kernel.intc.enable(cause::VBLANK_START);
        rt.kernel.dmac.add(dmac::GIF as u32, 0x0010_0100, 0, 0);
        rt.kernel.dmac.enable(dmac::GIF as u32);
        rt.dmac.stat = 1 << dmac::GIF | 1 << dmac::VIF1;
        let handlers: Vec<(u32, u32)> =
            std::iter::from_fn(|| rt.next_interrupt(ENABLED).map(|h| (h.func, h.source))).collect();
        assert_eq!(handlers, [(0x0010_0000, cause::VBLANK_START), (0x0010_0100, dmac::GIF as u32)]);
        assert_eq!(rt.dmac.stat, 1 << dmac::VIF1, "no handler enabled for VIF1");
    }

    #[test]
    fn dma_interrupts_wait_for_int1() {
        let mut rt = runtime(0);
        rt.kernel.dmac.add(dmac::GIF as u32, 0x0010_0100, 0, 0);
        rt.kernel.dmac.enable(dmac::GIF as u32);
        rt.dmac.stat = 1 << dmac::GIF;
        assert_eq!(rt.next_interrupt(ENABLED & !STATUS_IM_INT1), None);
        assert!(rt.next_interrupt(ENABLED).is_some());
    }
}
