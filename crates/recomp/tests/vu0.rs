//! VU0 macro instructions (COP2), checked by running the generated C. Vectors
//! go in and out through 128-bit GPRs with `qmtc2`/`qmfc2`, lane x lowest,
//! and the flags and Q are read with `cfc2`.

mod common;

use common::asm::*;
use common::machine::{Program, Regs, State};

const FLT_MAX: u32 = 0x7F7F_FFFF;
const SIGN: u32 = 0x8000_0000;

/// Control registers.
const STATUS: u32 = 16;
const MAC: u32 = 17;
const R: u32 = 20;
const I: u32 = 21;
const Q: u32 = 22;
const FBRST: u32 = 28;
const VPU_STAT: u32 = 29;
const CMSAR1: u32 = 31;

/// Status flags; the sticky copies are 6 bits up.
const ZERO_FLAG: u64 = 0x01;
const SIGN_FLAG: u64 = 0x02;
const UNDERFLOW: u64 = 0x04;
const OVERFLOW: u64 = 0x08;
const INVALID: u64 = 0x10;
const DIVIDE: u64 = 0x20;
const fn sticky(flags: u64) -> u64 {
    flags << 6
}

/// Loads `inputs` into vf1, vf2... through $t0, $t1..., then runs `body` and
/// `jr ra`. `name` must be unique per test.
fn run(name: &str, inputs: &[[f32; 4]], body: &[u32]) -> Regs {
    let inputs: Vec<[u32; 4]> = inputs.iter().map(|v| v.map(f32::to_bits)).collect();
    run_bits(name, State::default(), &inputs, body)
}

/// [`run`] with bit patterns and an initial state.
fn run_bits(name: &str, mut state: State, inputs: &[[u32; 4]], body: &[u32]) -> Regs {
    let mut words = Vec::new();
    for (n, &lanes) in inputs.iter().enumerate() {
        let gpr = T0 + n as u32;
        let (lo, hi) = quad(lanes);
        state = state.reg128(gpr, lo, hi);
        words.push(qmtc2(gpr, 1 + n as u32));
    }
    words.extend(body);
    words.extend([jr(RA), nop()]);
    Program::new(&words).build(name).run(&state)
}

fn quad(lanes: [u32; 4]) -> (u64, u64) {
    let pair = |a: u32, b: u32| u64::from(b) << 32 | u64::from(a);
    (pair(lanes[0], lanes[1]), pair(lanes[2], lanes[3]))
}

/// The lanes of a GPR that `qmfc2` wrote.
fn lanes(r: &Regs, reg: u32) -> [u32; 4] {
    let (lo, hi) = (r[reg], r.hi(reg));
    [lo as u32, (lo >> 32) as u32, hi as u32, (hi >> 32) as u32]
}

fn floats(r: &Regs, reg: u32) -> [f32; 4] {
    lanes(r, reg).map(f32::from_bits)
}

/// The low word of a GPR, where `cfc2` put a float register.
fn word(value: u64) -> u32 {
    value as u32
}

#[test]
fn arithmetic_writes_only_the_masked_lanes() {
    let r = run(
        "vu0_arithmetic",
        &[[1.0, 2.0, 3.0, 4.0], [0.5, 0.25, 2.0, -1.0], [9.0; 4]],
        &[
            vadd(XYZW, 4, 1, 2),
            vsub(X | Z, 3, 1, 2),
            vmul(XYZW, 5, 1, 2),
            vmulbc(XYZW, 6, 1, 2, BC_W),
            // Destination and both sources the same register.
            vsubbc(Y | W, 1, 1, 1, BC_X),
            vadd(XYZW, 0, 1, 2),
            qmfc2(V0, 4),
            qmfc2(V1, 3),
            qmfc2(A0, 5),
            qmfc2(A1, 6),
            qmfc2(A2, 1),
            qmfc2(A3, 0),
        ],
    );
    assert_eq!(floats(&r, V0), [1.5, 2.25, 5.0, 3.0]);
    assert_eq!(floats(&r, V1), [0.5, 9.0, 1.0, 9.0]);
    assert_eq!(floats(&r, A0), [0.5, 0.5, 6.0, -4.0]);
    assert_eq!(floats(&r, A1), [-1.0, -2.0, -3.0, -4.0]);
    assert_eq!(floats(&r, A2), [1.0, 1.0, 3.0, 3.0]);
    assert_eq!(floats(&r, A3), [0.0, 0.0, 0.0, 1.0], "VF0 ignores writes");
}

/// A matrix (columns vf1-vf4) times a vector (vf5), as libvu0 does it.
#[test]
fn accumulator_forms() {
    let r = run(
        "vu0_accumulator",
        &[
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 2.0, 0.0, 0.0],
            [0.0, 0.0, 3.0, 0.0],
            [10.0, 20.0, 30.0, 1.0],
            [1.0, 2.0, 3.0, 1.0],
        ],
        &[
            vmulabc(XYZW, 1, 5, BC_X),
            vmaddabc(XYZW, 2, 5, BC_Y),
            vmaddabc(XYZW, 3, 5, BC_Z),
            vmaddbc(XYZW, 6, 4, 5, BC_W),
            vmsubbc(XYZW, 7, 4, 5, BC_Y),
            vmula(XYZW, 5, 4),
            vmadd(XYZW, 8, 5, 5),
            vadda(XYZW, 5, 4),
            vmsub(XYZW, 9, 5, 5),
            qmfc2(V0, 6),
            qmfc2(V1, 7),
            qmfc2(A0, 8),
            qmfc2(A1, 9),
        ],
    );
    assert_eq!(floats(&r, V0), [11.0, 24.0, 39.0, 1.0]);
    assert_eq!(floats(&r, V1), [-19.0, -36.0, -51.0, -2.0]);
    assert_eq!(floats(&r, A0), [11.0, 44.0, 99.0, 2.0], "vf5 * vf4 + vf5 * vf5");
    assert_eq!(floats(&r, A1), [10.0, 18.0, 24.0, 1.0], "vf5 + vf4 - vf5 * vf5");
}

#[test]
fn outer_product_gives_the_cross_product() {
    let r = run(
        "vu0_outer_product",
        &[[1.0, 2.0, 3.0, 0.0], [4.0, 5.0, 6.0, 0.0], [9.0; 4]],
        &[vopmula(XYZ, 1, 2), vopmsub(XYZ, 3, 2, 1), qmfc2(V0, 3)],
    );
    assert_eq!(floats(&r, V0), [-3.0, 6.0, -3.0, 9.0]);
}

#[test]
fn arithmetic_sets_mac_and_status_flags() {
    let r = run(
        "vu0_flags",
        &[[2.0, 1.0, 3.0, 5.0], [2.0, 2.0, 1.0, 5.0], [1e-20, -1e30, 1.0, 1.0], [1e-20, 1e30, 1.0, 0.0]],
        &[
            vsub(XYZ, 5, 1, 2),
            cfc2(V0, MAC),
            cfc2(V1, STATUS),
            vmul(XYZW, 6, 3, 4),
            cfc2(A0, MAC),
            cfc2(A1, STATUS),
            qmfc2(A2, 6),
            // CTC2 clears the sticky flags and keeps the others.
            ctc2(ZERO, STATUS),
            cfc2(A3, STATUS),
            // A write to VF0 still sets the flags.
            vadd(XYZW, 0, 1, 2),
            cfc2(T4, MAC),
            cfc2(T5, STATUS),
        ],
    );
    // x is zero, y negative; w is not written.
    assert_eq!(r[V0], 0x0008 | 0x0040);
    assert_eq!(r[V1], ZERO_FLAG | SIGN_FLAG | sticky(ZERO_FLAG | SIGN_FLAG));
    // x underflows (and is zero), y overflows (and is negative), w is zero.
    assert_eq!(r[A0], 0x0808 | 0x4040 | 0x0001);
    let all = ZERO_FLAG | SIGN_FLAG | UNDERFLOW | OVERFLOW;
    assert_eq!(r[A1], all | sticky(all));
    assert_eq!(lanes(&r, A2), [0, SIGN | FLT_MAX, 1.0f32.to_bits(), 0]);
    assert_eq!(r[A3], all);
    assert_eq!((r[T4], r[T5]), (0, 0));
}

/// libvu0's clip test (0x001D7EB8 in the game): is vf7, loaded from $a0,
/// inside (0, 4096) in x and y with w above 0? Returns the sticky zero and
/// sign flags, 0 if inside.
#[test]
fn game_clip_test_reads_sticky_flags() {
    #[rustfmt::skip]
    let words = [
        0x4BE0_012C, // vsub.xyzw vf4, vf0, vf0
        0x3C02_4580, // lui v0, 0x4580
        0x0002_1438, // dsll v0, v0, 16
        0x3442_4580, // ori v0, v0, 0x4580
        0x0002_1438, // dsll v0, v0, 16
        0xD887_0000, // lqc2 vf7, 0(a0)
        0x48A2_3000, // qmtc2 v0, vf6
        0x48C0_8000, // ctc2 zero, vi16
        0x4BA4_396C, // vsub.xyw vf5, vf7, vf4
        0x4B87_316C, // vsub.xy vf5, vf6, vf7
        0x4A00_02FF, 0x4A00_02FF, 0x4A00_02FF, 0x4A00_02FF, 0x4A00_02FF, // vnop
        0x4842_8000, // cfc2 v0, vi16
        0x03E0_0008, // jr ra
        0x3042_00C0, // andi v0, v0, 0xC0
    ];
    let clip = Program::new(&words).build("vu0_game_clip");
    let test = |point: [f32; 4]| {
        let (lo, hi) = quad(point.map(f32::to_bits));
        clip.run(&State::default().reg(A0, 0x1000).mem64(0x1000, lo).mem64(0x1008, hi))[V0]
    };
    assert_eq!(test([100.0, 200.0, 7.0, 1.0]), 0);
    assert_eq!(test([5000.0, 200.0, 7.0, 1.0]), sticky(SIGN_FLAG));
    assert_eq!(test([100.0, 200.0, 7.0, -1.0]), sticky(SIGN_FLAG));
    assert_eq!(test([0.0, 200.0, 7.0, 1.0]), sticky(ZERO_FLAG));
    assert_eq!(test([-1.0, 4096.0, 7.0, 1.0]), sticky(ZERO_FLAG | SIGN_FLAG));
}

#[test]
fn division_and_square_roots_write_q() {
    let r = run(
        "vu0_division",
        &[[3.0, 0.0, -4.0, 16.0], [2.0, 4.0, 0.0, -9.0]],
        &[
            vdiv(1, BC_X, 2, BC_Y),
            vwaitq(),
            cfc2(V0, Q),
            cfc2(V1, STATUS),
            vmulq(XYZW, 3, 1),
            qmfc2(A0, 3),
            // x / 0, then 0 / 0.
            vdiv(1, BC_X, 2, BC_Z),
            cfc2(A1, Q),
            cfc2(A2, STATUS),
            vdiv(1, BC_Y, 2, BC_Z),
            cfc2(A3, STATUS),
            vsqrt(1, BC_W),
            cfc2(T4, Q),
            vsqrt(2, BC_W),
            cfc2(T5, Q),
            cfc2(T6, STATUS),
            vrsqrt(1, BC_X, 1, BC_W),
            cfc2(T7, Q),
            vrsqrt(1, BC_Z, 2, BC_Z),
            cfc2(S0, Q),
        ],
    );
    assert_eq!(word(r[V0]), 0.75f32.to_bits());
    assert_eq!(r[V1], 0);
    assert_eq!(floats(&r, A0), [2.25, 0.0, -3.0, 12.0]);
    assert_eq!(word(r[A1]), FLT_MAX);
    // VMULQ left Z and S (y is 0, z negative); DIV keeps them.
    let mul = ZERO_FLAG | SIGN_FLAG | sticky(ZERO_FLAG | SIGN_FLAG);
    assert_eq!(r[A2], mul | DIVIDE | sticky(DIVIDE));
    assert_eq!(r[A3], mul | INVALID | sticky(INVALID | DIVIDE), "DIV clears I and D, not their sticky copies");
    assert_eq!(word(r[T4]), 4.0f32.to_bits());
    assert_eq!(word(r[T5]), 3.0f32.to_bits(), "square root of the magnitude");
    assert_eq!(r[T6], mul | INVALID | sticky(INVALID | DIVIDE));
    assert_eq!(word(r[T7]), 0.75f32.to_bits());
    assert_eq!(r[S0], 0xFFFF_FFFF_0000_0000 | u64::from(SIGN | FLT_MAX), "-4 / 0; cfc2 sign-extends");
}

#[test]
fn fixed_point_conversions() {
    let r = run_bits(
        "vu0_conversions",
        State::default(),
        &[
            [1.5, -2.25, 1e10, -1e10].map(f32::to_bits),
            [24, -36i32 as u32, 16, 1],
            [1.9, -1.9, 0.5, 3e9].map(f32::to_bits),
        ],
        &[
            vftoi4(XYZW, 4, 1),
            vftoi0(XYZW, 5, 3),
            vitof4(XYZW, 6, 2),
            vitof0(XYZW, 7, 2),
            vftoi12(XYZW, 8, 6),
            // Integers are moved as they are, though they look like denormals.
            vmove(XYZW, 9, 2),
            qmfc2(V0, 4),
            qmfc2(V1, 5),
            qmfc2(A0, 6),
            qmfc2(A1, 7),
            qmfc2(A2, 8),
            qmfc2(A3, 9),
        ],
    );
    assert_eq!(lanes(&r, V0), [24, -36i32 as u32, 0x7FFF_FFFF, 0x8000_0000]);
    assert_eq!(lanes(&r, V1), [1, -1i32 as u32, 0, 0x7FFF_FFFF]);
    assert_eq!(floats(&r, A0), [1.5, -2.25, 1.0, 0.0625]);
    assert_eq!(floats(&r, A1), [24.0, -36.0, 16.0, 1.0]);
    assert_eq!(lanes(&r, A2), [6144, -9216i32 as u32, 4096, 256]);
    assert_eq!(lanes(&r, A3), [24, -36i32 as u32, 16, 1]);
}

#[test]
fn moves_and_comparisons() {
    let r = run(
        "vu0_moves",
        &[[1.0, -2.0, 3.0, -4.0], [5.0, 6.0, 7.0, 8.0], [0.5, -0.5, 10.0, -10.0]],
        &[
            vmove(X | W, 2, 1),
            vmr32(XYZW, 4, 1),
            vabs(XYZW, 5, 1),
            vmaxbc(XYZW, 6, 1, 3, BC_X),
            vminibc(XYZW, 7, 1, 3, BC_Y),
            vmax(XYZW, 8, 1, 3),
            vmini(XYZW, 9, 1, 3),
            vmove(XYZW, 0, 1),
            qmfc2(V0, 2),
            qmfc2(V1, 4),
            qmfc2(A0, 5),
            qmfc2(A1, 6),
            qmfc2(A2, 7),
            qmfc2(A3, 8),
            qmfc2(T4, 9),
            qmfc2(T5, 0),
        ],
    );
    assert_eq!(floats(&r, V0), [1.0, 6.0, 7.0, -4.0]);
    assert_eq!(floats(&r, V1), [-2.0, 3.0, -4.0, 1.0]);
    assert_eq!(floats(&r, A0), [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(floats(&r, A1), [1.0, 0.5, 3.0, 0.5]);
    assert_eq!(floats(&r, A2), [-0.5, -2.0, -0.5, -4.0]);
    assert_eq!(floats(&r, A3), [1.0, -0.5, 10.0, -4.0]);
    assert_eq!(floats(&r, T4), [0.5, -2.0, 3.0, -10.0]);
    assert_eq!(floats(&r, T5), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn loads_and_stores_align_to_16_bytes() {
    let (lo, hi) = quad([1.0f32, 2.0, 3.0, 4.0].map(f32::to_bits));
    let state = State::default().reg(A0, 0x2004).mem64(0x2000, lo).mem64(0x2008, hi);
    let r = run_bits(
        "vu0_loads_stores",
        state,
        &[],
        &[lqc2(1, 0, A0), sqc2(1, 0x10, A0), lq(V0, 0x10, A0), lqc2(0, 0, A0), qmfc2(V1, 0), qmfc2(A1, 1)],
    );
    assert_eq!((r[V0], r.hi(V0)), (lo, hi));
    assert_eq!(floats(&r, V1), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!((r[A1], r.hi(A1)), (lo, hi));
}

#[test]
fn control_registers() {
    let state = State::default()
        .reg(S0, 0x1_2345)
        .reg(S1, u64::from(2.5f32.to_bits()))
        .reg(S2, u64::from(0.5f32.to_bits()))
        .reg(T9, 0xFFFF_FFFF);
    let r = run_bits(
        "vu0_control",
        state,
        &[[1.0f32, 2.0, 3.0, 4.0].map(f32::to_bits)],
        &[
            // Integer registers are 16 bits; vi0 stays 0.
            ctc2(S0, 1),
            cfc2(V0, 1),
            ctc2(S0, 0),
            cfc2(V1, 0),
            ctc2(S1, I),
            vaddi(XYZW, 2, 1),
            ctc2(S2, Q),
            vaddq(XYZW, 3, 1),
            qmfc2(A0, 2),
            qmfc2(A1, 3),
            // R keeps its fraction, read alone.
            ctc2(T9, R),
            cfc2(A2, R),
            // The VU0 reset the game does at startup.
            cfc2(A3, FBRST),
            ori(A3, A3, 2),
            ctc2(A3, FBRST),
            cfc2(T4, FBRST),
            ctc2(T9, FBRST),
            cfc2(T5, FBRST),
            cfc2(T6, VPU_STAT),
            // Only the sticky flags take a write; MAC takes none.
            ctc2(T9, STATUS),
            cfc2(T7, STATUS),
            ctc2(T9, MAC),
            cfc2(S0, MAC),
        ],
    );
    assert_eq!((r[V0], r[V1]), (0x2345, 0));
    assert_eq!(floats(&r, A0), [3.5, 4.5, 5.5, 6.5]);
    assert_eq!(floats(&r, A1), [1.5, 2.5, 3.5, 4.5]);
    assert_eq!(r[A2], 0x7F_FFFF);
    assert_eq!((r[T4], r[T5], r[T6]), (0, 0x0C0C, 0));
    assert_eq!(r[T7], 0xFC0);
    assert_eq!(r[S0], 0);
}

#[test]
fn cmsar1_submits_mscal() {
    let words = [ctc2(ZERO, CMSAR1), jr(RA), nop()];
    let out = Program::new(&words).build("vu0_cmsar1").code();
    assert!(out.contains("0x14000000u | (0u & 0x7FFu)"));
    assert!(out.contains("Ctx *restrict ctx"));
}

#[test]
fn postincrement_transfers_round_trip() {
    let words = [
        qmtc2(A1, 1),
        ctc2(A0, 1),
        0x4BE10B7D,
        qmtc2(ZERO, 1),
        ctc2(A0, 1),
        0x4BE10B7C,
        qmfc2(V0, 1),
        cfc2(V1, 1),
        jr(RA),
        nop(),
    ];
    let regs = Program::new(&words).build("vu0_postinc").run(&State::default().reg(A0, 0xffff).reg128(A1, 123, 456));
    assert_eq!((regs[V0], regs.hi(V0), regs[V1]), (123, 456, 0));
}

#[test]
fn vcallmsr_runs_the_end_delay_pair() {
    // sq a1, 0(a0) uploads two pairs at VU0 micro address 2.
    let words = [0x7C850000, qmtc2(A2, 1), ctc2(A3, 27), 0x4A00D839, qmfc2(V0, 2), jr(RA), nop()];
    let state = State::default()
        .reg(A0, 0x11000010)
        .reg(A3, 2)
        .reg128(A1, 0x400002ff8000033c, 0x01e108a88000033c)
        .reg128(A2, 0x3f800000, 0);
    let r = Program::new(&words).build("vu0_call").run(&state);
    assert_eq!(r[V0], 0x40000000);
}

#[test]
fn return_stub_does_not_consume_the_next_branch() {
    let words =
        [jr(RA), 0x10A0000A, nop(), jr(RA), nop(), nop(), nop(), nop(), nop(), nop(), nop(), nop(), jr(RA), nop()];
    let out = Program::with_functions(&words, &[0, 1]).build("return_stub").code();
    assert!(!out.contains("rt_unimplemented"));
    assert_eq!(out.matches("beq a1").count(), 1);
}

/// Compare every write mask, including VF0 and ACC destinations, against
/// the scalar implementation with raw PS2 bit patterns.
#[test]
fn vector_fmac_matches_scalar_bits_and_flags() {
    use std::{fs, path::PathBuf, process::Command};
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("vu0_fmac");
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("check.c");
    fs::write(
        &source,
        r#"
#include "ps2recomp.h"
#include <stdio.h>
static uint32_t seed = 12345;
static float operand(void) {
    static const uint32_t edge[] = {
        0, 0x80000000, 1, 0x807fffff, 0x00800000, 0x7f7fffff,
        0xff800000, 0x7fc01234, 0x3f800000, 0xbf800000
    };
    seed = seed * 1664525u + 1013904223u;
    return ps2_u2f(seed >> 31 ? seed << 1 | (seed >> 17 & 1) : edge[(seed >> 8) % 10]);
}
int main(void) {
    Ctx ctx = {0};
    for (int op = PS2_VU_ADD; op <= PS2_VU_MSUB; ++op)
    for (unsigned mask = 0; mask < 16; ++mask)
    for (int k = 0; k < 96; ++k) {
        PS2Vec a, b;
        for (int i = 0; i < 4; ++i) {
            a.f[i] = operand();
            b.f[i] = operand();
            ctx.vu_acc[i] = operand();
        }
        ctx.vu_status = seed & 0xfff;
        ps2_vu_fmac(&ctx, k % 3 == 0 ? NULL : k % 3 == 1 ? ctx.vu_acc : a.f, mask, op, a, b);
        printf("%x %x", ctx.vu_status, ctx.vu_mac);
        for (int i = 0; i < 4; ++i) printf(" %x %x", ps2_f2u(ctx.vu_acc[i]), ps2_f2u(a.f[i]));
        puts("");
    }
}
"#,
    )
    .unwrap();
    let run = |mode: &str| {
        let exe = dir.join(format!("{mode}.exe"));
        let mut cc = Command::new(common::machine::clang());
        if mode == "scalar" {
            cc.arg("-DPS2_SCALAR");
        }
        let status = cc
            .args(["-O2", "-std=c11", "-I"])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../include"))
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap();
        assert!(status.success());
        let output = Command::new(exe).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let scalar = run("scalar");
    let vector = run("vector");
    assert_eq!(vector.lines().count(), 5 * 16 * 96);
    assert_eq!(scalar.lines().count(), vector.lines().count());
    for (n, (a, b)) in scalar.lines().zip(vector.lines()).enumerate() {
        assert_eq!(a, b, "FMAC case {n}");
    }
}
