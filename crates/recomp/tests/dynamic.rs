//! The gamecode library ABI: `table.c` built with `PS2RECOMP_DYNAMIC`
//! reaches the runtime only through the `RtApi` handed to `gamecode_init`.

mod common;

use common::asm::*;
use common::machine::{Program, clang};
use recomp::{codegen, vu1};
use std::path::PathBuf;
use std::process::Command;

const SHA: &str = "fd87861406402f113329a2b05d267528b8d51f48c20024239cf6d5b91c8e4a6d";

const HARNESS: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include "ps2recomp.h"

static uint32_t hooked = 0xFFFFFFFFu;
#define READ(bits) static uint##bits##_t r##bits(Ctx *c, uint32_t a) { (void)c; (void)a; return 0; }
#define WRITE(bits) static void w##bits(Ctx *c, uint32_t a, uint##bits##_t v) { (void)c; (void)a; (void)v; }
READ(8) READ(16) READ(32) READ(64) WRITE(8) WRITE(16) WRITE(32) WRITE(64)
static void r128(Ctx *c, uint32_t a, U128 *o) { (void)c; (void)a; (void)o; }
static void w128(Ctx *c, uint32_t a, const U128 *v) { (void)c; (void)a; (void)v; }
static void sys(Ctx *c) { (void)c; }
static void ind(Ctx *c, uint32_t a) { (void)c; (void)a; }
static void hook(Ctx *c, uint32_t i) { (void)c; hooked = i; }
static void stop(Ctx *c, uint32_t pc, uint32_t w) { (void)c; (void)pc; (void)w; exit(3); }
static uint32_t cyc(Ctx *c) { (void)c; return 0; }

int main(void) {
    RtApi api = {PS2RT_API_VERSION, sizeof(RtApi), r8, r16, r32, r64, w8, w16, w32, w64,
                 r128, w128, sys, ind, hook, stop, stop, cyc};
    RtApi old = api;
    old.version = PS2RT_API_VERSION + 1;
    if (gamecode_init(&old) != NULL) return 4;
    old = api;
    old.size -= 8;
    if (gamecode_init(&old) != NULL) return 5;
    const GameCodeInfo *info = gamecode_init(&api);
    if (info == NULL || info->size != sizeof(GameCodeInfo) || info->version != PS2RT_API_VERSION) return 6;
    Ctx *ctx = calloc(1, sizeof(Ctx));
    info->funcs[0].func(ctx);
    printf("%zu %zu %s %zu %u %u %u %s\n", info->func_count, info->hook_count, info->hooks[0].name,
           info->vu1_count, info->vu1[0].addr, info->vu1[0].len, info->vu1[0].start_count, info->elf_sha256);
    printf("%u\n", hooked);
    return 0;
}
"#;

#[test]
fn a_gamecode_library_reaches_the_runtime_through_its_api() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("exec").join("dynamic_abi");
    let generated = dir.join("generated");
    std::fs::create_dir_all(&generated).unwrap();
    let code = [jal(4), nop(), jr(RA), nop(), addiu(V0, ZERO, 1), jr(RA), nop()];
    Program::with_functions(&code, &[0, 4]).hook(4, "sif_bind_rpc").emit(&generated).unwrap();

    // NOP; NOP with E; NOP.
    const NOP: u64 = 0x2FF << 32 | 0x8000_033C;
    let vu = vu1::Program { addr: 0x40, code: vec![NOP, NOP | 1 << 62, NOP] };
    codegen::append_dynamic_table(&generated, &vu1::emit_c(&[vu]), SHA).unwrap();
    assert!(codegen::append_dynamic_table(&generated, "", "not a hash").is_err());
    std::fs::write(dir.join("harness.c"), HARNESS).unwrap();

    let exe = dir.join(if cfg!(windows) { "program.exe" } else { "program" });
    let sources = std::fs::read_dir(&generated)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "c"))
        .chain([dir.join("harness.c")]);
    let output = Command::new(clang())
        .args(["-std=c11", "-O1", "-Wall", "-Wextra", "-Werror", "-DPS2RECOMP_DYNAMIC", "-I"])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../include"))
        .args(sources)
        .arg("-o")
        .arg(&exe)
        .args(if cfg!(windows) { &[][..] } else { &["-lm"][..] })
        .output()
        .expect("running clang (install LLVM or set ER_CC)");
    assert!(output.status.success(), "clang failed:\n{}", String::from_utf8_lossy(&output.stderr));

    let output = Command::new(&exe).output().unwrap();
    assert!(output.status.success(), "harness failed: {}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(stdout.lines().collect::<Vec<_>>(), [format!("2 1 sif_bind_rpc 1 64 3 1 {SHA}").as_str(), "0"]);
}
