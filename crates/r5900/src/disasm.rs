use crate::{Class, GPR_NAMES, Insn};

/// Disassemble one instruction at `pc`. Covers the common integer subset;
/// anything else is printed as a raw word so output is always usable.
pub fn disassemble(insn: Insn, pc: u32) -> String {
    let (rs, rt, rd) = (GPR_NAMES[insn.rs()], GPR_NAMES[insn.rt()], GPR_NAMES[insn.rd()]);
    if insn.0 == 0 {
        return "nop".into();
    }
    match insn.op() {
        0x00 => match insn.funct() {
            0x00 => format!("sll {rd}, {rt}, {}", insn.sa()),
            0x02 => format!("srl {rd}, {rt}, {}", insn.sa()),
            0x03 => format!("sra {rd}, {rt}, {}", insn.sa()),
            0x08 => format!("jr {rs}"),
            0x09 => format!("jalr {rd}, {rs}"),
            0x0C => "syscall".into(),
            0x21 => format!("addu {rd}, {rs}, {rt}"),
            0x23 => format!("subu {rd}, {rs}, {rt}"),
            0x24 => format!("and {rd}, {rs}, {rt}"),
            0x25 if insn.rt() == 0 => format!("move {rd}, {rs}"),
            0x25 => format!("or {rd}, {rs}, {rt}"),
            0x2A => format!("slt {rd}, {rs}, {rt}"),
            0x2B => format!("sltu {rd}, {rs}, {rt}"),
            0x2D => format!("daddu {rd}, {rs}, {rt}"),
            _ => raw(insn),
        },
        0x02 => format!("j 0x{:08X}", insn.jump_target(pc)),
        0x03 => format!("jal 0x{:08X}", insn.jump_target(pc)),
        0x04 => format!("beq {rs}, {rt}, 0x{:08X}", insn.branch_target(pc)),
        0x05 => format!("bne {rs}, {rt}, 0x{:08X}", insn.branch_target(pc)),
        0x09 => format!("addiu {rt}, {rs}, {}", insn.simm()),
        0x0C => format!("andi {rt}, {rs}, 0x{:X}", insn.imm()),
        0x0D => format!("ori {rt}, {rs}, 0x{:X}", insn.imm()),
        0x0F => format!("lui {rt}, 0x{:X}", insn.imm()),
        0x20 => format!("lb {rt}, {}({rs})", insn.simm()),
        0x23 => format!("lw {rt}, {}({rs})", insn.simm()),
        0x24 => format!("lbu {rt}, {}({rs})", insn.simm()),
        0x28 => format!("sb {rt}, {}({rs})", insn.simm()),
        0x2B => format!("sw {rt}, {}({rs})", insn.simm()),
        0x37 => format!("ld {rt}, {}({rs})", insn.simm()),
        0x3F => format!("sd {rt}, {}({rs})", insn.simm()),
        0x1E => format!("lq {rt}, {}({rs})", insn.simm()),
        0x1F => format!("sq {rt}, {}({rs})", insn.simm()),
        _ => match insn.class() {
            Class::Branch { .. } => format!("branch 0x{:08X}  ; {}", insn.branch_target(pc), raw(insn)),
            _ => raw(insn),
        },
    }
}

fn raw(insn: Insn) -> String {
    format!(".word 0x{:08X}", insn.0)
}
