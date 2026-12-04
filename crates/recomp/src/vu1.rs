//! VU1 microprograms into Rust.
//!
//! Each program becomes a function that runs it block by block, and each
//! block a function of its own, which keeps them small enough for the
//! compiler to build quickly. A pair is a call of the runtime's `Vu1::exec`
//! on a pair decoded at compile time, so the compiler keeps only what that
//! pair does, and the results are the interpreter's by construction. Here
//! only the control flow is worked out: where blocks start, and where they
//! go next.

use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// VU1 code memory, in 64-bit instructions.
const CODE_SIZE: usize = 2048;
const I_BIT: u32 = 1 << 31;
const E_BIT: u32 = 1 << 30;

/// A program: where it is loaded, in instructions, and its instruction pairs.
pub struct Program {
    pub addr: usize,
    pub code: Vec<u64>,
}

/// The programs at `(address, length)`, in instructions, as the VIF1 MPG
/// packets in `vudata` upload them. The overlay sections give where the
/// programs go and how long they are, but their bytes in the file are not
/// the code.
pub fn find(programs: &[(usize, usize)], vudata: &[u8]) -> Result<Vec<Program>> {
    let words: Vec<u32> = vudata.as_chunks::<4>().0.iter().map(|&w| u32::from_le_bytes(w)).collect();
    let mut image: Vec<Option<u64>> = vec![None; CODE_SIZE];
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        i += 1;
        if (w >> 24) & 0x7F != 0x4A {
            continue;
        }
        let num = match (w >> 16) & 0xFF {
            0 => 256,
            n => n as usize,
        };
        let Some(data) = words.get(i..i + 2 * num) else { break };
        for (k, &[lower, upper]) in data.as_chunks::<2>().0.iter().enumerate() {
            image[((w as usize & 0xFFFF) + k) % CODE_SIZE] = Some(u64::from(lower) | u64::from(upper) << 32);
        }
        i += 2 * num;
    }
    programs
        .iter()
        .map(|&(addr, len)| {
            let code = (addr..addr + len).map(|pc| image[pc % CODE_SIZE]).collect::<Option<Vec<u64>>>();
            let code = code.with_context(|| format!("no MPG uploads all of the VU1 program at 0x{addr:03X}"))?;
            Ok(Program { addr, code })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Next,
    /// B, BAL and the conditional branches, with their target.
    Branch(usize),
    /// JR and JALR.
    Jump,
}

fn flow(instr: u64, pc: usize) -> Flow {
    let (lower, upper) = (instr as u32, (instr >> 32) as u32);
    if upper & I_BIT != 0 {
        return Flow::Next;
    }
    let imm11 = ((lower << 21) as i32 >> 21) as isize;
    match lower >> 25 {
        0x20 | 0x21 | 0x28 | 0x29 | 0x2C..=0x2F => {
            Flow::Branch((pc as isize + 1 + imm11).rem_euclid(CODE_SIZE as isize) as usize)
        }
        0x24 | 0x25 => Flow::Jump,
        _ => Flow::Next,
    }
}

fn ends(instr: u64) -> bool {
    (instr >> 32) as u32 & E_BIT != 0
}

#[derive(Debug, PartialEq, Eq)]
enum Exit {
    /// Goes on at that instruction.
    Next(usize),
    /// The last pair is a branch's delay slot: goes on where it branches, or else there.
    Branch(usize),
    /// The program ends; MSCNT continues where the pair before last
    /// branches, or else there.
    End(usize),
    /// The interpreter takes over there.
    Interpret(usize),
}

#[derive(Debug, PartialEq, Eq)]
struct Block {
    start: usize,
    /// Pairs, in the order they run; the one whose branch counts is
    /// second to last, if any.
    pairs: Vec<usize>,
    exit: Exit,
}

/// Where blocks start: the program's start, branch targets inside it, and
/// the instruction after each delay slot or each program end.
fn starts(p: &Program) -> BTreeSet<usize> {
    let range = p.addr..p.addr + p.code.len();
    let mut starts = BTreeSet::from([p.addr]);
    for (k, &instr) in p.code.iter().enumerate() {
        let pc = p.addr + k;
        match flow(instr, pc) {
            Flow::Branch(target) => {
                starts.insert(target);
                starts.insert(pc + 2);
            }
            Flow::Jump => {
                starts.insert(pc + 2);
            }
            Flow::Next if ends(instr) => {
                starts.insert(pc + 2);
            }
            Flow::Next => {}
        }
    }
    starts.retain(|s| range.contains(s));
    starts
}

/// The block from `start` to the next start, branch or end. A branch whose
/// delay slot branches or ends the program is left to the interpreter.
fn block(p: &Program, start: usize, starts: &BTreeSet<usize>) -> Block {
    let end = p.addr + p.code.len();
    let at = |pc: usize| p.code[pc - p.addr];
    let mut pairs = Vec::new();
    let mut pc = start;
    let exit = loop {
        if pc >= end {
            break Exit::Next(pc % CODE_SIZE);
        }
        let instr = at(pc);
        let next = pc + 1;
        if flow(instr, pc) != Flow::Next {
            if next >= end || flow(at(next), next) != Flow::Next || ends(at(next)) {
                break Exit::Interpret(pc);
            }
            pairs.extend([pc, next]);
            let after = (pc + 2) % CODE_SIZE;
            break if ends(instr) { Exit::End(after) } else { Exit::Branch(after) };
        }
        if ends(instr) {
            if next >= end {
                break Exit::Interpret(pc);
            }
            pairs.extend([pc, next]);
            break Exit::End((pc + 2) % CODE_SIZE);
        }
        pairs.push(pc);
        pc = next;
        if starts.contains(&pc) {
            break Exit::Next(pc % CODE_SIZE);
        }
    };
    Block { start, pairs, exit }
}

/// Rust for the programs: `PROGRAMS`, a `runtime::vu::Program` for each.
pub fn emit(programs: &[Program]) -> String {
    let mut out = String::from(
        "// Generated by recomp. Do not edit, do not commit.\n\n\
         use runtime::gif::Gif;\nuse runtime::gs::Gs;\nuse runtime::vu::{Exit, Pair, Program, Vu1};\n",
    );
    let mut table = String::new();
    for p in programs {
        let starts = starts(p);
        let blocks: Vec<Block> = starts.iter().map(|&s| block(p, s, &starts)).collect();
        let entries: Vec<String> =
            blocks.iter().filter(|b| !b.pairs.is_empty()).map(|b| format!("0x{:03X}", b.start)).collect();
        // Statics are named in upper case, functions in lower case.
        let (name, id) = (format!("{:03X}", p.addr), format!("{:03x}", p.addr));
        let _ = writeln!(
            table,
            "    Program {{ addr: 0x{name}, code: &CODE_{name}, starts: &[{}], run: run_{id} }},",
            entries.join(", ")
        );

        let _ = write!(out, "\nstatic CODE_{name}: [u64; {}] = [", p.code.len());
        for (k, instr) in p.code.iter().enumerate() {
            out.push_str(if k % 4 == 0 { "\n    " } else { " " });
            let _ = write!(out, "0x{instr:016X},");
        }
        let _ = write!(
            out,
            "\n];\n\nfn run_{id}(vu: &mut Vu1, mut pc: usize, left: &mut u32, gif: &mut Gif, gs: &mut Gs) -> Exit {{\n    \
             loop {{\n        let next = match pc {{\n"
        );
        let blocks: Vec<&Block> = blocks.iter().filter(|b| !b.pairs.is_empty()).collect();
        for b in &blocks {
            let _ = writeln!(out, "            0x{0:03X} => b{id}_{0:03x}(vu, left, gif, gs),", b.start);
        }
        out.push_str(
            "            _ => return Exit::Interpret(pc),\n        };\n        match next {\n            \
             Ok(next) => pc = next,\n            Err(exit) => return exit,\n        }\n    }\n}\n",
        );
        for b in blocks {
            emit_block(&mut out, &id, p, b);
        }
    }
    let _ = write!(out, "\npub static PROGRAMS: &[Program] = &[\n{table}];\n");
    out
}

/// The block as a function: where to go on, or how the program is left.
fn emit_block(out: &mut String, id: &str, p: &Program, b: &Block) {
    let n = b.pairs.len();
    let _ = write!(
        out,
        "\n#[inline(never)]\nfn b{id}_{0:03x}(vu: &mut Vu1, left: &mut u32, gif: &mut Gif, gs: &mut Gs) -> Result<usize, Exit> {{\n    \
         if *left < {n} {{\n        return Err(Exit::Interpret(0x{0:03X}));\n    }}\n    *left -= {n};\n",
        b.start
    );
    let branches =
        matches!(b.exit, Exit::Branch(_) | Exit::End(_)) && flow(p.code[b.pairs[n - 2] - p.addr], 0) != Flow::Next;
    for (k, &pc) in b.pairs.iter().enumerate() {
        let call = format!("vu.exec(const {{ Pair::decode(0x{:016X}, 0x{pc:03X}) }}, gif, gs)", p.code[pc - p.addr]);
        if branches && k == n - 2 {
            let _ = writeln!(out, "    let jump = {call};");
        } else {
            let _ = writeln!(out, "    {call};");
        }
    }
    let or = |after: usize| if branches { format!("jump.unwrap_or(0x{after:03X})") } else { format!("0x{after:03X}") };
    let _ = match b.exit {
        Exit::Next(pc) => writeln!(out, "    Ok(0x{pc:03X})"),
        Exit::Branch(after) => writeln!(out, "    Ok({})", or(after)),
        Exit::End(after) => writeln!(out, "    Err(Exit::End({}))", or(after)),
        Exit::Interpret(pc) => writeln!(out, "    Err(Exit::Interpret(0x{pc:03X}))"),
    };
    out.push_str("}\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOP: u64 = 0x2FF << 32 | 0x8000_033C;

    fn branch(op: u32, offset: i32) -> u64 {
        0x2FF << 32 | u64::from(op << 25 | (offset as u32 & 0x7FF))
    }

    fn end(instr: u64) -> u64 {
        instr | u64::from(E_BIT) << 32
    }

    fn blocks(p: &Program) -> Vec<Block> {
        let starts = starts(p);
        starts.iter().map(|&s| block(p, s, &starts)).collect()
    }

    #[test]
    fn programs_come_from_their_mpg_packets() {
        // A DMA tag, then MPG 2 at 0x10, then MPG 1 at 0x12.
        let words = [0x1000_0002, 0, 0, 0x4A02_0010, 1, 2, 3, 4, 0x4A01_0012, 5, 6, 0];
        let bytes: Vec<u8> = words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect();
        let p = find(&[(0x10, 3)], &bytes).unwrap();
        assert_eq!(p[0].code, [2 << 32 | 1, 4 << 32 | 3, 6 << 32 | 5]);
        assert!(find(&[(0x10, 4)], &bytes).is_err(), "0x13 is not uploaded");
    }

    #[test]
    fn a_loop_and_an_end() {
        // 0x100: NOP; IBNE back to 0x100, NOP in its delay slot; NOP with E; NOP.
        let p = Program { addr: 0x100, code: vec![NOP, branch(0x29, -2), NOP, end(NOP), NOP] };
        assert_eq!(
            blocks(&p),
            [
                Block { start: 0x100, pairs: vec![0x100, 0x101, 0x102], exit: Exit::Branch(0x103) },
                Block { start: 0x103, pairs: vec![0x103, 0x104], exit: Exit::End(0x105) },
            ]
        );
        let rust = emit(&[p]);
        assert!(rust.contains("let jump = vu.exec(const { Pair::decode(0x000002FF520007FE, 0x101) }, gif, gs);"));
        assert!(rust.contains("jump.unwrap_or(0x103)"));
        assert!(rust.contains("Err(Exit::End(0x105))"));
        assert!(rust.contains("0x103 => b100_103(vu, left, gif, gs),"));
        assert!(rust.contains("starts: &[0x100, 0x103]"));
    }

    #[test]
    fn a_branch_that_ends_the_program_continues_where_it_goes() {
        let p = Program { addr: 0, code: vec![end(branch(0x20, 5)), NOP] };
        assert_eq!(blocks(&p)[0].exit, Exit::End(2));
        assert!(emit(&[p]).contains("Err(Exit::End(jump.unwrap_or(0x002)))"));
    }

    #[test]
    fn odd_delay_slots_are_left_to_the_interpreter() {
        // A branch in a delay slot, then an end in one.
        let p = Program { addr: 0, code: vec![NOP, branch(0x20, 4), branch(0x20, 4), NOP, branch(0x20, 4), end(NOP)] };
        assert_eq!(
            blocks(&p),
            [
                Block { start: 0, pairs: vec![0], exit: Exit::Interpret(1) },
                Block { start: 3, pairs: vec![3], exit: Exit::Next(4) },
                Block { start: 4, pairs: vec![], exit: Exit::Interpret(4) },
            ]
        );
        assert!(emit(&[p]).contains("starts: &[0x000, 0x003]"), "compiled code is not entered at 4");
    }

    #[test]
    fn jumps_through_a_register_go_back_to_the_dispatch() {
        // BAL to 3; NOP; NOP with E; JR; NOP; NOP.
        let p = Program { addr: 0, code: vec![branch(0x21, 2), NOP, end(NOP), 0x2FF << 32 | 0x24 << 25, NOP, NOP] };
        let b = blocks(&p);
        assert_eq!(b.iter().map(|b| b.start).collect::<Vec<_>>(), [0, 2, 3, 4, 5]);
        assert_eq!(b[0], Block { start: 0, pairs: vec![0, 1], exit: Exit::Branch(2) });
        assert_eq!(b[2], Block { start: 3, pairs: vec![3, 4], exit: Exit::Branch(5) });
    }
}
