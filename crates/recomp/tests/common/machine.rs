//! Translates a test program, compiles it with clang against a small C
//! stand-in for the runtime, runs it and reads back the registers.

#![allow(dead_code)]

use super::asm::{BASE, at};
use recomp::analysis::{self, Analysis, Code, Function};
use recomp::codegen::{self, Hook, Options};
use recomp::config::Recomp;
use std::collections::BTreeMap;
use std::ops::Index;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Program {
    words: Vec<u32>,
    /// Function start -> hook. The harness's `rt_hook` sets $v0 to the hook's
    /// address and $v1 to the length of its name.
    hooks: BTreeMap<u32, Hook>,
    /// `None`: found by the recompiler's analysis.
    function_starts: Option<Vec<usize>>,
    /// The words after these are data, loaded into RAM at their address.
    code_words: usize,
}

pub struct Built {
    exe: PathBuf,
    generated: PathBuf,
    data: Vec<(u32, u64)>,
}

#[derive(Default, Clone)]
pub struct State {
    regs: Vec<(u32, u64, u64)>,
    memory: Vec<(u32, u64)>,
    fcr31: u32,
}

impl State {
    pub fn reg(self, reg: u32, value: u64) -> Self {
        self.reg128(reg, value, 0)
    }

    pub fn reg128(mut self, reg: u32, lo: u64, hi: u64) -> Self {
        self.regs.push((reg, lo, hi));
        self
    }

    /// Stores a little-endian doubleword in RAM before the program runs.
    pub fn mem64(mut self, addr: u32, value: u64) -> Self {
        self.memory.push((addr, value));
        self
    }

    pub fn fcr31(mut self, value: u32) -> Self {
        self.fcr31 = value;
        self
    }
}

/// The GPRs after a run. Indexing gives the lower 64 bits.
pub struct Regs {
    lo: [u64; 32],
    hi: [u64; 32],
}

impl Regs {
    /// Upper 64 bits of a 128-bit register.
    pub fn hi(&self, reg: u32) -> u64 {
        self.hi[reg as usize]
    }
}

impl Index<u32> for Regs {
    type Output = u64;

    fn index(&self, reg: u32) -> &u64 {
        &self.lo[reg as usize]
    }
}

impl Program {
    pub fn new(words: &[u32]) -> Self {
        Self::with_functions(words, &[0])
    }

    pub fn with_functions(words: &[u32], function_starts: &[usize]) -> Self {
        Program {
            words: words.to_vec(),
            hooks: BTreeMap::new(),
            function_starts: Some(function_starts.to_vec()),
            code_words: words.len(),
        }
    }

    /// Code then data, with functions found by the analysis from the first instruction.
    pub fn analyzed(code: &[u32], data: &[u32]) -> Self {
        Program { words: [code, data].concat(), hooks: BTreeMap::new(), function_starts: None, code_words: code.len() }
    }

    /// Replaces the function starting at instruction `index` with a hook.
    pub fn hook(mut self, index: usize, name: &str) -> Self {
        self.hooks.insert(at(index), Hook { name: name.to_string(), before: false });
        self
    }

    /// Calls a hook on entry to the function starting at instruction `index`.
    pub fn hook_before(mut self, index: usize, name: &str) -> Self {
        self.hooks.insert(at(index), Hook { name: name.to_string(), before: true });
        self
    }

    pub fn analysis(&self) -> Analysis {
        let bytes = self.bytes();
        let code = Code::new(BASE, &bytes, BASE, at(self.code_words)).unwrap();
        match &self.function_starts {
            Some(starts) => Analysis { functions: functions(starts, at(self.code_words)), ..Analysis::default() },
            None => analysis::analyze(&code, BASE, &Recomp::default()).unwrap(),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// Writes the generated C into `dir`.
    pub fn emit(&self, dir: &Path) -> anyhow::Result<codegen::Stats> {
        let bytes = self.bytes();
        let code = Code::new(BASE, &bytes, BASE, at(self.code_words)).unwrap();
        let options = Options { functions_per_file: 64, hooks: self.hooks.clone() };
        codegen::emit(&code, &self.analysis(), &options, dir)
    }

    /// `name` must be unique per test: it names the build directory.
    pub fn build(&self, name: &str) -> Built {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("exec").join(name);
        let generated = dir.join("generated");
        std::fs::create_dir_all(&dir).unwrap();

        self.emit(&generated).unwrap();

        std::fs::write(dir.join("harness.c"), HARNESS).unwrap();
        let exe = dir.join(if cfg!(windows) { "program.exe" } else { "program" });
        compile(&dir, &generated, &exe);
        let data = self.words[self.code_words..]
            .chunks(2)
            .enumerate()
            .map(|(i, pair)| {
                let hi = pair.get(1).copied().unwrap_or(0);
                (at(self.code_words + 2 * i), u64::from(pair[0]) | (u64::from(hi) << 32))
            })
            .collect();
        Built { exe, generated, data }
    }
}

fn functions(starts: &[usize], end: u32) -> Vec<Function> {
    let starts: Vec<u32> = starts.iter().map(|&i| at(i)).collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| Function { start, end: starts.get(n + 1).copied().unwrap_or(end), name: None })
        .collect()
}

impl Built {
    /// Runs from the first instruction.
    pub fn run(&self, state: &State) -> Regs {
        let output = self.command(state).output().expect("running test program");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "test program failed ({}):\n{stdout}\n{}", output.status, self.code());

        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 32, "harness prints 32 registers:\n{stdout}");
        let mut regs = Regs { lo: [0; 32], hi: [0; 32] };
        for (n, line) in lines.iter().enumerate() {
            let (hi, lo) = line.trim().split_once(' ').expect("upper and lower half");
            regs.hi[n] = u64::from_str_radix(hi, 16).unwrap();
            regs.lo[n] = u64::from_str_radix(lo, 16).unwrap();
        }
        regs
    }

    fn command(&self, state: &State) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.arg(format!("{BASE:x}")).arg(format!("{:x}", state.fcr31));
        cmd.args(state.regs.iter().map(|(reg, lo, hi)| format!("{reg}={lo:x}:{hi:x}")));
        cmd.args(self.data.iter().chain(&state.memory).map(|(addr, value)| format!("@{addr:x}={value:x}")));
        cmd
    }

    /// Runs a program expected to stop the game; returns what it printed.
    pub fn stops(&self, state: &State) -> String {
        let output = self.command(state).output().expect("running test program");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(!output.status.success(), "test program should have stopped:\n{stdout}\n{}", self.code());
        stdout
    }

    pub fn generated(&self) -> &Path {
        &self.generated
    }

    pub fn code(&self) -> String {
        std::fs::read_to_string(self.generated.join("funcs_000.c")).unwrap_or_default()
    }
}

fn compile(dir: &Path, generated: &Path, exe: &Path) {
    let include = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../include");
    let sources = std::fs::read_dir(generated)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "c"))
        .chain([dir.join("harness.c")]);
    let output = Command::new(clang())
        .args(["-std=c11", "-O1", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(include)
        .args(sources)
        .arg("-o")
        .arg(exe)
        .args(if cfg!(windows) { &[][..] } else { &["-lm"][..] })
        .output()
        .expect("running clang (install LLVM or set ER_CC)");
    assert!(
        output.status.success(),
        "clang failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        std::fs::read_to_string(generated.join("funcs_000.c")).unwrap_or_default()
    );
}

/// Same lookup as crates/game/build.rs.
pub fn clang() -> PathBuf {
    if let Some(cc) = std::env::var_os("ER_CC") {
        return cc.into();
    }
    let llvm = PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe");
    if cfg!(windows) && llvm.exists() { llvm } else { "clang".into() }
}

/// What the harness's `rt_cycles` advances by on each call.
pub const CYCLES_PER_CALL: u64 = 100;

/// Usage: program <entry> <fcr31> [reg=lo:hi | @addr=doubleword]..., numbers in
/// hex except `reg`. Prints the 32 GPRs, upper half first.
const HARNESS: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include "ps2recomp.h"

static uint32_t phys(uint32_t addr) { return addr & (PS2_RAM_SIZE - 1u); }

#define DEFINE_ACCESS(bits)                                                 \
    uint##bits##_t rt_read##bits(Ctx *ctx, uint32_t addr) {                 \
        uint##bits##_t v;                                                   \
        memcpy(&v, ctx->ram + phys(addr), sizeof v);                        \
        return v;                                                           \
    }                                                                       \
    void rt_write##bits(Ctx *ctx, uint32_t addr, uint##bits##_t v) {        \
        memcpy(ctx->ram + phys(addr), &v, sizeof v);                        \
    }
DEFINE_ACCESS(8)
DEFINE_ACCESS(16)
DEFINE_ACCESS(32)
DEFINE_ACCESS(64)

void rt_read128(Ctx *ctx, uint32_t addr, U128 *out) { memcpy(out, ctx->ram + phys(addr), sizeof *out); }
void rt_write128(Ctx *ctx, uint32_t addr, const U128 *v) { memcpy(ctx->ram + phys(addr), v, sizeof *v); }

/* Lets tests check that ctx->pc is set before the call. */
void rt_syscall(Ctx *ctx) { GPR64(ctx, 2) = ctx->pc; }

void rt_call_indirect(Ctx *ctx, uint32_t addr) {
    for (size_t i = 0; i < recomp_func_count; i++) {
        if (recomp_funcs[i].addr == addr) {
            recomp_funcs[i].func(ctx);
            return;
        }
    }
    printf("no function at %08x (jump from %08x)\n", addr, ctx->pc);
    exit(4);
}

void rt_hook(Ctx *ctx, uint32_t index) {
    if (index >= recomp_hook_count) exit(6);
    GPR64(ctx, 2) = recomp_hooks[index].addr;
    GPR64(ctx, 3) = strlen(recomp_hooks[index].name);
}

_Noreturn void rt_unimplemented(Ctx *ctx, uint32_t pc, uint32_t word) {
    (void)ctx;
    printf("unimplemented instruction %08x at %08x\n", word, pc);
    exit(3);
}

_Noreturn void rt_break(Ctx *ctx, uint32_t pc, uint32_t code) {
    (void)ctx;
    printf("break %u at %08x\n", code, pc);
    exit(5);
}

/* Advances by CYCLES_PER_CALL (machine.rs) each time, so tests can predict Count. */
uint32_t rt_cycles(Ctx *ctx) {
    static uint32_t cycles;
    (void)ctx;
    return cycles += 100;
}

int main(int argc, char **argv) {
    static Ctx ctx;
    ctx.ram = calloc(PS2_RAM_SIZE, 1);
    if (argc < 3 || !ctx.ram) return 2;
    uint32_t entry = (uint32_t)strtoul(argv[1], NULL, 16);
    ctx.fcr31 = (uint32_t)strtoul(argv[2], NULL, 16);
    ctx.vf[0][3] = 1.0f; /* VF0 is (0, 0, 0, 1), as in Ctx::new */
    for (int i = 3; i < argc; i++) {
        char *end;
        if (argv[i][0] == '@') {
            uint32_t addr = (uint32_t)strtoul(argv[i] + 1, &end, 16);
            if (*end != '=' || addr > PS2_RAM_SIZE - 8) return 2;
            uint64_t value = strtoull(end + 1, NULL, 16);
            memcpy(ctx.ram + addr, &value, sizeof value);
            continue;
        }
        unsigned long reg = strtoul(argv[i], &end, 10);
        if (*end != '=' || reg > 31) return 2;
        ctx.gpr[reg].lo = strtoull(end + 1, &end, 16);
        if (*end != ':') return 2;
        ctx.gpr[reg].hi = strtoull(end + 1, NULL, 16);
    }
    ctx.pc = entry;
    rt_call_indirect(&ctx, entry);
    for (int r = 0; r < 32; r++)
        printf("%016llx %016llx\n", (unsigned long long)ctx.gpr[r].hi, (unsigned long long)ctx.gpr[r].lo);
    return 0;
}
"#;
