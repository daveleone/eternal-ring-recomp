//! Instruction tests built from hand-assembled words, so CI needs no game data.

use r5900::{Cond, Flow, Insn, Opcode, disassemble};

const PC: u32 = 0x0010_0000;

fn flow(word: u32) -> Flow {
    Insn(word).flow(PC)
}

#[test]
fn opcodes() {
    let op = |w| Insn(w).opcode();
    assert_eq!(op(0x0085_102B), Opcode::Sltu);
    assert_eq!(op(0x0004_103C), Opcode::Dsll32);
    assert_eq!(op(0x0401_0001), Opcode::Bgez);
    assert_eq!(op(0x7FBF_0000), Opcode::Sq);
    assert_eq!(op(0x8888_0003), Opcode::Lwl);
    assert_eq!(op(0x4100_0001), Opcode::Bc0f);
    assert_eq!(op(0x4503_0001), Opcode::Bc1tl);
    assert_eq!(op(0x4602_0800), Opcode::AddS);
    assert_eq!(op(0x4680_0820), Opcode::CvtSW);
    assert_eq!(op(0x4442_F800), Opcode::Cfc1);
    assert_eq!(op(0x4620_0000), Opcode::Unknown);
    assert_eq!(op(0x4002_6000), Opcode::Mfc0);
    assert_eq!(op(0x4082_4800), Opcode::Mtc0);
    assert_eq!(op(0x4200_0038), Opcode::Ei);
    assert_eq!(op(0x4200_0039), Opcode::Di);
    assert_eq!(op(0x4200_0018), Opcode::Eret);
    assert_eq!(op(0x4200_0002), Opcode::Tlbwi);
    assert_eq!(op(0x4002_C801), Opcode::Unknown); // mfpc v0, 0: selector bits not decoded
    assert_eq!(op(0x4200_0000), Opcode::Unknown);
    assert_eq!(op(0x0000_01CD), Opcode::Break);
    assert_eq!(op(0x0500_0000 | (0x18 << 16)), Opcode::Mtsab);
    assert_eq!(op(0x4A00_0000), Opcode::VaddBc);
    assert_eq!(op(0x4800_0000), Opcode::Unknown);
    assert_eq!(op(0x0000_0001), Opcode::Unknown);
    assert_eq!(op(0x4504_0001), Opcode::Unknown);
    assert_eq!(op(0xEC00_0000), Opcode::Unknown);
}

#[test]
fn mmi_opcodes() {
    let op = |w| Insn(w).opcode();
    assert_eq!(op(0x7085_0000), Opcode::Madd);
    assert_eq!(op(0x7085_1018), Opcode::Mult1);
    assert_eq!(op(0x7085_001A), Opcode::Div1);
    assert_eq!(op(0x7000_1010), Opcode::Mfhi1);
    assert_eq!(op(0x7080_1004), Opcode::Plzcw);
    assert_eq!(op(0x7005_10F4), Opcode::Psllh);
    // MMI0-3: the sa field picks the instruction.
    assert_eq!(op(0x7085_1008), Opcode::Paddw);
    assert_eq!(op(0x7085_1488), Opcode::Pextlw);
    assert_eq!(op(0x7005_17C8), Opcode::Ppac5);
    assert_eq!(op(0x7085_16E8), Opcode::Qfsrv);
    assert_eq!(op(0x7085_1389), Opcode::Pcpyld);
    assert_eq!(op(0x7085_0749), Opcode::Pdivbw);
    assert_eq!(op(0x7080_14A9), Opcode::Por);
    assert_eq!(op(0x7085_13A9), Opcode::Pcpyud);
    assert_eq!(op(0x7080_0229), Opcode::Pmthi);
    // PMFHL and PMTHL: the sa field is the format.
    assert_eq!(op(0x7000_10B0), Opcode::PmfhlSlw);
    assert_eq!(op(0x7080_0031), Opcode::PmthlLw);
    // Holes in the tables.
    assert_eq!(op(0x7000_0002), Opcode::Unknown);
    assert_eq!(op(0x7085_12C8), Opcode::Unknown); // MMI0 0x0B
    assert_eq!(op(0x7085_1028), Opcode::Unknown); // MMI1 0x00
    assert_eq!(op(0x7000_1170), Opcode::Unknown); // PMFHL format 5
    assert_eq!(op(0x7080_0071), Opcode::Unknown); // PMTHL format 1
}

/// Words from the game, as the VU assembler writes them.
#[test]
fn vu0_macro_instructions() {
    let d = |w| disassemble(Insn(w), PC);
    let op = |w| Insn(w).opcode();
    assert_eq!(d(0x4842_E000), "cfc2 v0, vi28");
    assert_eq!(d(0x48C2_E000), "ctc2 v0, vi28");
    assert_eq!(d(0x48A2_3000), "qmtc2 v0, vf6");
    assert_eq!(d(0x4825_0800), "qmfc2 a1, vf1");
    assert_eq!(d(0x4825_0801), "qmfc2.i a1, vf1");
    assert_eq!(d(0x4BA4_396C), "vsub.xyw vf5, vf7, vf4");
    assert_eq!(d(0x4A00_02FF), "vnop");
    assert_eq!(d(0x4BE8_21BC), "vmulax.xyzw ACC, vf4, vf8x");
    assert_eq!(d(0x4BE8_28BD), "vmadday.xyzw ACC, vf5, vf8y");
    assert_eq!(d(0x4BE8_3A0B), "vmaddw.xyzw vf8, vf7, vf8w");
    assert_eq!(d(0x4BE1_0B7D), "vsqi.xyzw vf1, (vi1++)");
    assert_eq!(d(0x4BE1_0B7C), "vlqi.xyzw vf1, (vi1++)");
    assert_eq!(d(0x4A00_D839), "vcallmsr vi27");
    assert_eq!(op(0x4A00_02FF), Opcode::Vnop);
    // Special2 holes.
    assert_eq!(op(0x4A00_02BF), Opcode::Unknown); // index 0x2B
    assert_eq!(op(0x4A00_00BF), Opcode::VmaddaBc); // index 0x0B: vmaddaw
}

#[test]
fn plain_instructions_continue() {
    assert_eq!(flow(0), Flow::Next); // nop
    assert_eq!(flow(0x27BD_FFF0), Flow::Next); // addiu sp, sp, -16
    assert!(!Flow::Next.has_delay_slot());
}

#[test]
fn jr_and_jalr() {
    assert_eq!(flow(0x03E0_0008), Flow::JumpRegister { rs: 31, link: None }); // jr ra
    assert_eq!(flow(0x0320_F809), Flow::JumpRegister { rs: 25, link: Some(31) }); // jalr t9
    assert!(flow(0x03E0_0008).is_unconditional_exit());
    assert!(!flow(0x0320_F809).is_unconditional_exit());
}

#[test]
fn j_and_jal_targets() {
    // jal 0x00100040
    assert_eq!(flow(0x0C04_0010), Flow::Jump { target: 0x0010_0040, link: true });
    // j 0x00100040
    assert_eq!(flow(0x0804_0010), Flow::Jump { target: 0x0010_0040, link: false });
    assert!(flow(0x0C04_0010).has_delay_slot());
}

#[test]
fn branch_targets_are_relative_to_the_delay_slot() {
    // bne v0, zero, -1: branches to itself
    let Flow::Branch { target, .. } = flow(0x1440_FFFF) else { panic!() };
    assert_eq!(target, PC);
    // beq zero, zero, +3
    let Flow::Branch { target, .. } = flow(0x1000_0003) else { panic!() };
    assert_eq!(target, PC + 4 + 12);
}

#[test]
fn branch_conditions() {
    let cond = |w| match flow(w) {
        Flow::Branch { cond, .. } => cond,
        f => panic!("not a branch: {f:?}"),
    };
    assert_eq!(cond(0x1109_0001), Cond::Eq(8, 9)); // beq t0, t1
    assert_eq!(cond(0x1509_0001), Cond::Ne(8, 9)); // bne t0, t1
    assert_eq!(cond(0x1900_0001), Cond::Lez(8)); // blez t0
    assert_eq!(cond(0x1D00_0001), Cond::Gtz(8)); // bgtz t0
    assert_eq!(cond(0x0500_0001), Cond::Ltz(8)); // bltz t0
    assert_eq!(cond(0x0501_0001), Cond::Gez(8)); // bgez t0
    assert_eq!(cond(0x4501_0001), Cond::Cop { cop: 1, set: true }); // bc1t
    assert_eq!(cond(0x4500_0001), Cond::Cop { cop: 1, set: false }); // bc1f
}

#[test]
fn likely_and_link_bits() {
    let bits = |w| match flow(w) {
        Flow::Branch { likely, link, .. } => (likely, link),
        f => panic!("not a branch: {f:?}"),
    };
    assert_eq!(bits(0x1109_0001), (false, false)); // beq
    assert_eq!(bits(0x5109_0001), (true, false)); // beql
    assert_eq!(bits(0x0502_0001), (true, false)); // bltzl
    assert_eq!(bits(0x0511_0001), (false, true)); // bgezal
    assert_eq!(bits(0x0513_0001), (true, true)); // bgezall
    assert_eq!(bits(0x4503_0001), (true, false)); // bc1tl
}

#[test]
fn unconditional_branch_idiom() {
    let b = flow(0x1000_0003); // beq zero, zero == b
    assert!(b.is_unconditional_exit());
    let bal = flow(0x0411_0003); // bgezal zero == bal: returns, so not an exit
    assert!(!bal.is_unconditional_exit());
}

#[test]
fn disassembly() {
    let d = |w| disassemble(Insn(w), PC);
    assert_eq!(d(0), "nop");
    assert_eq!(d(0x27BD_FFF0), "addiu sp, sp, -16");
    assert_eq!(d(0x3C02_0035), "lui v0, 0x35");
    assert_eq!(d(0x7FBF_0000), "sq ra, 0(sp)");
    assert_eq!(d(0x03E0_0008), "jr ra");
    assert_eq!(d(0x0320_F809), "jalr t9");
    assert_eq!(d(0x0C04_0010), "jal 0x00100040");
    assert_eq!(d(0x1000_0003), "b 0x00100010");
    assert_eq!(d(0x5109_0001), "beql t0, t1, 0x00100008");
    assert_eq!(d(0x0513_0001), "bgezall t0, 0x00100008");
    assert_eq!(d(0x4503_0001), "bc1tl 0x00100008");
    assert_eq!(d(0x0085_102B), "sltu v0, a0, a1");
    assert_eq!(d(0x0004_103C), "dsll32 v0, a0, 0");
    assert_eq!(d(0x0085_1018), "mult v0, a0, a1");
    assert_eq!(d(0x0085_0018), "mult a0, a1");
    assert_eq!(d(0x0080_1025), "move v0, a0");
    assert_eq!(d(0x0080_1021), "addu v0, a0, zero");
    assert_eq!(d(0x8888_0003), "lwl t0, 3(a0)");
    assert_eq!(d(0x4602_0800), "add.s $f0, $f1, $f2");
    assert_eq!(d(0x4604_00C4), "sqrt.s $f3, $f4");
    assert_eq!(d(0x4602_081E), "madda.s $f1, $f2");
    assert_eq!(d(0x4602_0834), "c.lt.s $f1, $f2");
    assert_eq!(d(0x4680_0820), "cvt.s.w $f0, $f1");
    assert_eq!(d(0x4402_6000), "mfc1 v0, $f12");
    assert_eq!(d(0x4442_F800), "cfc1 v0, $31");
    assert_eq!(d(0x4002_6000), "mfc0 v0, $12");
    assert_eq!(d(0x4082_4800), "mtc0 v0, $9");
    assert_eq!(d(0x4200_0038), "ei");
    assert_eq!(d(0x0000_01CD), "break 7");
    assert_eq!(d(0x0000_000D), "break");
    assert_eq!(d(0x4002_C801), ".word 0x4002C801");
    assert_eq!(d(0x4A00_0000), "vaddx vf0, vf0, vf0x");
    assert_eq!(d(0x7085_0000), "madd a0, a1");
    assert_eq!(d(0x7085_1018), "mult1 v0, a0, a1");
    assert_eq!(d(0x7085_001A), "div1 a0, a1");
    assert_eq!(d(0x7000_1010), "mfhi1 v0");
    assert_eq!(d(0x7080_0013), "mtlo1 a0");
    assert_eq!(d(0x7080_1004), "plzcw v0, a0");
    assert_eq!(d(0x7085_1488), "pextlw v0, a0, a1");
    assert_eq!(d(0x7080_14A9), "por v0, a0, zero");
    assert_eq!(d(0x7005_17C8), "ppac5 v0, a1");
    assert_eq!(d(0x7005_10F4), "psllh v0, a1, 3");
    assert_eq!(d(0x7085_10E9), "psravw v0, a1, a0");
    assert_eq!(d(0x7000_1209), "pmfhi v0");
    assert_eq!(d(0x7000_10B0), "pmfhl.slw v0");
    assert_eq!(d(0x7080_0031), "pmthl.lw a0");
    assert_eq!(d(0x7085_0749), "pdivbw a0, a1");
    assert_eq!(d(0x7085_12C8), ".word 0x708512C8");
}
