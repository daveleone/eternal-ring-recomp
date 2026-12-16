//! Translation of one function and its control flow.
//!
//! Branch conditions are evaluated before the delay slot, which may overwrite
//! the registers being compared. Jumps within the function become `goto`,
//! jumps to other functions become tail calls, jump tables become a `switch`
//! of `goto`s, and anything not known at translation time goes through
//! `rt_call_indirect`.

use super::{Program, Stats, insn};
use crate::analysis::{Function, JumpTable};
use r5900::{Cond, Flow, Insn, disassemble};
use std::collections::BTreeSet;
use std::ops::Range;

const RA: usize = 31;

/// `hook_before`: the index of a hook to call on entry.
pub(super) fn emit(out: &mut String, program: &Program, f: &Function, hook_before: Option<usize>, stats: &mut Stats) {
    let range = f.start..f.end;
    let labels = labels(program, &range);
    FunctionWriter { program, f, range, labels, out, stats }.function(hook_before);
}

fn labels(program: &Program, range: &Range<u32>) -> BTreeSet<u32> {
    let mut labels: BTreeSet<u32> = range
        .clone()
        .step_by(4)
        .flat_map(|addr| match program.code.insn(addr).flow(addr) {
            Flow::Branch { target, link: false, .. } | Flow::Jump { target, link: false } => vec![target],
            Flow::JumpRegister { .. } => program.jump_tables.get(&addr).map(|t| t.targets.clone()).unwrap_or_default(),
            _ => vec![],
        })
        .filter(|target| range.contains(target))
        .collect();

    // A jump into a delay slot gets its own copy of that instruction after the
    // branch; the normal path then needs a label to skip over the copy.
    let after_labelled_delay_slots: Vec<u32> = labels
        .iter()
        .filter(|&&label| {
            let flow = (label > range.start).then(|| program.code.insn(label - 4).flow(label - 4));
            flow.is_some_and(|flow| flow.has_delay_slot() && !flow.is_unconditional_exit())
        })
        .map(|&label| label + 4)
        .collect();
    labels.extend(after_labelled_delay_slots);
    labels
}

struct FunctionWriter<'a> {
    program: &'a Program<'a>,
    f: &'a Function,
    range: Range<u32>,
    labels: BTreeSet<u32>,
    out: &'a mut String,
    stats: &'a mut Stats,
}

impl FunctionWriter<'_> {
    fn function(&mut self, hook_before: Option<usize>) {
        if let Some(name) = &self.f.name {
            self.line(0, format!("// {name}"));
        }
        self.line(0, format!("void f_{:08X}(Ctx *restrict ctx) {{", self.f.start));
        self.line(1, "(void)ctx;"); // Empty returns and constant-only functions may not use it.
        // Before the first label, so a loop back to the start does not run it again.
        if let Some(i) = hook_before {
            self.line(1, format!("rt_hook(ctx, {i}u);"));
        }

        let mut addr = self.range.start;
        let mut falls_through = true;
        while self.range.contains(&addr) {
            self.label_if_needed(addr);
            let insn = self.program.code.insn(addr);
            let flow = insn.flow(addr);
            self.comment(1, addr, insn);

            if flow.has_delay_slot() {
                self.control_flow(addr, flow);
                let delay_slot = addr + 4;
                if self.labels.contains(&delay_slot) {
                    if !flow.is_unconditional_exit() {
                        self.line(1, format!("goto {};", label(delay_slot + 4)));
                    }
                    self.line(0, format!("{}:", label(delay_slot)));
                    self.write_delay_slot(addr, 1);
                }
                falls_through = !flow.is_unconditional_exit() || self.labels.contains(&delay_slot);
                addr += 8;
            } else {
                self.simple(addr, insn, flow);
                falls_through = true;
                addr += 4;
            }
        }

        // `addr` can be past the end when the last branch's delay slot starts the next function.
        if self.labels.contains(&addr) {
            self.line(0, format!("{}:", label(addr)));
            falls_through = true;
        }
        if falls_through {
            self.line(1, format!("// falls through into 0x{addr:08X}"));
            let transfer = self.transfer(addr - 4, addr);
            self.line(1, transfer);
        }
        self.line(0, "}");
    }

    fn simple(&mut self, addr: u32, insn: Insn, flow: Flow) {
        match flow {
            Flow::Next => {
                let (stmt, translated) = plain(addr, insn);
                self.count(translated);
                self.line(1, stmt);
            }
            Flow::Syscall => {
                self.count(true);
                self.line(1, format!("ctx->pc = 0x{addr:08X}u;"));
                self.line(1, "rt_syscall(ctx);");
            }
            Flow::Break => {
                self.count(true);
                self.line(1, format!("rt_break(ctx, 0x{addr:08X}u, {});", insn.code()));
            }
            Flow::Branch { .. } | Flow::Jump { .. } | Flow::JumpRegister { .. } => {
                unreachable!("instructions with a delay slot are handled by control_flow")
            }
        }
    }

    fn control_flow(&mut self, addr: u32, flow: Flow) {
        match flow {
            Flow::Branch { cond, target, likely, link } => self.branch(addr, cond, target, likely, link),
            Flow::Jump { target, link } => {
                self.count(true);
                if link {
                    self.set_return_address(1, RA, addr);
                }
                self.delay_slot(addr, 1);
                let action = if link { self.call(addr, target) } else { self.transfer(addr, target) };
                self.line(1, action);
            }
            Flow::JumpRegister { rs, link } => self.jump_register(addr, rs, link),
            Flow::Next | Flow::Syscall | Flow::Break => unreachable!("no delay slot"),
        }
    }

    fn branch(&mut self, addr: u32, cond: Cond, target: u32, likely: bool, link: bool) {
        let Some(condition) = condition(cond) else {
            self.count(false);
            self.line(1, unimplemented(addr, self.program.code.insn(addr)));
            return;
        };
        self.count(true);
        let action = if link { self.call(addr, target) } else { self.transfer(addr, target) };

        if cond.is_always() {
            // Always taken, so "likely" makes no difference.
            if link {
                self.set_return_address(1, RA, addr);
            }
            self.delay_slot(addr, 1);
            self.line(1, action);
            return;
        }

        self.line(1, "{");
        self.line(2, format!("const int taken = {condition};"));
        if link {
            // The link register is written whether or not the branch is taken.
            self.set_return_address(2, RA, addr);
        }
        if likely {
            self.line(2, "if (taken) {");
            self.delay_slot(addr, 3);
            self.line(3, action);
            self.line(2, "}");
        } else {
            self.delay_slot(addr, 2);
            self.line(2, format!("if (taken) {{ {action} }}"));
        }
        self.line(1, "}");
    }

    fn jump_register(&mut self, addr: u32, rs: usize, link: Option<usize>) {
        self.count(true);
        if rs == RA && link.is_none() {
            if !(addr == self.f.start
                && self.f.end == addr + 4
                && self.program.code.get(addr + 4).is_some_and(|i| matches!(i.flow(addr + 4), Flow::Branch { .. })))
            {
                self.delay_slot(addr, 1);
            }
            self.line(1, "return;");
            return;
        }
        self.line(1, "{");
        // Read the target before the delay slot, which may overwrite `rs`.
        self.line(2, format!("const uint32_t target = {};", insn::word(rs)));
        if let Some(rd) = link {
            self.set_return_address(2, rd, addr);
        }
        self.delay_slot(addr, 2);
        if let Some(table) = self.program.jump_tables.get(&addr) {
            self.jump_table(table);
        }
        self.line(2, format!("ctx->pc = 0x{addr:08X}u;"));
        self.line(2, "rt_call_indirect(ctx, target);");
        if link.is_none() {
            self.line(2, "return;");
        }
        self.line(1, "}");
    }

    /// Targets outside the function (never, after analysis) fall through to `rt_call_indirect`.
    fn jump_table(&mut self, table: &JumpTable) {
        let targets: BTreeSet<u32> = table.targets.iter().copied().filter(|t| self.range.contains(t)).collect();
        self.line(
            2,
            format!("switch (target) {{ // jump table at 0x{:08X}, {} entries", table.table, table.targets.len()),
        );
        for target in targets {
            self.line(2, format!("case 0x{target:08X}u: goto {};", label(target)));
        }
        self.line(2, "default: break;");
        self.line(2, "}");
    }

    fn transfer(&self, from: u32, target: u32) -> String {
        if self.range.contains(&target) {
            format!("goto {};", label(target))
        } else if self.program.translated.contains(&target) {
            format!("f_{target:08X}(ctx); return;")
        } else {
            format!("ctx->pc = 0x{from:08X}u; rt_call_indirect(ctx, 0x{target:08X}u); return;")
        }
    }

    fn call(&self, from: u32, target: u32) -> String {
        if self.program.translated.contains(&target) {
            format!("f_{target:08X}(ctx);")
        } else {
            format!("ctx->pc = 0x{from:08X}u; rt_call_indirect(ctx, 0x{target:08X}u);")
        }
    }

    fn set_return_address(&mut self, indent: usize, reg: usize, branch: u32) {
        if reg != 0 {
            self.line(indent, format!("SET_GPR32(ctx, {reg}, 0x{:08X}u);", branch + 8));
        }
    }

    fn delay_slot(&mut self, branch: u32, indent: usize) {
        let translated = self.write_delay_slot(branch, indent);
        self.count(translated);
    }

    /// Returns whether the instruction was translated.
    fn write_delay_slot(&mut self, branch: u32, indent: usize) -> bool {
        let addr = branch + 4;
        let Some(insn) = self.program.code.get(addr) else {
            self.line(indent, format!("// {addr:08X}: outside the code"));
            self.line(indent, unimplemented(addr, Insn(0)));
            return false;
        };
        self.comment(indent, addr, insn);
        let (stmt, translated) = match insn.flow(addr) {
            Flow::Next => plain(addr, insn),
            // GCC puts the `break 7` of a division by zero check there.
            Flow::Break => (format!("rt_break(ctx, 0x{addr:08X}u, {});", insn.code()), true),
            // A jump in a delay slot is undefined behaviour on MIPS.
            _ => (unimplemented(addr, insn), false),
        };
        self.line(indent, stmt);
        translated
    }

    fn label_if_needed(&mut self, addr: u32) {
        if self.labels.contains(&addr) {
            self.line(0, format!("{}:", label(addr)));
        }
    }

    fn comment(&mut self, indent: usize, addr: u32, insn: Insn) {
        self.line(indent, format!("// {addr:08X}: {}", disassemble(insn, addr)));
    }

    fn count(&mut self, translated: bool) {
        if translated {
            self.stats.translated += 1;
        } else {
            self.stats.unimplemented += 1;
        }
    }

    fn line(&mut self, indent: usize, text: impl AsRef<str>) {
        for _ in 0..indent {
            self.out.push_str("    ");
        }
        self.out.push_str(text.as_ref());
        self.out.push('\n');
    }
}

fn plain(addr: u32, insn: Insn) -> (String, bool) {
    match insn::translate(insn) {
        Some(stmt) => (stmt, true),
        None => (unimplemented(addr, insn), false),
    }
}

fn unimplemented(addr: u32, insn: Insn) -> String {
    format!("rt_unimplemented(ctx, 0x{addr:08X}u, 0x{:08X}u);", insn.0)
}

fn label(addr: u32) -> String {
    format!("L_{addr:08X}")
}

/// `None` for conditions not supported yet.
fn condition(cond: Cond) -> Option<String> {
    let reg = insn::dword;
    let signed = |r: usize| format!("(int64_t){}", reg(r));
    Some(match cond {
        Cond::Eq(a, 0) | Cond::Eq(0, a) => format!("{} == 0", reg(a)),
        Cond::Eq(a, b) => format!("{} == {}", reg(a), reg(b)),
        Cond::Ne(a, 0) | Cond::Ne(0, a) => format!("{} != 0", reg(a)),
        Cond::Ne(a, b) => format!("{} != {}", reg(a), reg(b)),
        Cond::Lez(a) => format!("{} <= 0", signed(a)),
        Cond::Gtz(a) => format!("{} > 0", signed(a)),
        Cond::Ltz(a) => format!("{} < 0", signed(a)),
        Cond::Gez(a) => format!("{} >= 0", signed(a)),
        Cond::Cop { cop: 1, set: true } => "(ctx->fcr31 & FCR31_C) != 0".to_string(),
        Cond::Cop { cop: 1, set: false } => "(ctx->fcr31 & FCR31_C) == 0".to_string(),
        Cond::Cop { .. } => return None,
    })
}
