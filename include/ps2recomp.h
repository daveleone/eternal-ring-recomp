/* Helpers for the generated C code. Hand-written; the generated files only
 * include this header. Runtime functions (rt_*) are implemented in Rust in
 * crates/runtime/src/ffi.rs. */
#pragma once
#include <string.h>
#include "ps2ctx.h"

#define PS2_RAM_SIZE 0x02000000u

/* ---- Runtime entry points (Rust) ---- */
uint8_t  rt_read8 (Ctx *ctx, uint32_t addr);
uint16_t rt_read16(Ctx *ctx, uint32_t addr);
uint32_t rt_read32(Ctx *ctx, uint32_t addr);
uint64_t rt_read64(Ctx *ctx, uint32_t addr);
void rt_write8 (Ctx *ctx, uint32_t addr, uint8_t v);
void rt_write16(Ctx *ctx, uint32_t addr, uint16_t v);
void rt_write32(Ctx *ctx, uint32_t addr, uint32_t v);
void rt_write64(Ctx *ctx, uint32_t addr, uint64_t v);
void rt_syscall(Ctx *ctx);
void rt_call_indirect(Ctx *ctx, uint32_t addr); /* ctx->pc = address of the jump */
_Noreturn void rt_unimplemented(Ctx *ctx, uint32_t pc, uint32_t word);

/* ---- Function table exported by generated/table.c ---- */
typedef struct FuncEntry {
    uint32_t addr;
    void (*func)(Ctx *ctx);
} FuncEntry;
extern const FuncEntry recomp_funcs[];
extern const size_t recomp_func_count;

/* ---- Registers ---- */
#define GPR64(ctx, r) ((ctx)->gpr[(r)].lo)
#define GPR32(ctx, r) ((uint32_t)(ctx)->gpr[(r)].lo)
/* 32-bit results are sign-extended to 64 bits, as on MIPS. */
#define SET_GPR32(ctx, r, v) ((ctx)->gpr[(r)].lo = (uint64_t)(int64_t)(int32_t)(uint32_t)(v))

#define FCR31_C (1u << 23) /* FPU condition flag, tested by BC1T/BC1F */

/* ---- Memory ----
 * Fast path: plain physical RAM below 32 MB is accessed directly.
 * Everything else (KSEG mirrors, scratchpad, hardware) goes to the runtime. */
#define DEFINE_MEM(bits)                                                          \
    static inline uint##bits##_t MEM_READ##bits(Ctx *ctx, uint32_t a) {           \
        if (a < PS2_RAM_SIZE) {                                                   \
            uint##bits##_t v;                                                     \
            memcpy(&v, ctx->ram + a, sizeof v);                                   \
            return v;                                                             \
        }                                                                         \
        return rt_read##bits(ctx, a);                                             \
    }                                                                             \
    static inline void MEM_WRITE##bits(Ctx *ctx, uint32_t a, uint##bits##_t v) {  \
        if (a < PS2_RAM_SIZE) {                                                   \
            memcpy(ctx->ram + a, &v, sizeof v);                                   \
            return;                                                               \
        }                                                                         \
        rt_write##bits(ctx, a, v);                                                \
    }
DEFINE_MEM(8)
DEFINE_MEM(16)
DEFINE_MEM(32)
DEFINE_MEM(64)
#undef DEFINE_MEM

/* ---- FPU ----
 * The PS2 FPU has no infinities or NaNs: results that would overflow clamp to
 * +/-FLT_MAX. Used by the generated FPU code once it exists. */
static inline float ps2_clamp(float f) {
    uint32_t u;
    memcpy(&u, &f, 4);
    if ((u & 0x7F800000u) == 0x7F800000u) {
        u = (u & 0x80000000u) | 0x7F7FFFFFu;
        memcpy(&f, &u, 4);
    }
    return f;
}
