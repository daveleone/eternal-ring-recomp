//! Translates a test program, compiles it with clang against a small C
//! stand-in for the runtime, runs it and reads back the registers.

#![allow(dead_code)]

use super::asm::{BASE, at};
use recomp::analysis::{Code, Function};
use recomp::codegen::{self, Options};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Program {
    words: Vec<u32>,
    function_starts: Vec<usize>,
}

pub struct Built {
    exe: PathBuf,
    generated: PathBuf,
}

#[derive(Default, Clone)]
pub struct State {
    regs: Vec<(u32, u64)>,
    fcr31: u32,
}

impl State {
    pub fn reg(mut self, reg: u32, value: u64) -> Self {
        self.regs.push((reg, value));
        self
    }

    pub fn fcr31(mut self, value: u32) -> Self {
        self.fcr31 = value;
        self
    }
}

impl Program {
    pub fn new(words: &[u32]) -> Self {
        Self::with_functions(words, &[0])
    }

    pub fn with_functions(words: &[u32], function_starts: &[usize]) -> Self {
        Program { words: words.to_vec(), function_starts: function_starts.to_vec() }
    }

    /// `name` must be unique per test: it names the build directory.
    pub fn build(&self, name: &str) -> Built {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("exec").join(name);
        let generated = dir.join("generated");
        std::fs::create_dir_all(&dir).unwrap();

        let bytes: Vec<u8> = self.words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let end = BASE + bytes.len() as u32;
        let code = Code::new(BASE, &bytes, BASE, end).unwrap();
        let options = Options { functions_per_file: 64, hooks: Default::default() };
        codegen::emit(&code, &self.functions(end), &options, &generated).unwrap();

        std::fs::write(dir.join("harness.c"), HARNESS).unwrap();
        let exe = dir.join(if cfg!(windows) { "program.exe" } else { "program" });
        compile(&dir, &generated, &exe);
        Built { exe, generated }
    }

    fn functions(&self, end: u32) -> Vec<Function> {
        let starts: Vec<u32> = self.function_starts.iter().map(|&i| at(i)).collect();
        starts
            .iter()
            .enumerate()
            .map(|(n, &start)| Function { start, end: starts.get(n + 1).copied().unwrap_or(end), name: None })
            .collect()
    }
}

impl Built {
    /// Runs from the first instruction and returns the 32 GPRs (lower 64 bits).
    pub fn run(&self, state: &State) -> [u64; 32] {
        let mut cmd = Command::new(&self.exe);
        cmd.arg(format!("{BASE:x}")).arg(format!("{:x}", state.fcr31));
        cmd.args(state.regs.iter().map(|(reg, value)| format!("{reg}={value:x}")));
        let output = cmd.output().expect("running test program");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "test program failed ({}):\n{stdout}\n{}", output.status, self.code());
        let regs: Vec<u64> = stdout.lines().map(|l| u64::from_str_radix(l.trim(), 16).unwrap()).collect();
        regs.try_into().expect("harness prints 32 registers")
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
fn clang() -> PathBuf {
    if let Some(cc) = std::env::var_os("ER_CC") {
        return cc.into();
    }
    let llvm = PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe");
    if cfg!(windows) && llvm.exists() { llvm } else { "clang".into() }
}

/// Usage: program <entry> <fcr31> [reg=value]..., all hex. Prints the 32 GPRs.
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

_Noreturn void rt_unimplemented(Ctx *ctx, uint32_t pc, uint32_t word) {
    (void)ctx;
    printf("unimplemented instruction %08x at %08x\n", word, pc);
    exit(3);
}

int main(int argc, char **argv) {
    static Ctx ctx;
    ctx.ram = calloc(PS2_RAM_SIZE, 1);
    if (argc < 3 || !ctx.ram) return 2;
    uint32_t entry = (uint32_t)strtoul(argv[1], NULL, 16);
    ctx.fcr31 = (uint32_t)strtoul(argv[2], NULL, 16);
    for (int i = 3; i < argc; i++) {
        char *eq;
        unsigned long reg = strtoul(argv[i], &eq, 10);
        if (*eq != '=' || reg > 31) return 2;
        ctx.gpr[reg].lo = strtoull(eq + 1, NULL, 16);
    }
    ctx.pc = entry;
    rt_call_indirect(&ctx, entry);
    for (int r = 0; r < 32; r++) printf("%016llx\n", (unsigned long long)ctx.gpr[r].lo);
    return 0;
}
"#;
