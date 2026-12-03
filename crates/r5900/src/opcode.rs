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
    // COP0 (system control)
    Mfc0 => "mfc0", Mtc0 => "mtc0", Tlbr => "tlbr", Tlbwi => "tlbwi", Tlbwr => "tlbwr", Tlbp => "tlbp",
    Eret => "eret", Ei => "ei", Di => "di",
    // COP1 (FPU)
    Mfc1 => "mfc1", Cfc1 => "cfc1", Mtc1 => "mtc1", Ctc1 => "ctc1",
    AddS => "add.s", SubS => "sub.s", MulS => "mul.s", DivS => "div.s", SqrtS => "sqrt.s", AbsS => "abs.s",
    MovS => "mov.s", NegS => "neg.s", RsqrtS => "rsqrt.s", AddaS => "adda.s", SubaS => "suba.s",
    MulaS => "mula.s", MaddS => "madd.s", MsubS => "msub.s", MaddaS => "madda.s", MsubaS => "msuba.s",
    CvtWS => "cvt.w.s", MaxS => "max.s", MinS => "min.s",
    CfS => "c.f.s", CEqS => "c.eq.s", CLtS => "c.lt.s", CLeS => "c.le.s", CvtSW => "cvt.s.w",
    // MMI: second multiply pipeline (HI1/LO1)
    Madd => "madd", Maddu => "maddu", Madd1 => "madd1", Maddu1 => "maddu1",
    Mult1 => "mult1", Multu1 => "multu1", Div1 => "div1", Divu1 => "divu1",
    Mfhi1 => "mfhi1", Mthi1 => "mthi1", Mflo1 => "mflo1", Mtlo1 => "mtlo1",
    // MMI: parallel (128-bit) instructions
    Plzcw => "plzcw",
    PmfhlLw => "pmfhl.lw", PmfhlUw => "pmfhl.uw", PmfhlSlw => "pmfhl.slw", PmfhlLh => "pmfhl.lh",
    PmfhlSh => "pmfhl.sh", PmthlLw => "pmthl.lw",
    Psllh => "psllh", Psrlh => "psrlh", Psrah => "psrah", Psllw => "psllw", Psrlw => "psrlw", Psraw => "psraw",
    Paddw => "paddw", Psubw => "psubw", Pcgtw => "pcgtw", Pmaxw => "pmaxw",
    Paddh => "paddh", Psubh => "psubh", Pcgth => "pcgth", Pmaxh => "pmaxh",
    Paddb => "paddb", Psubb => "psubb", Pcgtb => "pcgtb",
    Paddsw => "paddsw", Psubsw => "psubsw", Pextlw => "pextlw", Ppacw => "ppacw",
    Paddsh => "paddsh", Psubsh => "psubsh", Pextlh => "pextlh", Ppach => "ppach",
    Paddsb => "paddsb", Psubsb => "psubsb", Pextlb => "pextlb", Ppacb => "ppacb",
    Pext5 => "pext5", Ppac5 => "ppac5",
    Pabsw => "pabsw", Pceqw => "pceqw", Pminw => "pminw",
    Padsbh => "padsbh", Pabsh => "pabsh", Pceqh => "pceqh", Pminh => "pminh", Pceqb => "pceqb",
    Padduw => "padduw", Psubuw => "psubuw", Pextuw => "pextuw",
    Padduh => "padduh", Psubuh => "psubuh", Pextuh => "pextuh",
    Paddub => "paddub", Psubub => "psubub", Pextub => "pextub", Qfsrv => "qfsrv",
    Pmaddw => "pmaddw", Psllvw => "psllvw", Psrlvw => "psrlvw", Pmsubw => "pmsubw",
    Pmfhi => "pmfhi", Pmflo => "pmflo", Pinth => "pinth", Pmultw => "pmultw", Pdivw => "pdivw", Pcpyld => "pcpyld",
    Pmaddh => "pmaddh", Phmadh => "phmadh", Pand => "pand", Pxor => "pxor", Pmsubh => "pmsubh", Phmsbh => "phmsbh",
    Pexeh => "pexeh", Prevh => "prevh", Pmulth => "pmulth", Pdivbw => "pdivbw", Pexew => "pexew", Prot3w => "prot3w",
    Pmadduw => "pmadduw", Psravw => "psravw", Pmthi => "pmthi", Pmtlo => "pmtlo", Pinteh => "pinteh",
    Pmultuw => "pmultuw", Pdivuw => "pdivuw", Pcpyud => "pcpyud", Por => "por", Pnor => "pnor",
    Pexch => "pexch", Pcpyh => "pcpyh", Pexcw => "pexcw",
    // COP2 (VU0 macro mode). Transfers, then upper (FMAC) and lower instructions;
    // for the ...Bc forms the disassembler adds the broadcast lane to the name.
    Qmfc2 => "qmfc2", Cfc2 => "cfc2", Qmtc2 => "qmtc2", Ctc2 => "ctc2",
    VaddBc => "vadd", VsubBc => "vsub", VmaddBc => "vmadd", VmsubBc => "vmsub",
    VmaxBc => "vmax", VminiBc => "vmini", VmulBc => "vmul",
    Vaddq => "vaddq", Vsubq => "vsubq", Vmulq => "vmulq", Vmaddq => "vmaddq", Vmsubq => "vmsubq",
    Vaddi => "vaddi", Vsubi => "vsubi", Vmuli => "vmuli", Vmaddi => "vmaddi", Vmsubi => "vmsubi",
    Vmaxi => "vmaxi", Vminii => "vminii",
    Vadd => "vadd", Vsub => "vsub", Vmul => "vmul", Vmadd => "vmadd", Vmsub => "vmsub",
    Vmax => "vmax", Vmini => "vmini", Vopmsub => "vopmsub",
    VaddaBc => "vadda", VsubaBc => "vsuba", VmulaBc => "vmula", VmaddaBc => "vmadda", VmsubaBc => "vmsuba",
    Vaddaq => "vaddaq", Vsubaq => "vsubaq", Vmulaq => "vmulaq", Vmaddaq => "vmaddaq", Vmsubaq => "vmsubaq",
    Vaddai => "vaddai", Vsubai => "vsubai", Vmulai => "vmulai", Vmaddai => "vmaddai", Vmsubai => "vmsubai",
    Vadda => "vadda", Vsuba => "vsuba", Vmula => "vmula", Vmadda => "vmadda", Vmsuba => "vmsuba",
    Vopmula => "vopmula",
    Vitof0 => "vitof0", Vitof4 => "vitof4", Vitof12 => "vitof12", Vitof15 => "vitof15",
    Vftoi0 => "vftoi0", Vftoi4 => "vftoi4", Vftoi12 => "vftoi12", Vftoi15 => "vftoi15",
    Vabs => "vabs", Vclipw => "vclipw", Vnop => "vnop", Vmove => "vmove", Vmr32 => "vmr32",
    Vdiv => "vdiv", Vsqrt => "vsqrt", Vrsqrt => "vrsqrt", Vwaitq => "vwaitq",
    Viadd => "viadd", Visub => "visub", Viaddi => "viaddi", Viand => "viand", Vior => "vior",
    Vlqi => "vlqi", Vsqi => "vsqi", Vlqd => "vlqd", Vsqd => "vsqd",
    Vmtir => "vmtir", Vmfir => "vmfir", Vilwr => "vilwr", Viswr => "viswr",
    Vrnext => "vrnext", Vrget => "vrget", Vrinit => "vrinit", Vrxor => "vrxor",
    Vcallms => "vcallms", Vcallmsr => "vcallmsr",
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
            op @ 0x10..=0x12 => coprocessor(op - 0x10, self),
            0x14 => Beql,
            0x15 => Bnel,
            0x16 => Blezl,
            0x17 => Bgtzl,
            0x18 => Daddi,
            0x19 => Daddiu,
            0x1A => Ldl,
            0x1B => Ldr,
            0x1C => mmi(self),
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

fn coprocessor(cop: u32, insn: Insn) -> Opcode {
    use Opcode::*;
    const BRANCHES: [[Opcode; 4]; 3] =
        [[Bc0f, Bc0t, Bc0fl, Bc0tl], [Bc1f, Bc1t, Bc1fl, Bc1tl], [Bc2f, Bc2t, Bc2fl, Bc2tl]];
    match (cop, insn.rs()) {
        (_, 0x08) => BRANCHES[cop as usize].get(insn.rt()).copied().unwrap_or(Unknown),
        (0, _) => cop0(insn),
        (1, fmt) => fpu(fmt, insn.funct()),
        _ => cop2(insn),
    }
}

/// COP2: register transfers, or with the CO bit (25) a VU0 macro instruction.
/// Transfers carry an interlock bit (bit 0) that does not change what they do.
fn cop2(insn: Insn) -> Opcode {
    use Opcode::*;
    if insn.0 & (1 << 25) != 0 {
        return match insn.funct() {
            0x3C..=0x3F => vu_special2((insn.funct() & 3) | (insn.sa() << 2)),
            funct => vu_special1(funct),
        };
    }
    match insn.rs() {
        0x01 => Qmfc2,
        0x02 => Cfc2,
        0x05 => Qmtc2,
        0x06 => Ctc2,
        _ => Unknown,
    }
}

fn vu_special1(funct: u32) -> Opcode {
    use Opcode::*;
    match funct {
        0x00..=0x03 => VaddBc,
        0x04..=0x07 => VsubBc,
        0x08..=0x0B => VmaddBc,
        0x0C..=0x0F => VmsubBc,
        0x10..=0x13 => VmaxBc,
        0x14..=0x17 => VminiBc,
        0x18..=0x1B => VmulBc,
        0x1C => Vmulq,
        0x1D => Vmaxi,
        0x1E => Vmuli,
        0x1F => Vminii,
        0x20 => Vaddq,
        0x21 => Vmaddq,
        0x22 => Vaddi,
        0x23 => Vmaddi,
        0x24 => Vsubq,
        0x25 => Vmsubq,
        0x26 => Vsubi,
        0x27 => Vmsubi,
        0x28 => Vadd,
        0x29 => Vmadd,
        0x2A => Vmul,
        0x2B => Vmax,
        0x2C => Vsub,
        0x2D => Vmsub,
        0x2E => Vopmsub,
        0x2F => Vmini,
        0x30 => Viadd,
        0x31 => Visub,
        0x32 => Viaddi,
        0x34 => Viand,
        0x35 => Vior,
        0x38 => Vcallms,
        0x39 => Vcallmsr,
        _ => Unknown,
    }
}

/// Function fields 0x3C-0x3F: the low two bits and bits 10-6 together pick the instruction.
fn vu_special2(index: u32) -> Opcode {
    use Opcode::*;
    match index {
        0x00..=0x03 => VaddaBc,
        0x04..=0x07 => VsubaBc,
        0x08..=0x0B => VmaddaBc,
        0x0C..=0x0F => VmsubaBc,
        0x10 => Vitof0,
        0x11 => Vitof4,
        0x12 => Vitof12,
        0x13 => Vitof15,
        0x14 => Vftoi0,
        0x15 => Vftoi4,
        0x16 => Vftoi12,
        0x17 => Vftoi15,
        0x18..=0x1B => VmulaBc,
        0x1C => Vmulaq,
        0x1D => Vabs,
        0x1E => Vmulai,
        0x1F => Vclipw,
        0x20 => Vaddaq,
        0x21 => Vmaddaq,
        0x22 => Vaddai,
        0x23 => Vmaddai,
        0x24 => Vsubaq,
        0x25 => Vmsubaq,
        0x26 => Vsubai,
        0x27 => Vmsubai,
        0x28 => Vadda,
        0x29 => Vmadda,
        0x2A => Vmula,
        0x2C => Vsuba,
        0x2D => Vmsuba,
        0x2E => Vopmula,
        0x2F => Vnop,
        0x30 => Vmove,
        0x31 => Vmr32,
        0x34 => Vlqi,
        0x35 => Vsqi,
        0x36 => Vlqd,
        0x37 => Vsqd,
        0x38 => Vdiv,
        0x39 => Vsqrt,
        0x3A => Vrsqrt,
        0x3B => Vwaitq,
        0x3C => Vmtir,
        0x3D => Vmfir,
        0x3E => Vilwr,
        0x3F => Viswr,
        0x40 => Vrnext,
        0x41 => Vrget,
        0x42 => Vrinit,
        0x43 => Vrxor,
        _ => Unknown,
    }
}

/// MFC0/MTC0 of the debug (24) and performance counter (25) registers carry
/// a selector in the low bits (MFBPC, MFPC...); those are not decoded.
fn cop0(insn: Insn) -> Opcode {
    use Opcode::*;
    let plain_move = insn.0 & 0x7FF == 0;
    match (insn.rs(), insn.funct()) {
        (0x00, _) if plain_move => Mfc0,
        (0x04, _) if plain_move => Mtc0,
        (0x10, 0x01) => Tlbr,
        (0x10, 0x02) => Tlbwi,
        (0x10, 0x06) => Tlbwr,
        (0x10, 0x08) => Tlbp,
        (0x10, 0x18) => Eret,
        (0x10, 0x38) => Ei,
        (0x10, 0x39) => Di,
        _ => Unknown,
    }
}

fn fpu(fmt: usize, funct: u32) -> Opcode {
    use Opcode::*;
    match (fmt, funct) {
        (0x00, _) => Mfc1,
        (0x02, _) => Cfc1,
        (0x04, _) => Mtc1,
        (0x06, _) => Ctc1,
        (0x10, 0x00) => AddS,
        (0x10, 0x01) => SubS,
        (0x10, 0x02) => MulS,
        (0x10, 0x03) => DivS,
        (0x10, 0x04) => SqrtS,
        (0x10, 0x05) => AbsS,
        (0x10, 0x06) => MovS,
        (0x10, 0x07) => NegS,
        (0x10, 0x16) => RsqrtS,
        (0x10, 0x18) => AddaS,
        (0x10, 0x19) => SubaS,
        (0x10, 0x1A) => MulaS,
        (0x10, 0x1C) => MaddS,
        (0x10, 0x1D) => MsubS,
        (0x10, 0x1E) => MaddaS,
        (0x10, 0x1F) => MsubaS,
        (0x10, 0x24) => CvtWS,
        (0x10, 0x28) => MaxS,
        (0x10, 0x29) => MinS,
        (0x10, 0x30) => CfS,
        (0x10, 0x32) => CEqS,
        (0x10, 0x34) => CLtS,
        (0x10, 0x36) => CLeS,
        (0x14, 0x20) => CvtSW,
        _ => Unknown,
    }
}

/// MMI (primary opcode 0x1C). Four sub-tables (MMI0-3) are selected by the
/// function field and indexed by the `sa` field.
fn mmi(insn: Insn) -> Opcode {
    use Opcode::*;
    match insn.funct() {
        0x00 => Madd,
        0x01 => Maddu,
        0x04 => Plzcw,
        0x08 => mmi0(insn.sa()),
        0x09 => mmi2(insn.sa()),
        0x10 => Mfhi1,
        0x11 => Mthi1,
        0x12 => Mflo1,
        0x13 => Mtlo1,
        0x18 => Mult1,
        0x19 => Multu1,
        0x1A => Div1,
        0x1B => Divu1,
        0x20 => Madd1,
        0x21 => Maddu1,
        0x28 => mmi1(insn.sa()),
        0x29 => mmi3(insn.sa()),
        // PMFHL/PMTHL take their format (LW, UW...) in the sa field.
        0x30 => [PmfhlLw, PmfhlUw, PmfhlSlw, PmfhlLh, PmfhlSh].get(insn.sa() as usize).copied().unwrap_or(Unknown),
        0x31 if insn.sa() == 0 => PmthlLw,
        0x34 => Psllh,
        0x36 => Psrlh,
        0x37 => Psrah,
        0x3C => Psllw,
        0x3E => Psrlw,
        0x3F => Psraw,
        _ => Unknown,
    }
}

fn mmi0(sub: u32) -> Opcode {
    use Opcode::*;
    match sub {
        0x00 => Paddw,
        0x01 => Psubw,
        0x02 => Pcgtw,
        0x03 => Pmaxw,
        0x04 => Paddh,
        0x05 => Psubh,
        0x06 => Pcgth,
        0x07 => Pmaxh,
        0x08 => Paddb,
        0x09 => Psubb,
        0x0A => Pcgtb,
        0x10 => Paddsw,
        0x11 => Psubsw,
        0x12 => Pextlw,
        0x13 => Ppacw,
        0x14 => Paddsh,
        0x15 => Psubsh,
        0x16 => Pextlh,
        0x17 => Ppach,
        0x18 => Paddsb,
        0x19 => Psubsb,
        0x1A => Pextlb,
        0x1B => Ppacb,
        0x1E => Pext5,
        0x1F => Ppac5,
        _ => Unknown,
    }
}

fn mmi1(sub: u32) -> Opcode {
    use Opcode::*;
    match sub {
        0x01 => Pabsw,
        0x02 => Pceqw,
        0x03 => Pminw,
        0x04 => Padsbh,
        0x05 => Pabsh,
        0x06 => Pceqh,
        0x07 => Pminh,
        0x0A => Pceqb,
        0x10 => Padduw,
        0x11 => Psubuw,
        0x12 => Pextuw,
        0x14 => Padduh,
        0x15 => Psubuh,
        0x16 => Pextuh,
        0x18 => Paddub,
        0x19 => Psubub,
        0x1A => Pextub,
        0x1B => Qfsrv,
        _ => Unknown,
    }
}

fn mmi2(sub: u32) -> Opcode {
    use Opcode::*;
    match sub {
        0x00 => Pmaddw,
        0x02 => Psllvw,
        0x03 => Psrlvw,
        0x04 => Pmsubw,
        0x08 => Pmfhi,
        0x09 => Pmflo,
        0x0A => Pinth,
        0x0C => Pmultw,
        0x0D => Pdivw,
        0x0E => Pcpyld,
        0x10 => Pmaddh,
        0x11 => Phmadh,
        0x12 => Pand,
        0x13 => Pxor,
        0x14 => Pmsubh,
        0x15 => Phmsbh,
        0x1A => Pexeh,
        0x1B => Prevh,
        0x1C => Pmulth,
        0x1D => Pdivbw,
        0x1E => Pexew,
        0x1F => Prot3w,
        _ => Unknown,
    }
}

fn mmi3(sub: u32) -> Opcode {
    use Opcode::*;
    match sub {
        0x00 => Pmadduw,
        0x03 => Psravw,
        0x08 => Pmthi,
        0x09 => Pmtlo,
        0x0A => Pinteh,
        0x0C => Pmultuw,
        0x0D => Pdivuw,
        0x0E => Pcpyud,
        0x12 => Por,
        0x13 => Pnor,
        0x1A => Pexch,
        0x1B => Pcpyh,
        0x1E => Pexcw,
        _ => Unknown,
    }
}
