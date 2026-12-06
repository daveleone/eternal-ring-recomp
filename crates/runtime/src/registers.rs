//! Hardware registers the runtime implements; the rest go to [`crate::mem::Memory`].

use crate::dmac::{self, Dmac};
use crate::gif::{self, Path};
use crate::vif::{self, Vif};
use crate::{Runtime, intc, video};

fn physical(addr: u32) -> u32 {
    addr & 0x1FFF_FFFF
}

impl Runtime {
    pub(crate) fn read_register(&mut self, addr: u32) -> Option<u64> {
        let phys = physical(addr);
        if phys != intc::STAT {
            self.intc.vblank_poll_streak = 0;
        }
        Some(match phys {
            intc::STAT => {
                // `sceGsSyncV` polls `INTC_STAT` in a tight spin loop (either after
                // `SetVSyncFlag` or directly clearing/polling `VBLANK_START` in `f_001D05D0`).
                // Sleep precisely until the next vblank edge instead of burning 100% CPU
                // and starving the GPU/window threads.
                let vblank_clear = (self.intc.stat & (1 << intc::cause::VBLANK_START)) == 0;
                if vblank_clear && !self.intc.busy {
                    self.intc.vblank_poll_streak = self.intc.vblank_poll_streak.saturating_add(1);
                    if self.video.waiting_for_vsync() || self.intc.vblank_poll_streak >= 2 {
                        crate::fibers::sleep_until_recorded(&self.started, self.video.next_change());
                    }
                } else {
                    self.intc.vblank_poll_streak = 0;
                }
                u64::from(self.intc.stat)
            }
            intc::MASK => u64::from(self.kernel.intc.enabled & intc::CAUSES),
            video::GS_CSR => self.video.csr(),
            vif::VIF1_STAT => u64::from(self.vif.vif1_stat(self.gs.download_len())),
            dmac::STAT => u64::from(self.dmac.stat | (self.kernel.dmac.enabled & dmac::CHANNEL_BITS) << 16),
            a if Dmac::owns(a) => u64::from(self.dmac.read(a)),
            a if Vif::owns(a) => u64::from(self.vif.read(a)),
            a => return self.gif.read(a).map(u64::from).or_else(|| self.gs.read_privileged(a)),
        })
    }

    pub(crate) fn write_register(&mut self, addr: u32, value: u64) -> bool {
        self.intc.vblank_poll_streak = 0;
        match physical(addr) {
            intc::STAT => self.intc.stat &= !(value as u32),
            intc::MASK => self.kernel.intc.enabled ^= value as u32 & intc::CAUSES,
            video::GS_CSR => self.video.write_csr(value),
            // Status bits clear on 1s, mask bits flip on 1s.
            dmac::STAT => {
                self.dmac.stat &= !(value as u32 & 0xFFFF);
                self.kernel.dmac.enabled ^= (value as u32 >> 16) & dmac::CHANNEL_BITS;
            }
            a if Dmac::owns(a) => {
                if let Some(ch) = self.dmac.write(a, value as u32) {
                    self.run_dma(ch);
                }
            }
            a if Vif::owns(a) => self.vif.write_register(a, value as u32),
            a => {
                if self.gif.write_register(a, value as u32) {
                    return true;
                }
                if !self.gs.write_privileged(a, value) {
                    return false;
                }
                match a {
                    0x1200_0070 | 0x1200_0090 => {
                        let fbp = (value & 0x1FF) as u32;
                        let first = self.vblanks_since_flip > 0;
                        self.flip_diag.note_dispfb(first, fbp);
                        if first {
                            self.disp_flip_armed = true;
                        }
                    }
                    0x1200_0080 | 0x1200_00A0 if self.disp_flip_armed => {
                        self.disp_flip_armed = false;
                        self.on_frame_flip();
                    }
                    _ => {}
                }
            }
        }
        true
    }

    pub(crate) fn read_register128(&mut self, addr: u32) -> Option<u128> {
        self.intc.vblank_poll_streak = 0;
        match physical(addr) {
            vif::VIF1_FIFO => Some(self.gs.read_fifo().unwrap_or(0)),
            _ => None,
        }
    }

    pub(crate) fn write_register128(&mut self, addr: u32, value: u128) -> bool {
        self.intc.vblank_poll_streak = 0;
        match physical(addr) {
            gif::FIFO => self.gif.write(Path::Three, &mut self.gs, &[value]),
            vif::VIF1_FIFO => {
                let words: [u32; 4] = std::array::from_fn(|i| (value >> (32 * i)) as u32);
                self.vif.vif1(&mut self.gif, &mut self.gs, &mut self.vu1, &words);
            }
            _ => return false,
        }
        self.gs_events();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::reg;

    #[test]
    fn intc_stat_clears_and_mask_flips_on_1s() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.intc.stat = 0b1100;
        assert!(rt.write_register(0xB000_F000, 0b0100));
        assert_eq!(rt.read_register(intc::STAT), Some(0b1000));

        rt.write_register(intc::MASK, 0b0110);
        rt.write_register(intc::MASK, 0b0010);
        assert_eq!(rt.read_register(intc::MASK), Some(0b0100));
        assert!(rt.kernel.intc.is_enabled(intc::cause::VBLANK_START));
    }

    #[test]
    fn dmac_stat_holds_the_kernels_mask() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.kernel.dmac.enable(dmac::GIF as u32);
        rt.dmac.stat = 0b110;
        // What this game writes at startup: clear every status bit.
        rt.write_register(dmac::STAT, 0xFF1F);
        assert_eq!(rt.read_register(dmac::STAT), Some(1 << (16 + dmac::GIF)));
        rt.write_register(dmac::STAT, 1 << (16 + dmac::GIF));
        assert!(!rt.kernel.dmac.is_enabled(dmac::GIF as u32));
    }

    #[test]
    fn gif_dma_reaches_the_gs() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        // A+D packet: FINISH.
        rt.mem.write128(0x2000, 1 | 1 << 15 | 1 << 60 | 0xE << 64);
        rt.mem.write128(0x2010, u128::from(reg::FINISH) << 64);
        rt.write_register(0x1000_A010, 0x2000);
        rt.write_register(0x1000_A020, 2);
        rt.write_register(0x1000_A000, 0x101);
        assert_eq!(rt.read_register(0x1000_A000), Some(0x1), "done");
        assert_eq!(rt.read_register(dmac::STAT), Some(1 << dmac::GIF));
        assert_eq!(rt.video.csr() & 2, 2, "FINISH");
    }

    /// As libgraph's `sceGsExecStoreImage` reads a 4x5 PSMCT32 rectangle:
    /// whole multiples of 8 quadwords by DMA, the rest from the FIFO.
    #[test]
    fn downloads_reach_memory_through_vif1() {
        use crate::gs::memory::psm;
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        for i in 0..20 {
            rt.gs.mem.write(psm::CT32, 0, 1, i % 4, i / 4, 100 + i);
        }
        rt.gs.write(reg::BITBLTBUF, 1 << 16);
        rt.gs.write(reg::TRXPOS, 0);
        rt.gs.write(reg::TRXREG, 4 | 5 << 32);
        rt.gs.write(reg::TRXDIR, 1);
        assert_eq!(rt.read_register(vif::VIF1_STAT), Some(0), "the FIFO still runs toward the GS");
        rt.write_register(vif::VIF1_STAT, 1 << 23);
        assert_eq!(rt.read_register(vif::VIF1_STAT), Some(1 << 23 | 5 << 24));

        rt.write_register(0x1000_9010, 0x3000);
        rt.write_register(0x1000_9020, 4);
        rt.write_register(0x1000_9000, 0x100);
        assert_eq!(rt.read_register(0x1000_9000), Some(0), "done");
        let words: Vec<u32> = (0..16).map(|i| rt.mem.read32(0x3000 + 4 * i)).collect();
        assert_eq!(words, (100..116).collect::<Vec<_>>());

        assert_eq!(rt.read_register(vif::VIF1_STAT), Some(1 << 23 | 1 << 24));
        let last = rt.read_register128(0xB000_5000).unwrap();
        assert_eq!(last, 116 | 117 << 32 | 118 << 64 | 119 << 96);
        assert_eq!(rt.read_register(vif::VIF1_STAT), Some(1 << 23));
    }

    #[test]
    fn fifo_writes() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        assert!(rt.write_register128(gif::FIFO, 1 | 1 << 15 | 1 << 60 | 0xE << 64));
        assert!(rt.write_register128(0xB000_6000, 9 | u128::from(reg::FOG) << 64));
        assert_eq!(rt.gs.reg(reg::FOG), 9);
        assert!(!rt.write_register128(0x1000_4000, 0));
    }

    #[test]
    fn other_hardware_is_left_to_memory() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        assert_eq!(rt.read_register(0x1000_0000), None);
        assert!(!rt.write_register(0x1000_0000, 1));
    }

    #[test]
    fn back_to_back_dbuff_swaps_flip_once_per_vblank() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut rt = Runtime::new(&[], &[], "").unwrap();
        let flips = Arc::new(AtomicUsize::new(0));
        let flips_cb = flips.clone();
        rt.on_vblank(move |_gs, _mem| {
            flips_cb.fetch_add(1, Ordering::Relaxed);
        });

        // One vblank allows the primary `sceGsSwapDBuff(db1)` to flip, even if
        // the immediately following `sceGsSwapDBuff(db2)` writes a different FBP.
        rt.vblanks_since_flip = 1;
        assert!(rt.write_register(0x1200_0090, 0)); // DISPFB2 = FBP 0
        assert!(rt.write_register(0x1200_00A0, 0)); // DISPLAY2
        assert_eq!(flips.load(Ordering::Relaxed), 1);
        assert_eq!(rt.vblanks_since_flip, 0);

        // Second back-to-back swap (`db2`, out-of-phase FBP 70) in the same vblank must be ignored.
        assert!(rt.write_register(0x1200_0090, 70)); // DISPFB2 = FBP 70
        assert!(rt.write_register(0x1200_00A0, 0)); // DISPLAY2
        assert_eq!(flips.load(Ordering::Relaxed), 1);

        // Next vblank re-enables flipping.
        rt.vblanks_since_flip = 1;
        assert!(rt.write_register(0x1200_0090, 70));
        assert!(rt.write_register(0x1200_00A0, 0));
        assert_eq!(flips.load(Ordering::Relaxed), 2);
    }
}
