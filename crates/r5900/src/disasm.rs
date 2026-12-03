use crate::{GPR_NAMES, Insn, Opcode};

/// Instructions not decoded yet print as `.word`.
pub fn disassemble(insn: Insn, pc: u32) -> String {
    use Opcode::*;
    let op = insn.opcode();
    let name = op.mnemonic();
    let [rs, rt, rd] = [insn.rs(), insn.rt(), insn.rd()].map(|r| GPR_NAMES[r]);
    let (sa, imm, simm) = (insn.sa(), insn.imm(), insn.simm());
    let [fs, ft, fd] = [insn.fs(), insn.ft(), insn.fd()];
    let branch = insn.branch_target(pc);

    match op {
        _ if insn.0 == 0 => "nop".into(),
        Or | Daddu if insn.rt() == 0 => format!("move {rd}, {rs}"),
        Beq if insn.rs() == 0 && insn.rt() == 0 => format!("b 0x{branch:08X}"),
        Jalr if insn.rd() == 31 => format!("jalr {rs}"),
        Mult | Multu | Mult1 | Multu1 | Madd | Maddu | Madd1 | Maddu1 if insn.rd() == 0 => {
            format!("{name} {rs}, {rt}")
        }
        Sync if sa & 0x10 != 0 => "sync.p".into(),

        Add | Addu | Sub | Subu | And | Or | Xor | Nor | Slt | Sltu | Dadd | Daddu | Dsub | Dsubu | Movz | Movn
        | Mult | Multu => format!("{name} {rd}, {rs}, {rt}"),
        Sllv | Srlv | Srav | Dsllv | Dsrlv | Dsrav => format!("{name} {rd}, {rt}, {rs}"),
        Sll | Srl | Sra | Dsll | Dsrl | Dsra | Dsll32 | Dsrl32 | Dsra32 => format!("{name} {rd}, {rt}, {sa}"),
        Mfhi | Mflo | Mfsa => format!("{name} {rd}"),
        Mthi | Mtlo | Mtsa | Jr => format!("{name} {rs}"),
        Jalr => format!("{name} {rd}, {rs}"),
        Div | Divu | Tge | Tgeu | Tlt | Tltu | Teq | Tne => format!("{name} {rs}, {rt}"),
        Break if insn.code() != 0 => format!("{name} {}", insn.code()),
        Syscall | Break | Sync | Tlbr | Tlbwi | Tlbwr | Tlbp | Eret | Ei | Di => name.into(),

        Addi | Addiu | Slti | Sltiu | Daddi | Daddiu => format!("{name} {rt}, {rs}, {simm}"),
        Andi | Ori | Xori => format!("{name} {rt}, {rs}, 0x{imm:X}"),
        Lui => format!("{name} {rt}, 0x{imm:X}"),
        Tgei | Tgeiu | Tlti | Tltiu | Teqi | Tnei | Mtsab | Mtsah => format!("{name} {rs}, {simm}"),

        Lb | Lbu | Lh | Lhu | Lw | Lwu | Lwl | Lwr | Ld | Ldl | Ldr | Lq | Sb | Sh | Sw | Swl | Swr | Sd | Sdl
        | Sdr | Sq => format!("{name} {rt}, {simm}({rs})"),
        Lwc1 | Swc1 => format!("{name} $f{}, {simm}({rs})", insn.rt()),
        Lqc2 | Sqc2 => format!("{name} vf{}, {simm}({rs})", insn.rt()),
        Cache | Pref => format!("{name} 0x{:X}, {simm}({rs})", insn.rt()),

        Beq | Bne | Beql | Bnel => format!("{name} {rs}, {rt}, 0x{branch:08X}"),
        Blez | Bgtz | Bltz | Bgez | Blezl | Bgtzl | Bltzl | Bgezl | Bltzal | Bgezal | Bltzall | Bgezall => {
            format!("{name} {rs}, 0x{branch:08X}")
        }
        Bc0f | Bc0t | Bc0fl | Bc0tl | Bc1f | Bc1t | Bc1fl | Bc1tl | Bc2f | Bc2t | Bc2fl | Bc2tl => {
            format!("{name} 0x{branch:08X}")
        }
        J | Jal => format!("{name} 0x{:08X}", insn.jump_target(pc)),

        AddS | SubS | MulS | DivS | MaxS | MinS | MaddS | MsubS | RsqrtS => format!("{name} $f{fd}, $f{fs}, $f{ft}"),
        AddaS | SubaS | MulaS | MaddaS | MsubaS | CfS | CEqS | CLtS | CLeS => format!("{name} $f{fs}, $f{ft}"),
        SqrtS => format!("{name} $f{fd}, $f{ft}"),
        AbsS | MovS | NegS | CvtWS | CvtSW => format!("{name} $f{fd}, $f{fs}"),
        Mfc1 | Mtc1 => format!("{name} {rt}, $f{fs}"),
        Cfc1 | Ctc1 => format!("{name} {rt}, ${fs}"),
        Mfc0 | Mtc0 => format!("{name} {rt}, ${}", insn.rd()),

        Mult1 | Multu1 | Madd | Maddu | Madd1 | Maddu1 | Paddw | Psubw | Pcgtw | Pmaxw | Paddh | Psubh | Pcgth
        | Pmaxh | Paddb | Psubb | Pcgtb | Paddsw | Psubsw | Pextlw | Ppacw | Paddsh | Psubsh | Pextlh | Ppach
        | Paddsb | Psubsb | Pextlb | Ppacb | Pceqw | Pminw | Padsbh | Pceqh | Pminh | Pceqb | Padduw | Psubuw
        | Pextuw | Padduh | Psubuh | Pextuh | Paddub | Psubub | Pextub | Qfsrv | Pmaddw | Pmsubw | Pinth | Pmultw
        | Pcpyld | Pmaddh | Phmadh | Pand | Pxor | Pmsubh | Phmsbh | Pmulth | Pmadduw | Pinteh | Pmultuw | Pcpyud
        | Por | Pnor => format!("{name} {rd}, {rs}, {rt}"),
        Pabsw | Pabsh | Pext5 | Ppac5 | Pexeh | Prevh | Pexew | Prot3w | Pexch | Pcpyh | Pexcw => {
            format!("{name} {rd}, {rt}")
        }
        Plzcw => format!("{name} {rd}, {rs}"),
        Psllh | Psrlh | Psrah | Psllw | Psrlw | Psraw => format!("{name} {rd}, {rt}, {sa}"),
        Psllvw | Psrlvw | Psravw => format!("{name} {rd}, {rt}, {rs}"),
        Mfhi1 | Mflo1 | Pmfhi | Pmflo | PmfhlLw | PmfhlUw | PmfhlSlw | PmfhlLh | PmfhlSh => format!("{name} {rd}"),
        Mthi1 | Mtlo1 | Pmthi | Pmtlo | PmthlLw => format!("{name} {rs}"),
        Div1 | Divu1 | Pdivw | Pdivuw | Pdivbw => format!("{name} {rs}, {rt}"),

        Cop2 | Unknown => format!(".word 0x{:08X}", insn.0),
    }
}
