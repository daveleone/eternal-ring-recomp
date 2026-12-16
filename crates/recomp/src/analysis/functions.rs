//! Function boundaries.
//!
//! Every known start is followed forward, keeping track of the furthest
//! address a branch or jump table inside the function goes to. The function
//! ends after the first unconditional exit (`jr ra`, `j`, `b`) that nothing
//! goes past, and the code after it (less `nop` padding) starts a new
//! function: one reached only by a tail call or through a pointer.
//!
//! GCC for the EE (EABI) jumps within a function with `b`; it only uses `j`
//! for tail calls, so a `j` target always starts a function, even in the
//! middle of what looked like another one (in this game all 3,709 `b` stay
//! inside their function). A branch to outside the function is a tail call
//! too. Starts are added until none are left to find.
//!
//! A function with a `jr` through a register that is not a resolved jump
//! table is not cut after a return, as the jump may lead past it.

use super::{Analysis, Code, Function, JumpTable, Report, jump_table};
use crate::config::Recomp;
use anyhow::{Result, ensure};
use r5900::Flow;
use std::collections::{BTreeMap, BTreeSet};

const RA: usize = 31;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Source {
    Entry,
    Config,
    Call,
    TailCall,
    AfterReturn,
}

/// One function, followed from its start up to `bound` (the next known start).
#[derive(Default)]
struct Sweep {
    end: u32,
    /// Where the next function starts, when this one ends before `bound`.
    next: Option<u32>,
    /// Jumps and branches to code outside `start..bound`: (from, to).
    tail_calls: Vec<(u32, u32)>,
    /// The conditional ones among them.
    branches_out: Vec<(u32, u32)>,
    /// Jumps and branches leaving the code: (from, to).
    outside_code: Vec<(u32, u32)>,
    jump_tables: Vec<(u32, JumpTable)>,
    unresolved_jumps: Vec<u32>,
}

pub fn analyze(code: &Code, entry: u32, config: &Recomp) -> Result<Analysis> {
    let mut starts: BTreeMap<u32, Source> = BTreeMap::new();
    ensure!(code.contains(entry), "entry point 0x{entry:08X} is outside the code");
    starts.insert(entry, Source::Entry);
    for f in &config.function {
        ensure!(
            code.contains(f.address) && f.address.is_multiple_of(4),
            "config function 0x{:08X} is not an instruction address in the code",
            f.address
        );
        starts.entry(f.address).or_insert(Source::Config);
    }
    for addr in code.addrs() {
        if let Flow::Jump { target, link: true } | Flow::Branch { target, link: true, .. } = code.insn(addr).flow(addr)
            && code.contains(target)
        {
            starts.entry(target).or_insert(Source::Call);
        }
    }
    let fixed_ends: BTreeMap<u32, u32> =
        config.function.iter().filter_map(|f| Some((f.address, f.address + f.size?))).collect();
    let manual_tables: BTreeMap<u32, (u32, u32)> =
        config.jump_table.iter().map(|t| (t.jr_address, (t.table_address, t.entries))).collect();

    // Passes until one finds no new start. A start found after the function
    // being swept is swept in the same pass.
    let sweeps: BTreeMap<u32, Sweep> = loop {
        let before = starts.len();
        let mut sweeps = BTreeMap::new();
        let mut cursor = starts.keys().next().copied();
        while let Some(start) = cursor {
            let next = starts.range(start + 4..).next().map_or(code.end, |(&n, _)| n);
            let s = match fixed_ends.get(&start) {
                Some(&end) => sweep(code, start, end.min(next), false, &manual_tables),
                None => sweep(code, start, next, true, &manual_tables),
            };
            for &(_, target) in &s.tail_calls {
                starts.entry(target).or_insert(Source::TailCall);
            }
            if let Some(next) = s.next {
                starts.entry(next).or_insert(Source::AfterReturn);
            }
            sweeps.insert(start, s);
            cursor = starts.range(start + 4..).next().map(|(&n, _)| n);
        }
        if starts.len() == before {
            break sweeps;
        }
    };

    let names: BTreeMap<u32, &String> =
        config.function.iter().filter_map(|f| Some((f.address, f.name.as_ref()?))).collect();
    let mut analysis = Analysis::default();
    let mut report = Report::default();
    for ((&start, &source), (_, s)) in starts.iter().zip(sweeps) {
        match source {
            Source::Entry => {}
            Source::Config => report.from_config += 1,
            Source::Call => report.from_calls += 1,
            Source::TailCall => report.from_tail_calls += 1,
            Source::AfterReturn => report.after_returns += 1,
        }
        if s.next.is_none() && !ends_with_exit(code, start, s.end) {
            report.functions_falling_through += 1;
        }
        analysis.functions.push(Function { start, end: s.end, name: names.get(&start).map(|n| n.to_string()) });
        analysis.jump_tables.extend(s.jump_tables);
        report.unresolved_jumps.extend(s.unresolved_jumps);
        report.branches_out.extend(s.branches_out);
        report.outside_code.extend(s.outside_code);
    }
    analysis.report = report;
    Ok(analysis)
}

/// Whether the function's last instruction pair leaves it for good.
fn ends_with_exit(code: &Code, start: u32, end: u32) -> bool {
    end >= start + 8 && code.get(end - 8).is_some_and(|insn| insn.flow(end - 8).is_unconditional_exit())
}

/// `can_end_early`: false when the config gives the function's size.
fn sweep(code: &Code, start: u32, bound: u32, can_end_early: bool, manual_tables: &BTreeMap<u32, (u32, u32)>) -> Sweep {
    let mut s = Sweep { end: bound, ..Sweep::default() };
    let inside = start..bound;
    // Highest address inside the function that something jumps to.
    let mut reach = start;

    let mut addr = start;
    while addr < bound {
        let flow = code.insn(addr).flow(addr);
        let mut exits = flow.is_unconditional_exit();
        match flow {
            Flow::Jump { target, link: false } if target != start => {
                if code.contains(target) {
                    s.tail_calls.push((addr, target));
                } else {
                    s.outside_code.push((addr, target));
                }
            }
            Flow::Branch { target, link: false, .. } | Flow::Jump { target, link: false } => {
                if inside.contains(&target) {
                    reach = reach.max(target);
                } else if code.contains(target) {
                    s.tail_calls.push((addr, target));
                    if !exits {
                        s.branches_out.push((addr, target));
                    }
                } else {
                    s.outside_code.push((addr, target));
                }
            }
            Flow::JumpRegister { rs, link: None } if rs != RA => {
                let cases: BTreeSet<u32> = s.jump_tables.iter().flat_map(|(_, t)| t.targets.iter().copied()).collect();
                let found =
                    manual_tables.get(&addr).copied().or_else(|| jump_table::find(code, start, bound, addr, &cases));
                let targets = found.and_then(|(table, n)| read_table(code, table, n, &inside));
                match (found, targets) {
                    (Some((table, _)), Some(targets)) => {
                        reach = reach.max(*targets.iter().max().expect("tables are not empty"));
                        s.jump_tables.push((addr, JumpTable { table, targets }));
                    }
                    _ => {
                        s.unresolved_jumps.push(addr);
                        exits = false;
                    }
                }
            }
            _ => {}
        }
        if !flow.has_delay_slot() {
            addr += 4;
            continue;
        }
        // Execution goes on after the delay slot if anything jumps to it.
        if can_end_early && exits && reach <= addr && s.unresolved_jumps.is_empty() {
            // A one-word return stub can abut another function's branch.
            // That branch cannot be a legal delay instruction.
            s.end = if addr == start
                && bound == addr + 4
                && matches!(flow, Flow::JumpRegister { rs: RA, link: None })
                && code.get(bound).is_some_and(|i| matches!(i.flow(bound), Flow::Branch { .. }))
            {
                bound
            } else {
                addr + 8
            };
            let mut next = s.end;
            while next < bound && code.insn(next).0 == 0 {
                next += 4;
            }
            s.next = (next < bound).then_some(next);
            return s;
        }
        addr += 8;
    }
    s
}

/// The table's entries, if they all lead inside the function.
fn read_table(code: &Code, table: u32, n: u32, inside: &std::ops::Range<u32>) -> Option<Vec<u32>> {
    (0..n).map(|i| code.word(table.wrapping_add(4 * i)).filter(|t| inside.contains(t) && t.is_multiple_of(4))).collect()
}
