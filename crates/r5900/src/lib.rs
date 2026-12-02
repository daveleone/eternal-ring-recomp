//! R5900 (PS2 Emotion Engine) instruction decoding.
//!
//! The R5900 is a MIPS III/IV derivative with 128-bit general-purpose registers,
//! the MMI (multimedia) instruction set, a non-IEEE single-precision FPU (COP1)
//! and VU0 accessible as COP2 ("macro mode").
//!
//! This crate only decodes: it has no knowledge of the recompiler or the runtime,
//! so the recompiler, the runtime's debugger and the tools can all share it.

mod decode;
mod disasm;
mod flow;
mod opcode;

pub use decode::Insn;
pub use disasm::disassemble;
pub use flow::{Cond, Flow};
pub use opcode::Opcode;

/// MIPS register names, indexed by register number.
pub const GPR_NAMES: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6", "t7", "s0", "s1", "s2",
    "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "fp", "ra",
];
