//! MMI (128-bit) instructions and the second multiply pipeline, checked by
//! running the generated C. HI and LO start at zero; tests read them back
//! with MFHI1, PMFHI and friends. Results are `(low 64 bits, high 64 bits)`.

mod common;

use common::asm::*;
use common::machine::{Built, Program, Regs, State};

/// Runs `body` followed by `jr ra`. `name` must be unique per test.
fn run(name: &str, body: &[u32], state: &State) -> Regs {
    build(name, body).run(state)
}

fn build(name: &str, body: &[u32]) -> Built {
    let words: Vec<u32> = body.iter().copied().chain([jr(RA), nop()]).collect();
    Program::new(&words).build(name)
}

fn q(r: &Regs, reg: u32) -> (u64, u64) {
    (r[reg], r.hi(reg))
}

fn as_u64(value: i64) -> u64 {
    value as u64
}

/// rs holds bytes 0x10..=0x1F and rt bytes 0x00..=0x0F, lane 0 lowest, so
/// every lane of a permutation's result names where it came from.
fn byte_ramps() -> State {
    State::default().reg128(A0, 0x1716_1514_1312_1110, 0x1F1E_1D1C_1B1A_1918).reg128(
        A1,
        0x0706_0504_0302_0100,
        0x0F0E_0D0C_0B0A_0908,
    )
}

#[test]
fn second_pipeline_multiplies_into_hi1_lo1() {
    let r = run(
        "mmi_mult1",
        &[mult1(V0, T0, T1), mfhi1(V1), mflo1(A0), multu1(A1, T0, T1), mfhi1(A2), mfhi(A3), mflo(T2)],
        &State::default().reg(T0, as_u64(-3)).reg(T1, 0x7FFF_FFFF),
    );
    assert_eq!(r[V0], 0xFFFF_FFFF_8000_0003, "rd gets LO1");
    assert_eq!(r[V1], 0xFFFF_FFFF_FFFF_FFFE);
    assert_eq!(r[A0], 0xFFFF_FFFF_8000_0003);
    assert_eq!(r[A1], 0xFFFF_FFFF_8000_0003);
    assert_eq!(r[A2], 0x7FFF_FFFD);
    assert_eq!((r[A3], r[T2]), (0, 0), "HI and LO are untouched");
}

#[test]
fn second_pipeline_division_edge_cases() {
    let p = build("mmi_div1", &[div1(T0, T1), mflo1(V0), mfhi1(V1), divu1(T0, T1), mflo1(A0), mfhi1(A1)]);
    let run = |n: i64, d: i64| {
        let r = p.run(&State::default().reg(T0, as_u64(n)).reg(T1, as_u64(d)));
        [r[V0], r[V1], r[A0], r[A1]]
    };
    assert_eq!(run(7, -2), [as_u64(-3), 1, 0, 7]);
    assert_eq!(run(-5, 0), [1, as_u64(-5), u64::MAX, as_u64(-5)]);
    assert_eq!(run(i32::MIN.into(), -1), [0xFFFF_FFFF_8000_0000, 0, 0, 0xFFFF_FFFF_8000_0000]);
}

#[test]
fn multiply_add_accumulates_in_hi_lo() {
    let r = run(
        "mmi_madd",
        &[
            // HI:LO = 0x0_FFFFFFFF: only the low word of each counts.
            mtlo(T2),
            madd(V0, T0, T1),
            mfhi(V1),
            madd(ZERO, T2, T3),
            mflo(A0),
            mfhi(A1),
            maddu(A2, T2, T3),
            mfhi(A3),
            mtlo1(T0),
            madd1(T4, T0, T1),
            maddu1(ZERO, T2, T1),
            mflo1(T5),
            mfhi1(T6),
            mflo(T7),
        ],
        &State::default().reg(T0, 2).reg(T1, 3).reg(T2, u64::MAX).reg(T3, 10),
    );
    assert_eq!((r[V0], r[V1]), (5, 1), "0xFFFFFFFF + 2 * 3 carries into HI");
    assert_eq!((r[A0], r[A1]), (0xFFFF_FFFF_FFFF_FFFB, 0), "-1 * 10, with rd = $zero");
    assert_eq!((r[A2], r[A3]), (0xFFFF_FFFF_FFFF_FFF1, 0xA), "0xFFFFFFFB + 0xFFFFFFFF * 10");
    assert_eq!(r[T4], 8);
    assert_eq!((r[T5], r[T6]), (5, 3), "8 + 0xFFFFFFFF * 3");
    assert_eq!(r[T7], 0xFFFF_FFFF_FFFF_FFF1, "pipeline 0 is untouched");
}

#[test]
fn word_lanes() {
    // rs words: INT32_MAX, INT32_MIN, -1, 5. rt words: 1, 1, -1, 7.
    let r = run(
        "mmi_words",
        &[
            paddw(V0, A0, A1),
            psubw(V1, A0, A1),
            paddsw(A2, A0, A1),
            psubsw(A3, A0, A1),
            padduw(T0, A0, A1),
            psubuw(T1, A0, A1),
            pcgtw(T2, A0, A1),
            pceqw(T3, A0, A1),
            pmaxw(T4, A0, A1),
            pminw(T5, A0, A1),
            pabsw(T6, A0),
        ],
        &State::default().reg128(A0, 0x8000_0000_7FFF_FFFF, 0x0000_0005_FFFF_FFFF).reg128(
            A1,
            0x0000_0001_0000_0001,
            0x0000_0007_FFFF_FFFF,
        ),
    );
    assert_eq!(q(&r, V0), (0x8000_0001_8000_0000, 0x0000_000C_FFFF_FFFE), "paddw wraps");
    assert_eq!(q(&r, V1), (0x7FFF_FFFF_7FFF_FFFE, 0xFFFF_FFFE_0000_0000), "psubw wraps");
    assert_eq!(q(&r, A2), (0x8000_0001_7FFF_FFFF, 0x0000_000C_FFFF_FFFE), "paddsw");
    assert_eq!(q(&r, A3), (0x8000_0000_7FFF_FFFE, 0xFFFF_FFFE_0000_0000), "psubsw");
    assert_eq!(q(&r, T0), (0x8000_0001_8000_0000, 0x0000_000C_FFFF_FFFF), "padduw");
    assert_eq!(q(&r, T1), (0x7FFF_FFFF_7FFF_FFFE, 0), "psubuw");
    assert_eq!(q(&r, T2), (0x0000_0000_FFFF_FFFF, 0), "pcgtw is signed");
    assert_eq!(q(&r, T3), (0, 0x0000_0000_FFFF_FFFF), "pceqw");
    assert_eq!(q(&r, T4), (0x0000_0001_7FFF_FFFF, 0x0000_0007_FFFF_FFFF), "pmaxw");
    assert_eq!(q(&r, T5), (0x8000_0000_0000_0001, 0x0000_0005_FFFF_FFFF), "pminw");
    assert_eq!(q(&r, T6), (0x7FFF_FFFF_7FFF_FFFF, 0x0000_0005_0000_0001), "pabsw saturates INT32_MIN");
}

#[test]
fn halfword_lanes() {
    // rs: 0x7FFF, 0x8000, -1, 5, 2, 0x8000, 0x7FFF, 16.
    // rt: 1, 1, -1, 7, 3, 0x8000, 0x8000, 16.
    let r = run(
        "mmi_halfwords",
        &[
            paddh(V0, A0, A1),
            psubh(V1, A0, A1),
            paddsh(A2, A0, A1),
            psubsh(A3, A0, A1),
            padduh(T0, A0, A1),
            psubuh(T1, A0, A1),
            pcgth(T2, A0, A1),
            pceqh(T3, A0, A1),
            pmaxh(T4, A0, A1),
            pminh(T5, A0, A1),
            padsbh(T6, A0, A1),
            pabsh(T7, A0),
        ],
        &State::default().reg128(A0, 0x0005_FFFF_8000_7FFF, 0x0010_7FFF_8000_0002).reg128(
            A1,
            0x0007_FFFF_0001_0001,
            0x0010_8000_8000_0003,
        ),
    );
    assert_eq!(q(&r, V0), (0x000C_FFFE_8001_8000, 0x0020_FFFF_0000_0005), "paddh");
    assert_eq!(q(&r, V1), (0xFFFE_0000_7FFF_7FFE, 0x0000_FFFF_0000_FFFF), "psubh");
    assert_eq!(q(&r, A2), (0x000C_FFFE_8001_7FFF, 0x0020_FFFF_8000_0005), "paddsh");
    assert_eq!(q(&r, A3), (0xFFFE_0000_8000_7FFE, 0x0000_7FFF_0000_FFFF), "psubsh");
    assert_eq!(q(&r, T0), (0x000C_FFFF_8001_8000, 0x0020_FFFF_FFFF_0005), "padduh");
    assert_eq!(q(&r, T1), (0x0000_0000_7FFF_7FFE, 0), "psubuh");
    assert_eq!(q(&r, T2), (0x0000_0000_0000_FFFF, 0x0000_FFFF_0000_0000), "pcgth");
    assert_eq!(q(&r, T3), (0x0000_FFFF_0000_0000, 0xFFFF_0000_FFFF_0000), "pceqh");
    assert_eq!(q(&r, T4), (0x0007_FFFF_0001_7FFF, 0x0010_7FFF_8000_0003), "pmaxh");
    assert_eq!(q(&r, T5), (0x0005_FFFF_8000_0001, 0x0010_8000_8000_0002), "pminh");
    assert_eq!(q(&r, T6), (0xFFFE_0000_7FFF_7FFE, 0x0020_FFFF_0000_0005), "padsbh: subtract low, add high");
    assert_eq!(q(&r, T7), (0x0005_0001_7FFF_7FFF, 0x0010_7FFF_7FFF_0002), "pabsh");
}

#[test]
fn byte_lanes() {
    // Both halves of rs: 0x7F, 0x80, -1, 5, 2, 0x80, 0x7F, 16.
    // Both halves of rt: 1, 1, -1, 7, 3, 0x80, 0x80, 16.
    let (rs, rt) = (0x107F_8002_05FF_807F, 0x1080_8003_07FF_0101);
    let r = run(
        "mmi_bytes",
        &[
            paddb(V0, A0, A1),
            psubb(V1, A0, A1),
            paddsb(A2, A0, A1),
            psubsb(A3, A0, A1),
            paddub(T0, A0, A1),
            psubub(T1, A0, A1),
            pcgtb(T2, A0, A1),
            pceqb(T3, A0, A1),
        ],
        &State::default().reg128(A0, rs, rs).reg128(A1, rt, rt),
    );
    let both = |value: u64| (value, value);
    assert_eq!(q(&r, V0), both(0x20FF_0005_0CFE_8180), "paddb");
    assert_eq!(q(&r, V1), both(0x00FF_00FF_FE00_7F7E), "psubb");
    assert_eq!(q(&r, A2), both(0x20FF_8005_0CFE_817F), "paddsb");
    assert_eq!(q(&r, A3), both(0x007F_00FF_FE00_807E), "psubsb");
    assert_eq!(q(&r, T0), both(0x20FF_FF05_0CFF_8180), "paddub");
    assert_eq!(q(&r, T1), both(0x0000_0000_0000_7F7E), "psubub");
    assert_eq!(q(&r, T2), both(0x00FF_0000_0000_00FF), "pcgtb");
    assert_eq!(q(&r, T3), both(0xFF00_FF00_00FF_0000), "pceqb");
}

#[test]
fn logic_is_128_bit() {
    let r = run(
        "mmi_logic",
        &[pand(V0, A0, A1), por(V1, A0, A1), pxor(A2, A0, A1), pnor(A3, A0, A1)],
        &State::default().reg128(A0, 0xFF00_FF00_FF00_FF00, 0x1234_5678_9ABC_DEF0).reg128(
            A1,
            0x0FF0_0FF0_0FF0_0FF0,
            0xFFFF_FFFF_0000_0000,
        ),
    );
    assert_eq!(q(&r, V0), (0x0F00_0F00_0F00_0F00, 0x1234_5678_0000_0000));
    assert_eq!(q(&r, V1), (0xFFF0_FFF0_FFF0_FFF0, 0xFFFF_FFFF_9ABC_DEF0));
    assert_eq!(q(&r, A2), (0xF0F0_F0F0_F0F0_F0F0, 0xEDCB_A987_9ABC_DEF0));
    assert_eq!(q(&r, A3), (0x000F_000F_000F_000F, 0x0000_0000_6543_210F));
}

#[test]
fn two_source_permutations() {
    let r = run(
        "mmi_permute2",
        &[
            pextlw(V0, A0, A1),
            pextuw(V1, A0, A1),
            ppacw(A2, A0, A1),
            pextlh(A3, A0, A1),
            pextuh(T0, A0, A1),
            ppach(T1, A0, A1),
            pinth(T2, A0, A1),
            pinteh(T3, A0, A1),
            pextlb(T4, A0, A1),
            pextub(T5, A0, A1),
            ppacb(T6, A0, A1),
            pcpyld(T7, A0, A1),
            pcpyud(S0, A0, A1),
            // rd may also be a source.
            pextlw(A1, A0, A1),
        ],
        &byte_ramps(),
    );
    assert_eq!(q(&r, V0), (0x1312_1110_0302_0100, 0x1716_1514_0706_0504), "pextlw");
    assert_eq!(q(&r, V1), (0x1B1A_1918_0B0A_0908, 0x1F1E_1D1C_0F0E_0D0C), "pextuw");
    assert_eq!(q(&r, A2), (0x0B0A_0908_0302_0100, 0x1B1A_1918_1312_1110), "ppacw");
    assert_eq!(q(&r, A3), (0x1312_0302_1110_0100, 0x1716_0706_1514_0504), "pextlh");
    assert_eq!(q(&r, T0), (0x1B1A_0B0A_1918_0908, 0x1F1E_0F0E_1D1C_0D0C), "pextuh");
    assert_eq!(q(&r, T1), (0x0D0C_0908_0504_0100, 0x1D1C_1918_1514_1110), "ppach");
    assert_eq!(q(&r, T2), (0x1B1A_0302_1918_0100, 0x1F1E_0706_1D1C_0504), "pinth");
    assert_eq!(q(&r, T3), (0x1514_0504_1110_0100, 0x1D1C_0D0C_1918_0908), "pinteh");
    assert_eq!(q(&r, T4), (0x1303_1202_1101_1000, 0x1707_1606_1505_1404), "pextlb");
    assert_eq!(q(&r, T5), (0x1B0B_1A0A_1909_1808, 0x1F0F_1E0E_1D0D_1C0C), "pextub");
    assert_eq!(q(&r, T6), (0x0E0C_0A08_0604_0200, 0x1E1C_1A18_1614_1210), "ppacb");
    assert_eq!(q(&r, T7), (0x0706_0504_0302_0100, 0x1716_1514_1312_1110), "pcpyld");
    assert_eq!(q(&r, S0), (0x1F1E_1D1C_1B1A_1918, 0x0F0E_0D0C_0B0A_0908), "pcpyud");
    assert_eq!(q(&r, A1), q(&r, V0));
}

#[test]
fn one_source_permutations() {
    let r = run(
        "mmi_permute1",
        &[pexew(V0, A1), prot3w(V1, A1), pexcw(A2, A1), pexeh(A3, A1), prevh(T0, A1), pexch(T1, A1), pcpyh(T2, A1)],
        &byte_ramps(),
    );
    assert_eq!(q(&r, V0), (0x0706_0504_0B0A_0908, 0x0F0E_0D0C_0302_0100), "pexew");
    assert_eq!(q(&r, V1), (0x0B0A_0908_0706_0504, 0x0F0E_0D0C_0302_0100), "prot3w");
    assert_eq!(q(&r, A2), (0x0B0A_0908_0302_0100, 0x0F0E_0D0C_0706_0504), "pexcw");
    assert_eq!(q(&r, A3), (0x0706_0100_0302_0504, 0x0F0E_0908_0B0A_0D0C), "pexeh");
    assert_eq!(q(&r, T0), (0x0100_0302_0504_0706, 0x0908_0B0A_0D0C_0F0E), "prevh");
    assert_eq!(q(&r, T1), (0x0706_0302_0504_0100, 0x0F0E_0B0A_0D0C_0908), "pexch");
    assert_eq!(q(&r, T2), (0x0100_0100_0100_0100, 0x0908_0908_0908_0908), "pcpyh");
}

#[test]
fn parallel_shifts() {
    // Halfwords 0x8001, 0x7FFF, 0x00F0, 0xFFFF, 0xDEF0, 0x9ABC, 0x5678, 0x1234.
    let r = run(
        "mmi_shifts",
        &[
            psllh(V0, A0, 4),
            psrlh(V1, A0, 4),
            psrah(A2, A0, 4),
            psllw(A3, A0, 8),
            psrlw(T0, A0, 8),
            psraw(T1, A0, 8),
            // Shift amounts: 36 (taken mod 32) for word 0, 4 for word 2.
            psllvw(T2, A0, A1),
            psrlvw(T3, A0, A1),
            psravw(T4, A0, A1),
            psrlvw(T5, A0, ZERO),
        ],
        &State::default().reg128(A0, 0xFFFF_00F0_7FFF_8001, 0x1234_5678_9ABC_DEF0).reg128(A1, 36, 4),
    );
    assert_eq!(q(&r, V0), (0xFFF0_0F00_FFF0_0010, 0x2340_6780_ABC0_EF00), "psllh");
    assert_eq!(q(&r, V1), (0x0FFF_000F_07FF_0800, 0x0123_0567_09AB_0DEF), "psrlh");
    assert_eq!(q(&r, A2), (0xFFFF_000F_07FF_F800, 0x0123_0567_F9AB_FDEF), "psrah");
    assert_eq!(q(&r, A3), (0xFF00_F000_FF80_0100, 0x3456_7800_BCDE_F000), "psllw");
    assert_eq!(q(&r, T0), (0x00FF_FF00_007F_FF80, 0x0012_3456_009A_BCDE), "psrlw");
    assert_eq!(q(&r, T1), (0xFFFF_FF00_007F_FF80, 0x0012_3456_FF9A_BCDE), "psraw");
    assert_eq!(q(&r, T2), (0xFFFF_FFFF_FFF8_0010, 0xFFFF_FFFF_ABCD_EF00), "psllvw sign-extends");
    assert_eq!(q(&r, T3), (0x07FF_F800, 0x09AB_CDEF), "psrlvw");
    assert_eq!(q(&r, T4), (0x07FF_F800, 0xFFFF_FFFF_F9AB_CDEF), "psravw");
    assert_eq!(q(&r, T5), (0x7FFF_8001, 0xFFFF_FFFF_9ABC_DEF0), "psrlvw by 0 still sign-extends");
}

#[test]
fn colour_packing() {
    let r = run(
        "mmi_pac5",
        &[ppac5(V0, A0), pext5(V1, A1)],
        &State::default()
            .reg128(A0, 0x7F10_20F8_80FF_0800, 0xFFFF_FFFF_0000_0000)
            // The upper halfword of each word is ignored.
            .reg128(A1, 0x0000_089F_ABCD_FC20, 0x0000_FFFF_0000_0000),
    );
    assert_eq!(q(&r, V0), (0x0000_089F_0000_FC20, 0x0000_FFFF_0000_0000), "ppac5");
    assert_eq!(q(&r, V1), (0x0010_20F8_80F8_0800, 0x80F8_F8F8_0000_0000), "pext5");
}

#[test]
fn leading_sign_bit_count() {
    let r = run(
        "mmi_plzcw",
        &[plzcw(V0, A0), plzcw(V1, A1), plzcw(A2, A3)],
        &State::default()
            .reg(A0, 0x0000_0001_FFFF_FFFF)
            .reg(A1, 0x8000_0000_4000_0000)
            .reg(A3, 0x0000_0000_0000_FFFF)
            .reg128(V0, 0, 0xDEAD),
    );
    assert_eq!(q(&r, V0), (0x0000_001E_0000_001F, 0xDEAD), "the upper 64 bits of rd are kept");
    assert_eq!(r[V1], 0);
    assert_eq!(r[A2], 0x0000_001F_0000_000F);
}

#[test]
fn funnel_shift_by_sa_bytes() {
    let r = run(
        "mmi_qfsrv",
        &[mtsab(ZERO, 3), qfsrv(V0, A0, A1), mtsab(ZERO, 0), qfsrv(V1, A0, A1), mtsah(ZERO, 5), qfsrv(A2, A0, A1)],
        &byte_ramps(),
    );
    assert_eq!(q(&r, V0), (0x0A09_0807_0605_0403, 0x1211_100F_0E0D_0C0B), "3 bytes");
    assert_eq!(q(&r, V1), (0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908), "0 bytes gives rt");
    assert_eq!(q(&r, A2), (0x1110_0F0E_0D0C_0B0A, 0x1918_1716_1514_1312), "5 halfwords");
}

#[test]
fn hi_lo_moves() {
    // LO words: 0x10, INT32_MIN, INT32_MAX, 0xFFFF0000.
    // HI words: 0, 0x8000, -1, 1.
    let r = run(
        "mmi_hi_lo_moves",
        &[
            pmthi(S0),
            pmtlo(S1),
            pmfhl_lw(V0),
            pmfhl_uw(V1),
            pmfhl_slw(A0),
            pmfhl_lh(A1),
            pmfhl_sh(A2),
            mfhi1(A3),
            mflo1(T0),
            pmthl_lw(S2),
            pmfhi(T1),
            pmflo(T2),
            mthi1(S2),
            mtlo1(ZERO),
            pmfhi(T3),
            pmflo(T4),
        ],
        &State::default()
            .reg128(S0, 0x0000_8000_0000_0000, 0x0000_0001_FFFF_FFFF)
            .reg128(S1, 0x8000_0000_0000_0010, 0xFFFF_0000_7FFF_FFFF)
            .reg128(S2, 0x0000_0002_0000_0001, 0x0000_0004_0000_0003),
    );
    assert_eq!(q(&r, V0), (0x0000_0000_0000_0010, 0xFFFF_FFFF_7FFF_FFFF), "pmfhl.lw");
    assert_eq!(q(&r, V1), (0x0000_8000_8000_0000, 0x0000_0001_FFFF_0000), "pmfhl.uw");
    assert_eq!(q(&r, A0), (0x10, 0xFFFF_FFFF_8000_0000), "pmfhl.slw saturates HI:LO");
    assert_eq!(q(&r, A1), (0x8000_0000_0000_0010, 0x0001_FFFF_0000_FFFF), "pmfhl.lh");
    assert_eq!(q(&r, A2), (0x7FFF_0000_8000_0010, 0x0001_FFFF_8000_7FFF), "pmfhl.sh saturates words");
    assert_eq!((r[A3], r[T0]), (0x0000_0001_FFFF_FFFF, 0xFFFF_0000_7FFF_FFFF), "mfhi1/mflo1");
    assert_eq!(q(&r, T1), (0x0000_8000_0000_0002, 0x0000_0001_0000_0004), "pmthl.lw sets HI words 0 and 2");
    assert_eq!(q(&r, T2), (0x8000_0000_0000_0001, 0xFFFF_0000_0000_0003), "pmthl.lw sets LO words 0 and 2");
    assert_eq!(q(&r, T3), (0x0000_8000_0000_0002, 0x0000_0002_0000_0001), "mthi1");
    assert_eq!(q(&r, T4), (0x8000_0000_0000_0001, 0), "mtlo1");
}

#[test]
fn word_multiplies_use_both_pipelines() {
    // Words 0 and 2: rs = -3 and 0x10000, rt = 0x7FFFFFFF and 0x10000.
    // Words 1 and 3 are ignored.
    let r = run(
        "mmi_word_multiply",
        &[
            pmultuw(V1, A0, A1),
            pmultw(V0, A0, A1),
            pmfhi(T0),
            pmflo(T1),
            pmaddw(A2, A0, A1),
            pmsubw(A3, A0, A1),
            pmadduw(T2, A0, A1),
            pmfhi(T3),
            pmflo(T4),
            pmultw(ZERO, A0, A1),
            pmflo(T5),
        ],
        &State::default().reg128(A0, 0x1234_5678_FFFF_FFFD, 0x9ABC_DEF0_0001_0000).reg128(
            A1,
            0xCAFE_BABE_7FFF_FFFF,
            0x0BAD_F00D_0001_0000,
        ),
    );
    assert_eq!(q(&r, V1), (0x7FFF_FFFD_8000_0003, 0x0000_0001_0000_0000), "pmultuw");
    assert_eq!(q(&r, V0), (0xFFFF_FFFE_8000_0003, 0x0000_0001_0000_0000), "pmultw: rd gets the products");
    assert_eq!(q(&r, T0), (0xFFFF_FFFF_FFFF_FFFE, 1), "HI: sign-extended upper words");
    assert_eq!(q(&r, T1), (0xFFFF_FFFF_8000_0003, 0), "LO: sign-extended lower words");
    assert_eq!(q(&r, A2), (0xFFFF_FFFD_0000_0006, 0x0000_0002_0000_0000), "pmaddw");
    assert_eq!(q(&r, A3), (0xFFFF_FFFE_8000_0003, 0x0000_0001_0000_0000), "pmsubw");
    assert_eq!(q(&r, T2), (0x7FFF_FFFC_0000_0006, 0x0000_0002_0000_0000), "pmadduw");
    assert_eq!((q(&r, T3), q(&r, T4)), ((0x7FFF_FFFC, 2), (6, 0)));
    assert_eq!(q(&r, T5), (0xFFFF_FFFF_8000_0003, 0), "rd = $zero still writes HI/LO");
    assert_eq!(q(&r, ZERO), (0, 0));
}

#[test]
fn halfword_multiplies() {
    // rs: 1, 2, 3, 4, -1, 0x7FFF, -0x8000, 100. rt: 5, 6, 7, 8, 9, 0x7FFF, -0x8000, -100.
    // Products: 5, 12, 21, 32, -9, 0x3FFF0001, 0x40000000, -10000.
    let r = run(
        "mmi_halfword_multiply",
        &[
            pmulth(V0, A0, A1),
            pmaddh(V1, A0, A1),
            pmsubh(A2, A0, A1),
            pmflo(A3),
            pmfhi(T0),
            phmadh(T1, A0, A1),
            phmsbh(T2, A0, A1),
        ],
        &State::default().reg128(A0, 0x0004_0003_0002_0001, 0x0064_8000_7FFF_FFFF).reg128(
            A1,
            0x0008_0007_0006_0005,
            0xFF9C_8000_7FFF_0009,
        ),
    );
    assert_eq!(q(&r, V0), (0x0000_0015_0000_0005, 0x4000_0000_FFFF_FFF7), "pmulth: rd gets products 0, 2, 4, 6");
    assert_eq!(q(&r, V1), (0x0000_002A_0000_000A, 0x8000_0000_FFFF_FFEE), "pmaddh doubles them");
    assert_eq!(q(&r, A2), q(&r, V0), "pmsubh takes them away again");
    assert_eq!(q(&r, A3), (0x0000_000C_0000_0005, 0x3FFF_0001_FFFF_FFF7), "LO: products 0, 1, 4, 5");
    assert_eq!(q(&r, T0), (0x0000_0020_0000_0015, 0xFFFF_D8F0_4000_0000), "HI: products 2, 3, 6, 7");
    assert_eq!(q(&r, T1), (0x0000_0035_0000_0011, 0x3FFF_D8F0_3FFE_FFF8), "phmadh: pairs added");
    assert_eq!(q(&r, T2), (0x0000_000B_0000_0007, 0xBFFF_D8F0_3FFF_000A), "phmsbh: upper minus lower");
}

#[test]
fn parallel_divides() {
    let r = run(
        "mmi_word_divide",
        &[pdivw(A0, A1), pmflo(V0), pmfhi(V1), pdivuw(A0, A1), pmflo(A2), pmfhi(A3)],
        // Words 0 and 2: rs = 7 and INT32_MIN, rt = -2 and -1.
        &State::default().reg128(A0, 0xAAAA_AAAA_0000_0007, 0xBBBB_BBBB_8000_0000).reg128(
            A1,
            0xCCCC_CCCC_FFFF_FFFE,
            0xDDDD_DDDD_FFFF_FFFF,
        ),
    );
    assert_eq!(q(&r, V0), (as_u64(-3), 0xFFFF_FFFF_8000_0000), "pdivw quotients");
    assert_eq!(q(&r, V1), (1, 0), "pdivw remainders");
    assert_eq!(q(&r, A2), (0, 0), "pdivuw quotients");
    assert_eq!(q(&r, A3), (7, 0xFFFF_FFFF_8000_0000), "pdivuw remainders");
}

#[test]
fn divide_words_by_a_halfword() {
    let p = build("mmi_pdivbw", &[pdivbw(A0, A1), pmflo(V0), pmfhi(V1)]);
    // rs words: 100, -100, INT32_MIN, 7. Only halfword 0 of rt is the divisor.
    let rs = (0xFFFF_FF9C_0000_0064, 0x0000_0007_8000_0000);
    let run = |divisor: u64| {
        let r = p.run(&State::default().reg128(A0, rs.0, rs.1).reg(A1, 0x1234_5678_9ABC_0000 | divisor));
        (q(&r, V0), q(&r, V1))
    };
    assert_eq!(
        run(0xFFF9),
        ((0x0000_000E_FFFF_FFF2, 0xFFFF_FFFF_1249_2492), (0xFFFF_FFFE_0000_0002, 0x0000_0000_FFFF_FFFE)),
        "divided by -7"
    );
    assert_eq!(
        run(0),
        ((0x0000_0001_FFFF_FFFF, 0xFFFF_FFFF_0000_0001), (rs.0, rs.1)),
        "divided by zero: quotient -1 or 1, remainder the dividend"
    );
}

#[test]
fn zero_register_stays_zero() {
    let r = run(
        "mmi_zero_destination",
        &[paddw(ZERO, A0, A0), pcpyld(ZERO, A0, A0), pmfhi(ZERO), psllw(ZERO, A0, 1), mult1(ZERO, A0, A0)],
        &State::default().reg128(A0, u64::MAX, u64::MAX),
    );
    assert_eq!(q(&r, ZERO), (0, 0));
}
