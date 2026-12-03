//! Minimal R5900 assembler for test programs. Branches take instruction
//! indices (`from`, `to`) so tests read like the listing.

#![allow(dead_code)]

pub const ZERO: u32 = 0;
pub const V0: u32 = 2;
pub const V1: u32 = 3;
pub const A0: u32 = 4;
pub const A1: u32 = 5;
pub const A2: u32 = 6;
pub const A3: u32 = 7;
pub const T0: u32 = 8;
pub const T1: u32 = 9;
pub const T2: u32 = 10;
pub const T3: u32 = 11;
pub const S0: u32 = 16;
pub const T9: u32 = 25;
pub const RA: u32 = 31;

pub const F0: u32 = 0;
pub const F1: u32 = 1;
pub const F2: u32 = 2;
pub const F3: u32 = 3;
pub const F4: u32 = 4;
pub const F5: u32 = 5;
pub const F6: u32 = 6;
pub const F7: u32 = 7;
pub const F8: u32 = 8;
pub const F9: u32 = 9;
pub const F10: u32 = 10;

pub const BASE: u32 = 0x0010_0000;

pub fn at(index: usize) -> u32 {
    BASE + 4 * index as u32
}

fn i_type(op: u32, rs: u32, rt: u32, imm: u16) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | u32::from(imm)
}

fn r_type(rs: u32, rt: u32, rd: u32, funct: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | funct
}

fn offset(from: usize, to: usize) -> u16 {
    (to as i64 - from as i64 - 1) as i16 as u16
}

fn regimm(rs: u32, kind: u32, from: usize, to: usize) -> u32 {
    i_type(0x01, rs, kind, offset(from, to))
}

/// `name(rd, rs, rt)`
macro_rules! three_registers {
    ($($name:ident = $funct:literal),* $(,)?) => {
        $(pub fn $name(rd: u32, rs: u32, rt: u32) -> u32 {
            r_type(rs, rt, rd, $funct)
        })*
    };
}
three_registers!(
    movz = 0x0A,
    movn = 0x0B,
    mult = 0x18,
    multu = 0x19,
    addu = 0x21,
    subu = 0x23,
    and = 0x24,
    or = 0x25,
    xor = 0x26,
    nor = 0x27,
    slt = 0x2A,
    sltu = 0x2B,
    daddu = 0x2D,
    dsubu = 0x2F,
);

/// `name(rd, rt, sa)`
macro_rules! shifts {
    ($($name:ident = $funct:literal),* $(,)?) => {
        $(pub fn $name(rd: u32, rt: u32, sa: u32) -> u32 {
            r_type(0, rt, rd, $funct) | (sa << 6)
        })*
    };
}
shifts!(
    sll = 0x00,
    srl = 0x02,
    sra = 0x03,
    dsll = 0x38,
    dsrl = 0x3A,
    dsra = 0x3B,
    dsll32 = 0x3C,
    dsrl32 = 0x3E,
    dsra32 = 0x3F
);

/// `name(rd, rt, rs)`
macro_rules! variable_shifts {
    ($($name:ident = $funct:literal),* $(,)?) => {
        $(pub fn $name(rd: u32, rt: u32, rs: u32) -> u32 {
            r_type(rs, rt, rd, $funct)
        })*
    };
}
variable_shifts!(sllv = 0x04, srlv = 0x06, srav = 0x07, dsllv = 0x14, dsrlv = 0x16, dsrav = 0x17);

/// `name(rt, rs, imm)`, sign-extended immediate.
macro_rules! arithmetic_immediates {
    ($($name:ident = $op:literal),* $(,)?) => {
        $(pub fn $name(rt: u32, rs: u32, imm: i16) -> u32 {
            i_type($op, rs, rt, imm as u16)
        })*
    };
}
arithmetic_immediates!(addiu = 0x09, slti = 0x0A, sltiu = 0x0B, daddiu = 0x19);

/// `name(rt, rs, imm)`, zero-extended immediate.
macro_rules! logical_immediates {
    ($($name:ident = $op:literal),* $(,)?) => {
        $(pub fn $name(rt: u32, rs: u32, imm: u16) -> u32 {
            i_type($op, rs, rt, imm)
        })*
    };
}
logical_immediates!(andi = 0x0C, ori = 0x0D, xori = 0x0E);

/// `name(rt, offset, base)`, as in `lw rt, offset(base)`.
macro_rules! memory {
    ($($name:ident = $op:literal),* $(,)?) => {
        $(pub fn $name(rt: u32, offset: i16, base: u32) -> u32 {
            i_type($op, base, rt, offset as u16)
        })*
    };
}
memory!(
    ldl = 0x1A,
    ldr = 0x1B,
    lq = 0x1E,
    sq = 0x1F,
    lb = 0x20,
    lh = 0x21,
    lwl = 0x22,
    lw = 0x23,
    lbu = 0x24,
    lhu = 0x25,
    lwr = 0x26,
    lwu = 0x27,
    sb = 0x28,
    sh = 0x29,
    swl = 0x2A,
    sw = 0x2B,
    sdl = 0x2C,
    sdr = 0x2D,
    swr = 0x2E,
    lwc1 = 0x31,
    ld = 0x37,
    swc1 = 0x39,
    sd = 0x3F,
);

fn cop1(fmt: u32, ft: u32, fs: u32, fd: u32, funct: u32) -> u32 {
    (0x11 << 26) | (fmt << 21) | (ft << 16) | (fs << 11) | (fd << 6) | funct
}

/// `name(fd, fs, ft)`
macro_rules! fpu_three_registers {
    ($($name:ident = $funct:literal),* $(,)?) => {
        $(pub fn $name(fd: u32, fs: u32, ft: u32) -> u32 {
            cop1(0x10, ft, fs, fd, $funct)
        })*
    };
}
fpu_three_registers!(
    add_s = 0x00,
    sub_s = 0x01,
    mul_s = 0x02,
    div_s = 0x03,
    rsqrt_s = 0x16,
    madd_s = 0x1C,
    msub_s = 0x1D,
    max_s = 0x28,
    min_s = 0x29,
);

/// `name(fs, ft)`: accumulator forms and comparisons.
macro_rules! fpu_two_sources {
    ($($name:ident = $funct:literal),* $(,)?) => {
        $(pub fn $name(fs: u32, ft: u32) -> u32 {
            cop1(0x10, ft, fs, 0, $funct)
        })*
    };
}
fpu_two_sources!(
    adda_s = 0x18,
    suba_s = 0x19,
    mula_s = 0x1A,
    madda_s = 0x1E,
    msuba_s = 0x1F,
    c_f_s = 0x30,
    c_eq_s = 0x32,
    c_lt_s = 0x34,
    c_le_s = 0x36,
);

/// `name(fd, fs)`
macro_rules! fpu_one_source {
    ($($name:ident = $funct:literal),* $(,)?) => {
        $(pub fn $name(fd: u32, fs: u32) -> u32 {
            cop1(0x10, 0, fs, fd, $funct)
        })*
    };
}
fpu_one_source!(abs_s = 0x05, mov_s = 0x06, neg_s = 0x07, cvt_w_s = 0x24);

pub fn sqrt_s(fd: u32, ft: u32) -> u32 {
    cop1(0x10, ft, 0, fd, 0x04)
}
pub fn cvt_s_w(fd: u32, fs: u32) -> u32 {
    cop1(0x14, 0, fs, fd, 0x20)
}
pub fn mfc1(rt: u32, fs: u32) -> u32 {
    cop1(0x00, rt, fs, 0, 0)
}
pub fn cfc1(rt: u32, fs: u32) -> u32 {
    cop1(0x02, rt, fs, 0, 0)
}
pub fn mtc1(rt: u32, fs: u32) -> u32 {
    cop1(0x04, rt, fs, 0, 0)
}
pub fn ctc1(rt: u32, fs: u32) -> u32 {
    cop1(0x06, rt, fs, 0, 0)
}

fn cop0(rs: u32, rt: u32, rd: u32, funct: u32) -> u32 {
    (0x10 << 26) | (rs << 21) | (rt << 16) | (rd << 11) | funct
}
pub fn mfc0(rt: u32, rd: u32) -> u32 {
    cop0(0x00, rt, rd, 0)
}
pub fn mtc0(rt: u32, rd: u32) -> u32 {
    cop0(0x04, rt, rd, 0)
}
pub fn ei() -> u32 {
    cop0(0x10, 0, 0, 0x38)
}
pub fn di() -> u32 {
    cop0(0x10, 0, 0, 0x39)
}
pub fn eret() -> u32 {
    cop0(0x10, 0, 0, 0x18)
}

pub fn mfsa(rd: u32) -> u32 {
    r_type(0, 0, rd, 0x28)
}
pub fn mtsa(rs: u32) -> u32 {
    r_type(rs, 0, 0, 0x29)
}
pub fn mtsab(rs: u32, imm: u16) -> u32 {
    i_type(0x01, rs, 0x18, imm)
}
pub fn mtsah(rs: u32, imm: u16) -> u32 {
    i_type(0x01, rs, 0x19, imm)
}
pub fn brk(code: u32) -> u32 {
    (code << 6) | 0x0D
}

pub fn nop() -> u32 {
    0
}
pub fn lui(rt: u32, imm: u16) -> u32 {
    i_type(0x0F, 0, rt, imm)
}
pub fn div(rs: u32, rt: u32) -> u32 {
    r_type(rs, rt, 0, 0x1A)
}
pub fn divu(rs: u32, rt: u32) -> u32 {
    r_type(rs, rt, 0, 0x1B)
}
pub fn mfhi(rd: u32) -> u32 {
    r_type(0, 0, rd, 0x10)
}
pub fn mthi(rs: u32) -> u32 {
    r_type(rs, 0, 0, 0x11)
}
pub fn mflo(rd: u32) -> u32 {
    r_type(0, 0, rd, 0x12)
}
pub fn mtlo(rs: u32) -> u32 {
    r_type(rs, 0, 0, 0x13)
}
pub fn syscall() -> u32 {
    0x0C
}

pub fn beq(rs: u32, rt: u32, from: usize, to: usize) -> u32 {
    i_type(0x04, rs, rt, offset(from, to))
}
pub fn bne(rs: u32, rt: u32, from: usize, to: usize) -> u32 {
    i_type(0x05, rs, rt, offset(from, to))
}
pub fn blez(rs: u32, from: usize, to: usize) -> u32 {
    i_type(0x06, rs, 0, offset(from, to))
}
pub fn bgtz(rs: u32, from: usize, to: usize) -> u32 {
    i_type(0x07, rs, 0, offset(from, to))
}
pub fn beql(rs: u32, rt: u32, from: usize, to: usize) -> u32 {
    i_type(0x14, rs, rt, offset(from, to))
}
pub fn bltz(rs: u32, from: usize, to: usize) -> u32 {
    regimm(rs, 0x00, from, to)
}
pub fn bgez(rs: u32, from: usize, to: usize) -> u32 {
    regimm(rs, 0x01, from, to)
}
pub fn bltzal(rs: u32, from: usize, to: usize) -> u32 {
    regimm(rs, 0x10, from, to)
}
pub fn bc1t(from: usize, to: usize) -> u32 {
    i_type(0x11, 0x08, 0x01, offset(from, to))
}

pub fn j(to: usize) -> u32 {
    (0x02 << 26) | ((at(to) >> 2) & 0x03FF_FFFF)
}
pub fn jal(to: usize) -> u32 {
    (0x03 << 26) | ((at(to) >> 2) & 0x03FF_FFFF)
}
pub fn jr(rs: u32) -> u32 {
    r_type(rs, 0, 0, 0x08)
}
pub fn jalr(rs: u32) -> u32 {
    r_type(rs, 0, RA, 0x09)
}
