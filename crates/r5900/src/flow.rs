use crate::Insn;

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
        let branch = |cond, likely, link| Flow::Branch { cond, target: self.branch_target(pc), likely, link };
        let (rs, rt) = (self.rs(), self.rt());
        match self.op() {
            0x00 => match self.funct() {
                0x08 => Flow::JumpRegister { rs, link: None },
                0x09 => Flow::JumpRegister { rs, link: Some(self.rd()) },
                0x0C => Flow::Syscall,
                0x0D => Flow::Break,
                _ => Flow::Next,
            },
            // REGIMM
            0x01 => match rt {
                0x00 => branch(Cond::Ltz(rs), false, false),
                0x01 => branch(Cond::Gez(rs), false, false),
                0x02 => branch(Cond::Ltz(rs), true, false),
                0x03 => branch(Cond::Gez(rs), true, false),
                0x10 => branch(Cond::Ltz(rs), false, true),
                0x11 => branch(Cond::Gez(rs), false, true),
                0x12 => branch(Cond::Ltz(rs), true, true),
                0x13 => branch(Cond::Gez(rs), true, true),
                _ => Flow::Next,
            },
            0x02 => Flow::Jump { target: self.jump_target(pc), link: false },
            0x03 => Flow::Jump { target: self.jump_target(pc), link: true },
            0x04 => branch(Cond::Eq(rs, rt), false, false),
            0x05 => branch(Cond::Ne(rs, rt), false, false),
            0x06 => branch(Cond::Lez(rs), false, false),
            0x07 => branch(Cond::Gtz(rs), false, false),
            0x14 => branch(Cond::Eq(rs, rt), true, false),
            0x15 => branch(Cond::Ne(rs, rt), true, false),
            0x16 => branch(Cond::Lez(rs), true, false),
            0x17 => branch(Cond::Gtz(rs), true, false),
            // BCxF, BCxT, BCxFL, BCxTL
            op @ 0x10..=0x12 if rs == 0x08 => {
                let cop = (op - 0x10) as u8;
                branch(Cond::Cop { cop, set: rt & 1 != 0 }, rt & 2 != 0, false)
            }
            _ => Flow::Next,
        }
    }
}
