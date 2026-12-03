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
    /// FPU register fields of COP1 instructions.
    #[inline]
    pub fn ft(self) -> usize {
        self.rt()
    }
    #[inline]
    pub fn fs(self) -> usize {
        self.rd()
    }
    #[inline]
    pub fn fd(self) -> usize {
        self.sa() as usize
    }
    /// Code field of BREAK and SYSCALL.
    #[inline]
    pub fn code(self) -> u32 {
        (self.0 >> 6) & 0xF_FFFF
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
}
