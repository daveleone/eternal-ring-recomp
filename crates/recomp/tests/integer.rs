//! Integer instructions, checked by running the generated C.

mod common;

use common::asm::*;
use common::machine::{Built, Program, Regs, State};

/// Runs `body` as a function ending in `jr ra`. `name` must be unique per test.
fn run(name: &str, body: &[u32], state: &State) -> Regs {
    build(name, body).run(state)
}

fn build(name: &str, body: &[u32]) -> Built {
    let words: Vec<u32> = body.iter().copied().chain([jr(RA), nop()]).collect();
    Program::new(&words).build(name)
}

fn as_u64(value: i64) -> u64 {
    value as u64
}

#[test]
fn shifts_sign_extend_32_bit_results() {
    let r = run(
        "shifts32",
        &[sll(V0, T0, 4), srl(V1, T1, 0), sra(A0, T1, 4), srl(A1, T1, 4), sllv(A2, T0, T2), srav(A3, T1, T2)],
        &State::default().reg(T0, 0xFFFF_0000_0800_0001).reg(T1, 0x8000_0000).reg(T2, 36),
    );
    assert_eq!(r[V0], 0xFFFF_FFFF_8000_0010);
    assert_eq!(r[V1], 0xFFFF_FFFF_8000_0000);
    assert_eq!(r[A0], 0xFFFF_FFFF_F800_0000);
    assert_eq!(r[A1], 0x0800_0000);
    assert_eq!(r[A2], 0xFFFF_FFFF_8000_0010, "shift amount is taken mod 32");
    assert_eq!(r[A3], 0xFFFF_FFFF_F800_0000);
}

#[test]
fn doubleword_shifts() {
    let r = run(
        "shifts64",
        &[
            dsll(V0, T0, 4),
            dsrl(V1, T0, 4),
            dsra(A0, T0, 4),
            dsll32(A1, T0, 0),
            dsrl32(A2, T0, 0),
            dsra32(A3, T0, 4),
            dsrlv(T2, T0, T1),
        ],
        &State::default().reg(T0, 0x8000_0000_0000_0001).reg(T1, 68),
    );
    assert_eq!(r[V0], 0x10);
    assert_eq!(r[V1], 0x0800_0000_0000_0000);
    assert_eq!(r[A0], 0xF800_0000_0000_0000);
    assert_eq!(r[A1], 0x0000_0001_0000_0000);
    assert_eq!(r[A2], 0x8000_0000);
    assert_eq!(r[A3], 0xFFFF_FFFF_F800_0000);
    assert_eq!(r[T2], 0x0800_0000_0000_0000, "shift amount is taken mod 64");
}

#[test]
fn arithmetic_wraps() {
    let r = run(
        "arithmetic",
        &[addu(V0, T0, T1), subu(V1, ZERO, T1), daddu(A0, T0, T1), dsubu(A1, ZERO, T1), addiu(A2, T0, 1)],
        &State::default().reg(T0, 0x7FFF_FFFF).reg(T1, 1),
    );
    assert_eq!(r[V0], 0xFFFF_FFFF_8000_0000, "32-bit results are sign-extended");
    assert_eq!(r[V1], u64::MAX);
    assert_eq!(r[A0], 0x8000_0000);
    assert_eq!(r[A1], u64::MAX);
    assert_eq!(r[A2], 0xFFFF_FFFF_8000_0000);
}

#[test]
fn immediates() {
    let r = run(
        "immediates",
        &[
            daddiu(V0, ZERO, -1),
            andi(V1, T0, 0xFFFF),
            ori(A0, T0, 0x00FF),
            xori(A1, T0, 0xFFFF),
            lui(A2, 0x8000),
            slti(A3, T1, 0),
            sltiu(T2, T0, -1),
        ],
        &State::default().reg(T0, 0xFF00_FF00_FF00_FF00).reg(T1, u64::MAX),
    );
    assert_eq!(r[V0], u64::MAX);
    assert_eq!(r[V1], 0xFF00, "andi zero-extends its immediate");
    assert_eq!(r[A0], 0xFF00_FF00_FF00_FFFF);
    assert_eq!(r[A1], 0xFF00_FF00_FF00_00FF);
    assert_eq!(r[A2], 0xFFFF_FFFF_8000_0000);
    assert_eq!(r[A3], 1);
    assert_eq!(r[T2], 1, "sltiu compares against the sign-extended immediate");
}

#[test]
fn logic_is_64_bit() {
    let r = run(
        "logic",
        &[and(V0, T0, T1), or(V1, T0, T1), xor(A0, T0, T1), nor(A1, T0, T1)],
        &State::default().reg(T0, 0xFF00_FF00_FF00_FF00).reg(T1, 0x0FF0_0FF0_0FF0_0FF0),
    );
    assert_eq!(r[V0], 0x0F00_0F00_0F00_0F00);
    assert_eq!(r[V1], 0xFFF0_FFF0_FFF0_FFF0);
    assert_eq!(r[A0], 0xF0F0_F0F0_F0F0_F0F0);
    assert_eq!(r[A1], 0x000F_000F_000F_000F);
}

#[test]
fn set_on_less_than_compares_64_bits() {
    let r = run(
        "slt",
        &[slt(V0, T0, T1), sltu(V1, T0, T1), slt(A0, T2, T1), sltu(A1, T1, T2)],
        &State::default().reg(T0, u64::MAX).reg(T1, 1).reg(T2, 0x1_0000_0000),
    );
    assert_eq!((r[V0], r[V1]), (1, 0));
    assert_eq!((r[A0], r[A1]), (0, 1));
}

#[test]
fn conditional_moves() {
    let r = run(
        "movz_movn",
        &[movz(V0, T0, ZERO), movn(V1, T0, ZERO), movn(A0, T0, T1)],
        &State::default().reg(T0, 0x1234_5678_9ABC_DEF0).reg(T1, 0x1_0000_0000).reg(V1, 7),
    );
    assert_eq!(r[V0], 0x1234_5678_9ABC_DEF0);
    assert_eq!(r[V1], 7);
    assert_eq!(r[A0], 0x1234_5678_9ABC_DEF0, "the condition tests all 64 bits");
}

#[test]
fn multiply_writes_hi_lo_and_rd() {
    let r = run(
        "mult",
        &[mult(V0, T0, T1), mfhi(V1), mflo(A0), multu(A1, T0, T1), mfhi(A2)],
        &State::default().reg(T0, as_u64(-3)).reg(T1, 0x7FFF_FFFF),
    );
    assert_eq!(r[V0], 0xFFFF_FFFF_8000_0003);
    assert_eq!(r[V1], 0xFFFF_FFFF_FFFF_FFFE);
    assert_eq!(r[A0], 0xFFFF_FFFF_8000_0003);
    assert_eq!(r[A1], 0xFFFF_FFFF_8000_0003);
    assert_eq!(r[A2], 0x7FFF_FFFD);
}

#[test]
fn division_edge_cases_match_the_hardware() {
    let p = build("div", &[div(T0, T1), mflo(V0), mfhi(V1), divu(T0, T1), mflo(A0), mfhi(A1)]);
    let run = |n: i64, d: i64| {
        let r = p.run(&State::default().reg(T0, as_u64(n)).reg(T1, as_u64(d)));
        [r[V0], r[V1], r[A0], r[A1]]
    };
    assert_eq!(run(7, -2), [as_u64(-3), 1, 0, 7]);
    assert_eq!(run(5, 0), [u64::MAX, 5, u64::MAX, 5]);
    assert_eq!(run(-5, 0), [1, as_u64(-5), u64::MAX, as_u64(-5)]);
    assert_eq!(run(i32::MIN.into(), -1), [0xFFFF_FFFF_8000_0000, 0, 0, 0xFFFF_FFFF_8000_0000]);
}

#[test]
fn hi_lo_moves() {
    let r = run(
        "hi_lo",
        &[mthi(T0), mtlo(T1), mfhi(V0), mflo(V1)],
        &State::default().reg(T0, 0x1111_2222_3333_4444).reg(T1, 0x5555_6666_7777_8888),
    );
    assert_eq!((r[V0], r[V1]), (0x1111_2222_3333_4444, 0x5555_6666_7777_8888));
}

#[test]
fn loads_extend_to_64_bits() {
    let r = run(
        "loads",
        &[
            lb(V0, 0x1000, ZERO),
            lbu(V1, 0x1000, ZERO),
            lh(A0, 0x1000, ZERO),
            lhu(A1, 0x1000, ZERO),
            lw(A2, 0x1000, ZERO),
            lwu(A3, 0x1000, ZERO),
            ld(T0, 0x1000, ZERO),
            lb(T1, 7, T9),
        ],
        &State::default().mem64(0x1000, 0x8081_8283_8485_8687).reg(T9, 0x1000),
    );
    assert_eq!(r[V0], 0xFFFF_FFFF_FFFF_FF87);
    assert_eq!(r[V1], 0x87);
    assert_eq!(r[A0], 0xFFFF_FFFF_FFFF_8687);
    assert_eq!(r[A1], 0x8687);
    assert_eq!(r[A2], 0xFFFF_FFFF_8485_8687);
    assert_eq!(r[A3], 0x8485_8687);
    assert_eq!(r[T0], 0x8081_8283_8485_8687);
    assert_eq!(r[T1], 0xFFFF_FFFF_FFFF_FF80);
}

#[test]
fn stores_truncate() {
    let r = run(
        "stores",
        &[
            sb(T0, 0x1000, ZERO),
            sh(T0, 0x1002, ZERO),
            sw(T0, 0x1004, ZERO),
            sd(T0, 0x1008, ZERO),
            ld(V0, 0x1000, ZERO),
            ld(V1, 0x1008, ZERO),
        ],
        &State::default().reg(T0, 0x1122_3344_5566_7788),
    );
    assert_eq!(r[V0], 0x5566_7788_7788_0088);
    assert_eq!(r[V1], 0x1122_3344_5566_7788);
}

#[test]
fn quadword_access_ignores_the_low_address_bits() {
    let r = run(
        "quadwords",
        &[
            lq(V0, 0x1004, ZERO),
            sq(V0, 0x102C, ZERO),
            ld(V1, 0x1020, ZERO),
            ld(A0, 0x1028, ZERO),
            // Through KSEG0, so the runtime's slow path is used.
            lq(A1, 0x1000, T0),
            sq(T1, 0x1030, T0),
            ld(A2, 0x1030, ZERO),
            ld(A3, 0x1038, ZERO),
        ],
        &State::default()
            .mem64(0x1000, 0x0706_0504_0302_0100)
            .mem64(0x1008, 0x0F0E_0D0C_0B0A_0908)
            .reg(T0, 0xFFFF_FFFF_8000_0000)
            .reg128(T1, 0x1111, 0x2222),
    );
    assert_eq!((r[V0], r.hi(V0)), (0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908));
    assert_eq!((r[V1], r[A0]), (0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908));
    assert_eq!((r[A1], r.hi(A1)), (0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908));
    assert_eq!((r[A2], r[A3]), (0x1111, 0x2222));
}

#[test]
fn unaligned_loads() {
    let r = run(
        "unaligned_loads",
        &[
            lwr(V0, 0x1001, ZERO),
            lwl(V0, 0x1004, ZERO),
            ldr(V1, 0x1003, ZERO),
            ldl(V1, 0x100A, ZERO),
            lwr(A0, 0x1001, ZERO),
            lwr(A1, 0x1010, ZERO),
        ],
        &State::default()
            .mem64(0x1000, 0x0706_0504_0302_0100)
            .mem64(0x1008, 0x0F0E_0D0C_0B0A_0908)
            .mem64(0x1010, 0x8000_0000)
            .reg(V0, u64::MAX)
            .reg(V1, u64::MAX)
            .reg(A0, 0xAAAA_AAAA_BBBB_BBBB),
    );
    assert_eq!(r[V0], 0x0403_0201);
    assert_eq!(r[V1], 0x0A09_0807_0605_0403);
    assert_eq!(r[A0], 0xAAAA_AAAA_BB03_0201, "a partial lwr keeps the other bytes");
    assert_eq!(r[A1], 0xFFFF_FFFF_8000_0000, "a full-word lwr sign-extends");
}

#[test]
fn unaligned_stores_leave_neighbouring_bytes() {
    let r = run(
        "unaligned_stores",
        &[
            swr(T0, 0x1011, ZERO),
            swl(T0, 0x1014, ZERO),
            sdr(T1, 0x1022, ZERO),
            sdl(T1, 0x1029, ZERO),
            ld(V0, 0x1010, ZERO),
            ld(V1, 0x1020, ZERO),
            ld(A0, 0x1028, ZERO),
        ],
        &State::default()
            .mem64(0x1010, u64::MAX)
            .mem64(0x1020, 0xEEEE_EEEE_EEEE_EEEE)
            .mem64(0x1028, 0xEEEE_EEEE_EEEE_EEEE)
            .reg(T0, 0xAABB_CCDD)
            .reg(T1, 0x1122_3344_5566_7788),
    );
    assert_eq!(r[V0], 0xFFFF_FFAA_BBCC_DDFF);
    assert_eq!(r[V1], 0x3344_5566_7788_EEEE);
    assert_eq!(r[A0], 0xEEEE_EEEE_EEEE_1122);
}

#[test]
fn zero_register_stays_zero() {
    let r = run(
        "zero_destination",
        &[
            lq(ZERO, 0x1000, ZERO),
            lwl(ZERO, 0x1003, ZERO),
            ldr(ZERO, 0x1001, ZERO),
            movz(ZERO, T0, ZERO),
            mult(ZERO, T0, T0),
        ],
        &State::default().mem64(0x1000, u64::MAX).reg(T0, 5),
    );
    assert_eq!((r[ZERO], r.hi(ZERO)), (0, 0));
}
