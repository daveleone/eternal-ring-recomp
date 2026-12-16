use super::{mmi, vu0};
use r5900::{Insn, Opcode};

/// `None` if not translated yet. Only for instructions with [`r5900::Flow::Next`].
pub(super) fn translate(insn: Insn) -> Option<String> {
    use Opcode::*;
    let (rs, rt, rd, sa) = (insn.rs(), insn.rt(), insn.rd(), insn.sa());
    let (fs, ft, fd) = (insn.fs(), insn.ft(), insn.fd());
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
        Mfsa => set64(rd, "ctx->sa".into()),
        Mtsa => format!("ctx->sa = {};", word(rs)),
        Mtsab => format!("ctx->sa = ({} ^ 0x{:X}u) & 15;", word(rs), imm & 15),
        Mtsah => format!("ctx->sa = (({} ^ 0x{:X}u) & 7) << 1;", word(rs), imm & 7),

        Mult => multiply("ps2_mult", 0, rd, rs, rt),
        Multu => multiply("ps2_multu", 0, rd, rs, rt),
        Div => format!("ps2_div(ctx, 0, {}, {});", word(rs), word(rt)),
        Divu => format!("ps2_divu(ctx, 0, {}, {});", word(rs), word(rt)),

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
        Lqc2 => match ft {
            0 => format!("(void)MEM_READ128(ctx, ({addr}) & ~15u);"),
            _ => format!("ps2_set_vf128(ctx, {ft}, MEM_READ128(ctx, ({addr}) & ~15u));"),
        },
        Sqc2 => format!("MEM_WRITE128(ctx, ({addr}) & ~15u, ps2_vf128(ctx, {ft}));"),

        Lwc1 => format!("{} = ps2_u2f(MEM_READ32(ctx, {addr}));", fpr(ft)),
        Swc1 => format!("MEM_WRITE32(ctx, {addr}, ps2_f2u({}));", fpr(ft)),
        Mfc1 => set32(rt, format!("ps2_f2u({})", fpr(fs))),
        Mtc1 => format!("{} = ps2_u2f({});", fpr(fs), word(rt)),
        Cfc1 if fs >= 16 => set32(rt, "ps2_read_fcr31(ctx)".into()),
        Cfc1 => set32(rt, "FPU_FCR0".into()),
        Ctc1 if fs == 31 => format!("ctx->fcr31 = {};", word(rt)),
        Ctc1 => ";".into(),

        Mfc0 | Mtc0 if matches!(rd, COP0_DEBUG | COP0_PERF) => return None,
        Mfc0 if rd == COP0_COUNT => set32(rt, "ps2_mfc0_count(ctx)".into()),
        Mfc0 => set32(rt, format!("ctx->cop0[{rd}]")),
        Mtc0 if rd == COP0_COUNT => format!("ps2_mtc0_count(ctx, {});", word(rt)),
        Mtc0 if rd == COP0_PRID => ";".into(), // read-only
        Mtc0 => format!("ctx->cop0[{rd}] = {};", word(rt)),
        Ei => "ctx->cop0[COP0_STATUS] |= STATUS_EIE;".into(),
        Di => "ctx->cop0[COP0_STATUS] &= ~STATUS_EIE;".into(),

        AddS => fpu(&fpr(fd), "ps2_add_s", &[fs, ft]),
        SubS => fpu(&fpr(fd), "ps2_sub_s", &[fs, ft]),
        MulS => fpu(&fpr(fd), "ps2_mul_s", &[fs, ft]),
        DivS => fpu(&fpr(fd), "ps2_div_s", &[fs, ft]),
        MaddS => fpu(&fpr(fd), "ps2_madd_s", &[fs, ft]),
        MsubS => fpu(&fpr(fd), "ps2_msub_s", &[fs, ft]),
        AddaS => fpu(ACC, "ps2_add_s", &[fs, ft]),
        SubaS => fpu(ACC, "ps2_sub_s", &[fs, ft]),
        MulaS => fpu(ACC, "ps2_mul_s", &[fs, ft]),
        MaddaS => fpu(ACC, "ps2_madda_s", &[fs, ft]),
        MsubaS => fpu(ACC, "ps2_msuba_s", &[fs, ft]),
        SqrtS => fpu(&fpr(fd), "ps2_sqrt_s", &[ft]),
        RsqrtS => fpu(&fpr(fd), "ps2_rsqrt_s", &[fs, ft]),
        AbsS => fpu(&fpr(fd), "ps2_abs_s", &[fs]),
        NegS => fpu(&fpr(fd), "ps2_neg_s", &[fs]),
        MaxS => fpu(&fpr(fd), "ps2_max_s", &[fs, ft]),
        MinS => fpu(&fpr(fd), "ps2_min_s", &[fs, ft]),
        MovS => format!("{} = {};", fpr(fd), fpr(fs)),
        CvtSW => format!("{} = ps2_cvt_s_w({});", fpr(fd), fpr(fs)),
        CvtWS => format!("{} = ps2_cvt_w_s({});", fpr(fd), fpr(fs)),
        CfS => "ctx->fcr31 &= ~FCR31_C;".into(),
        CEqS => format!("ps2_c_eq_s(ctx, {}, {});", fpr(fs), fpr(ft)),
        CLtS => format!("ps2_c_lt_s(ctx, {}, {});", fpr(fs), fpr(ft)),
        CLeS => format!("ps2_c_le_s(ctx, {}, {});", fpr(fs), fpr(ft)),

        // COP2: VU0 macro mode.
        _ if insn.op() == 0x12 => return vu0::translate(insn),
        _ => return mmi::translate(insn),
    };
    Some(stmt)
}

/// The R5900 also copies LO (LO1 for pipeline 1) to rd.
pub(super) fn multiply(helper: &str, pipe: u8, rd: usize, rs: usize, rt: usize) -> String {
    let call = format!("{helper}(ctx, {pipe}, {}, {});", word(rs), word(rt));
    let lo = if pipe == 0 { "ctx->lo.lo" } else { "ctx->lo.hi" };
    match rd {
        0 => call,
        _ => format!("{call} {}", set64(rd, lo.into())),
    }
}

const ACC: &str = "ctx->acc";

const COP0_COUNT: usize = 9;
const COP0_PRID: usize = 15;
const COP0_DEBUG: usize = 24;
const COP0_PERF: usize = 25;

/// `dest = helper(ctx, $f...);`
fn fpu(dest: &str, helper: &str, sources: &[usize]) -> String {
    let args: Vec<String> = sources.iter().map(|&reg| fpr(reg)).collect();
    format!("{dest} = {helper}(ctx, {});", args.join(", "))
}

fn fpr(reg: usize) -> String {
    format!("ctx->fpr[{reg}]")
}

pub(super) fn word(reg: usize) -> String {
    if reg == 0 { "0u".into() } else { format!("GPR32(ctx, {reg})") }
}

pub(super) fn dword(reg: usize) -> String {
    if reg == 0 { "0ULL".into() } else { format!("GPR64(ctx, {reg})") }
}

fn signed(reg: usize) -> String {
    format!("(int64_t){}", dword(reg))
}

/// Sign-extends to 64 bits. A `$zero` destination still evaluates the value,
/// which may be a load with side effects.
pub(super) fn set32(reg: usize, value: String) -> String {
    match reg {
        0 => format!("(void)({value});"),
        _ => format!("SET_GPR32(ctx, {reg}, {value});"),
    }
}

pub(super) fn set64(reg: usize, value: String) -> String {
    match reg {
        0 => format!("(void)({value});"),
        _ => format!("GPR64(ctx, {reg}) = {value};"),
    }
}

fn address(base: usize, offset: i32) -> String {
    match offset {
        0 => word(base),
        _ => format!("{} + (uint32_t){offset}", word(base)),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn zero_operands_are_literals() {
        assert_eq!(super::word(0), "0u");
        assert_eq!(super::dword(0), "0ULL");
        assert_eq!(super::address(0, 0), "0u");
    }
}
