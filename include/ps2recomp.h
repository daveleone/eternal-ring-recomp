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
void rt_read128(Ctx *ctx, uint32_t addr, U128 *out);
void rt_write128(Ctx *ctx, uint32_t addr, const U128 *v);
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
#define SEXT32(v) ((uint64_t)(int64_t)(int32_t)(uint32_t)(v))
/* 32-bit results are sign-extended to 64 bits, as on MIPS. */
#define SET_GPR32(ctx, r, v) ((ctx)->gpr[(r)].lo = SEXT32(v))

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

static inline U128 MEM_READ128(Ctx *ctx, uint32_t a) {
    U128 v;
    if (a < PS2_RAM_SIZE)
        memcpy(&v, ctx->ram + a, sizeof v);
    else
        rt_read128(ctx, a, &v);
    return v;
}

static inline void MEM_WRITE128(Ctx *ctx, uint32_t a, U128 v) {
    if (a < PS2_RAM_SIZE)
        memcpy(ctx->ram + a, &v, sizeof v);
    else
        rt_write128(ctx, a, &v);
}

/* ---- Multiply and divide ----
 * HI and LO receive the sign-extended halves of the 64-bit product, or the
 * remainder and quotient. Division by zero does not trap. */
static inline void ps2_set_hi_lo(Ctx *ctx, uint32_t hi, uint32_t lo) {
    ctx->hi.lo = SEXT32(hi);
    ctx->lo.lo = SEXT32(lo);
}

static inline void ps2_mult(Ctx *ctx, uint32_t a, uint32_t b) {
    uint64_t p = (uint64_t)((int64_t)(int32_t)a * (int32_t)b);
    ps2_set_hi_lo(ctx, (uint32_t)(p >> 32), (uint32_t)p);
}

static inline void ps2_multu(Ctx *ctx, uint32_t a, uint32_t b) {
    uint64_t p = (uint64_t)a * b;
    ps2_set_hi_lo(ctx, (uint32_t)(p >> 32), (uint32_t)p);
}

static inline void ps2_div(Ctx *ctx, uint32_t a, uint32_t b) {
    int32_t n = (int32_t)a, d = (int32_t)b;
    if (d == 0)
        ps2_set_hi_lo(ctx, a, n < 0 ? 1u : UINT32_MAX);
    else if (n == INT32_MIN && d == -1)
        ps2_set_hi_lo(ctx, 0, a);
    else
        ps2_set_hi_lo(ctx, (uint32_t)(n % d), (uint32_t)(n / d));
}

static inline void ps2_divu(Ctx *ctx, uint32_t n, uint32_t d) {
    if (d == 0)
        ps2_set_hi_lo(ctx, n, UINT32_MAX);
    else
        ps2_set_hi_lo(ctx, n % d, n / d);
}

/* ---- Unaligned loads and stores ----
 * Each reads or writes only the aligned word (doubleword) containing `addr`;
 * the left/right pair together covers the unaligned value. Loads return the
 * register merged with the bytes loaded. */
static inline uint64_t ps2_lwl(Ctx *ctx, uint32_t addr, uint64_t rt) {
    unsigned s = (addr & 3) * 8;
    uint32_t mem = MEM_READ32(ctx, addr & ~3u);
    return SEXT32(((uint32_t)rt & (0x00FFFFFFu >> s)) | (mem << (24 - s)));
}

static inline uint64_t ps2_lwr(Ctx *ctx, uint32_t addr, uint64_t rt) {
    unsigned s = (addr & 3) * 8;
    uint32_t mem = MEM_READ32(ctx, addr & ~3u);
    uint32_t word = ((uint32_t)rt & ~(UINT32_MAX >> s)) | (mem >> s);
    /* Sign-extends only when the whole word is loaded; otherwise bits 63..32 are kept. */
    return s == 0 ? SEXT32(word) : (rt & 0xFFFFFFFF00000000u) | word;
}

static inline uint64_t ps2_ldl(Ctx *ctx, uint32_t addr, uint64_t rt) {
    unsigned s = (addr & 7) * 8;
    uint64_t mem = MEM_READ64(ctx, addr & ~7u);
    return (rt & (0x00FFFFFFFFFFFFFFu >> s)) | (mem << (56 - s));
}

static inline uint64_t ps2_ldr(Ctx *ctx, uint32_t addr, uint64_t rt) {
    unsigned s = (addr & 7) * 8;
    uint64_t mem = MEM_READ64(ctx, addr & ~7u);
    return (rt & ~(UINT64_MAX >> s)) | (mem >> s);
}

static inline void ps2_swl(Ctx *ctx, uint32_t addr, uint32_t rt) {
    unsigned s = (addr & 3) * 8;
    uint32_t mem = MEM_READ32(ctx, addr & ~3u);
    MEM_WRITE32(ctx, addr & ~3u, (rt >> (24 - s)) | (mem & ~(UINT32_MAX >> (24 - s))));
}

static inline void ps2_swr(Ctx *ctx, uint32_t addr, uint32_t rt) {
    unsigned s = (addr & 3) * 8;
    uint32_t mem = MEM_READ32(ctx, addr & ~3u);
    MEM_WRITE32(ctx, addr & ~3u, (rt << s) | (mem & (0x00FFFFFFu >> (24 - s))));
}

static inline void ps2_sdl(Ctx *ctx, uint32_t addr, uint64_t rt) {
    unsigned s = (addr & 7) * 8;
    uint64_t mem = MEM_READ64(ctx, addr & ~7u);
    MEM_WRITE64(ctx, addr & ~7u, (rt >> (56 - s)) | (mem & ~(UINT64_MAX >> (56 - s))));
}

static inline void ps2_sdr(Ctx *ctx, uint32_t addr, uint64_t rt) {
    unsigned s = (addr & 7) * 8;
    uint64_t mem = MEM_READ64(ctx, addr & ~7u);
    MEM_WRITE64(ctx, addr & ~7u, (rt << s) | (mem & (0x00FFFFFFFFFFFFFFu >> (56 - s))));
}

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
