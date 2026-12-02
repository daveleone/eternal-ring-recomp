/// A raw 32-bit instruction word with field accessors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Insn(pub u32);

impl Insn {
    #[inline]
    pub fn op(self) -> u32 {
        self.0 >> 26
    }
    #[inline]
    pub fn rs(self) -> usize {
        ((self.0 >> 21) & 31) as usize
    }
    #[inline]
    pub fn rt(self) -> usize {
        ((self.0 >> 16) & 31) as usize
    }
    #[inline]
    pub fn rd(self) -> usize {
        ((self.0 >> 11) & 31) as usize
    }
    #[inline]
    pub fn sa(self) -> u32 {
        (self.0 >> 6) & 31
    }
    #[inline]
    pub fn funct(self) -> u32 {
        self.0 & 63
    }
    #[inline]
    pub fn imm(self) -> u16 {
        self.0 as u16
    }
    #[inline]
    pub fn simm(self) -> i32 {
        self.0 as u16 as i16 as i32
    }
    #[inline]
    pub fn target(self) -> u32 {
        self.0 & 0x03FF_FFFF
    }

    /// Absolute target of a J/JAL located at `pc`.
    pub fn jump_target(self, pc: u32) -> u32 {
        (pc.wrapping_add(4) & 0xF000_0000) | (self.target() << 2)
    }

    /// Target of a PC-relative branch located at `pc`.
    pub fn branch_target(self, pc: u32) -> u32 {
        pc.wrapping_add(4).wrapping_add((self.simm() << 2) as u32)
    }

    /// Coarse classification, enough for control-flow analysis.
    pub fn class(self) -> Class {
        match self.op() {
            0x00 => match self.funct() {
                0x08 if self.rs() == 31 => Class::Return,
                0x08 => Class::JumpRegister,
                0x09 => Class::CallRegister,
                0x0C => Class::Syscall,
                0x0D => Class::Break,
                _ => Class::Other,
            },
            0x01 => match self.rt() {
                // BLTZAL, BGEZAL, BLTZALL, BGEZALL
                0x10..=0x13 => Class::Call,
                // BLTZ, BGEZ, BLTZL, BGEZL
                0x00..=0x03 => Class::Branch { likely: self.rt() & 2 != 0 },
                _ => Class::Other,
            },
            0x02 => Class::Jump,
            0x03 => Class::Call,
            0x04..=0x07 => Class::Branch { likely: false },
            0x14..=0x17 => Class::Branch { likely: true },
            // COP0/1/2 branches: BCxF/BCxT/BCxFL/BCxTL
            0x10..=0x12 if self.rs() == 0x08 => Class::Branch { likely: self.rt() & 2 != 0 },
            0x1C => Class::Mmi,
            0x11 => Class::Fpu,
            0x12 => Class::Vu0Macro,
            _ => Class::Other,
        }
    }

    /// True if this instruction has a delay slot.
    pub fn has_delay_slot(self) -> bool {
        matches!(
            self.class(),
            Class::Branch { .. }
                | Class::Jump
                | Class::Call
                | Class::Return
                | Class::JumpRegister
                | Class::CallRegister
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    /// Conditional branch. `likely` branches nullify the delay slot when not taken.
    Branch {
        likely: bool,
    },
    /// J
    Jump,
    /// JAL, BxxAL
    Call,
    /// JR $ra
    Return,
    /// JR to anything other than $ra (switch tables, tail calls through pointers)
    JumpRegister,
    /// JALR (function pointers)
    CallRegister,
    Syscall,
    Break,
    Mmi,
    Fpu,
    Vu0Macro,
    Other,
}
