mod common;

use common::asm::*;
use common::machine::{Program, State};

fn regs(pairs: &[(u32, u64)]) -> State {
    pairs.iter().fold(State::default(), |s, &(r, v)| s.reg(r, v))
}

#[test]
fn delay_slot_runs_whether_or_not_branch_is_taken() {
    let p = Program::new(&[beq(T0, ZERO, 0, 3), addiu(V0, V0, 1), addiu(V1, V1, 10), jr(RA), nop()])
        .build("delay_slot_runs");

    let taken = p.run(&regs(&[(T0, 0)]));
    assert_eq!((taken[V0 as usize], taken[V1 as usize]), (1, 0));
    let not_taken = p.run(&regs(&[(T0, 5)]));
    assert_eq!((not_taken[V0 as usize], not_taken[V1 as usize]), (1, 10));
}

#[test]
fn condition_is_read_before_delay_slot() {
    let p = Program::new(&[beq(T0, ZERO, 0, 3), addiu(T0, T0, 1), addiu(V1, ZERO, 7), jr(RA), nop()])
        .build("condition_before_delay_slot");

    let r = p.run(&regs(&[(T0, 0)]));
    assert_eq!(r[T0 as usize], 1);
    assert_eq!(r[V1 as usize], 0, "branch must be taken on the old value of t0");
}

#[test]
fn likely_branch_skips_delay_slot_when_not_taken() {
    let p = Program::new(&[beql(T0, ZERO, 0, 3), addiu(V0, ZERO, 1), addiu(V1, ZERO, 2), jr(RA), nop()])
        .build("likely_branch");

    let taken = p.run(&regs(&[(T0, 0)]));
    assert_eq!((taken[V0 as usize], taken[V1 as usize]), (1, 0));
    let not_taken = p.run(&regs(&[(T0, 1)]));
    assert_eq!((not_taken[V0 as usize], not_taken[V1 as usize]), (0, 2));
}

#[test]
fn backward_loop_runs_delay_slot_every_iteration() {
    let p =
        Program::new(&[addiu(T0, T0, -1), bne(T0, ZERO, 1, 0), addiu(V0, V0, 3), jr(RA), nop()]).build("backward_loop");

    assert_eq!(p.run(&regs(&[(T0, 4)]))[V0 as usize], 12);
}

#[test]
fn conditions_compare_signed_64_bit_values() {
    // Each block sets a bit in v0 when its branch is NOT taken.
    let p = Program::new(&[
        bltz(T0, 0, 3),
        nop(),
        ori(V0, V0, 1),
        bgez(T0, 3, 6),
        nop(),
        ori(V0, V0, 2),
        blez(T0, 6, 9),
        nop(),
        ori(V0, V0, 4),
        bgtz(T0, 9, 12),
        nop(),
        ori(V0, V0, 8),
        jr(RA),
        nop(),
    ])
    .build("signed_64_bit_conditions");

    let not_taken = |t0: u64| p.run(&regs(&[(T0, t0)]))[V0 as usize];
    assert_eq!(not_taken(u64::MAX), 0b1010, "-1");
    assert_eq!(not_taken(0), 0b1001, "0");
    assert_eq!(not_taken(1 << 32), 0b0101, "positive with zero low word");
}

#[test]
fn call_runs_delay_slot_first_and_returns() {
    let p = Program::with_functions(
        &[
            jal(6),
            addiu(A0, ZERO, 5),
            addu(V1, V0, V0),
            jr(RA),
            nop(),
            nop(),
            addiu(V0, A0, 1),
            or(S0, RA, ZERO),
            jr(RA),
            nop(),
        ],
        &[0, 6],
    )
    .build("call_and_return");

    let r = p.run(&State::default());
    assert_eq!(r[V0 as usize], 6);
    assert_eq!(r[V1 as usize], 12);
    assert_eq!(r[S0 as usize], u64::from(at(2)), "return address is after the delay slot");
}

#[test]
fn jump_to_another_function_is_a_tail_call() {
    let p = Program::with_functions(
        &[j(3), addiu(V0, ZERO, 1), addiu(V0, ZERO, 99), addiu(V1, V0, 1), jr(RA), nop()],
        &[0, 3],
    )
    .build("tail_call");

    let r = p.run(&State::default());
    assert_eq!((r[V0 as usize], r[V1 as usize]), (1, 2));
}

#[test]
fn jalr_calls_through_the_runtime() {
    let target = at(6);
    let p = Program::with_functions(
        &[
            lui(T9, (target >> 16) as u16),
            ori(T9, T9, target as u16),
            jalr(T9),
            addiu(A0, ZERO, 3),
            jr(RA),
            nop(),
            addu(V0, A0, A0),
            jr(RA),
            nop(),
        ],
        &[0, 6],
    )
    .build("jalr");

    let r = p.run(&State::default());
    assert_eq!(r[V0 as usize], 6);
    assert_eq!(r[RA as usize], u64::from(at(4)));
}

#[test]
fn branch_and_link_writes_ra_even_when_not_taken() {
    let p = Program::with_functions(
        &[bltzal(T0, 0, 5), addiu(A0, ZERO, 4), addu(V1, V0, ZERO), jr(RA), nop(), addiu(V0, A0, 10), jr(RA), nop()],
        &[0, 5],
    )
    .build("branch_and_link");

    let taken = p.run(&regs(&[(T0, u64::MAX)]));
    assert_eq!(taken[V1 as usize], 14);
    assert_eq!(taken[RA as usize], u64::from(at(2)));
    let not_taken = p.run(&regs(&[(T0, 1)]));
    assert_eq!(not_taken[V1 as usize], 0);
    assert_eq!(not_taken[RA as usize], u64::from(at(2)));
}

#[test]
fn jump_into_a_delay_slot() {
    let p = Program::new(&[
        bne(T1, ZERO, 0, 3),
        nop(),
        beq(T0, ZERO, 2, 5),
        addiu(V0, V0, 1), // delay slot of 2, target of 0
        addiu(V1, V1, 1),
        jr(RA),
        nop(),
    ])
    .build("jump_into_delay_slot");

    let run = |t0, t1| {
        let r = p.run(&regs(&[(T0, t0), (T1, t1)]));
        (r[V0 as usize], r[V1 as usize])
    };
    assert_eq!(run(0, 0), (1, 0));
    assert_eq!(run(1, 0), (1, 1));
    assert_eq!(run(0, 1), (1, 1), "entering at the delay slot skips the second branch");
}

#[test]
fn falls_through_into_next_function() {
    let p =
        Program::with_functions(&[addiu(V0, ZERO, 1), addiu(V1, V0, 1), jr(RA), nop()], &[0, 1]).build("fall_through");

    assert_eq!(p.run(&State::default())[V1 as usize], 2);
}

#[test]
fn zero_register_is_never_written() {
    let p = Program::new(&[addiu(ZERO, ZERO, 5), lui(ZERO, 0x1234), or(V0, ZERO, ZERO), jr(RA), nop()])
        .build("zero_register");

    let r = p.run(&regs(&[(V0, 9)]));
    assert_eq!((r[0], r[V0 as usize]), (0, 0));
}

#[test]
fn syscall_sets_pc() {
    let p = Program::new(&[nop(), syscall(), jr(RA), nop()]).build("syscall");

    assert_eq!(p.run(&State::default())[V0 as usize], u64::from(at(1)));
}

#[test]
fn bc1t_tests_the_fpu_condition_flag() {
    let p = Program::new(&[bc1t(0, 3), nop(), addiu(V0, ZERO, 1), jr(RA), nop()]).build("bc1t");

    assert_eq!(p.run(&State::default().fcr31(1 << 23))[V0 as usize], 0);
    assert_eq!(p.run(&State::default())[V0 as usize], 1);
}
