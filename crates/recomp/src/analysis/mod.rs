//! Finding functions in the code.
//!
//! First pass (what is here now): every call target (`JAL`, `BGEZAL`, ...),
//! the entry point and the config's manual list each start a function; a
//! function ends where the next one starts. That is crude but matches how the
//! PS2's GCC lays out code.
//!
//! Still to do: functions only reached through pointers (scan data for
//! addresses inside .text that land on plausible prologues), jump tables
//! (resolve `lui/addiu/sll/addu/lw/jr` patterns), tail calls via `j`.

use crate::config::Config;
use anyhow::{Result, ensure};
use r5900::{Flow, Insn};
use std::collections::BTreeMap;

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
        if !self.contains(addr) || !addr.is_multiple_of(4) {
            return None;
        }
        let o = (addr - self.base) as usize;
        Some(Insn(u32::from_le_bytes(self.bytes[o..o + 4].try_into().ok()?)))
    }

    pub fn addrs(&self) -> impl Iterator<Item = u32> + '_ {
        (self.start..self.end).step_by(4)
    }
}

#[derive(Debug, Clone)]
pub struct Function {
    pub start: u32,
    pub end: u32,
    pub name: Option<String>,
}

pub fn find_functions(code: &Code, entry: u32, config: &Config) -> Vec<Function> {
    let mut starts: BTreeMap<u32, Option<String>> = BTreeMap::new();
    starts.insert(entry, Some("entry".into()));
    for addr in code.addrs() {
        let target = match code.insn(addr).flow(addr) {
            Flow::Jump { target, link: true } | Flow::Branch { target, link: true, .. } => target,
            _ => continue,
        };
        if code.contains(target) {
            starts.entry(target).or_insert(None);
        }
    }
    let mut fixed_ends = BTreeMap::new();
    for f in &config.recomp.function {
        starts.insert(f.address, f.name.clone());
        if let Some(size) = f.size {
            fixed_ends.insert(f.address, f.address + size);
        }
    }
    let list: Vec<(u32, Option<String>)> = starts.into_iter().collect();
    list.iter()
        .enumerate()
        .map(|(i, (start, name))| {
            let next = list.get(i + 1).map_or(code.end, |n| n.0);
            let end = fixed_ends.get(start).copied().unwrap_or(next);
            Function { start: *start, end, name: name.clone() }
        })
        .collect()
}
