use crate::{Insn, Opcode};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    Next,
    Branch {
        cond: Cond,
        target: u32,
        /// The delay slot only runs when the branch is taken.
        likely: bool,
        /// Writes the return address to `$ra`, taken or not.
        link: bool,
    },
    Jump {
        target: u32,
        link: bool,
    },
    /// `JR`/`JALR`; `link` is the register receiving the return address.
    JumpRegister {
        rs: usize,
        link: Option<usize>,
    },
    Syscall,
    Break,
}

/// Register comparisons are on the full 64 bits, signed for the zero tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cond {
    Eq(usize, usize),
    Ne(usize, usize),
    Lez(usize),
    Gtz(usize),
    Ltz(usize),
    Gez(usize),
    /// Coprocessor condition flag set (`BCxT`) or clear (`BCxF`).
    Cop {
        cop: u8,
        set: bool,
    },
}

impl Cond {
    /// `beq $x, $x` (the `b` idiom).
    pub fn is_always(self) -> bool {
        matches!(self, Cond::Eq(a, b) if a == b)
    }
}

impl Flow {
    pub fn has_delay_slot(self) -> bool {
        matches!(self, Flow::Branch { .. } | Flow::Jump { .. } | Flow::JumpRegister { .. })
    }

    /// Execution never continues after the delay slot (`J`, `JR`, `b`).
    pub fn is_unconditional_exit(self) -> bool {
        match self {
            Flow::Jump { link, .. } => !link,
            Flow::JumpRegister { link, .. } => link.is_none(),
            Flow::Branch { cond, link, .. } => cond.is_always() && !link,
            Flow::Next | Flow::Syscall | Flow::Break => false,
        }
    }
}

impl Insn {
    pub fn flow(self, pc: u32) -> Flow {
        use Opcode::*;
        let branch = |cond, likely, link| Flow::Branch { cond, target: self.branch_target(pc), likely, link };
        let (rs, rt) = (self.rs(), self.rt());
        match self.opcode() {
            Jr => Flow::JumpRegister { rs, link: None },
            Jalr => Flow::JumpRegister { rs, link: Some(self.rd()) },
            Syscall => Flow::Syscall,
            Break => Flow::Break,
            J => Flow::Jump { target: self.jump_target(pc), link: false },
            Jal => Flow::Jump { target: self.jump_target(pc), link: true },
            Beq => branch(Cond::Eq(rs, rt), false, false),
            Bne => branch(Cond::Ne(rs, rt), false, false),
            Blez => branch(Cond::Lez(rs), false, false),
            Bgtz => branch(Cond::Gtz(rs), false, false),
            Bltz => branch(Cond::Ltz(rs), false, false),
            Bgez => branch(Cond::Gez(rs), false, false),
            Beql => branch(Cond::Eq(rs, rt), true, false),
            Bnel => branch(Cond::Ne(rs, rt), true, false),
            Blezl => branch(Cond::Lez(rs), true, false),
            Bgtzl => branch(Cond::Gtz(rs), true, false),
            Bltzl => branch(Cond::Ltz(rs), true, false),
            Bgezl => branch(Cond::Gez(rs), true, false),
            Bltzal => branch(Cond::Ltz(rs), false, true),
            Bgezal => branch(Cond::Gez(rs), false, true),
            Bltzall => branch(Cond::Ltz(rs), true, true),
            Bgezall => branch(Cond::Gez(rs), true, true),
            Bc0f | Bc0t | Bc0fl | Bc0tl | Bc1f | Bc1t | Bc1fl | Bc1tl | Bc2f | Bc2t | Bc2fl | Bc2tl => {
                let cop = (self.op() - 0x10) as u8;
                branch(Cond::Cop { cop, set: rt & 1 != 0 }, rt & 2 != 0, false)
            }
            _ => Flow::Next,
        }
    }
}
