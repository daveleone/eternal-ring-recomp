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

uint32_t gamecode_vu1_v1(uint32_t, uint32_t, uint32_t *, void *, uint32_t (*)(void *, uint32_t));
static uint32_t step(void *state, uint32_t offset) {
    unsigned *count = state;
    if (offset != (*count)++) exit(7);
    return UINT32_MAX;
}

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
    unsigned count = 0;
    uint32_t left = 2;
    if (gamecode_vu1_v1(0, 64, &left, &count, step) != 64 || count || left != 2) return 8;
    left = 3;
    if (gamecode_vu1_v1(0, 64, &left, &count, step) != 0x80000043u || count != 3 || left) return 9;

    ctx->ram = calloc(1, PS2_RAM_SIZE + 16);
    ctx->scratchpad = calloc(1, 0x4000 + 16);
    MEM_WRITE32(ctx, 0x80000001u, 42);
    if (MEM_READ32(ctx, 0xA0000001u) != 42) return 10;
    MEM_WRITE64(ctx, 0x70003FF8u, 99);
    if (MEM_READ64(ctx, 0x70003FF8u) != 99) return 11;
    MEM_WRITE32(ctx, PS2_RAM_SIZE - 2, UINT32_MAX);
    MEM_WRITE128(ctx, 0x70003FFFu, ((U128){UINT64_MAX, UINT64_MAX}));
    if (ctx->ram[PS2_RAM_SIZE] || ctx->scratchpad[0x4000]) return 12;
    if (ps2_direct(ctx, PS2_RAM_SIZE - 15, 16) || ps2_direct(ctx, 0x70003FFDu, 4)) return 13;
    ps2_div_s(ctx, 1, 0);
    ps2_div_s(ctx, 2, 1);
    if ((ctx->fcr31 & (FCR31_D | FCR31_SD)) != FCR31_SD) return 14;
    ps2_sqrt_s(ctx, -0.0f);
    ps2_rsqrt_s(ctx, 1, -0.0f);
    if (ctx->fcr31 & (FCR31_I | FCR31_SI)) return 15;
    if (ps2_f2u(ps2_fpu_result(ctx, ps2_u2f(0x7FC00001u), 1)) != FPU_MAX) return 16;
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
