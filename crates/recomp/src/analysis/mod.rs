//! Finding functions in the code.
//!
//! Function starts come from call targets (`JAL`, `BGEZAL`, ...), the entry
//! point and the config. Each function is then followed from its start to
//! find where it ends (see [`functions`]); that also finds functions only
//! reached by tail calls or through pointers, and resolves switch statements
//! compiled to jump tables (see [`jump_table`]).
//!
//! Still to do: functions only reached through pointers that the sweep
//! cannot tell apart from the code before them (after a call that never
//! returns, or after an unresolved `jr`).

mod functions;
mod jump_table;

use anyhow::{Result, ensure};
use r5900::Insn;
use std::collections::BTreeMap;

pub use functions::analyze;

/// The executable's loaded segment. Instructions are only read inside the
/// text range; data (jump tables) anywhere in the segment.
pub struct Code<'a> {
    pub base: u32,
    bytes: &'a [u8],
    pub start: u32,
    pub end: u32,
}

impl<'a> Code<'a> {
    pub fn new(base: u32, bytes: &'a [u8], start: u32, end: u32) -> Result<Self> {
        ensure!(
            start >= base && end <= base + bytes.len() as u32 && start < end,
            "text range outside the code segment"
        );
        Ok(Code { base, bytes, start, end })
    }

    pub fn contains(&self, addr: u32) -> bool {
        (self.start..self.end).contains(&addr)
    }

    /// Panics outside the text range; see [`Code::get`].
    pub fn insn(&self, addr: u32) -> Insn {
        self.get(addr).unwrap_or_else(|| panic!("0x{addr:08X} is outside the code"))
    }

    pub fn get(&self, addr: u32) -> Option<Insn> {
        if !self.contains(addr) {
            return None;
        }
        self.word(addr).map(Insn)
    }

    /// A word anywhere in the segment's file data; `None` outside it or unaligned.
    pub fn word(&self, addr: u32) -> Option<u32> {
        if !addr.is_multiple_of(4) {
            return None;
        }
        let o = addr.checked_sub(self.base)? as usize;
        Some(u32::from_le_bytes(self.bytes.get(o..o + 4)?.try_into().ok()?))
    }

    pub fn addrs(&self) -> impl Iterator<Item = u32> + '_ {
        (self.start..self.end).step_by(4)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    pub start: u32,
    pub end: u32,
    pub name: Option<String>,
}

/// A `jr` through a table of addresses inside its function (a `switch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpTable {
    pub table: u32,
    /// Entries in table order; may repeat.
    pub targets: Vec<u32>,
}

#[derive(Debug, Default)]
pub struct Analysis {
    pub functions: Vec<Function>,
    /// Keyed by the address of the `jr`.
    pub jump_tables: BTreeMap<u32, JumpTable>,
    pub report: Report,
}

/// What the analysis found, for the recompiler's summary.
#[derive(Debug, Default)]
pub struct Report {
    /// Function starts by how they were found. A start found several ways
    /// counts under the first: entry, config, call, tail call, after a return.
    pub from_calls: usize,
    pub from_config: usize,
    pub from_tail_calls: usize,
    pub after_returns: usize,
    /// `jr` through a register other than `ra` that is not a resolved jump table.
    pub unresolved_jumps: Vec<u32>,
    /// Conditional branches to another function: (from, to). GCC does not
    /// emit those, so each is a sign of a wrong boundary.
    pub branches_out: Vec<(u32, u32)>,
    /// Jumps and branches to addresses outside the code: (from, to).
    pub outside_code: Vec<(u32, u32)>,
    /// Functions that run into the next one instead of ending in a return or
    /// jump (after a call that never returns, or a wrong boundary).
    pub functions_falling_through: usize,
}
