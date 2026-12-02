use r5900::Insn;

/// `None` if not translated yet. Only for instructions with [`r5900::Flow::Next`].
pub(super) fn translate(insn: Insn) -> Option<String> {
    let (rs, rt, rd) = (insn.rs(), insn.rt(), insn.rd());
    let (imm, simm) = (insn.imm(), insn.simm());
    let stmt = match (insn.op(), insn.funct()) {
        _ if insn.0 == 0 => ";".to_string(),                                       // nop
        (0x00, 0x00) => set32(rd, format!("GPR32(ctx, {rt}) << {}", insn.sa())),   // sll
        (0x00, 0x21) => set32(rd, format!("GPR32(ctx, {rs}) + GPR32(ctx, {rt})")), // addu
        (0x00, 0x25) => set64(rd, format!("GPR64(ctx, {rs}) | GPR64(ctx, {rt})")), // or
        (0x09, _) => set32(rt, format!("GPR32(ctx, {rs}) + (uint32_t){simm}")),    // addiu
        (0x0D, _) => set64(rt, format!("GPR64(ctx, {rs}) | 0x{imm:X}u")),          // ori
        (0x0F, _) => set32(rt, format!("0x{:08X}u", u32::from(imm) << 16)),        // lui
        (0x23, _) => set32(rt, format!("MEM_READ32(ctx, {})", address(rs, simm))), // lw
        (0x2B, _) => format!("MEM_WRITE32(ctx, {}, GPR32(ctx, {rt}));", address(rs, simm)), // sw
        _ => return None,
    };
    Some(stmt)
}

/// Sign-extends to 64 bits. A `$zero` destination still evaluates the value,
/// which may be a load with side effects.
fn set32(reg: usize, value: String) -> String {
    match reg {
        0 => format!("(void)({value});"),
        _ => format!("SET_GPR32(ctx, {reg}, {value});"),
    }
}

fn set64(reg: usize, value: String) -> String {
    match reg {
        0 => format!("(void)({value});"),
        _ => format!("GPR64(ctx, {reg}) = {value};"),
    }
}

fn address(base: usize, offset: i32) -> String {
    match offset {
        0 => format!("GPR32(ctx, {base})"),
        _ => format!("GPR32(ctx, {base}) + (uint32_t){offset}"),
    }
}
