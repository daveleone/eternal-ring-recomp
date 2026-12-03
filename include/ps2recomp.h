/* Helpers for the generated C code. Hand-written; the generated files only
 * include this header. Runtime functions (rt_*) are implemented in Rust in
 * crates/runtime/src/ffi.rs. */
#pragma once
#include <math.h>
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
_Noreturn void rt_break(Ctx *ctx, uint32_t pc, uint32_t code);
uint32_t rt_cycles(Ctx *ctx); /* EE cycles since start (294.912 MHz), wrapping */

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

/* ---- COP0 ----
 * Registers live in ctx->cop0. EI/DI only flip Status.EIE (privilege is not
 * modelled); the runtime checks it before delivering an interrupt. Count is
 * derived from host time: ctx->cop0[COP0_COUNT] holds the offset that MTC0
 * sets. The debug and performance counter registers are not supported. */
#define COP0_COUNT  9
#define COP0_STATUS 12
#define COP0_PRID   15
#define STATUS_EIE  (1u << 16)

static inline uint32_t ps2_mfc0_count(Ctx *ctx) {
    return ctx->cop0[COP0_COUNT] + rt_cycles(ctx);
}

static inline void ps2_mtc0_count(Ctx *ctx, uint32_t v) {
    ctx->cop0[COP0_COUNT] = v - rt_cycles(ctx);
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
 * The PS2 FPU is not IEEE 754. Operands with a zero exponent (denormals) read
 * as zero and those with a maximum exponent (infinity, NaN) as +/-FLT_MAX;
 * results are flushed and clamped the same way. Semantics follow the PCSX2
 * interpreter. Arithmetic rounds to nearest here, while the hardware rounds
 * toward zero, so the last bit can differ. */
#define FCR31_C  (1u << 23) /* condition, tested by BC1T/BC1F */
#define FCR31_I  (1u << 17) /* invalid operation */
#define FCR31_D  (1u << 16) /* division by zero */
#define FCR31_O  (1u << 15) /* overflow */
#define FCR31_U  (1u << 14) /* underflow */
#define FCR31_SI (1u << 6)  /* sticky I, D, O, U */
#define FCR31_SD (1u << 5)
#define FCR31_SO (1u << 4)
#define FCR31_SU (1u << 3)
#define FPU_FCR0 0x2E30u    /* implementation and revision, read by CFC1 */

#define FPU_SIGN 0x80000000u
#define FPU_EXPONENT 0x7F800000u
#define FPU_MAX 0x7F7FFFFFu

static inline uint32_t ps2_f2u(float f) {
    uint32_t u;
    memcpy(&u, &f, sizeof u);
    return u;
}

static inline float ps2_u2f(uint32_t u) {
    float f;
    memcpy(&f, &u, sizeof f);
    return f;
}

static inline float ps2_fpu_operand(float f) {
    uint32_t u = ps2_f2u(f);
    switch (u & FPU_EXPONENT) {
    case 0:
        return ps2_u2f(u & FPU_SIGN);
    case FPU_EXPONENT:
        return ps2_u2f((u & FPU_SIGN) | FPU_MAX);
    default:
        return f;
    }
}

/* With `flags`, overflow and underflow set O/SO and U/SU, and clear O and U
 * when they do not happen. */
static inline float ps2_fpu_result(Ctx *ctx, float f, int flags) {
    uint32_t u = ps2_f2u(f);
    if ((u & ~FPU_SIGN) == FPU_EXPONENT) {
        if (flags) ctx->fcr31 |= FCR31_O | FCR31_SO;
        return ps2_u2f((u & FPU_SIGN) | FPU_MAX);
    }
    if (flags) ctx->fcr31 &= ~FCR31_O;
    if ((u & FPU_EXPONENT) == 0 && (u & ~(FPU_SIGN | FPU_EXPONENT)) != 0) {
        if (flags) ctx->fcr31 |= FCR31_U | FCR31_SU;
        return ps2_u2f(u & FPU_SIGN);
    }
    if (flags) ctx->fcr31 &= ~FCR31_U;
    return f;
}

static inline float ps2_add_s(Ctx *ctx, float a, float b) {
    return ps2_fpu_result(ctx, ps2_fpu_operand(a) + ps2_fpu_operand(b), 1);
}

static inline float ps2_sub_s(Ctx *ctx, float a, float b) {
    return ps2_fpu_result(ctx, ps2_fpu_operand(a) - ps2_fpu_operand(b), 1);
}

static inline float ps2_mul_s(Ctx *ctx, float a, float b) {
    return ps2_fpu_result(ctx, ps2_fpu_operand(a) * ps2_fpu_operand(b), 1);
}

/* Separate statements keep the compiler from fusing the multiply and add. */
static inline float ps2_madd_s(Ctx *ctx, float a, float b) {
    float product = ps2_fpu_operand(ps2_fpu_operand(a) * ps2_fpu_operand(b));
    return ps2_fpu_result(ctx, ps2_fpu_operand(ctx->acc) + product, 1);
}

static inline float ps2_msub_s(Ctx *ctx, float a, float b) {
    float product = ps2_fpu_operand(ps2_fpu_operand(a) * ps2_fpu_operand(b));
    return ps2_fpu_result(ctx, ps2_fpu_operand(ctx->acc) - product, 1);
}

/* Unlike MADD.S/MSUB.S, the accumulating forms do not convert ACC or the product. */
static inline float ps2_madda_s(Ctx *ctx, float a, float b) {
    float product = ps2_fpu_operand(a) * ps2_fpu_operand(b);
    return ps2_fpu_result(ctx, ctx->acc + product, 1);
}

static inline float ps2_msuba_s(Ctx *ctx, float a, float b) {
    float product = ps2_fpu_operand(a) * ps2_fpu_operand(b);
    return ps2_fpu_result(ctx, ctx->acc - product, 1);
}

/* A zero or denormal divisor gives +/-FLT_MAX and sets D, or I for 0/0. */
static inline float ps2_div_s(Ctx *ctx, float a, float b) {
    uint32_t n = ps2_f2u(a), d = ps2_f2u(b);
    if ((d & FPU_EXPONENT) == 0) {
        ctx->fcr31 |= (n & FPU_EXPONENT) == 0 ? FCR31_I | FCR31_SI : FCR31_D | FCR31_SD;
        return ps2_u2f(((n ^ d) & FPU_SIGN) | FPU_MAX);
    }
    return ps2_fpu_result(ctx, ps2_fpu_operand(a) / ps2_fpu_operand(b), 0);
}

/* A negative operand sets I and uses its magnitude. */
static inline float ps2_sqrt_s(Ctx *ctx, float f) {
    uint32_t u = ps2_f2u(f);
    ctx->fcr31 &= ~(FCR31_I | FCR31_D);
    if (u & FPU_SIGN) ctx->fcr31 |= FCR31_I | FCR31_SI;
    if ((u & FPU_EXPONENT) == 0) return 0.0f;
    return sqrtf(fabsf(ps2_fpu_operand(f)));
}

/* fs / sqrt(ft). A zero divisor gives FLT_MAX with the sign of fs. */
static inline float ps2_rsqrt_s(Ctx *ctx, float a, float b) {
    uint32_t n = ps2_f2u(a), d = ps2_f2u(b);
    ctx->fcr31 &= ~(FCR31_I | FCR31_D);
    if (d & FPU_SIGN) ctx->fcr31 |= FCR31_I | FCR31_SI;
    if ((d & FPU_EXPONENT) == 0) {
        ctx->fcr31 |= (n & FPU_EXPONENT) == 0 ? FCR31_I | FCR31_SI : FCR31_D | FCR31_SD;
        return ps2_u2f((n & FPU_SIGN) | FPU_MAX);
    }
    float root = sqrtf(fabsf(ps2_fpu_operand(b)));
    return ps2_fpu_result(ctx, ps2_fpu_operand(a) / root, 0);
}

static inline float ps2_abs_s(Ctx *ctx, float f) {
    ctx->fcr31 &= ~(FCR31_O | FCR31_U);
    return ps2_u2f(ps2_f2u(f) & ~FPU_SIGN);
}

static inline float ps2_neg_s(Ctx *ctx, float f) {
    ctx->fcr31 &= ~(FCR31_O | FCR31_U);
    return ps2_u2f(ps2_f2u(f) ^ FPU_SIGN);
}

/* MAX.S/MIN.S compare the bit patterns as integers, reversed when both are
 * negative, so every pattern is ordered and +0 > -0. */
static inline float ps2_max_s(Ctx *ctx, float a, float b) {
    int32_t x = (int32_t)ps2_f2u(a), y = (int32_t)ps2_f2u(b);
    ctx->fcr31 &= ~(FCR31_O | FCR31_U);
    int both_negative = x < 0 && y < 0;
    return ps2_u2f((uint32_t)((x > y) != both_negative ? x : y));
}

static inline float ps2_min_s(Ctx *ctx, float a, float b) {
    int32_t x = (int32_t)ps2_f2u(a), y = (int32_t)ps2_f2u(b);
    ctx->fcr31 &= ~(FCR31_O | FCR31_U);
    int both_negative = x < 0 && y < 0;
    return ps2_u2f((uint32_t)((x < y) != both_negative ? x : y));
}

static inline void ps2_fpu_condition(Ctx *ctx, int condition) {
    if (condition)
        ctx->fcr31 |= FCR31_C;
    else
        ctx->fcr31 &= ~FCR31_C;
}

static inline void ps2_c_eq_s(Ctx *ctx, float a, float b) {
    ps2_fpu_condition(ctx, ps2_fpu_operand(a) == ps2_fpu_operand(b));
}

static inline void ps2_c_lt_s(Ctx *ctx, float a, float b) {
    ps2_fpu_condition(ctx, ps2_fpu_operand(a) < ps2_fpu_operand(b));
}

static inline void ps2_c_le_s(Ctx *ctx, float a, float b) {
    ps2_fpu_condition(ctx, ps2_fpu_operand(a) <= ps2_fpu_operand(b));
}

/* The source register holds the bits of a 32-bit integer. */
static inline float ps2_cvt_s_w(float f) {
    return (float)(int32_t)ps2_f2u(f);
}

/* Truncates; magnitudes of 2^31 and above, infinities and NaNs saturate. */
static inline float ps2_cvt_w_s(float f) {
    uint32_t u = ps2_f2u(f);
    int32_t w;
    if ((u & FPU_EXPONENT) <= 0x4E800000u)
        w = (int32_t)f;
    else
        w = (u & FPU_SIGN) ? INT32_MIN : INT32_MAX;
    return ps2_u2f((uint32_t)w);
}

/* CFC1 of FCR31 keeps only the flags; bits 24 and 0 always read as set. */
static inline uint32_t ps2_read_fcr31(const Ctx *ctx) {
    return (ctx->fcr31 & 0x0083C078u) | 0x01000001u;
}
