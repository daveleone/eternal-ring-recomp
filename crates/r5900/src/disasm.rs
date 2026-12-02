use crate::{Cond, Flow, GPR_NAMES, Insn};

/// Unknown instructions print as `.word`.
pub fn disassemble(insn: Insn, pc: u32) -> String {
    if insn.0 == 0 {
        return "nop".into();
    }
    match insn.flow(pc) {
        Flow::Next => plain(insn),
        flow => control_flow(flow),
    }
}

fn control_flow(flow: Flow) -> String {
    let reg = |r: usize| GPR_NAMES[r];
    match flow {
        Flow::Branch { cond: Cond::Eq(0, 0), target, likely: false, link: false } => format!("b 0x{target:08X}"),
        Flow::Branch { cond, target, likely, link } => {
            let (base, operands) = match cond {
                Cond::Eq(a, b) => ("beq".to_string(), format!("{}, {}, ", reg(a), reg(b))),
                Cond::Ne(a, b) => ("bne".to_string(), format!("{}, {}, ", reg(a), reg(b))),
                Cond::Lez(a) => ("blez".to_string(), format!("{}, ", reg(a))),
                Cond::Gtz(a) => ("bgtz".to_string(), format!("{}, ", reg(a))),
                Cond::Ltz(a) => ("bltz".to_string(), format!("{}, ", reg(a))),
                Cond::Gez(a) => ("bgez".to_string(), format!("{}, ", reg(a))),
                Cond::Cop { cop, set } => (format!("bc{cop}{}", if set { 't' } else { 'f' }), String::new()),
            };
            let suffix = match (link, likely) {
                (false, false) => "",
                (false, true) => "l",
                (true, false) => "al",
                (true, true) => "all",
            };
            format!("{base}{suffix} {operands}0x{target:08X}")
        }
        Flow::Jump { target, link } => format!("{} 0x{target:08X}", if link { "jal" } else { "j" }),
        Flow::JumpRegister { rs, link: None } => format!("jr {}", reg(rs)),
        Flow::JumpRegister { rs, link: Some(31) } => format!("jalr {}", reg(rs)),
        Flow::JumpRegister { rs, link: Some(rd) } => format!("jalr {}, {}", reg(rd), reg(rs)),
        Flow::Syscall => "syscall".into(),
        Flow::Break => "break".into(),
        Flow::Next => unreachable!("handled by plain()"),
    }
}

fn plain(insn: Insn) -> String {
    let (rs, rt, rd) = (GPR_NAMES[insn.rs()], GPR_NAMES[insn.rt()], GPR_NAMES[insn.rd()]);
    match insn.op() {
        0x00 => match insn.funct() {
            0x00 => format!("sll {rd}, {rt}, {}", insn.sa()),
            0x02 => format!("srl {rd}, {rt}, {}", insn.sa()),
            0x03 => format!("sra {rd}, {rt}, {}", insn.sa()),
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
        _ => raw(insn),
    }
}

fn raw(insn: Insn) -> String {
    format!(".word 0x{:08X}", insn.0)
}
