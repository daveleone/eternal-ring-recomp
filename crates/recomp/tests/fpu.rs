//! FPU instructions, checked by running the generated C. Values go in and out
//! through GPRs with `mtc1`/`mfc1`, and the flags are read with `cfc1`.

mod common;

use common::asm::*;
use common::machine::{Program, Regs, State};

const FLT_MAX: u32 = 0x7F7F_FFFF;
const INFINITY: u32 = 0x7F80_0000;
const NAN: u32 = 0x7FC0_0000;
const SIGN: u32 = 0x8000_0000;

/// FCR31 as `cfc1` reads it with no flags set.
const FCR31: u64 = 0x0100_0001;
const C: u64 = 1 << 23;
const I: u64 = 1 << 17;
const D: u64 = 1 << 16;
const O: u64 = 1 << 15;
const U: u64 = 1 << 14;
const SI: u64 = 1 << 6;
const SD: u64 = 1 << 5;
const SO: u64 = 1 << 4;
const SU: u64 = 1 << 3;

fn f(value: f32) -> u32 {
    value.to_bits()
}

/// Loads `inputs` (bit patterns) into $f1, $f2..., then runs `body` and `jr ra`.
/// `name` must be unique per test.
fn run(name: &str, inputs: &[u32], body: &[u32]) -> Regs {
    run_with(name, State::default(), inputs, body)
}

/// [`run`] with initial registers or memory. `inputs` go through $t0, $t1...
fn run_with(name: &str, mut state: State, inputs: &[u32], body: &[u32]) -> Regs {
    let mut words = Vec::new();
    for (n, &bits) in inputs.iter().enumerate() {
        let gpr = T0 + n as u32;
        state = state.reg(gpr, u64::from(bits));
        words.push(mtc1(gpr, F1 + n as u32));
    }
    words.extend(body);
    words.extend([jr(RA), nop()]);
    Program::new(&words).build(name).run(&state)
}

/// The low word of a GPR, where `mfc1` put an FPU register.
fn word(value: u64) -> u32 {
    value as u32
}

#[test]
fn arithmetic() {
    let r = run(
        "fpu_arithmetic",
        &[f(1.5), f(0.25)],
        &[
            add_s(F3, F1, F2),
            sub_s(F4, F1, F2),
            mul_s(F5, F1, F2),
            div_s(F6, F1, F2),
            sub_s(F7, F2, F1),
            mfc1(V0, F3),
            mfc1(V1, F4),
            mfc1(A0, F5),
            mfc1(A1, F6),
            mfc1(A2, F7),
        ],
    );
    assert_eq!([r[V0], r[V1], r[A0], r[A1]].map(word), [f(1.75), f(1.25), f(0.375), f(6.0)]);
    assert_eq!(r[A2], 0xFFFF_FFFF_0000_0000 | u64::from(f(-1.25)), "mfc1 sign-extends");
}

#[test]
fn special_operands_read_as_flt_max_or_zero() {
    let denormal = 1;
    let r = run(
        "fpu_special_operands",
        &[INFINITY, f(1.0), NAN | SIGN, denormal],
        &[
            add_s(F5, F1, F2),
            mul_s(F6, F3, F2),
            add_s(F7, F4, F2),
            c_eq_s(F4, F0),
            mfc1(V0, F5),
            mfc1(V1, F6),
            mfc1(A0, F7),
            cfc1(A1, 31),
        ],
    );
    assert_eq!(word(r[V0]), FLT_MAX);
    assert_eq!(word(r[V1]), SIGN | FLT_MAX);
    assert_eq!(word(r[A0]), f(1.0));
    assert_eq!(r[A1], FCR31 | C, "a denormal equals zero");
}

#[test]
fn overflow_and_underflow_clamp_and_set_flags() {
    let (two_pow_minus_100, two_pow_minus_30) = (0x0D80_0000, 0x3080_0000);
    let r = run(
        "fpu_overflow_underflow",
        &[f(f32::MAX), f(2.0), two_pow_minus_100, two_pow_minus_30],
        &[
            mul_s(F5, F1, F2),
            cfc1(V0, 31),
            mul_s(F6, F3, F4),
            cfc1(V1, 31),
            add_s(F7, F2, F2),
            cfc1(A0, 31),
            mfc1(A1, F5),
            mfc1(A2, F6),
        ],
    );
    assert_eq!(r[V0], FCR31 | O | SO);
    assert_eq!(r[V1], FCR31 | SO | U | SU, "O clears, SO stays");
    assert_eq!(r[A0], FCR31 | SO | SU);
    assert_eq!(word(r[A1]), FLT_MAX);
    assert_eq!(word(r[A2]), 0, "a denormal result flushes to zero");
}

#[test]
fn division_by_zero_gives_flt_max() {
    let r = run(
        "fpu_division_by_zero",
        &[f(1.0), f(-1.0), 0, SIGN],
        &[
            div_s(F5, F1, F3),
            cfc1(V0, 31),
            ctc1(ZERO, 31),
            div_s(F6, F3, F3),
            cfc1(V1, 31),
            div_s(F7, F1, F4),
            div_s(F8, F2, F4),
            mfc1(A0, F5),
            mfc1(A1, F6),
            mfc1(A2, F7),
            mfc1(A3, F8),
        ],
    );
    assert_eq!(r[V0], FCR31 | D | SD);
    assert_eq!(r[V1], FCR31 | I | SI, "0/0 is invalid, not a division by zero");
    assert_eq!([r[A0], r[A1], r[A2], r[A3]].map(word), [FLT_MAX, FLT_MAX, SIGN | FLT_MAX, FLT_MAX]);
}

#[test]
fn square_roots() {
    let r = run(
        "fpu_square_roots",
        &[f(4.0), f(-4.0), f(1.0), 0],
        &[
            sqrt_s(F5, F1),
            cfc1(V1, 31),
            sqrt_s(F6, F2),
            cfc1(A1, 31),
            rsqrt_s(F7, F3, F1),
            rsqrt_s(F8, F3, F4),
            cfc1(T0, 31),
            mfc1(V0, F5),
            mfc1(A0, F6),
            mfc1(A2, F7),
            mfc1(A3, F8),
        ],
    );
    assert_eq!((word(r[V0]), r[V1]), (f(2.0), FCR31));
    assert_eq!((word(r[A0]), r[A1]), (f(2.0), FCR31 | I | SI), "a negative operand uses its magnitude");
    assert_eq!(word(r[A2]), f(0.5));
    assert_eq!(word(r[A3]), FLT_MAX);
    assert_eq!(r[T0], FCR31 | SI | D | SD, "rsqrt clears I but not SI");
}

#[test]
fn sign_operations_and_moves_keep_bits() {
    let r = run(
        "fpu_sign_moves",
        &[f(-2.0), NAN | 1],
        &[
            abs_s(F3, F1),
            neg_s(F4, F3),
            mov_s(F5, F2),
            neg_s(F6, F2),
            mfc1(V0, F3),
            mfc1(V1, F4),
            mfc1(A0, F5),
            mfc1(A1, F6),
        ],
    );
    assert_eq!([r[V0], r[V1], r[A0], r[A1]].map(word), [f(2.0), f(-2.0), NAN | 1, SIGN | NAN | 1]);
}

#[test]
fn max_and_min_order_bit_patterns() {
    let r = run(
        "fpu_max_min",
        &[f(-1.0), f(-2.0), 0, SIGN, INFINITY],
        &[
            max_s(F6, F1, F2),
            min_s(F7, F1, F2),
            max_s(F8, F3, F4),
            min_s(F9, F3, F4),
            max_s(F10, F5, F2),
            mfc1(V0, F6),
            mfc1(V1, F7),
            mfc1(A0, F8),
            mfc1(A1, F9),
            mfc1(A2, F10),
        ],
    );
    assert_eq!([r[V0], r[V1]].map(word), [f(-1.0), f(-2.0)]);
    assert_eq!([r[A0], r[A1]].map(word), [0, SIGN], "+0 > -0");
    assert_eq!(word(r[A2]), INFINITY, "operands are not converted");
}

#[test]
fn comparisons_set_the_condition_flag() {
    let r = run(
        "fpu_comparisons",
        &[f(1.0), f(2.0), INFINITY, f(f32::MAX)],
        &[
            c_lt_s(F1, F2),
            cfc1(V0, 31),
            c_lt_s(F2, F1),
            cfc1(V1, 31),
            c_le_s(F1, F1),
            cfc1(A0, 31),
            c_eq_s(F3, F4),
            cfc1(A1, 31),
            c_f_s(F1, F1),
            cfc1(A2, 31),
        ],
    );
    assert_eq!([r[V0], r[V1], r[A0]], [FCR31 | C, FCR31, FCR31 | C]);
    assert_eq!(r[A1], FCR31 | C, "infinity compares as FLT_MAX");
    assert_eq!(r[A2], FCR31);
}

#[test]
fn conversions_truncate_and_saturate() {
    let r = run(
        "fpu_conversions",
        &[-3i32 as u32, f(-2.7), f(3.0e9), INFINITY | SIGN, NAN],
        &[
            cvt_s_w(F6, F1),
            cvt_w_s(F7, F2),
            cvt_w_s(F8, F3),
            cvt_w_s(F9, F4),
            cvt_w_s(F10, F5),
            mfc1(V0, F6),
            mfc1(V1, F7),
            mfc1(A0, F8),
            mfc1(A1, F9),
            mfc1(A2, F10),
        ],
    );
    assert_eq!(word(r[V0]), f(-3.0));
    assert_eq!(word(r[V1]), -2i32 as u32);
    assert_eq!([r[A0], r[A1], r[A2]].map(word), [0x7FFF_FFFF, 0x8000_0000, 0x7FFF_FFFF]);
}

#[test]
fn multiply_accumulate() {
    let r = run(
        "fpu_accumulator",
        &[f(2.0), f(3.0)],
        &[
            mula_s(F1, F2),
            madd_s(F3, F1, F2),
            msub_s(F4, F1, F2),
            madda_s(F1, F2),
            madd_s(F5, F0, F0),
            msuba_s(F1, F2),
            madd_s(F6, F0, F0),
            adda_s(F1, F2),
            madd_s(F7, F0, F0),
            suba_s(F2, F1),
            madd_s(F8, F1, F2),
            mfc1(V0, F3),
            mfc1(V1, F4),
            mfc1(A0, F5),
            mfc1(A1, F6),
            mfc1(A2, F7),
            mfc1(A3, F8),
        ],
    );
    assert_eq!([r[V0], r[V1]].map(word), [f(12.0), f(0.0)]);
    assert_eq!([r[A0], r[A1], r[A2], r[A3]].map(word), [f(12.0), f(6.0), f(5.0), f(7.0)]);
}

#[test]
fn loads_stores_and_register_moves() {
    let r = run_with(
        "fpu_memory",
        State::default().mem64(0x1000, 0x4049_0FDB_BF80_0000).reg(T0, 0x1234_5678_4000_0000),
        &[],
        &[
            lwc1(F1, 0x1000, ZERO),
            lwc1(F2, 0x1004, ZERO),
            swc1(F1, 0x1014, ZERO),
            swc1(F2, 0x1010, ZERO),
            ld(V0, 0x1010, ZERO),
            mfc1(V1, F1),
            mtc1(T0, F3),
            mfc1(A0, F3),
            mfc1(ZERO, F1),
        ],
    );
    assert_eq!(r[V0], 0xBF80_0000_4049_0FDB);
    assert_eq!(r[V1], 0xFFFF_FFFF_BF80_0000);
    assert_eq!(r[A0], u64::from(f(2.0)), "mtc1 takes the low word");
    assert_eq!(r[ZERO], 0);
}

#[test]
fn control_registers() {
    let r = run_with(
        "fpu_control_registers",
        State::default().reg(T0, 0xFFFF_FFFF),
        &[],
        &[cfc1(V0, 0), ctc1(T0, 31), cfc1(V1, 31), ctc1(ZERO, 1), cfc1(A0, 16), ctc1(ZERO, 31), cfc1(A1, 31)],
    );
    assert_eq!(r[V0], 0x2E30, "FCR0: implementation and revision");
    assert_eq!(r[V1], 0x0183_C079, "only the flag bits are kept");
    assert_eq!(r[A0], 0x0183_C079, "writes to other control registers are ignored");
    assert_eq!(r[A1], FCR31);
}
