//! Switch statements compiled to jump tables: found by the analysis, then
//! run as a C `switch`.

mod common;

use common::asm::*;
use common::machine::{Program, State};
use recomp::analysis::JumpTable;

fn hi(index: usize) -> u16 {
    (at(index) >> 16) as u16
}

fn lo(index: usize) -> i16 {
    at(index) as u16 as i16
}

/// `switch (a0) { case 0: v0 = 10; case 1: case 2: v0 = 11; default: v0 = -1; }`
fn switch() -> Program {
    let table = 16;
    Program::analyzed(
        &[
            sltiu(T0, A0, 3),
            beq(T0, ZERO, 1, 14),
            lui(T1, hi(table)),
            sll(T2, A0, 2),
            addiu(T1, T1, lo(table)),
            addu(T2, T2, T1),
            lw(T3, 0, T2),
            jr(T3),
            nop(),
            addiu(V0, ZERO, 10), // case 0
            jr(RA),
            nop(),
            jr(RA), // case 1, 2
            addiu(V0, ZERO, 11),
            jr(RA), // default
            addiu(V0, ZERO, -1),
        ],
        &[at(9), at(12), at(12)],
    )
}

#[test]
fn table_is_found_with_its_bound() {
    let a = switch().analysis();

    assert_eq!(a.jump_tables.get(&at(7)), Some(&JumpTable { table: at(16), targets: vec![at(9), at(12), at(12)] }));
    assert_eq!(a.functions.len(), 1, "the cases after the returns stay in the function");
    assert_eq!(a.functions[0].end, at(16));
}

#[test]
fn table_jumps_to_each_case() {
    let p = switch().build("jump_table");

    let v0 = |a0: u64| p.run(&State::default().reg(A0, a0))[V0];
    assert_eq!(v0(0), 10);
    assert_eq!(v0(1), 11);
    assert_eq!(v0(2), 11);
    assert_eq!(v0(3), u64::MAX);
    assert_eq!(v0(u64::MAX), u64::MAX, "the bound is unsigned");
}

/// The bounds check is reached two ways, each doing its own `sltiu`: by
/// the branch at 0 (in its delay slot) and by falling through 3.
fn check_in_delay_slot(check_on_both_ways: bool) -> Program {
    let table = 18;
    Program::analyzed(
        &[
            beq(A1, ZERO, 0, 4),
            if check_on_both_ways { sltiu(T0, A0, 2) } else { nop() },
            addiu(V1, ZERO, 5),
            sltiu(T0, A0, 2),
            beq(T0, ZERO, 4, 16),
            lui(T1, hi(table)),
            sll(T2, A0, 2),
            addiu(T1, T1, lo(table)),
            addu(T2, T2, T1),
            lw(T3, 0, T2),
            jr(T3),
            nop(),
            jr(RA), // case 0
            addiu(V0, ZERO, 20),
            jr(RA), // case 1
            addiu(V0, ZERO, 21),
            jr(RA), // default
            addiu(V0, ZERO, -1),
        ],
        &[at(12), at(14)],
    )
}

#[test]
fn bound_checked_in_the_delay_slot_of_a_branch_to_the_check() {
    let p = check_in_delay_slot(true);
    let a = p.analysis();
    assert_eq!(a.jump_tables.get(&at(10)).map(|t| t.targets.len()), Some(2));

    let p = p.build("jump_table_check_in_delay_slot");
    let run = |a0: u64, a1: u64| {
        let r = p.run(&State::default().reg(A0, a0).reg(A1, a1));
        (r[V0], r[V1])
    };
    assert_eq!(run(1, 0), (21, 0));
    assert_eq!(run(0, 1), (20, 5));
    assert_eq!(run(2, 0), (u64::MAX, 0));
}

#[test]
fn bound_must_be_checked_on_every_way_to_the_jump() {
    let a = check_in_delay_slot(false).analysis();

    assert!(a.jump_tables.is_empty());
    assert_eq!(a.report.unresolved_jumps, [at(10)]);
    assert_eq!(a.functions.len(), 1);
}

#[test]
fn index_sign_extended_after_the_check() {
    let table = 16;
    let a = Program::analyzed(
        &[
            sltiu(T0, A0, 2),
            beq(T0, ZERO, 1, 14),
            nop(),
            dsll32(T2, A0, 0),
            dsra32(T2, T2, 0),
            lui(T1, hi(table)),
            sll(T2, T2, 2),
            addiu(T1, T1, lo(table)),
            addu(T2, T2, T1),
            lw(T3, 0, T2),
            jr(T3),
            nop(),
            jr(RA), // case 0
            addiu(V0, ZERO, 30),
            jr(RA), // case 1, default
            addiu(V0, ZERO, 31),
        ],
        &[at(12), at(14)],
    )
    .analysis();

    assert_eq!(a.jump_tables.get(&at(10)).map(|t| t.table), Some(at(table)));
}
