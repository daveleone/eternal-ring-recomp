//! Instruction tests built from hand-assembled words, so CI needs no game data.

use r5900::{Class, Insn, disassemble};

#[test]
fn jr_ra_is_return() {
    assert_eq!(Insn(0x03E0_0008).class(), Class::Return);
}

#[test]
fn jal_target() {
    // jal 0x00100040 at 0x00100000
    let i = Insn(0x0C04_0010);
    assert_eq!(i.class(), Class::Call);
    assert_eq!(i.jump_target(0x0010_0000), 0x0010_0040);
    assert!(i.has_delay_slot());
}

#[test]
fn beql_is_likely() {
    // beql zero, zero, +4
    assert_eq!(Insn(0x5000_0001).class(), Class::Branch { likely: true });
}

#[test]
fn branch_target_negative() {
    // bne v0, zero, -1 (branch to self)
    let i = Insn(0x1440_FFFF);
    assert_eq!(i.branch_target(0x0010_0100), 0x0010_0100);
}

#[test]
fn disasm_basics() {
    assert_eq!(disassemble(Insn(0), 0), "nop");
    assert_eq!(disassemble(Insn(0x27BD_FFF0), 0), "addiu sp, sp, -16");
    assert_eq!(disassemble(Insn(0x3C02_0035), 0), "lui v0, 0x35");
    assert_eq!(disassemble(Insn(0x7FBF_0000), 0), "sq ra, 0(sp)");
}
