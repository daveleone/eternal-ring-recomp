//! CPU state shared with the generated C code.
//!
//! This layout must match `include/ps2ctx.h` byte for byte. Both sides check
//! the offsets: the test at the bottom of this file, and `_Static_assert`s in
//! the header. Change one, change the other.

use core::ffi::c_void;

/// A 128-bit R5900 register, stored as two little-endian halves.
#[repr(C, align(16))]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct U128 {
    pub lo: u64,
    pub hi: u64,
}

#[repr(C, align(16))]
pub struct Ctx {
    /// General-purpose registers. `gpr[0]` must always read as zero.
    pub gpr: [U128; 32],
    /// HI/LO. The upper halves are the R5900's HI1/LO1 (pipeline 1 multiply/divide).
    pub hi: U128,
    pub lo: U128,
    /// Shift amount register (QFSRV).
    pub sa: u32,
    /// Address of the instruction being executed, kept up to date at calls and
    /// at anything that may need it (syscalls, exceptions, debug output).
    pub pc: u32,
    /// FPU control/status register 31.
    pub fcr31: u32,
    pub _pad0: u32,
    /// FPU (COP1) registers.
    pub fpr: [f32; 32],
    /// FPU accumulator (MADD.S and friends).
    pub acc: f32,
    pub _pad1: [u32; 3],
    /// VU0 float registers, used by COP2 macro-mode instructions in EE code.
    pub vf: [[f32; 4]; 32],
    pub vu_acc: [f32; 4],
    /// VU0 integer registers.
    pub vi: [u32; 16],
    pub vu_q: f32,
    pub vu_p: f32,
    pub vu_status: u32,
    pub vu_mac: u32,
    pub vu_clip: u32,
    pub _pad2: u32,
    /// Base of the 32 MB of main RAM, for the fast path in generated loads/stores.
    pub ram: *mut u8,
    /// Base of the 16 KB scratchpad RAM.
    pub scratchpad: *mut u8,
    /// The owning [`crate::Runtime`].
    pub rt: *mut c_void,
}

impl Ctx {
    pub fn new() -> Self {
        Ctx {
            gpr: [U128::default(); 32],
            hi: U128::default(),
            lo: U128::default(),
            sa: 0,
            pc: 0,
            fcr31: 0,
            _pad0: 0,
            fpr: [0.0; 32],
            acc: 0.0,
            _pad1: [0; 3],
            vf: {
                let mut vf = [[0.0; 4]; 32];
                vf[0] = [0.0, 0.0, 0.0, 1.0]; // VF0 is the constant (0, 0, 0, 1)
                vf
            },
            vu_acc: [0.0; 4],
            vi: [0; 16],
            vu_q: 0.0,
            vu_p: 0.0,
            vu_status: 0,
            vu_mac: 0,
            vu_clip: 0,
            _pad2: 0,
            ram: core::ptr::null_mut(),
            scratchpad: core::ptr::null_mut(),
            rt: core::ptr::null_mut(),
        }
    }
}

impl Default for Ctx {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    /// Must match the _Static_asserts in include/ps2ctx.h.
    #[test]
    fn layout_matches_c_header() {
        assert_eq!(offset_of!(Ctx, gpr), 0);
        assert_eq!(offset_of!(Ctx, hi), 512);
        assert_eq!(offset_of!(Ctx, lo), 528);
        assert_eq!(offset_of!(Ctx, sa), 544);
        assert_eq!(offset_of!(Ctx, pc), 548);
        assert_eq!(offset_of!(Ctx, fcr31), 552);
        assert_eq!(offset_of!(Ctx, fpr), 560);
        assert_eq!(offset_of!(Ctx, acc), 688);
        assert_eq!(offset_of!(Ctx, vf), 704);
        assert_eq!(offset_of!(Ctx, vu_acc), 1216);
        assert_eq!(offset_of!(Ctx, vi), 1232);
        assert_eq!(offset_of!(Ctx, vu_q), 1296);
        assert_eq!(offset_of!(Ctx, vu_clip), 1312);
        assert_eq!(offset_of!(Ctx, ram), 1320);
        assert_eq!(offset_of!(Ctx, scratchpad), 1328);
        assert_eq!(offset_of!(Ctx, rt), 1336);
        assert_eq!(size_of::<Ctx>(), 1344);
    }
}
