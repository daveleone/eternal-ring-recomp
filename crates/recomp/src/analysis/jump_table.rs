//! Switch statements compiled to jump tables.
//!
//! GCC emits, with the instructions possibly interleaved with others:
//!
//! ```text
//! sltiu  c, i, N          ; bounds check
//! beq    c, zero, default
//! lui    b, %hi(table)
//! sll    s, i, 2
//! addiu  b, b, %lo(table) ; or the %lo in the lw offset
//! addu   s, s, b
//! lw     t, 0(s)
//! jr     t
//! ```
//!
//! Each path leading to the `jr` is run with symbolic register values, going
//! back through branch targets to the branches that jump there (the `sltiu`
//! is often in such a branch's delay slot). If on every path the jump target
//! is an entry of the same constant table, indexed by a value checked
//! against `N` on the way, the table has `N` entries.

use super::Code;
use r5900::{Cond, Flow, Insn, Opcode};
use std::collections::{BTreeMap, BTreeSet};

/// Longest table accepted; anything bigger is more likely a misreading.
const MAX_ENTRIES: u32 = 1024;
/// How far back paths are followed: short first, as far as needed.
const PATH_LENGTHS: [usize; 4] = [8, 16, 32, 64];
/// Paths tried before giving up.
const MAX_PATHS: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Val {
    /// A value we know nothing about; equal ids mean the same value.
    Opaque(u32),
    Const(u32),
    /// `Opaque(index) << 32`, half of a sign extension.
    Shifted32(u32),
    /// `Opaque(index) << 2`
    Scaled(u32),
    /// `base + (Opaque(index) << 2)`
    Element {
        base: u32,
        index: u32,
    },
    /// The word at `table + (Opaque(index) << 2)`.
    Entry {
        table: u32,
        index: u32,
    },
    /// `Opaque(index) < n` (unsigned), from `sltiu`.
    Below {
        index: u32,
        n: u32,
    },
}

/// One instruction on the path to the `jr`.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Runs as a plain instruction (including delay slots).
    Run(u32),
    /// A conditional branch, taken or not on this path.
    Branch { addr: u32, taken: bool },
    /// A call, after its delay slot: any register may change.
    Call,
}

struct Regs {
    vals: [Val; 32],
    next_id: u32,
}

impl Regs {
    fn new() -> Self {
        let mut vals = [Val::Const(0); 32];
        for (r, v) in vals.iter_mut().enumerate().skip(1) {
            *v = Val::Opaque(r as u32);
        }
        Regs { vals, next_id: 32 }
    }

    fn get(&self, r: usize) -> Val {
        self.vals[r]
    }

    fn set(&mut self, r: usize, v: Val) {
        if r != 0 {
            self.vals[r] = v;
        }
    }

    fn clobber(&mut self, r: usize) {
        let id = self.next_id;
        self.next_id += 1;
        self.set(r, Val::Opaque(id));
    }

    fn clobber_all(&mut self) {
        for r in 1..32 {
            self.clobber(r);
        }
    }
}

/// The table address and entry count of the jump table read by the `jr` at
/// `jr`, in the function `start..bound`. `cases` are targets of jump tables
/// already found, where the path cannot be followed back.
pub(super) fn find(code: &Code, start: u32, bound: u32, jr: u32, cases: &BTreeSet<u32>) -> Option<(u32, u32)> {
    let mut branches_to: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for addr in (start..bound).step_by(4) {
        if let Flow::Branch { target, link: false, .. } | Flow::Jump { target, link: false } =
            code.insn(addr).flow(addr)
            && (start..bound).contains(&target)
        {
            branches_to.entry(target).or_default().push(addr);
        }
    }
    let ctx = PathCtx { code, start, cases, branches_to };
    for max_len in PATH_LENGTHS {
        let mut paths = Vec::new();
        if !ctx.paths(jr, Vec::new(), max_len, &mut paths) {
            return None;
        }
        let mut found = paths.iter().map(|p| run(code, p, jr));
        if let Some(Some(first)) = found.next()
            && found.all(|f| f == Some(first))
        {
            return Some(first);
        }
    }
    None
}

/// Runs the steps (in execution order) up to the `jr`.
fn run(code: &Code, path: &[Step], jr: u32) -> Option<(u32, u32)> {
    let mut regs = Regs::new();
    // Indexes checked on the path, with their bound.
    let mut checked: Vec<(u32, u32)> = Vec::new();

    for &step in path {
        let addr = match step {
            Step::Call => {
                regs.clobber_all();
                continue;
            }
            Step::Branch { addr, taken } => {
                let Flow::Branch { cond, .. } = code.insn(addr).flow(addr) else { continue };
                // Falling through `beq c, zero` or taking `bne c, zero` means c != 0.
                if let (Cond::Eq(x, 0) | Cond::Eq(0, x), false) | (Cond::Ne(x, 0) | Cond::Ne(0, x), true) =
                    (cond, taken)
                    && let Val::Below { index, n } = regs.get(x)
                {
                    checked.push((index, n));
                }
                continue;
            }
            Step::Run(addr) => addr,
        };
        let insn = code.insn(addr);
        let (rs, rt, rd) = (insn.rs(), insn.rt(), insn.rd());
        let (a, b) = (regs.get(rs), regs.get(rt));
        use Opcode::*;
        let simm = insn.simm() as u32;
        // (register written, its new value if known)
        let (dst, val) = match insn.opcode() {
            Lui => (rt, Some(Val::Const(u32::from(insn.imm()) << 16))),
            Addiu | Daddiu => (
                rt,
                match a {
                    Val::Const(c) => Some(Val::Const(c.wrapping_add(simm))),
                    Val::Element { base, index } => Some(Val::Element { base: base.wrapping_add(simm), index }),
                    _ => None,
                },
            ),
            Ori => (rt, if let Val::Const(c) = a { Some(Val::Const(c | u32::from(insn.imm()))) } else { None }),
            // Sign extensions of a checked (so small) index leave it unchanged.
            Sll if insn.sa() == 0 => (rd, Some(b).filter(|v| matches!(v, Val::Opaque(_)))),
            Dsll32 if insn.sa() == 0 => {
                (rd, if let Val::Opaque(index) = b { Some(Val::Shifted32(index)) } else { None })
            }
            Dsra32 if insn.sa() == 0 => {
                (rd, if let Val::Shifted32(index) = b { Some(Val::Opaque(index)) } else { None })
            }
            Sll if insn.sa() == 2 => (rd, if let Val::Opaque(index) = b { Some(Val::Scaled(index)) } else { None }),
            Addu | Daddu | Or => (
                rd,
                match (a, b) {
                    (Val::Const(0), v) | (v, Val::Const(0)) => Some(v),
                    _ if insn.opcode() == Or => None,
                    (Val::Const(x), Val::Const(y)) => Some(Val::Const(x.wrapping_add(y))),
                    (Val::Const(base), Val::Scaled(index)) | (Val::Scaled(index), Val::Const(base)) => {
                        Some(Val::Element { base, index })
                    }
                    _ => None,
                },
            ),
            Lw => (
                rt,
                match a {
                    Val::Element { base, index } => Some(Val::Entry { table: base.wrapping_add(simm), index }),
                    _ => None,
                },
            ),
            Sltiu => (rt, if let Val::Opaque(index) = a { Some(Val::Below { index, n: simm }) } else { None }),
            _ => {
                written(insn).into_iter().flatten().for_each(|r| regs.clobber(r));
                continue;
            }
        };
        match val {
            Some(v) => regs.set(dst, v),
            None => regs.clobber(dst),
        }
    }

    let Val::Entry { table, index } = regs.get(code.insn(jr).rs()) else {
        return None;
    };
    let &(_, n) = checked.iter().find(|(i, _)| *i == index)?;
    (1..=MAX_ENTRIES).contains(&n).then_some((table, n))
}

struct PathCtx<'a> {
    code: &'a Code<'a>,
    start: u32,
    cases: &'a BTreeSet<u32>,
    /// Branches inside the function, by target.
    branches_to: BTreeMap<u32, Vec<u32>>,
}

impl PathCtx<'_> {
    /// Adds to `out` every path (in execution order, at most `max_len`
    /// steps) that reaches `at` with the steps in `after` (in reverse order)
    /// following. False when there are too many paths.
    fn paths(&self, at: u32, after: Vec<Step>, max_len: usize, out: &mut Vec<Vec<Step>>) -> bool {
        let ways = if after.len() >= max_len || at == self.start || self.cases.contains(&at) {
            Vec::new()
        } else {
            self.ways_into(at)
        };
        if ways.is_empty() {
            out.push(after.into_iter().rev().collect());
            return out.len() <= MAX_PATHS;
        }
        ways.into_iter().all(|(steps, from)| {
            let mut path = after.clone();
            path.extend(steps);
            self.paths(from, path, max_len, out)
        })
    }

    /// The ways execution reaches `at`: (steps in reverse order, where they
    /// start). None known when `at` is a delay slot something jumps into.
    fn ways_into(&self, at: u32) -> Vec<(Vec<Step>, u32)> {
        let flow = |addr: u32| self.code.insn(addr).flow(addr);
        let mut ways = Vec::new();
        if at >= self.start + 8 && flow(at - 8).has_delay_slot() {
            // Fall through from a branch and its delay slot.
            let (branch, delay_slot) = (at - 8, at - 4);
            match flow(branch) {
                f if f.is_unconditional_exit() => {}
                Flow::Branch { likely: true, link: false, .. } => {
                    ways.push((vec![Step::Branch { addr: branch, taken: false }], branch));
                }
                Flow::Branch { link: false, .. } => {
                    ways.push((vec![Step::Run(delay_slot), Step::Branch { addr: branch, taken: false }], branch));
                }
                // A call returning here.
                _ => ways.push((vec![Step::Call, Step::Run(delay_slot)], branch)),
            }
        } else if at >= self.start + 4 {
            if flow(at - 4).has_delay_slot() {
                return Vec::new();
            }
            ways.push((vec![Step::Run(at - 4)], at - 4));
        }
        for &branch in self.branches_to.get(&at).into_iter().flatten() {
            ways.push((vec![Step::Run(branch + 4), Step::Branch { addr: branch, taken: true }], branch));
        }
        ways
    }
}

/// The general-purpose registers an instruction may write (other than
/// through a call), erring towards too many.
fn written(insn: Insn) -> [Option<usize>; 2] {
    use Opcode::*;
    match insn.opcode() {
        Sb | Sh | Sw | Sd | Sq | Swl | Swr | Sdl | Sdr | Swc1 | Sqc2 | Cache | Pref | Sync | Lwc1 | Lqc2 | Mtc1
        | Ctc1 | Mtc0 | Mthi | Mtlo | Mthi1 | Mtlo1 | Div | Divu | Div1 | Divu1 | Mtsa | Mtsab | Mtsah | AddS
        | SubS | MulS | DivS | SqrtS | AbsS | MovS | NegS | RsqrtS | AddaS | SubaS | MulaS | MaddS | MsubS | MaddaS
        | MsubaS | CvtWS | MaxS | MinS | CfS | CEqS | CLtS | CLeS | CvtSW | Ei | Di => [None, None],
        Addi | Addiu | Slti | Sltiu | Andi | Ori | Xori | Lui | Daddi | Daddiu | Lb | Lh | Lwl | Lw | Lbu | Lhu
        | Lwr | Lwu | Ld | Ldl | Ldr | Lq | Mfc1 | Cfc1 | Mfc0 | Qmfc2 | Cfc2 => [Some(insn.rt()), None],
        // The rest of COP2 is VU0, with registers of its own.
        _ if insn.op() == 0x12 => [None, None],
        // SPECIAL and MMI instructions write rd if anything.
        _ if insn.op() == 0x00 || insn.op() == 0x1C => [Some(insn.rd()), None],
        _ => [Some(insn.rd()), Some(insn.rt())],
    }
}
