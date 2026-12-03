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

pub const COP0_COUNT: usize = 9;
pub const COP0_STATUS: usize = 12;
pub const COP0_PRID: usize = 15;

pub const STATUS_IE: u32 = 1;
pub const STATUS_EXL: u32 = 1 << 1;
pub const STATUS_ERL: u32 = 1 << 2;
/// IM2: INT0, the INTC's line.
pub const STATUS_IM_INT0: u32 = 1 << 10;
/// IM3: INT1, the DMAC's line.
pub const STATUS_IM_INT1: u32 = 1 << 11;
/// Status.EIE: master interrupt enable, set by EI and cleared by DI.
pub const STATUS_EIE: u32 = 1 << 16;
/// Status when the game starts: COP0-2 usable, INT0 (INTC) and INT1 (DMAC)
/// unmasked, IE set, EIE clear. The startup code enables interrupts with EI.
pub const STATUS_AT_ENTRY: u32 = 0x7000_0C01;
/// Processor revision read from PRId (R5900 rev 2.0, as in PCSX2).
pub const PRID: u32 = 0x2E20;

/// GPR numbers, as the code uses them (the EE's EABI).
pub mod reg {
    pub const V0: usize = 2;
    pub const V1: usize = 3;
    /// Arguments 0-3; arguments 4-7 are in $t0-$t3, the registers that follow.
    pub const A0: usize = 4;
    pub const A1: usize = 5;
    pub const A2: usize = 6;
    pub const T0: usize = 8;
    pub const GP: usize = 28;
    pub const SP: usize = 29;
    pub const RA: usize = 31;
}

#[repr(C, align(16))]
#[derive(Clone)]
pub struct Ctx {
    /// General-purpose registers. `gpr[0]` must always read as zero.
    pub gpr: [U128; 32],
    /// HI/LO. The upper halves are the R5900's HI1/LO1 (pipeline 1 multiply/divide).
    pub hi: U128,
    pub lo: U128,
    /// Shift amount register for QFSRV, in bytes (0-15). MFSA/MTSA only save
    /// and restore it, so the unit is ours to choose.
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
    pub vu_i: f32,
    /// Random number register: float bits of a value in [1, 2).
    pub vu_r: u32,
    /// Z S U O I D (bits 0-5), then their sticky copies (bits 6-11).
    pub vu_status: u32,
    /// Z S U O flags for each lane, in bits 0-3, 4-7, 8-11 and 12-15 (x highest).
    pub vu_mac: u32,
    pub vu_clip: u32,
    /// Start address of VCALLMSR's microprogram.
    pub vu_cmsar0: u32,
    /// VU0/VU1 force break and reset; only the D and T enable bits are kept.
    pub vu_fbrst: u32,
    pub _pad2: u32,
    /// COP0 registers, indexed by register number. `cop0[COP0_COUNT]` holds an
    /// offset: Count reads as that plus the cycles elapsed (`rt_cycles`).
    pub cop0: [u32; 32],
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
            vu_i: 0.0,
            vu_r: 0x3F80_0000,
            vu_status: 0,
            vu_mac: 0,
            vu_clip: 0,
            vu_cmsar0: 0,
            vu_fbrst: 0,
            _pad2: 0,
            cop0: {
                let mut cop0 = [0; 32];
                cop0[COP0_STATUS] = STATUS_AT_ENTRY;
                cop0[COP0_PRID] = PRID;
                cop0
            },
            ram: core::ptr::null_mut(),
            scratchpad: core::ptr::null_mut(),
            rt: core::ptr::null_mut(),
        }
    }
}

impl Ctx {
    /// Argument `n` (0-7) of a call: $a0-$a3, then $t0-$t3.
    pub fn arg(&self, n: usize) -> u32 {
        assert!(n < 8, "argument {n} is on the stack");
        self.gpr[reg::A0 + n].lo as u32
    }

    /// Returns a 32-bit result in $v0, sign-extended like every 32-bit value in a register.
    pub fn set_return(&mut self, value: i32) {
        self.gpr[reg::V0].lo = i64::from(value) as u64;
    }

    /// Takes the state the threads share, from the context of the thread
    /// that ran last: VU0, and COP0 but Status. A thread switch saves only
    /// the rest (the kernel keeps 0x2A0 bytes per thread: GPRs, HI/LO, FPRs).
    pub fn copy_shared_state(&mut self, from: &Ctx) {
        self.vf = from.vf;
        self.vu_acc = from.vu_acc;
        self.vi = from.vi;
        (self.vu_q, self.vu_p, self.vu_i, self.vu_r) = (from.vu_q, from.vu_p, from.vu_i, from.vu_r);
        (self.vu_status, self.vu_mac, self.vu_clip) = (from.vu_status, from.vu_mac, from.vu_clip);
        (self.vu_cmsar0, self.vu_fbrst) = (from.vu_cmsar0, from.vu_fbrst);
        let status = self.cop0[COP0_STATUS];
        self.cop0 = from.cop0;
        self.cop0[COP0_STATUS] = status;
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
        assert_eq!(offset_of!(Ctx, vu_i), 1304);
        assert_eq!(offset_of!(Ctx, vu_status), 1312);
        assert_eq!(offset_of!(Ctx, vu_clip), 1320);
        assert_eq!(offset_of!(Ctx, vu_fbrst), 1328);
        assert_eq!(offset_of!(Ctx, cop0), 1336);
        assert_eq!(offset_of!(Ctx, ram), 1464);
        assert_eq!(offset_of!(Ctx, scratchpad), 1472);
        assert_eq!(offset_of!(Ctx, rt), 1480);
        assert_eq!(size_of::<Ctx>(), 1488);
    }
}
