//! COP0 (system control), the SA register and BREAK, checked by running the
//! generated C. The test harness starts with every COP0 register at zero.

mod common;

use common::asm::*;
use common::machine::{CYCLES_PER_CALL, Program, Regs, State};

const STATUS: u32 = 12;
const COUNT: u32 = 9;
const EPC: u32 = 14;
const PRID: u32 = 15;
const PERF: u32 = 25;
const EIE: u64 = 1 << 16;

/// Runs `body` followed by `jr ra`. `name` must be unique per test.
fn run(name: &str, state: State, body: &[u32]) -> Regs {
    Program::new(&with_return(body)).build(name).run(&state)
}

fn stops(name: &str, body: &[u32]) -> String {
    Program::new(&with_return(body)).build(name).stops(&State::default())
}

fn with_return(body: &[u32]) -> Vec<u32> {
    body.iter().copied().chain([jr(RA), nop()]).collect()
}

#[test]
fn ei_and_di_flip_only_status_eie() {
    let r = run(
        "cop0_ei_di",
        State::default().reg(T0, 0x8000_0C01),
        &[mtc0(T0, STATUS), ei(), mfc0(V0, STATUS), di(), mfc0(V1, STATUS)],
    );
    // MFC0 sign-extends, like every 32-bit result.
    assert_eq!(r[V0], 0xFFFF_FFFF_8001_0C01);
    assert_eq!(r[V1], 0xFFFF_FFFF_8000_0C01);
    assert_eq!(r[V1] & EIE, 0);
}

#[test]
fn count_keeps_running_from_the_value_written() {
    // The harness clock advances CYCLES_PER_CALL between the MTC0 and the MFC0.
    let r = run("cop0_count", State::default().reg(T0, 0x7FFF_FFF0), &[mtc0(T0, COUNT), mfc0(V0, COUNT)]);
    assert_eq!(r[V0], (0x7FFF_FFF0 + CYCLES_PER_CALL) as u32 as i32 as u64);
}

#[test]
fn other_registers_hold_what_was_written() {
    let r = run(
        "cop0_plain_registers",
        State::default().reg(T0, 0x0012_3450).reg(T1, 0x2E21),
        &[mtc0(T0, EPC), mfc0(V0, EPC), mtc0(T1, PRID), mfc0(V1, PRID), mfc0(ZERO, EPC)],
    );
    assert_eq!(r[V0], 0x0012_3450);
    assert_eq!(r[V1], 0, "PRId is read-only");
    assert_eq!(r[ZERO], 0);
}

#[test]
fn unsupported_cop0_instructions_stop_with_their_address() {
    assert!(stops("cop0_perf_counter", &[mfc0(V0, PERF)]).contains("unimplemented instruction 4002c800 at 00100000"));
    assert!(stops("cop0_eret", &[nop(), eret()]).contains("unimplemented instruction 42000018 at 00100004"));
}

#[test]
fn sa_register() {
    let r = run(
        "sa_register",
        State::default().reg(T0, 5).reg(T1, 0xF).reg(T2, 0x1234),
        &[
            // Byte amount: (5 ^ 3) & 15.
            mtsab(T0, 3),
            mfsa(V0),
            // Halfword amount in bytes: ((15 ^ 1) & 7) * 2.
            mtsah(T1, 1),
            mfsa(V1),
            // MTSA restores whatever MFSA saved.
            mtsa(T2),
            mfsa(A0),
        ],
    );
    assert_eq!((r[V0], r[V1], r[A0]), (6, 12, 0x1234));
}

#[test]
fn break_stops_with_its_code_and_address() {
    let out = stops("break_code", &[addiu(V0, ZERO, 1), brk(7)]);
    assert!(out.contains("break 7 at 00100004"), "{out}");
}

#[test]
fn break_in_a_likely_delay_slot() {
    // GCC's division by zero check: `beql divisor, zero, 1f; break 7; 1:`.
    let p = Program::new(&[beql(A1, ZERO, 0, 2), brk(7), jr(RA), nop()]).build("break_delay_slot");

    let out = p.stops(&State::default());
    assert!(out.contains("break 7 at 00100004"), "{out}");
    p.run(&State::default().reg(A1, 3));
}
