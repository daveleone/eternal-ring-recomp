//! Minimal R5900 assembler for test programs. Branches take instruction
//! indices (`from`, `to`) so tests read like the listing.

#![allow(dead_code)]

pub const ZERO: u32 = 0;
pub const V0: u32 = 2;
pub const V1: u32 = 3;
pub const A0: u32 = 4;
pub const T0: u32 = 8;
pub const T1: u32 = 9;
pub const S0: u32 = 16;
pub const T9: u32 = 25;
pub const RA: u32 = 31;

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

pub fn nop() -> u32 {
    0
}
pub fn addiu(rt: u32, rs: u32, imm: i16) -> u32 {
    i_type(0x09, rs, rt, imm as u16)
}
pub fn ori(rt: u32, rs: u32, imm: u16) -> u32 {
    i_type(0x0D, rs, rt, imm)
}
pub fn lui(rt: u32, imm: u16) -> u32 {
    i_type(0x0F, 0, rt, imm)
}
pub fn addu(rd: u32, rs: u32, rt: u32) -> u32 {
    r_type(rs, rt, rd, 0x21)
}
pub fn or(rd: u32, rs: u32, rt: u32) -> u32 {
    r_type(rs, rt, rd, 0x25)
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
