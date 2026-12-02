use crate::Insn;

macro_rules! opcodes {
    ($($name:ident => $mnemonic:literal,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Opcode {
            $($name,)*
        }

        impl Opcode {
            pub fn mnemonic(self) -> &'static str {
                match self {
                    $(Opcode::$name => $mnemonic,)*
                }
            }
        }
    };
}

opcodes! {
    // SPECIAL
    Sll => "sll", Srl => "srl", Sra => "sra", Sllv => "sllv", Srlv => "srlv", Srav => "srav",
    Jr => "jr", Jalr => "jalr", Movz => "movz", Movn => "movn", Syscall => "syscall", Break => "break",
    Sync => "sync", Mfhi => "mfhi", Mthi => "mthi", Mflo => "mflo", Mtlo => "mtlo",
    Dsllv => "dsllv", Dsrlv => "dsrlv", Dsrav => "dsrav",
    Mult => "mult", Multu => "multu", Div => "div", Divu => "divu",
    Add => "add", Addu => "addu", Sub => "sub", Subu => "subu",
    And => "and", Or => "or", Xor => "xor", Nor => "nor", Mfsa => "mfsa", Mtsa => "mtsa",
    Slt => "slt", Sltu => "sltu", Dadd => "dadd", Daddu => "daddu", Dsub => "dsub", Dsubu => "dsubu",
    Tge => "tge", Tgeu => "tgeu", Tlt => "tlt", Tltu => "tltu", Teq => "teq", Tne => "tne",
    Dsll => "dsll", Dsrl => "dsrl", Dsra => "dsra", Dsll32 => "dsll32", Dsrl32 => "dsrl32", Dsra32 => "dsra32",
    // REGIMM
    Bltz => "bltz", Bgez => "bgez", Bltzl => "bltzl", Bgezl => "bgezl",
    Tgei => "tgei", Tgeiu => "tgeiu", Tlti => "tlti", Tltiu => "tltiu", Teqi => "teqi", Tnei => "tnei",
    Bltzal => "bltzal", Bgezal => "bgezal", Bltzall => "bltzall", Bgezall => "bgezall",
    Mtsab => "mtsab", Mtsah => "mtsah",
    // Coprocessor branches
    Bc0f => "bc0f", Bc0t => "bc0t", Bc0fl => "bc0fl", Bc0tl => "bc0tl",
    Bc1f => "bc1f", Bc1t => "bc1t", Bc1fl => "bc1fl", Bc1tl => "bc1tl",
    Bc2f => "bc2f", Bc2t => "bc2t", Bc2fl => "bc2fl", Bc2tl => "bc2tl",
    // Primary opcodes
    J => "j", Jal => "jal", Beq => "beq", Bne => "bne", Blez => "blez", Bgtz => "bgtz",
    Addi => "addi", Addiu => "addiu", Slti => "slti", Sltiu => "sltiu",
    Andi => "andi", Ori => "ori", Xori => "xori", Lui => "lui",
    Beql => "beql", Bnel => "bnel", Blezl => "blezl", Bgtzl => "bgtzl",
    Daddi => "daddi", Daddiu => "daddiu", Ldl => "ldl", Ldr => "ldr", Lq => "lq", Sq => "sq",
    Lb => "lb", Lh => "lh", Lwl => "lwl", Lw => "lw", Lbu => "lbu", Lhu => "lhu", Lwr => "lwr", Lwu => "lwu",
    Sb => "sb", Sh => "sh", Swl => "swl", Sw => "sw", Sdl => "sdl", Sdr => "sdr", Swr => "swr",
    Cache => "cache", Lwc1 => "lwc1", Pref => "pref", Lqc2 => "lqc2", Ld => "ld",
    Swc1 => "swc1", Sqc2 => "sqc2", Sd => "sd",
    // Not decoded further yet
    Cop0 => "cop0", Cop1 => "cop1", Cop2 => "cop2", Mmi => "mmi",
    Unknown => "unknown",
}

impl Insn {
    pub fn opcode(self) -> Opcode {
        use Opcode::*;
        match self.op() {
            0x00 => special(self.funct()),
            0x01 => regimm(self.rt()),
            0x02 => J,
            0x03 => Jal,
            0x04 => Beq,
            0x05 => Bne,
            0x06 => Blez,
            0x07 => Bgtz,
            0x08 => Addi,
            0x09 => Addiu,
            0x0A => Slti,
            0x0B => Sltiu,
            0x0C => Andi,
            0x0D => Ori,
            0x0E => Xori,
            0x0F => Lui,
            op @ 0x10..=0x12 => coprocessor(op - 0x10, self.rs(), self.rt()),
            0x14 => Beql,
            0x15 => Bnel,
            0x16 => Blezl,
            0x17 => Bgtzl,
            0x18 => Daddi,
            0x19 => Daddiu,
            0x1A => Ldl,
            0x1B => Ldr,
            0x1C => Mmi,
            0x1E => Lq,
            0x1F => Sq,
            0x20 => Lb,
            0x21 => Lh,
            0x22 => Lwl,
            0x23 => Lw,
            0x24 => Lbu,
            0x25 => Lhu,
            0x26 => Lwr,
            0x27 => Lwu,
            0x28 => Sb,
            0x29 => Sh,
            0x2A => Swl,
            0x2B => Sw,
            0x2C => Sdl,
            0x2D => Sdr,
            0x2E => Swr,
            0x2F => Cache,
            0x31 => Lwc1,
            0x33 => Pref,
            0x36 => Lqc2,
            0x37 => Ld,
            0x39 => Swc1,
            0x3E => Sqc2,
            0x3F => Sd,
            _ => Unknown,
        }
    }
}

fn special(funct: u32) -> Opcode {
    use Opcode::*;
    match funct {
        0x00 => Sll,
        0x02 => Srl,
        0x03 => Sra,
        0x04 => Sllv,
        0x06 => Srlv,
        0x07 => Srav,
        0x08 => Jr,
        0x09 => Jalr,
        0x0A => Movz,
        0x0B => Movn,
        0x0C => Syscall,
        0x0D => Break,
        0x0F => Sync,
        0x10 => Mfhi,
        0x11 => Mthi,
        0x12 => Mflo,
        0x13 => Mtlo,
        0x14 => Dsllv,
        0x16 => Dsrlv,
        0x17 => Dsrav,
        0x18 => Mult,
        0x19 => Multu,
        0x1A => Div,
        0x1B => Divu,
        0x20 => Add,
        0x21 => Addu,
        0x22 => Sub,
        0x23 => Subu,
        0x24 => And,
        0x25 => Or,
        0x26 => Xor,
        0x27 => Nor,
        0x28 => Mfsa,
        0x29 => Mtsa,
        0x2A => Slt,
        0x2B => Sltu,
        0x2C => Dadd,
        0x2D => Daddu,
        0x2E => Dsub,
        0x2F => Dsubu,
        0x30 => Tge,
        0x31 => Tgeu,
        0x32 => Tlt,
        0x33 => Tltu,
        0x34 => Teq,
        0x36 => Tne,
        0x38 => Dsll,
        0x3A => Dsrl,
        0x3B => Dsra,
        0x3C => Dsll32,
        0x3E => Dsrl32,
        0x3F => Dsra32,
        _ => Unknown,
    }
}

fn regimm(rt: usize) -> Opcode {
    use Opcode::*;
    match rt {
        0x00 => Bltz,
        0x01 => Bgez,
        0x02 => Bltzl,
        0x03 => Bgezl,
        0x08 => Tgei,
        0x09 => Tgeiu,
        0x0A => Tlti,
        0x0B => Tltiu,
        0x0C => Teqi,
        0x0E => Tnei,
        0x10 => Bltzal,
        0x11 => Bgezal,
        0x12 => Bltzall,
        0x13 => Bgezall,
        0x18 => Mtsab,
        0x19 => Mtsah,
        _ => Unknown,
    }
}

fn coprocessor(cop: u32, rs: usize, rt: usize) -> Opcode {
    use Opcode::*;
    const BRANCHES: [[Opcode; 4]; 3] =
        [[Bc0f, Bc0t, Bc0fl, Bc0tl], [Bc1f, Bc1t, Bc1fl, Bc1tl], [Bc2f, Bc2t, Bc2fl, Bc2tl]];
    match (rs, rt) {
        (0x08, 0..=3) => BRANCHES[cop as usize][rt],
        (0x08, _) => Unknown,
        _ => [Cop0, Cop1, Cop2][cop as usize],
    }
}
