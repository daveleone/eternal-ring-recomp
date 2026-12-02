use r5900::{Insn, Opcode};

/// `None` if not translated yet. Only for instructions with [`r5900::Flow::Next`].
pub(super) fn translate(insn: Insn) -> Option<String> {
    use Opcode::*;
    let (rs, rt, rd, sa) = (insn.rs(), insn.rt(), insn.rd(), insn.sa());
    let (imm, simm) = (insn.imm(), insn.simm());
    let addr = address(rs, simm);

    let stmt = match insn.opcode() {
        _ if insn.0 == 0 => ";".into(), // nop
        Sync | Cache | Pref => ";".into(),

        Sll => set32(rd, format!("{} << {sa}", word(rt))),
        Srl => set32(rd, format!("{} >> {sa}", word(rt))),
        Sra => set32(rd, format!("(int32_t){} >> {sa}", word(rt))),
        Sllv => set32(rd, format!("{} << ({} & 31)", word(rt), word(rs))),
        Srlv => set32(rd, format!("{} >> ({} & 31)", word(rt), word(rs))),
        Srav => set32(rd, format!("(int32_t){} >> ({} & 31)", word(rt), word(rs))),
        Dsll => set64(rd, format!("{} << {sa}", dword(rt))),
        Dsrl => set64(rd, format!("{} >> {sa}", dword(rt))),
        Dsra => set64(rd, format!("{} >> {sa}", signed(rt))),
        Dsll32 => set64(rd, format!("{} << {}", dword(rt), sa + 32)),
        Dsrl32 => set64(rd, format!("{} >> {}", dword(rt), sa + 32)),
        Dsra32 => set64(rd, format!("{} >> {}", signed(rt), sa + 32)),
        Dsllv => set64(rd, format!("{} << ({} & 63)", dword(rt), word(rs))),
        Dsrlv => set64(rd, format!("{} >> ({} & 63)", dword(rt), word(rs))),
        Dsrav => set64(rd, format!("{} >> ({} & 63)", signed(rt), word(rs))),

        // Overflow exceptions (ADD, SUB, ADDI, DADD...) are not emulated.
        Add | Addu => set32(rd, format!("{} + {}", word(rs), word(rt))),
        Sub | Subu => set32(rd, format!("{} - {}", word(rs), word(rt))),
        Dadd | Daddu => set64(rd, format!("{} + {}", dword(rs), dword(rt))),
        Dsub | Dsubu => set64(rd, format!("{} - {}", dword(rs), dword(rt))),
        And => set64(rd, format!("{} & {}", dword(rs), dword(rt))),
        Or => set64(rd, format!("{} | {}", dword(rs), dword(rt))),
        Xor => set64(rd, format!("{} ^ {}", dword(rs), dword(rt))),
        Nor => set64(rd, format!("~({} | {})", dword(rs), dword(rt))),
        Slt => set64(rd, format!("{} < {}", signed(rs), signed(rt))),
        Sltu => set64(rd, format!("{} < {}", dword(rs), dword(rt))),
        Movz => format!("if ({} == 0) {}", dword(rt), set64(rd, dword(rs))),
        Movn => format!("if ({} != 0) {}", dword(rt), set64(rd, dword(rs))),

        Addi | Addiu => set32(rt, format!("{} + (uint32_t){simm}", word(rs))),
        Daddi | Daddiu => set64(rt, format!("{} + (uint64_t){simm}", dword(rs))),
        Slti => set64(rt, format!("{} < {simm}", signed(rs))),
        Sltiu => set64(rt, format!("{} < (uint64_t){simm}", dword(rs))),
        Andi => set64(rt, format!("{} & 0x{imm:X}u", dword(rs))),
        Ori => set64(rt, format!("{} | 0x{imm:X}u", dword(rs))),
        Xori => set64(rt, format!("{} ^ 0x{imm:X}u", dword(rs))),
        Lui => set32(rt, format!("0x{:08X}u", u32::from(imm) << 16)),

        Mfhi => set64(rd, "ctx->hi.lo".into()),
        Mflo => set64(rd, "ctx->lo.lo".into()),
        Mthi => format!("ctx->hi.lo = {};", dword(rs)),
        Mtlo => format!("ctx->lo.lo = {};", dword(rs)),
        Mult => multiply("ps2_mult", rd, rs, rt),
        Multu => multiply("ps2_multu", rd, rs, rt),
        Div => format!("ps2_div(ctx, {}, {});", word(rs), word(rt)),
        Divu => format!("ps2_divu(ctx, {}, {});", word(rs), word(rt)),

        Lb => set64(rt, format!("(uint64_t)(int8_t)MEM_READ8(ctx, {addr})")),
        Lbu => set64(rt, format!("MEM_READ8(ctx, {addr})")),
        Lh => set64(rt, format!("(uint64_t)(int16_t)MEM_READ16(ctx, {addr})")),
        Lhu => set64(rt, format!("MEM_READ16(ctx, {addr})")),
        Lw => set32(rt, format!("MEM_READ32(ctx, {addr})")),
        Lwu => set64(rt, format!("MEM_READ32(ctx, {addr})")),
        Ld => set64(rt, format!("MEM_READ64(ctx, {addr})")),
        Lwl => set64(rt, format!("ps2_lwl(ctx, {addr}, {})", dword(rt))),
        Lwr => set64(rt, format!("ps2_lwr(ctx, {addr}, {})", dword(rt))),
        Ldl => set64(rt, format!("ps2_ldl(ctx, {addr}, {})", dword(rt))),
        Ldr => set64(rt, format!("ps2_ldr(ctx, {addr}, {})", dword(rt))),
        Lq => match rt {
            0 => format!("(void)MEM_READ128(ctx, ({addr}) & ~15u);"),
            _ => format!("ctx->gpr[{rt}] = MEM_READ128(ctx, ({addr}) & ~15u);"),
        },

        Sb => format!("MEM_WRITE8(ctx, {addr}, (uint8_t){});", word(rt)),
        Sh => format!("MEM_WRITE16(ctx, {addr}, (uint16_t){});", word(rt)),
        Sw => format!("MEM_WRITE32(ctx, {addr}, {});", word(rt)),
        Sd => format!("MEM_WRITE64(ctx, {addr}, {});", dword(rt)),
        Swl => format!("ps2_swl(ctx, {addr}, {});", word(rt)),
        Swr => format!("ps2_swr(ctx, {addr}, {});", word(rt)),
        Sdl => format!("ps2_sdl(ctx, {addr}, {});", dword(rt)),
        Sdr => format!("ps2_sdr(ctx, {addr}, {});", dword(rt)),
        Sq => format!("MEM_WRITE128(ctx, ({addr}) & ~15u, ctx->gpr[{rt}]);"),

        _ => return None,
    };
    Some(stmt)
}

/// The R5900 also copies LO to rd.
fn multiply(helper: &str, rd: usize, rs: usize, rt: usize) -> String {
    let call = format!("{helper}(ctx, {}, {});", word(rs), word(rt));
    match rd {
        0 => call,
        _ => format!("{call} {}", set64(rd, "ctx->lo.lo".into())),
    }
}

fn word(reg: usize) -> String {
    format!("GPR32(ctx, {reg})")
}

fn dword(reg: usize) -> String {
    format!("GPR64(ctx, {reg})")
}

fn signed(reg: usize) -> String {
    format!("(int64_t)GPR64(ctx, {reg})")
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
