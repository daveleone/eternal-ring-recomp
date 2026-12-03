//! Function boundaries found by the analysis.

mod common;

use common::asm::*;
use common::machine::{Program, State};
use recomp::analysis::Analysis;

fn analyze(code: &[u32]) -> Analysis {
    Program::analyzed(code, &[]).analysis()
}

/// (first, end) instruction indexes of each function.
fn bounds(analysis: &Analysis) -> Vec<(usize, usize)> {
    analysis.functions.iter().map(|f| (index(f.start), index(f.end))).collect()
}

fn index(addr: u32) -> usize {
    ((addr - BASE) / 4) as usize
}

#[test]
fn function_ends_at_return_and_next_one_starts_after_padding() {
    let a = analyze(&[addiu(V0, ZERO, 1), jr(RA), nop(), nop(), addiu(V0, ZERO, 2), jr(RA), nop()]);

    assert_eq!(bounds(&a), [(0, 3), (4, 7)]);
    assert_eq!(a.report.after_returns, 1);
}

#[test]
fn branch_past_a_return_keeps_the_function_going() {
    let a = analyze(&[beq(A0, ZERO, 0, 4), nop(), jr(RA), nop(), addiu(V0, ZERO, 1), jr(RA), nop()]);

    assert_eq!(bounds(&a), [(0, 7)]);
}

#[test]
fn branch_into_the_delay_slot_of_a_return_keeps_the_function_going() {
    // Entering at 3 runs it as a plain instruction and goes on to 4.
    let a = analyze(&[beq(A0, ZERO, 0, 3), nop(), jr(RA), addiu(V0, V0, 1), addiu(V1, ZERO, 2), jr(RA), nop()]);

    assert_eq!(bounds(&a), [(0, 7)]);
}

#[test]
fn jump_starts_a_function_even_inside_another_one() {
    let a = analyze(&[
        jal(4),
        nop(),
        jr(RA),
        nop(),
        addiu(V0, V0, 1), // called; runs into 5
        addiu(V1, V1, 1), // tail called from 8
        jr(RA),
        nop(),
        j(5), // only after a return
        addiu(V0, ZERO, 7),
    ]);

    assert_eq!(bounds(&a), [(0, 4), (4, 5), (5, 8), (8, 10)]);
    assert_eq!((a.report.from_calls, a.report.from_tail_calls, a.report.after_returns), (1, 1, 1));
    assert_eq!(a.report.functions_falling_through, 1);
}

#[test]
fn forward_jump_is_a_tail_call() {
    // Not a jump within the function: GCC uses `b` for those.
    let a = analyze(&[j(2), nop(), addiu(V0, ZERO, 1), jr(RA), nop()]);

    assert_eq!(bounds(&a), [(0, 2), (2, 5)]);
    assert_eq!((a.report.from_tail_calls, a.report.after_returns), (1, 0));
}

#[test]
fn tail_call_into_the_middle_of_a_function_runs() {
    let p = Program::analyzed(
        &[jal(8), nop(), jr(RA), nop(), addiu(V0, V0, 1), addiu(V1, V1, 1), jr(RA), nop(), j(5), addiu(V0, ZERO, 7)],
        &[],
    )
    .build("tail_call_into_middle");

    let r = p.run(&State::default());
    assert_eq!((r[V0], r[V1]), (7, 1));
}

#[test]
fn jump_to_its_own_start_is_a_loop() {
    let code = [addiu(V0, V0, 1), slti(T0, V0, 5), beq(T0, ZERO, 2, 6), nop(), j(0), nop(), jr(RA), nop()];
    let a = analyze(&code);
    assert_eq!(bounds(&a), [(0, 8)]);
    assert_eq!(a.report.from_tail_calls, 0);

    assert_eq!(Program::analyzed(&code, &[]).build("jump_to_own_start").run(&State::default())[V0], 5);
}

#[test]
fn unresolved_jump_through_a_register_keeps_the_function_whole() {
    // The jump may lead past the return, so the code after it is not split off.
    let a = analyze(&[jr(A0), nop(), jr(RA), nop(), addiu(V0, ZERO, 1), jr(RA), nop()]);

    assert_eq!(bounds(&a), [(0, 7)]);
    assert_eq!(a.report.unresolved_jumps, [at(0)]);
}

#[test]
fn conditional_branch_to_another_function_is_reported() {
    let a = analyze(&[addiu(V0, ZERO, 1), jr(RA), nop(), bne(A0, ZERO, 3, 0), nop(), jr(RA), nop()]);

    assert_eq!(bounds(&a), [(0, 3), (3, 7)]);
    assert_eq!(a.report.branches_out, [(at(3), at(0))]);
}
