//! Writes random VU1 programs, compiled by recomp, to `$OUT_DIR/programs.rs`,
//! with the instructions each can be started at.
//!
//! Random instructions fill straight runs; the control flow around them is
//! built so that every program ends: forward branches, loops counted down in
//! vi15, BAL/JR calls through vi13, ends followed by MSCNT continuing, and
//! the odd delay slots the compiled code leaves to the interpreter. Random
//! instructions only name vi0 to vi12, so they leave vi13 and vi15 alone.

use recomp::vu1::{Program, emit};
use std::fmt::Write as _;

const E_BIT: u64 = 1 << 62;
const I_BIT: u64 = 1 << 63;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// Lower opcodes 0x40 sets apart, with a second opcode: all of them but
/// XGKICK, whose packets this check leaves to the game.
const SPECIAL: [u32; 41] = [
    0x30, 0x31, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x64,
    0x68, 0x69, 0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x78, 0x79, 0x7A, 0x7C, 0x7D, 0x7E, 0x7B, 0x30, 0x31, 0x38,
    0x3A, 0x3C, 0x3D,
];
/// The other lower opcodes that do not branch.
const PLAIN: [u32; 17] =
    [0x00, 0x01, 0x04, 0x05, 0x08, 0x09, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x1A, 0x1B];

fn lower(rng: &mut Rng) -> u32 {
    let (t, s) = (rng.below(13), rng.below(13));
    let dest = rng.below(16);
    match rng.below(4) {
        0 => {
            // IADD, ISUB, IADDI, IAND, IOR.
            let code = [0x30, 0x31, 0x32, 0x34, 0x35][rng.below(5) as usize];
            0x40 << 25 | t << 16 | s << 11 | rng.below(13) << 6 | code
        }
        1 => {
            let code = SPECIAL[rng.below(SPECIAL.len() as u32) as usize];
            0x40 << 25 | dest << 21 | t << 16 | s << 11 | (code >> 2) << 6 | 0x3C | (code & 3)
        }
        _ => PLAIN[rng.below(PLAIN.len() as u32) as usize] << 25 | dest << 21 | t << 16 | s << 11 | rng.below(1 << 11),
    }
}

/// A random pair that does not branch or end. One in eight loads I instead.
fn pair(rng: &mut Rng) -> u64 {
    let upper = u64::from(rng.next() & 0x01FF_FFFF);
    if rng.below(8) == 0 { (upper << 32) | I_BIT | u64::from(rng.next()) } else { upper << 32 | u64::from(lower(rng)) }
}

/// A branch from `from` to `to`, with an upper NOP.
fn branch(op: u32, it: u32, is: u32, from: usize, to: usize) -> u64 {
    let offset = (to as i32 - from as i32 - 1) as u32 & 0x7FF;
    0x2FF << 32 | u64::from(op << 25 | it << 16 | is << 11 | offset)
}

struct Builder<'a> {
    rng: &'a mut Rng,
    addr: usize,
    code: Vec<u64>,
    /// Where a run can start with nothing pending.
    entries: Vec<usize>,
}

impl Builder<'_> {
    fn pc(&self) -> usize {
        self.addr + self.code.len()
    }

    fn random(&mut self, n: u32) {
        for _ in 0..n {
            let p = pair(self.rng);
            self.code.push(p);
        }
    }

    fn segment(&mut self) {
        self.entries.push(self.pc());
        match self.rng.below(10) {
            0..=3 => {
                let n = 1 + self.rng.below(8);
                self.random(n);
            }
            4 => {
                let skip = 1 + self.rng.below(5) as usize;
                let op = [0x28, 0x29, 0x2C, 0x2D, 0x2E, 0x2F][self.rng.below(6) as usize];
                let (it, is) = (self.rng.below(13), self.rng.below(13));
                let b = branch(op, it, is, self.pc(), self.pc() + 2 + skip);
                self.code.push(b);
                self.random(1 + skip as u32);
            }
            5 => {
                // IADDIU vi15, vi0, n; the body; ISUBIU vi15, vi15, 1; IBNE vi15, vi0 back.
                let upper = pair(self.rng) & !(I_BIT | 0xFFFF_FFFF);
                self.code.push(upper | 0x08 << 25 | 15 << 16 | u64::from(1 + self.rng.below(4)));
                let body = self.pc();
                let n = 1 + self.rng.below(6);
                self.random(n);
                self.code.push(0x2FF << 32 | 0x09 << 25 | 15 << 16 | 15 << 11 | 1);
                let b = branch(0x29, 15, 0, self.pc(), body);
                self.code.push(b);
                self.random(1);
            }
            6 => {
                // BAL vi13 to the routine; its delay slot; B past the routine, where
                // it returns; the routine; JR vi13 and its delay slot.
                let n = 1 + self.rng.below(5) as usize;
                let at = self.pc();
                self.code.push(branch(0x21, 13, 0, at, at + 4));
                self.random(1);
                self.code.push(branch(0x20, 0, 0, at + 2, at + 4 + n + 2));
                self.random(1 + n as u32);
                self.code.push(0x2FF << 32 | 0x24 << 25 | 13 << 11);
                self.random(1);
            }
            7 => {
                // An end, then MSCNT goes on after the pair that follows it.
                let p = pair(self.rng) | E_BIT;
                self.code.push(p);
                self.random(1);
            }
            8 => {
                // A branch in a delay slot: p, p + 1, p + 3, then p + 5.
                let at = self.pc();
                self.code.push(branch(0x20, 0, 0, at, at + 3));
                self.code.push(branch(0x20, 0, 0, at + 1, at + 5));
                self.random(3);
            }
            _ => {
                // An end in a delay slot: p, p + 1, p + 3, and MSCNT goes on at p + 4.
                let at = self.pc();
                self.code.push(branch(0x20, 0, 0, at, at + 3));
                let p = pair(self.rng) | E_BIT;
                self.code.push(p);
                self.random(3);
            }
        }
    }
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut programs = Vec::new();
    let mut entries = Vec::new();
    for addr in [0x000, 0x180, 0x300, 0x480] {
        let mut b = Builder { rng: &mut rng, addr, code: Vec::new(), entries: Vec::new() };
        while b.code.len() < 300 {
            b.segment();
        }
        // The end, and B back to the start for MSCNT.
        let p = pair(b.rng) | E_BIT;
        b.code.push(p);
        b.random(1);
        let to_start = branch(0x20, 0, 0, b.pc(), addr);
        b.code.push(to_start);
        b.random(1);
        entries.push(b.entries);
        programs.push(Program { addr, code: b.code });
    }
    // B to itself, for ever.
    programs.push(Program { addr: 0x700, code: vec![branch(0x20, 0, 0, 0x700, 0x700), 0x2FF << 32 | 0x8000_033C] });
    entries.push(vec![0x700]);

    let mut out = emit(&programs);
    let _ = writeln!(out, "\n/// Where each program can be started.\npub static ENTRIES: &[&[usize]] = &[");
    for e in &entries {
        let list: Vec<String> = e.iter().map(|pc| format!("0x{pc:03X}")).collect();
        let _ = writeln!(out, "    &[{}],", list.join(", "));
    }
    out.push_str("];\n");
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("programs.rs");
    std::fs::write(path, out).unwrap();
}
