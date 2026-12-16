//! VU0 macro mode: COP2 instructions, which the EE runs one at a time on
//! VU0's registers. The helpers in `ps2recomp.h` give the semantics; this
//! picks the helper, operands and destination for each instruction.

use super::insn::{set32, word};
use r5900::{Insn, Opcode};

/// The accumulator, as a destination.
const ACC: &str = "ctx->vu_acc";
const Q: &str = "ps2_vu_bc(ctx->vu_q)";
const I: &str = "ps2_vu_bc(ctx->vu_i)";

/// Control registers, numbered as CFC2/CTC2 do (16 and up).
const STATUS: usize = 16;
const MAC: usize = 17;
const CLIP: usize = 18;
const R: usize = 20;
const I_REG: usize = 21;
const Q_REG: usize = 22;
const CMSAR0: usize = 27;
const FBRST: usize = 28;
const CMSAR1: usize = 31;

/// `None` for what is not translated: the lower instructions that touch VU0
/// integer registers outside of post-increment transfers.
pub(super) fn translate(insn: Insn) -> Option<String> {
    use Opcode::*;
    let (rt, fs, ft, fd) = (insn.rt(), insn.fs(), insn.ft(), insn.fd());
    let mask = insn.dest();
    let bc = format!("ps2_vu_bc(ctx->vf[{ft}][{}])", insn.bc());
    let (s, t) = (vf(fs), vf(ft));
    let dest = vf_dest(fd);
    let fmac = |dest: &str, op: &str, t: &str| fmac(dest, mask, op, &s, t);

    let stmt = match insn.opcode() {
        Qmfc2 => match rt {
            0 => ";".into(),
            _ => format!("ctx->gpr[{rt}] = ps2_vf128(ctx, {fs});"),
        },
        Qmtc2 => match fs {
            0 => ";".into(),
            _ => format!("ps2_set_vf128(ctx, {fs}, ctx->gpr[{rt}]);"),
        },
        Cfc2 => set32(rt, read_control(fs)),
        Vcallmsr => "ps2_vcall(ctx, ctx->vu_cmsar0);".into(),
        Vcallms => format!("ps2_vcall(ctx, {});", (insn.0 >> 6) & 0x7fff),
        Vlqi => format!("ps2_vu0_transfer(ctx, {}, {ft}, {mask}, 0);", fs & 15),
        Vsqi => format!("ps2_vu0_transfer(ctx, {}, {fs}, {mask}, 1);", ft & 15),
        Ctc2 => write_control(fs, &word(rt)),

        VaddBc => fmac(&dest, "ADD", &bc),
        VsubBc => fmac(&dest, "SUB", &bc),
        VmulBc => fmac(&dest, "MUL", &bc),
        VmaddBc => fmac(&dest, "MADD", &bc),
        VmsubBc => fmac(&dest, "MSUB", &bc),
        Vaddq => fmac(&dest, "ADD", Q),
        Vsubq => fmac(&dest, "SUB", Q),
        Vmulq => fmac(&dest, "MUL", Q),
        Vmaddq => fmac(&dest, "MADD", Q),
        Vmsubq => fmac(&dest, "MSUB", Q),
        Vaddi => fmac(&dest, "ADD", I),
        Vsubi => fmac(&dest, "SUB", I),
        Vmuli => fmac(&dest, "MUL", I),
        Vmaddi => fmac(&dest, "MADD", I),
        Vmsubi => fmac(&dest, "MSUB", I),
        Vadd => fmac(&dest, "ADD", &t),
        Vsub => fmac(&dest, "SUB", &t),
        Vmul => fmac(&dest, "MUL", &t),
        Vmadd => fmac(&dest, "MADD", &t),
        Vmsub => fmac(&dest, "MSUB", &t),
        Vopmsub => self::fmac(&dest, mask, "MSUB", &format!("ps2_vu_yzx({s})"), &format!("ps2_vu_zxy({t})")),

        VaddaBc => fmac(ACC, "ADD", &bc),
        VsubaBc => fmac(ACC, "SUB", &bc),
        VmulaBc => fmac(ACC, "MUL", &bc),
        VmaddaBc => fmac(ACC, "MADD", &bc),
        VmsubaBc => fmac(ACC, "MSUB", &bc),
        Vaddaq => fmac(ACC, "ADD", Q),
        Vsubaq => fmac(ACC, "SUB", Q),
        Vmulaq => fmac(ACC, "MUL", Q),
        Vmaddaq => fmac(ACC, "MADD", Q),
        Vmsubaq => fmac(ACC, "MSUB", Q),
        Vaddai => fmac(ACC, "ADD", I),
        Vsubai => fmac(ACC, "SUB", I),
        Vmulai => fmac(ACC, "MUL", I),
        Vmaddai => fmac(ACC, "MADD", I),
        Vmsubai => fmac(ACC, "MSUB", I),
        Vadda => fmac(ACC, "ADD", &t),
        Vsuba => fmac(ACC, "SUB", &t),
        Vmula => fmac(ACC, "MUL", &t),
        Vmadda => fmac(ACC, "MADD", &t),
        Vmsuba => fmac(ACC, "MSUB", &t),
        Vopmula => self::fmac(ACC, mask, "MUL", &format!("ps2_vu_yzx({s})"), &format!("ps2_vu_zxy({t})")),

        VmaxBc => store(fd, mask, format!("ps2_vu_max({s}, {bc})")),
        VminiBc => store(fd, mask, format!("ps2_vu_min({s}, {bc})")),
        Vmaxi => store(fd, mask, format!("ps2_vu_max({s}, {I})")),
        Vminii => store(fd, mask, format!("ps2_vu_min({s}, {I})")),
        Vmax => store(fd, mask, format!("ps2_vu_max({s}, {t})")),
        Vmini => store(fd, mask, format!("ps2_vu_min({s}, {t})")),

        // Lower instructions: ft is the destination, fs the source.
        Vftoi0 => store(ft, mask, format!("ps2_vu_ftoi({s}, 1.0f)")),
        Vftoi4 => store(ft, mask, format!("ps2_vu_ftoi({s}, 16.0f)")),
        Vftoi12 => store(ft, mask, format!("ps2_vu_ftoi({s}, 4096.0f)")),
        Vftoi15 => store(ft, mask, format!("ps2_vu_ftoi({s}, 32768.0f)")),
        Vitof0 => store(ft, mask, format!("ps2_vu_itof({s}, 1.0f)")),
        Vitof4 => store(ft, mask, format!("ps2_vu_itof({s}, 0.0625f)")),
        Vitof12 => store(ft, mask, format!("ps2_vu_itof({s}, 1.0f / 4096)")),
        Vitof15 => store(ft, mask, format!("ps2_vu_itof({s}, 1.0f / 32768)")),
        Vabs => store(ft, mask, format!("ps2_vu_abs({s})")),
        Vmove => store(ft, mask, s.clone()),
        Vmr32 => store(ft, mask, format!("ps2_vu_mr32({s})")),

        Vdiv => format!("ps2_vu_div(ctx, {}, {});", lane(fs, insn.fsf()), lane(ft, insn.ftf())),
        Vsqrt => format!("ps2_vu_sqrt(ctx, {});", lane(ft, insn.ftf())),
        Vrsqrt => format!("ps2_vu_rsqrt(ctx, {}, {});", lane(fs, insn.fsf()), lane(ft, insn.ftf())),
        Vnop | Vwaitq => ";".into(),

        _ => return None,
    };
    Some(stmt)
}

fn vf(reg: usize) -> String {
    format!("ps2_vf(ctx, {reg})")
}

fn lane(reg: usize, lane: usize) -> String {
    format!("ctx->vf[{reg}][{lane}]")
}

/// Where arithmetic writes `vf[reg]`: nowhere for VF0, whose flags still change.
fn vf_dest(reg: usize) -> String {
    match reg {
        0 => "NULL".into(),
        _ => format!("ctx->vf[{reg}]"),
    }
}

fn fmac(dest: &str, mask: u32, op: &str, s: &str, t: &str) -> String {
    format!("ps2_vu_fmac(ctx, {dest}, 0x{mask:X}, PS2_VU_{op}, {s}, {t});")
}

/// For instructions that change no flags, a write to VF0 does nothing at all.
fn store(reg: usize, mask: u32, value: String) -> String {
    match reg {
        0 => ";".into(),
        _ => format!("ps2_vu_store(ctx->vf[{reg}], 0x{mask:X}, {value});"),
    }
}

/// CFC2: an integer register (16 bits) or a control register. R reads as
/// its fraction; TPC and VPU-STAT read as 0, between synchronous calls.
fn read_control(reg: usize) -> String {
    match reg {
        1..=15 => format!("ctx->vi[{reg}]"),
        STATUS => "ctx->vu_status".into(),
        MAC => "ctx->vu_mac".into(),
        CLIP => "ctx->vu_clip".into(),
        R => "ctx->vu_r & 0x7FFFFFu".into(),
        I_REG => "ps2_f2u(ctx->vu_i)".into(),
        Q_REG => "ps2_f2u(ctx->vu_q)".into(),
        CMSAR0 => "ctx->vu_cmsar0".into(),
        FBRST => "ctx->vu_fbrst".into(),
        _ => "0u".into(),
    }
}

/// CTC2. Status takes only the sticky flags; MAC, TPC and VPU-STAT are
/// read-only. A write to FBRST keeps its enable bits: its reset and force
/// break bits have no pending work between synchronous calls. Writing CMSAR1
/// starts a VU1 microprogram through VIF1.
fn write_control(reg: usize, value: &str) -> String {
    match reg {
        1..=15 => format!("ctx->vi[{reg}] = {value} & 0xFFFFu;"),
        STATUS => format!("ctx->vu_status = (ctx->vu_status & ~VU_STATUS_STICKY) | ({value} & VU_STATUS_STICKY);"),
        CLIP => format!("ctx->vu_clip = {value} & 0xFFFFFFu;"),
        R => format!("ctx->vu_r = ({value} & 0x7FFFFFu) | 0x3F800000u;"),
        I_REG => format!("ctx->vu_i = ps2_u2f({value});"),
        Q_REG => format!("ctx->vu_q = ps2_u2f({value});"),
        CMSAR0 => format!("ctx->vu_cmsar0 = {value} & 0xFFFFu;"),
        FBRST => format!("ctx->vu_fbrst = {value} & 0x0C0Cu;"),
        // Submit MSCAL followed by three NOPs through the runtime's VIF1 FIFO.
        CMSAR1 => format!("MEM_WRITE128(ctx, 0x10005000u, ((U128){{0x14000000u | ({value} & 0x7FFu), 0}}));"),
        _ => ";".into(),
    }
}
