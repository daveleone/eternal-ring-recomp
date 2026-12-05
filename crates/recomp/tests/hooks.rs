//! Functions replaced by the runtime (`[[hook]]` in the config).

mod common;

use common::asm::*;
use common::machine::{Program, State};
use std::path::PathBuf;

/// Function 0 calls function 4, which is hooked.
fn call() -> [u32; 7] {
    [jal(4), nop(), jr(RA), nop(), addiu(V0, ZERO, 1), jr(RA), nop()]
}

#[test]
fn call_to_a_hooked_function_reaches_the_runtime() {
    let p = Program::with_functions(&call(), &[0, 4]).hook(4, "sif_bind_rpc").build("hook_call");

    let r = p.run(&State::default());
    assert_eq!((r[V0], r[V1]), (u64::from(at(4)), "sif_bind_rpc".len() as u64));
    assert!(p.code().contains("rt_hook(ctx, 0u)"), "{}", p.code());
}

#[test]
fn a_hook_before_runs_then_the_function_goes_on() {
    // Function 4 adds to what the hook left in $v1, then loops back to its
    // start once: the hook runs on entry only.
    let code = [jal(4), nop(), jr(RA), nop(), addiu(V1, V1, 1), bne(V1, A0, 5, 4), nop(), jr(RA), nop()];
    let p = Program::with_functions(&code, &[0, 4]).hook_before(4, "player").build("hook_before");
    assert_eq!(p.code().matches("rt_hook(ctx, 0u)").count(), 1, "{}", p.code());

    let r = p.run(&State::default().reg(A0, "player".len() as u64 + 2));
    assert_eq!((r[V0], r[V1]), (u64::from(at(4)), "player".len() as u64 + 2));
}

#[test]
fn call_through_a_pointer_reaches_the_hook() {
    let target = at(6);
    let code = [
        lui(T9, (target >> 16) as u16),
        ori(T9, T9, target as u16),
        jalr(T9),
        nop(),
        jr(RA),
        nop(),
        addiu(V0, ZERO, 1),
        jr(RA),
        nop(),
    ];
    let p = Program::with_functions(&code, &[0, 6]).hook(6, "b").build("hook_pointer");

    let r = p.run(&State::default());
    assert_eq!((r[V0], r[V1]), (u64::from(target), 1));
}

#[test]
fn hooks_are_numbered_by_address() {
    let code = [jal(6), nop(), jal(8), nop(), jr(RA), nop(), jr(RA), nop(), jr(RA), nop()];
    let p = Program::with_functions(&code, &[0, 6, 8]).hook(8, "second").hook(6, "first").build("hook_order");

    let table = std::fs::read_to_string(p.generated().join("table.c")).unwrap();
    let first = table.find("\"first\"").unwrap();
    assert!(first < table.find("\"second\"").unwrap(), "{table}");
    assert!(table.contains("recomp_hook_count = 2;"), "{table}");
    // The last call wins: $v0 is the second hook's address.
    assert_eq!(p.run(&State::default())[V0], u64::from(at(8)));
}

#[test]
fn hook_must_start_a_function() {
    let err = Program::with_functions(&call(), &[0, 4]).hook(5, "x").emit(&out_dir("hook_not_a_function")).unwrap_err();
    assert!(err.to_string().contains("no function starts there"), "{err}");
}

#[test]
fn hook_name_must_be_an_identifier() {
    let err = Program::with_functions(&call(), &[0, 4]).hook(4, "a\"b").emit(&out_dir("hook_bad_name")).unwrap_err();
    assert!(err.to_string().contains("not a valid runtime name"), "{err}");
}

fn out_dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("exec").join(name)
}
