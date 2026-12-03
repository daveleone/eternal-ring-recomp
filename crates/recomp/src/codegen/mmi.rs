//! MMI: the R5900's 128-bit parallel instructions, and the scalar ones that
//! use the second multiply pipeline (MULT1, DIV1, MADD1...). A parallel
//! instruction calls the helper named after it in `include/ps2recomp.h`
//! (`pmfhl.lw` -> `ps2_pmfhl_lw`).

use super::insn::{dword, multiply, set64, word};
use r5900::{Insn, Opcode};

/// `None` if `insn` is not an MMI instruction.
pub(super) fn translate(insn: Insn) -> Option<String> {
    use Opcode::*;
    let (rs, rt, rd) = (insn.rs(), insn.rt(), insn.rd());
    let op = insn.opcode();
    let helper = format!("ps2_{}", op.mnemonic().replace('.', "_"));
    let (s, t) = (gpr(rs), gpr(rt));

    let stmt = match op {
        Madd => multiply("ps2_madd", 0, rd, rs, rt),
        Maddu => multiply("ps2_maddu", 0, rd, rs, rt),
        Madd1 => multiply("ps2_madd", 1, rd, rs, rt),
        Maddu1 => multiply("ps2_maddu", 1, rd, rs, rt),
        Mult1 => multiply("ps2_mult", 1, rd, rs, rt),
        Multu1 => multiply("ps2_multu", 1, rd, rs, rt),
        Div1 => format!("ps2_div(ctx, 1, {}, {});", word(rs), word(rt)),
        Divu1 => format!("ps2_divu(ctx, 1, {}, {});", word(rs), word(rt)),
        Mfhi1 => set64(rd, "ctx->hi.hi".into()),
        Mflo1 => set64(rd, "ctx->lo.hi".into()),
        Mthi1 => format!("ctx->hi.hi = {};", dword(rs)),
        Mtlo1 => format!("ctx->lo.hi = {};", dword(rs)),
        Plzcw => set64(rd, format!("ps2_plzcw({})", dword(rs))),

        Pmfhi => set128(rd, "ctx->hi".into()),
        Pmflo => set128(rd, "ctx->lo".into()),
        Pmthi => format!("ctx->hi = {s};"),
        Pmtlo => format!("ctx->lo = {s};"),
        PmfhlLw | PmfhlUw | PmfhlSlw | PmfhlLh | PmfhlSh => set128(rd, format!("{helper}(ctx)")),
        PmthlLw => format!("{helper}(ctx, {s});"),
        Pdivw | Pdivuw | Pdivbw => format!("{helper}(ctx, {s}, {t});"),
        // These also write HI and LO, or read SA, so they run even when rd is $zero.
        Pmultw | Pmultuw | Pmaddw | Pmadduw | Pmsubw | Pmulth | Pmaddh | Pmsubh | Phmadh | Phmsbh | Qfsrv => {
            set128(rd, format!("{helper}(ctx, {s}, {t})"))
        }

        Psllh | Psrlh | Psrah | Psllw | Psrlw | Psraw => set128(rd, format!("{helper}({t}, {}u)", insn.sa())),
        Pabsw | Pabsh | Pext5 | Ppac5 | Pexeh | Prevh | Pexew | Prot3w | Pexch | Pcpyh | Pexcw => {
            set128(rd, format!("{helper}({t})"))
        }
        Paddw | Psubw | Pcgtw | Pmaxw | Paddh | Psubh | Pcgth | Pmaxh | Paddb | Psubb | Pcgtb | Paddsw | Psubsw
        | Pextlw | Ppacw | Paddsh | Psubsh | Pextlh | Ppach | Paddsb | Psubsb | Pextlb | Ppacb | Pceqw | Pminw
        | Padsbh | Pceqh | Pminh | Pceqb | Padduw | Psubuw | Pextuw | Padduh | Psubuh | Pextuh | Paddub | Psubub
        | Pextub | Psllvw | Psrlvw | Psravw | Pinth | Pcpyld | Pand | Pxor | Pinteh | Pcpyud | Por | Pnor => {
            set128(rd, format!("{helper}({s}, {t})"))
        }

        _ => return None,
    };
    Some(stmt)
}

fn gpr(reg: usize) -> String {
    format!("ctx->gpr[{reg}]")
}

/// A `$zero` destination still evaluates the value, for its effect on HI/LO.
fn set128(reg: usize, value: String) -> String {
    match reg {
        0 => format!("(void)({value});"),
        _ => format!("ctx->gpr[{reg}] = {value};"),
    }
}
