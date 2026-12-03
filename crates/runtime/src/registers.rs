//! Hardware registers the runtime implements; the rest go to [`crate::mem::Memory`].

use crate::{Runtime, intc, video};

fn physical(addr: u32) -> u32 {
    addr & 0x1FFF_FFFF
}

impl Runtime {
    pub(crate) fn read_register(&mut self, addr: u32) -> Option<u64> {
        Some(match physical(addr) {
            intc::STAT => u64::from(self.intc.stat),
            intc::MASK => u64::from(self.kernel.intc.enabled & intc::CAUSES),
            video::GS_CSR => self.video.csr(),
            _ => return None,
        })
    }

    pub(crate) fn write_register(&mut self, addr: u32, value: u64) -> bool {
        match physical(addr) {
            intc::STAT => self.intc.stat &= !(value as u32),
            intc::MASK => self.kernel.intc.enabled ^= value as u32 & intc::CAUSES,
            video::GS_CSR => self.video.write_csr(value),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn other_hardware_is_left_to_memory() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        assert_eq!(rt.read_register(0x1000_A000), None);
        assert!(!rt.write_register(0x1000_A000, 1));
    }
}
