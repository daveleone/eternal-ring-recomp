/* Helpers for the generated C code. Hand-written; the generated files only
 * include this header. Runtime functions (rt_*) are implemented in Rust in
 * crates/runtime/src/ffi.rs. */
#pragma once
#include <math.h>
#include <string.h>
#include "ps2ctx.h"

#if defined(_MSC_VER) && !defined(__clang__)
#define restrict __restrict
#define __builtin_unreachable() __assume(0)
#endif

#define PS2_RAM_SIZE 0x02000000u

/* ---- Runtime entry points (Rust) ----
 * Static builds link the rt_* functions directly. A gamecode library built
 * with PS2RECOMP_DYNAMIC reaches them through the RtApi table the runtime
 * hands to gamecode_init. */
#ifndef PS2RECOMP_DYNAMIC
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
void rt_hook(Ctx *ctx, uint32_t index);         /* index into recomp_hooks */
_Noreturn void rt_unimplemented(Ctx *ctx, uint32_t pc, uint32_t word);
_Noreturn void rt_break(Ctx *ctx, uint32_t pc, uint32_t code);
uint32_t rt_cycles(Ctx *ctx); /* EE cycles since start (294.912 MHz), wrapping */
#else
#define PS2RT_API_VERSION 1

typedef struct RtApi {
    uint32_t version, size; /* PS2RT_API_VERSION, sizeof(RtApi) */
    uint8_t  (*read8)(Ctx *ctx, uint32_t addr);
    uint16_t (*read16)(Ctx *ctx, uint32_t addr);
    uint32_t (*read32)(Ctx *ctx, uint32_t addr);
    uint64_t (*read64)(Ctx *ctx, uint32_t addr);
    void (*write8)(Ctx *ctx, uint32_t addr, uint8_t v);
    void (*write16)(Ctx *ctx, uint32_t addr, uint16_t v);
    void (*write32)(Ctx *ctx, uint32_t addr, uint32_t v);
    void (*write64)(Ctx *ctx, uint32_t addr, uint64_t v);
    void (*read128)(Ctx *ctx, uint32_t addr, U128 *out);
    void (*write128)(Ctx *ctx, uint32_t addr, const U128 *v);
    void (*syscall)(Ctx *ctx);
    void (*call_indirect)(Ctx *ctx, uint32_t addr);
    void (*hook)(Ctx *ctx, uint32_t index);
    void (*unimplemented)(Ctx *ctx, uint32_t pc, uint32_t word); /* never returns */
    void (*brk)(Ctx *ctx, uint32_t pc, uint32_t code);           /* never returns */
    uint32_t (*cycles)(Ctx *ctx);
} RtApi;

#ifdef _WIN32
#define PS2_HIDDEN
#else
#define PS2_HIDDEN __attribute__((visibility("hidden")))
#endif
extern PS2_HIDDEN const RtApi *ps2_rt;

static inline uint8_t  rt_read8 (Ctx *ctx, uint32_t addr) { return ps2_rt->read8(ctx, addr); }
static inline uint16_t rt_read16(Ctx *ctx, uint32_t addr) { return ps2_rt->read16(ctx, addr); }
static inline uint32_t rt_read32(Ctx *ctx, uint32_t addr) { return ps2_rt->read32(ctx, addr); }
static inline uint64_t rt_read64(Ctx *ctx, uint32_t addr) { return ps2_rt->read64(ctx, addr); }
static inline void rt_write8 (Ctx *ctx, uint32_t addr, uint8_t v)  { ps2_rt->write8(ctx, addr, v); }
static inline void rt_write16(Ctx *ctx, uint32_t addr, uint16_t v) { ps2_rt->write16(ctx, addr, v); }
static inline void rt_write32(Ctx *ctx, uint32_t addr, uint32_t v) { ps2_rt->write32(ctx, addr, v); }
static inline void rt_write64(Ctx *ctx, uint32_t addr, uint64_t v) { ps2_rt->write64(ctx, addr, v); }
static inline void rt_read128(Ctx *ctx, uint32_t addr, U128 *out) { ps2_rt->read128(ctx, addr, out); }
static inline void rt_write128(Ctx *ctx, uint32_t addr, const U128 *v) { ps2_rt->write128(ctx, addr, v); }
static inline void rt_syscall(Ctx *ctx) { ps2_rt->syscall(ctx); }
static inline void rt_call_indirect(Ctx *ctx, uint32_t addr) { ps2_rt->call_indirect(ctx, addr); }
static inline void rt_hook(Ctx *ctx, uint32_t index) { ps2_rt->hook(ctx, index); }
static inline _Noreturn void rt_unimplemented(Ctx *ctx, uint32_t pc, uint32_t word) {
    ps2_rt->unimplemented(ctx, pc, word);
    __builtin_unreachable();
}
static inline _Noreturn void rt_break(Ctx *ctx, uint32_t pc, uint32_t code) {
    ps2_rt->brk(ctx, pc, code);
    __builtin_unreachable();
}
static inline uint32_t rt_cycles(Ctx *ctx) { return ps2_rt->cycles(ctx); }
#endif

/* ---- Function table exported by generated/table.c ---- */
typedef struct FuncEntry {
    uint32_t addr;
    void (*func)(Ctx *ctx);
} FuncEntry;
extern const FuncEntry recomp_funcs[];
extern const size_t recomp_func_count;

/* Functions replaced by the runtime: `name` is the runtime's implementation. */
typedef struct HookEntry {
    uint32_t addr;
    const char *name;
} HookEntry;
extern const HookEntry recomp_hooks[];
extern const size_t recomp_hook_count;

#ifdef PS2RECOMP_DYNAMIC
/* ---- What a gamecode library hands the runtime ---- */
/* A compiled VU1 program's code and block starts, in instructions; the
 * runtime interprets it, using the starts to recognise it in code memory. */
typedef struct Vu1ProgramDesc {
    uint32_t addr, len;
    const uint64_t *code;
    const uint16_t *starts;
    uint32_t start_count;
} Vu1ProgramDesc;

typedef struct GameCodeInfo {
    uint32_t version, size; /* PS2RT_API_VERSION, sizeof(GameCodeInfo) */
    const FuncEntry *funcs;
    size_t func_count;
    const HookEntry *hooks;
    size_t hook_count;
    const Vu1ProgramDesc *vu1;
    size_t vu1_count;
    const char *elf_sha256; /* of the executable this was translated from, lowercase hex */
} GameCodeInfo;

#ifdef _WIN32
#define PS2_EXPORT __declspec(dllexport)
#else
#define PS2_EXPORT __attribute__((visibility("default")))
#endif
/* NULL if `api` is not the version this library was built for. */
PS2_EXPORT const GameCodeInfo *gamecode_init(const RtApi *api);
#endif

/* ---- Registers ---- */
#define GPR64(ctx, r) ((ctx)->gpr[(r)].lo)
#define GPR32(ctx, r) ((uint32_t)(ctx)->gpr[(r)].lo)
#define SEXT32(v) ((uint64_t)(int64_t)(int32_t)(uint32_t)(v))
/* 32-bit results are sign-extended to 64 bits, as on MIPS. */
#define SET_GPR32(ctx, r, v) ((ctx)->gpr[(r)].lo = SEXT32(v))

/* ---- Memory ----
 * Use byte pointers and memcpy for unaligned accesses. Cross-region
 * transfers stay with the runtime, with the original virtual address. */
/* VU0 memories are shared by all translation units of one game library. */
extern uint32_t ps2_vu0_data[256][4];
extern uint64_t ps2_vu0_code[512];

static inline uint8_t *ps2_direct(Ctx *ctx, uint32_t a, size_t width) {
    if (width > 16) return NULL;
    if ((a & 0xC0000000u) == 0x80000000u) a &= 0x1FFFFFFFu;
    if (a <= PS2_RAM_SIZE - width) return ctx->ram + a;
    uint32_t offset = a - 0x70000000u;
    if (offset <= 0x4000u - width && ctx->scratchpad) return ctx->scratchpad + offset;
#ifdef PS2_GENERATED
    if (a - 0x11000000u <= 4096u - width) return (uint8_t *)ps2_vu0_code + (a - 0x11000000u);
    if (a - 0x11004000u <= 4096u - width) return (uint8_t *)ps2_vu0_data + (a - 0x11004000u);
#endif
    return NULL;
}

/* The runtime's fixed-width helpers require a contiguous backing slice. */
static inline int ps2_crosses_region(uint32_t a, size_t width) {
    if ((a >> 28) == 7) return (a & 0x3FFFu) > 0x4000u - width;
    uint32_t p = a & 0x1FFFFFFFu;
    return p < PS2_RAM_SIZE && p > PS2_RAM_SIZE - width;
}

/* Keep the ordinary RAM check small enough to inline at every translated
 * load/store. Aliases, scratchpad, VU memory, boundary splits and device
 * accesses still go through the full address decoder. */
#define DEFINE_MEM(bits, type, slow_read, slow_write)                               \
    static inline type ps2_read_other##bits(Ctx *ctx, uint32_t a) {                 \
        type v;                                                                     \
        uint8_t *ptr = ps2_direct(ctx, a, sizeof v);                                \
        if (ptr) memcpy(&v, ptr, sizeof v);                                         \
        else if (ps2_crosses_region(a, sizeof v)) {                                 \
            for (unsigned i = 0; i < sizeof v; ++i)                                 \
                ((uint8_t *)&v)[i] = rt_read8(ctx, a + i);                          \
        } else { slow_read; }                                                       \
        return v;                                                                   \
    }                                                                               \
    static inline void ps2_write_other##bits(Ctx *ctx, uint32_t a, type v) {        \
        uint8_t *ptr = ps2_direct(ctx, a, sizeof v);                                \
        if (ptr) memcpy(ptr, &v, sizeof v);                                         \
        else if (ps2_crosses_region(a, sizeof v)) {                                 \
            for (unsigned i = 0; i < sizeof v; ++i)                                 \
                rt_write8(ctx, a + i, ((const uint8_t *)&v)[i]);                    \
        } else { slow_write; }                                                      \
    }                                                                               \
    static inline type MEM_READ##bits(Ctx *ctx, uint32_t a) {                       \
        if (a > PS2_RAM_SIZE - sizeof(type)) return ps2_read_other##bits(ctx, a);   \
        type v;                                                                     \
        memcpy(&v, ctx->ram + a, sizeof v);                                         \
        return v;                                                                   \
    }                                                                               \
    static inline void MEM_WRITE##bits(Ctx *ctx, uint32_t a, type v) {              \
        if (a > PS2_RAM_SIZE - sizeof v) {                                          \
            ps2_write_other##bits(ctx, a, v);                                       \
            return;                                                                 \
        }                                                                           \
        memcpy(ctx->ram + a, &v, sizeof v);                                         \
    }
#define DEFINE_SCALAR(bits) DEFINE_MEM(bits, uint##bits##_t, v = rt_read##bits(ctx, a), rt_write##bits(ctx, a, v))
DEFINE_SCALAR(8)
DEFINE_SCALAR(16)
DEFINE_SCALAR(32)
DEFINE_SCALAR(64)
DEFINE_MEM(128, U128, rt_read128(ctx, a, &v), rt_write128(ctx, a, &v))
#undef DEFINE_SCALAR
#undef DEFINE_MEM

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
 * remainder and quotient. Division by zero does not trap. `pipe` 1 is the
 * second multiplier, used by MULT1, DIV1, MADD1...: it writes the upper
 * halves of HI and LO (HI1 and LO1) instead. */
static inline void ps2_set_hi_lo(Ctx *ctx, int pipe, uint32_t hi, uint32_t lo) {
    if (pipe) {
        ctx->hi.hi = SEXT32(hi);
        ctx->lo.hi = SEXT32(lo);
    } else {
        ctx->hi.lo = SEXT32(hi);
        ctx->lo.lo = SEXT32(lo);
    }
}

/* The low words of HI and LO as one 64-bit value, HI's above. */
static inline uint64_t ps2_hi_lo(const Ctx *ctx, int pipe) {
    uint32_t hi = (uint32_t)(pipe ? ctx->hi.hi : ctx->hi.lo);
    uint32_t lo = (uint32_t)(pipe ? ctx->lo.hi : ctx->lo.lo);
    return (uint64_t)hi << 32 | lo;
}

static inline void ps2_set_hi_lo64(Ctx *ctx, int pipe, uint64_t v) {
    ps2_set_hi_lo(ctx, pipe, (uint32_t)(v >> 32), (uint32_t)v);
}

static inline uint64_t ps2_signed_product(uint32_t a, uint32_t b) {
    return (uint64_t)((int64_t)(int32_t)a * (int32_t)b);
}

static inline void ps2_mult(Ctx *ctx, int pipe, uint32_t a, uint32_t b) {
    ps2_set_hi_lo64(ctx, pipe, ps2_signed_product(a, b));
}

static inline void ps2_multu(Ctx *ctx, int pipe, uint32_t a, uint32_t b) {
    ps2_set_hi_lo64(ctx, pipe, (uint64_t)a * b);
}

/* MADD and MADDU add the product to HI:LO. */
static inline void ps2_madd(Ctx *ctx, int pipe, uint32_t a, uint32_t b) {
    ps2_set_hi_lo64(ctx, pipe, ps2_hi_lo(ctx, pipe) + ps2_signed_product(a, b));
}

static inline void ps2_maddu(Ctx *ctx, int pipe, uint32_t a, uint32_t b) {
    ps2_set_hi_lo64(ctx, pipe, ps2_hi_lo(ctx, pipe) + (uint64_t)a * b);
}

/* Dividing by zero gives a quotient of -1 (1 for a negative dividend) and
 * the dividend as remainder; INT32_MIN / -1 gives INT32_MIN. */
static inline void ps2_divide(int32_t n, int32_t d, uint32_t *quotient, uint32_t *remainder) {
    if (d == 0) {
        *quotient = n < 0 ? 1u : UINT32_MAX;
        *remainder = (uint32_t)n;
    } else if (n == INT32_MIN && d == -1) {
        *quotient = (uint32_t)n;
        *remainder = 0;
    } else {
        *quotient = (uint32_t)(n / d);
        *remainder = (uint32_t)(n % d);
    }
}

static inline void ps2_div(Ctx *ctx, int pipe, uint32_t a, uint32_t b) {
    uint32_t quotient, remainder;
    ps2_divide((int32_t)a, (int32_t)b, &quotient, &remainder);
    ps2_set_hi_lo(ctx, pipe, remainder, quotient);
}

static inline void ps2_divu(Ctx *ctx, int pipe, uint32_t n, uint32_t d) {
    if (d == 0)
        ps2_set_hi_lo(ctx, pipe, n, UINT32_MAX);
    else
        ps2_set_hi_lo(ctx, pipe, n % d, n / d);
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
    if (flags) ctx->fcr31 &= ~(FCR31_I | FCR31_D | FCR31_U | FCR31_O);
    if ((u & FPU_EXPONENT) == FPU_EXPONENT) {
        if (flags) ctx->fcr31 |= FCR31_O | FCR31_SO;
        return ps2_u2f((u & FPU_SIGN) | FPU_MAX);
    }
    if ((u & FPU_EXPONENT) == 0 && (u & ~(FPU_SIGN | FPU_EXPONENT)) != 0) {
        if (flags) ctx->fcr31 |= FCR31_U | FCR31_SU;
        return ps2_u2f(u & FPU_SIGN);
    }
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
    ctx->fcr31 &= ~(FCR31_I | FCR31_D);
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
    if ((u & FPU_SIGN) && (u & ~FPU_SIGN)) ctx->fcr31 |= FCR31_I | FCR31_SI;
    if ((u & FPU_EXPONENT) == 0) return 0.0f;
    return sqrtf(fabsf(ps2_fpu_operand(f)));
}

/* fs / sqrt(ft). A zero divisor gives FLT_MAX with the sign of fs. */
static inline float ps2_rsqrt_s(Ctx *ctx, float a, float b) {
    uint32_t n = ps2_f2u(a), d = ps2_f2u(b);
    ctx->fcr31 &= ~(FCR31_I | FCR31_D);
    if ((d & FPU_SIGN) && (d & ~FPU_SIGN)) ctx->fcr31 |= FCR31_I | FCR31_SI;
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

/* MAX.S/MIN.S (and VU0's VMAX/VMINI) compare the bit patterns as integers,
 * reversed when both are negative, so every pattern is ordered and +0 > -0. */
static inline float ps2_fmax_bits(float a, float b) {
    int32_t x = (int32_t)ps2_f2u(a), y = (int32_t)ps2_f2u(b);
    int both_negative = x < 0 && y < 0;
    return ps2_u2f((uint32_t)((x > y) != both_negative ? x : y));
}

static inline float ps2_fmin_bits(float a, float b) {
    int32_t x = (int32_t)ps2_f2u(a), y = (int32_t)ps2_f2u(b);
    int both_negative = x < 0 && y < 0;
    return ps2_u2f((uint32_t)((x < y) != both_negative ? x : y));
}

static inline float ps2_max_s(Ctx *ctx, float a, float b) {
    ctx->fcr31 &= ~(FCR31_O | FCR31_U);
    return ps2_fmax_bits(a, b);
}

static inline float ps2_min_s(Ctx *ctx, float a, float b) {
    ctx->fcr31 &= ~(FCR31_O | FCR31_U);
    return ps2_fmin_bits(a, b);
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

/* ---- MMI ----
 * Parallel instructions see a 128-bit register as 2 doublewords, 4 words,
 * 8 halfwords or 16 bytes, lane 0 being the least significant (the PS2 and
 * the host are both little-endian). Each helper is named after its
 * instruction and takes rs before rt. Semantics follow the EE Core
 * Instruction Set Manual; results it leaves undefined are left unchanged. */
#if (defined(__clang__) || defined(__GNUC__)) && !defined(PS2_SCALAR)
#define PS2_SIMD 1
typedef float PS2_F4 __attribute__((vector_size(16)));
typedef uint64_t PS2_UD __attribute__((vector_size(16)));
typedef int64_t  PS2_SD __attribute__((vector_size(16)));
typedef uint32_t PS2_UW __attribute__((vector_size(16)));
typedef int32_t  PS2_SW __attribute__((vector_size(16)));
typedef uint16_t PS2_UH __attribute__((vector_size(16)));
typedef int16_t  PS2_SH __attribute__((vector_size(16)));
typedef uint8_t  PS2_UB __attribute__((vector_size(16)));
typedef int8_t   PS2_SB __attribute__((vector_size(16)));

#else
#define PS2_SIMD 0
typedef uint64_t PS2_UD[16 / sizeof(uint64_t)];
typedef int64_t PS2_SD[16 / sizeof(int64_t)];
typedef uint32_t PS2_UW[16 / sizeof(uint32_t)];
typedef int32_t PS2_SW[16 / sizeof(int32_t)];
typedef uint16_t PS2_UH[16 / sizeof(uint16_t)];
typedef int16_t PS2_SH[16 / sizeof(int16_t)];
typedef uint8_t PS2_UB[16 / sizeof(uint8_t)];
typedef int8_t PS2_SB[16 / sizeof(int8_t)];
#endif
typedef uint64_t PS2_lane_ud;
typedef int64_t PS2_lane_sd;
typedef uint32_t PS2_lane_uw;
typedef int32_t PS2_lane_sw;
typedef uint16_t PS2_lane_uh;
typedef int16_t PS2_lane_sh;
typedef uint8_t PS2_lane_ub;
typedef int8_t PS2_lane_sb;
typedef union PS2Lanes {
    U128 q;
    PS2_UD ud;
    PS2_SD sd;
    PS2_UW uw;
    PS2_SW sw;
    PS2_UH uh;
    PS2_SH sh;
    PS2_UB ub;
    PS2_SB sb;
} PS2Lanes;

static inline int64_t ps2_clamp(int64_t v, int64_t min, int64_t max) {
    return v < min ? min : v > max ? max : v;
}

/* rd = expr for each lane, where `a` is the lane of rs and `b` that of rt. */
#define PS2_LANEWISE(name, lane, expr)                                          \
    static inline U128 ps2_##name(U128 rs, U128 rt) {                           \
        PS2Lanes s = {rs}, t = {rt}, d;                                         \
        for (unsigned i = 0; i < sizeof d.lane / sizeof d.lane[0]; i++) {      \
            PS2_lane_##lane a = s.lane[i], b = t.lane[i];                       \
            d.lane[i] = (expr);                                                 \
        }                                                                       \
        return d.q;                                                             \
    }

/* rd = expr for each lane `a` of rt. */
#define PS2_LANEWISE_RT(name, lane, expr)                                       \
    static inline U128 ps2_##name(U128 rt) {                                    \
        PS2Lanes t = {rt}, d;                                                   \
        for (unsigned i = 0; i < sizeof d.lane / sizeof d.lane[0]; i++) {      \
            PS2_lane_##lane a = t.lane[i];                                      \
            d.lane[i] = (expr);                                                 \
        }                                                                       \
        return d.q;                                                             \
    }

/* rd = lanes picked by index: rt's lanes come first, then rs's. */
#if PS2_SIMD
#define PS2_PICK(dst, x, y, ...) ((dst) = __builtin_shufflevector(x, y, __VA_ARGS__))
#define PS2_WRAP(name, lane, expr)                            \
    static inline U128 ps2_##name(U128 rs, U128 rt) {         \
        PS2Lanes a = {rs}, b = {rt}, d;                       \
        d.lane = a.lane expr b.lane;                          \
        return d.q;                                            \
    }
#else
#define PS2_PICK(dst, x, y, ...) do {                         \
    const unsigned idx[] = {__VA_ARGS__};                     \
    const unsigned n = sizeof(idx) / sizeof(idx[0]);          \
    unsigned char tmp[16];                                    \
    for (unsigned j = 0; j < n; ++j)                          \
        memcpy(tmp + j * sizeof((x)[0]),                      \
            idx[j] < n ? &(x)[idx[j]] : &(y)[idx[j] - n], sizeof((x)[0])); \
    memcpy(dst, tmp, sizeof tmp);                              \
} while (0)
#define PS2_WRAP(name, lane, op) PS2_LANEWISE(name, lane, a op b)
#endif

#define PS2_SHUFFLE(name, lane, ...)                                            \
    static inline U128 ps2_##name(U128 rs, U128 rt) {                           \
        PS2Lanes s = {rs}, t = {rt}, d;                                         \
        PS2_PICK(d.lane, t.lane, s.lane, __VA_ARGS__);                          \
        return d.q;                                                             \
    }

#define PS2_SHUFFLE_RT(name, lane, ...)                                         \
    static inline U128 ps2_##name(U128 rt) {                                    \
        PS2Lanes t = {rt}, d;                                                   \
        PS2_PICK(d.lane, t.lane, t.lane, __VA_ARGS__);                          \
        return d.q;                                                             \
    }

/* Arithmetic wraps unless saturating (S: signed, U: unsigned). */
PS2_WRAP(paddw, uw, +)
PS2_WRAP(psubw, uw, -)
PS2_WRAP(paddh, uh, +)
PS2_WRAP(psubh, uh, -)
PS2_WRAP(paddb, ub, +)
PS2_WRAP(psubb, ub, -)
PS2_LANEWISE(paddsw, sw, ps2_clamp((int64_t)a + b, INT32_MIN, INT32_MAX))
PS2_LANEWISE(psubsw, sw, ps2_clamp((int64_t)a - b, INT32_MIN, INT32_MAX))
PS2_LANEWISE(paddsh, sh, ps2_clamp(a + b, INT16_MIN, INT16_MAX))
PS2_LANEWISE(psubsh, sh, ps2_clamp(a - b, INT16_MIN, INT16_MAX))
PS2_LANEWISE(paddsb, sb, ps2_clamp(a + b, INT8_MIN, INT8_MAX))
PS2_LANEWISE(psubsb, sb, ps2_clamp(a - b, INT8_MIN, INT8_MAX))
#if PS2_SIMD
/* A carry fills the sum with ones; a borrow clears the difference. */
#define PS2_UNSIGNED_SAT(suffix, lane, type)                                    \
    static inline U128 ps2_paddu##suffix(U128 rs, U128 rt) {                    \
        PS2Lanes a = {rs}, b = {rt}, d;                                        \
        d.lane = a.lane + b.lane;                                             \
        d.lane |= (type)(d.lane < a.lane);                                    \
        return d.q;                                                            \
    }                                                                          \
    static inline U128 ps2_psubu##suffix(U128 rs, U128 rt) {                    \
        PS2Lanes a = {rs}, b = {rt}, d;                                        \
        d.lane = (a.lane - b.lane) & (type)(a.lane >= b.lane);                 \
        return d.q;                                                            \
    }
PS2_UNSIGNED_SAT(w, uw, PS2_UW)
PS2_UNSIGNED_SAT(h, uh, PS2_UH)
PS2_UNSIGNED_SAT(b, ub, PS2_UB)
#undef PS2_UNSIGNED_SAT
#else
PS2_LANEWISE(padduw, uw, ps2_clamp((int64_t)a + b, 0, UINT32_MAX))
PS2_LANEWISE(psubuw, uw, ps2_clamp((int64_t)a - b, 0, UINT32_MAX))
PS2_LANEWISE(padduh, uh, ps2_clamp(a + b, 0, UINT16_MAX))
PS2_LANEWISE(psubuh, uh, ps2_clamp(a - b, 0, UINT16_MAX))
PS2_LANEWISE(paddub, ub, ps2_clamp(a + b, 0, UINT8_MAX))
PS2_LANEWISE(psubub, ub, ps2_clamp(a - b, 0, UINT8_MAX))
#endif

/* Comparisons set every bit of the lane when true. */
PS2_LANEWISE(pcgtw, sw, a > b ? -1 : 0)
PS2_LANEWISE(pcgth, sh, a > b ? -1 : 0)
PS2_LANEWISE(pcgtb, sb, a > b ? -1 : 0)
PS2_LANEWISE(pceqw, sw, a == b ? -1 : 0)
PS2_LANEWISE(pceqh, sh, a == b ? -1 : 0)
PS2_LANEWISE(pceqb, sb, a == b ? -1 : 0)
PS2_LANEWISE(pmaxw, sw, a > b ? a : b)
PS2_LANEWISE(pmaxh, sh, a > b ? a : b)
PS2_LANEWISE(pminw, sw, a < b ? a : b)
PS2_LANEWISE(pminh, sh, a < b ? a : b)

PS2_LANEWISE(pand, ud, a & b)
PS2_LANEWISE(por, ud, a | b)
PS2_LANEWISE(pxor, ud, a ^ b)
PS2_LANEWISE(pnor, ud, ~(a | b))

/* The most negative value saturates. */
PS2_LANEWISE_RT(pabsw, sw, a == INT32_MIN ? INT32_MAX : a < 0 ? -a : a)
PS2_LANEWISE_RT(pabsh, sh, a == INT16_MIN ? INT16_MAX : a < 0 ? -a : a)

/* 1-5-5-5 colours in the low halfword of each word <-> 8-8-8-8. */
PS2_LANEWISE_RT(pext5, uw, (a & 0x1Fu) << 3 | (a & 0x3E0u) << 6 | (a & 0x7C00u) << 9 | (a & 0x8000u) << 16)
PS2_LANEWISE_RT(ppac5, uw, (a >> 3 & 0x1Fu) | (a >> 6 & 0x3E0u) | (a >> 9 & 0x7C00u) | (a >> 16 & 0x8000u))

/* Halfwords 0-3 subtract, 4-7 add. */
static inline U128 ps2_padsbh(U128 rs, U128 rt) {
    PS2Lanes s = {rs}, t = {rt}, d;
    for (unsigned i = 0; i < 8; i++)
        d.uh[i] = (uint16_t)(i < 4 ? s.uh[i] - t.uh[i] : s.uh[i] + t.uh[i]);
    return d.q;
}

PS2_SHUFFLE(pextlw, uw, 0, 4, 1, 5)
PS2_SHUFFLE(pextuw, uw, 2, 6, 3, 7)
PS2_SHUFFLE(ppacw, uw, 0, 2, 4, 6)
PS2_SHUFFLE(pextlh, uh, 0, 8, 1, 9, 2, 10, 3, 11)
PS2_SHUFFLE(pextuh, uh, 4, 12, 5, 13, 6, 14, 7, 15)
PS2_SHUFFLE(ppach, uh, 0, 2, 4, 6, 8, 10, 12, 14)
PS2_SHUFFLE(pinth, uh, 0, 12, 1, 13, 2, 14, 3, 15)
PS2_SHUFFLE(pinteh, uh, 0, 8, 2, 10, 4, 12, 6, 14)
PS2_SHUFFLE(pextlb, ub, 0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23)
PS2_SHUFFLE(pextub, ub, 8, 24, 9, 25, 10, 26, 11, 27, 12, 28, 13, 29, 14, 30, 15, 31)
PS2_SHUFFLE(ppacb, ub, 0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30)
PS2_SHUFFLE(pcpyld, ud, 0, 2)
PS2_SHUFFLE(pcpyud, ud, 3, 1)
PS2_SHUFFLE_RT(pexew, uw, 2, 1, 0, 3)
PS2_SHUFFLE_RT(prot3w, uw, 1, 2, 0, 3)
PS2_SHUFFLE_RT(pexcw, uw, 0, 2, 1, 3)
PS2_SHUFFLE_RT(pexeh, uh, 2, 1, 0, 3, 6, 5, 4, 7)
PS2_SHUFFLE_RT(prevh, uh, 3, 2, 1, 0, 7, 6, 5, 4)
PS2_SHUFFLE_RT(pexch, uh, 0, 2, 1, 3, 4, 6, 5, 7)
PS2_SHUFFLE_RT(pcpyh, uh, 0, 0, 0, 0, 4, 4, 4, 4)

/* Shifts by the instruction's sa field. */
#define PS2_SHIFT(name, lane, bits, expr)                                       \
    static inline U128 ps2_##name(U128 rt, unsigned sa) {                       \
        PS2Lanes t = {rt}, d;                                                   \
        sa &= (bits) - 1;                                                       \
        for (unsigned i = 0; i < sizeof d.lane / sizeof d.lane[0]; i++) {      \
            PS2_lane_##lane a = t.lane[i];                                      \
            d.lane[i] = (expr);                                                 \
        }                                                                       \
        return d.q;                                                             \
    }
PS2_SHIFT(psllh, uh, 16, a << sa)
PS2_SHIFT(psrlh, uh, 16, a >> sa)
PS2_SHIFT(psrah, sh, 16, a >> sa)
PS2_SHIFT(psllw, uw, 32, a << sa)
PS2_SHIFT(psrlw, uw, 32, a >> sa)
PS2_SHIFT(psraw, sw, 32, a >> sa)

/* Words 0 and 2 of rt, shifted by the low 5 bits of the same words of rs;
 * each 32-bit result is sign-extended to a doubleword, as with SLLV. */
#define PS2_VARIABLE_SHIFT(name, expr)                                          \
    static inline U128 ps2_##name(U128 rs, U128 rt) {                           \
        PS2Lanes s = {rs}, t = {rt}, d;                                         \
        for (unsigned i = 0; i < 2; i++) {                                      \
            uint32_t v = t.uw[2 * i], n = s.uw[2 * i] & 31;                     \
            d.ud[i] = SEXT32(expr);                                             \
        }                                                                       \
        return d.q;                                                             \
    }
PS2_VARIABLE_SHIFT(psllvw, v << n)
PS2_VARIABLE_SHIFT(psrlvw, v >> n)
PS2_VARIABLE_SHIFT(psravw, (int32_t)v >> n)

#undef PS2_LANEWISE
#undef PS2_LANEWISE_RT
#undef PS2_SHUFFLE
#undef PS2_SHUFFLE_RT
#undef PS2_SHIFT
#undef PS2_VARIABLE_SHIFT

/* Leading bits equal to the sign bit, not counting it, of each word of the
 * low doubleword. */
static inline uint32_t ps2_leading_sign_bits(uint32_t w) {
    w ^= (uint32_t)((int32_t)w >> 31);
    if (!w) return 31u;
#if defined(__clang__) || defined(__GNUC__)
    return (uint32_t)__builtin_clz(w) - 1;
#else
    unsigned n = 0;
    while (!(w & 0x40000000u)) { w <<= 1; ++n; }
    return n;
#endif
}

static inline uint64_t ps2_plzcw(uint64_t rs) {
    return (uint64_t)ps2_leading_sign_bits((uint32_t)(rs >> 32)) << 32 | ps2_leading_sign_bits((uint32_t)rs);
}

/* The low 128 bits of rs:rt shifted right by SA bytes. */
static inline U128 ps2_qfsrv(const Ctx *ctx, U128 rs, U128 rt) {
    uint8_t bytes[32];
    U128 d;
    memcpy(bytes, &rt, sizeof rt);
    memcpy(bytes + 16, &rs, sizeof rs);
    memcpy(&d, bytes + (ctx->sa & 15), sizeof d);
    return d;
}

/* PMFHL: HI and LO interleaved, in one of five formats. */
static inline U128 ps2_pmfhl_lw(const Ctx *ctx) {
    PS2Lanes hi = {ctx->hi}, lo = {ctx->lo}, d;
    PS2_PICK(d.uw, lo.uw, hi.uw, 0, 4, 2, 6);
    return d.q;
}

static inline U128 ps2_pmfhl_uw(const Ctx *ctx) {
    PS2Lanes hi = {ctx->hi}, lo = {ctx->lo}, d;
    PS2_PICK(d.uw, lo.uw, hi.uw, 1, 5, 3, 7);
    return d.q;
}

static inline U128 ps2_pmfhl_lh(const Ctx *ctx) {
    PS2Lanes hi = {ctx->hi}, lo = {ctx->lo}, d;
    PS2_PICK(d.uh, lo.uh, hi.uh, 0, 2, 8, 10, 4, 6, 12, 14);
    return d.q;
}

/* HI:LO words 0 and 2 as 64-bit values, saturated to 32 bits and sign-extended. */
static inline U128 ps2_pmfhl_slw(const Ctx *ctx) {
    PS2Lanes d;
    for (int pipe = 0; pipe < 2; pipe++)
        d.sd[pipe] = ps2_clamp((int64_t)ps2_hi_lo(ctx, pipe), INT32_MIN, INT32_MAX);
    return d.q;
}

/* Each word of LO and HI saturated to a halfword. */
static inline U128 ps2_pmfhl_sh(const Ctx *ctx) {
    PS2Lanes hi = {ctx->hi}, lo = {ctx->lo}, d;
    int32_t words[8] = {lo.sw[0], lo.sw[1], hi.sw[0], hi.sw[1], lo.sw[2], lo.sw[3], hi.sw[2], hi.sw[3]};
    for (unsigned i = 0; i < 8; i++)
        d.sh[i] = (int16_t)ps2_clamp(words[i], INT16_MIN, INT16_MAX);
    return d.q;
}

/* LO words 0 and 2 and HI words 0 and 2 from rs words 0, 2, 1 and 3. */
static inline void ps2_pmthl_lw(Ctx *ctx, U128 rs) {
    PS2Lanes s = {rs}, hi = {ctx->hi}, lo = {ctx->lo};
    PS2_PICK(lo.uw, lo.uw, s.uw, 4, 1, 6, 3);
    PS2_PICK(hi.uw, hi.uw, s.uw, 5, 1, 7, 3);
    ctx->hi = hi.q;
    ctx->lo = lo.q;
}

/* Word multiplies use words 0 and 2 on pipelines 0 and 1, like MULT and
 * MULT1. rd gets the two 64-bit results, which is what PMFHL.LW reads. */
static inline void ps2_msub(Ctx *ctx, int pipe, uint32_t a, uint32_t b) {
    ps2_set_hi_lo64(ctx, pipe, ps2_hi_lo(ctx, pipe) - ps2_signed_product(a, b));
}

#define PS2_WORD_MULTIPLY(name, scalar)                                         \
    static inline U128 ps2_##name(Ctx *ctx, U128 rs, U128 rt) {                 \
        PS2Lanes s = {rs}, t = {rt};                                            \
        for (int pipe = 0; pipe < 2; pipe++)                                    \
            scalar(ctx, pipe, s.uw[2 * pipe], t.uw[2 * pipe]);                  \
        return ps2_pmfhl_lw(ctx);                                               \
    }
PS2_WORD_MULTIPLY(pmultw, ps2_mult)
PS2_WORD_MULTIPLY(pmultuw, ps2_multu)
PS2_WORD_MULTIPLY(pmaddw, ps2_madd)
PS2_WORD_MULTIPLY(pmadduw, ps2_maddu)
PS2_WORD_MULTIPLY(pmsubw, ps2_msub)
#undef PS2_WORD_MULTIPLY

static inline void ps2_pdivw(Ctx *ctx, U128 rs, U128 rt) {
    PS2Lanes s = {rs}, t = {rt};
    for (int pipe = 0; pipe < 2; pipe++)
        ps2_div(ctx, pipe, s.uw[2 * pipe], t.uw[2 * pipe]);
}

static inline void ps2_pdivuw(Ctx *ctx, U128 rs, U128 rt) {
    PS2Lanes s = {rs}, t = {rt};
    for (int pipe = 0; pipe < 2; pipe++)
        ps2_divu(ctx, pipe, s.uw[2 * pipe], t.uw[2 * pipe]);
}

/* Each word of rs divided by halfword 0 of rt: quotients to LO, remainders to HI. */
static inline void ps2_pdivbw(Ctx *ctx, U128 rs, U128 rt) {
    PS2Lanes s = {rs}, t = {rt}, hi, lo;
    for (unsigned i = 0; i < 4; i++) {
        uint32_t quotient, remainder;
        ps2_divide(s.sw[i], t.sh[0], &quotient, &remainder);
        lo.uw[i] = quotient;
        hi.uw[i] = remainder;
    }
    ctx->hi = hi.q;
    ctx->lo = lo.q;
}

/* PMULTH, PMADDH and PMSUBH (`accumulate` 0, 1 and -1): the eight halfword
 * products go, in order, to LO words 0-1, HI words 0-1, LO words 2-3 and HI
 * words 2-3. rd gets LO word 0, HI word 0, LO word 2 and HI word 2. */
static inline U128 ps2_halfword_multiply(Ctx *ctx, U128 rs, U128 rt, int accumulate) {
    PS2Lanes s = {rs}, t = {rt}, hl[2] = {{ctx->lo}, {ctx->hi}};
    for (unsigned i = 0; i < 8; i++) {
        PS2Lanes *reg = &hl[i / 2 % 2];
        unsigned w = i / 4 * 2 + i % 2;
        uint32_t product = (uint32_t)(s.sh[i] * t.sh[i]);
        reg->uw[w] = accumulate == 0 ? product : accumulate > 0 ? reg->uw[w] + product : reg->uw[w] - product;
    }
    ctx->lo = hl[0].q;
    ctx->hi = hl[1].q;
    return ps2_pmfhl_lw(ctx);
}

static inline U128 ps2_pmulth(Ctx *ctx, U128 rs, U128 rt) { return ps2_halfword_multiply(ctx, rs, rt, 0); }
static inline U128 ps2_pmaddh(Ctx *ctx, U128 rs, U128 rt) { return ps2_halfword_multiply(ctx, rs, rt, 1); }
static inline U128 ps2_pmsubh(Ctx *ctx, U128 rs, U128 rt) { return ps2_halfword_multiply(ctx, rs, rt, -1); }

/* PHMADH and PHMSBH: for each pair of halfwords, the upper product plus (or
 * minus) the lower one, to LO word 0, HI word 0, LO word 2 and HI word 2,
 * which is also rd. The odd words of HI and LO are undefined. */
static inline U128 ps2_halfword_pairs(Ctx *ctx, U128 rs, U128 rt, int subtract) {
    PS2Lanes s = {rs}, t = {rt}, hl[2] = {{ctx->lo}, {ctx->hi}};
    for (unsigned pair = 0; pair < 4; pair++) {
        uint32_t lower = (uint32_t)(s.sh[2 * pair] * t.sh[2 * pair]);
        uint32_t upper = (uint32_t)(s.sh[2 * pair + 1] * t.sh[2 * pair + 1]);
        hl[pair % 2].uw[pair / 2 * 2] = subtract ? upper - lower : upper + lower;
    }
    ctx->lo = hl[0].q;
    ctx->hi = hl[1].q;
    return ps2_pmfhl_lw(ctx);
}

static inline U128 ps2_phmadh(Ctx *ctx, U128 rs, U128 rt) { return ps2_halfword_pairs(ctx, rs, rt, 0); }
static inline U128 ps2_phmsbh(Ctx *ctx, U128 rs, U128 rt) { return ps2_halfword_pairs(ctx, rs, rt, 1); }

static inline void ps2_vu0_transfer(Ctx *ctx, unsigned vi, unsigned vf, unsigned mask, int store) {
    unsigned addr = vi ? ctx->vi[vi] : 0;
    uint32_t *data = ps2_vu0_data[addr & 255];
    for (unsigned i = 0; i < 4; ++i) {
        if (!(mask & (8u >> i))) continue;
        if (store) data[i] = ps2_f2u(ctx->vf[vf][i]);
        else if (vf) ctx->vf[vf][i] = ps2_u2f(data[i]);
    }
    if (vi) ctx->vi[vi] = (addr + 1) & 0xFFFFu;
}

/* ---- VU0 macro mode (COP2) ----
 * The EE runs VU0 instructions one at a time as coprocessor 2. A VF register
 * is 4 floats, x, y, z, w; `mask` is an instruction's dest field (x = 8 ...
 * w = 1) and only those lanes are written. VF0 is (0, 0, 0, 1) and ignores
 * writes. Floats follow the FPU's rules: denormal operands read as 0,
 * infinities and NaNs as +/-FLT_MAX, and results are flushed and clamped;
 * this rounds to nearest where the hardware truncates. Arithmetic (ADD, SUB,
 * MUL, MADD, MSUB and their ACC, broadcast, Q and I forms, OPMULA, OPMSUB)
 * sets the MAC flags of the lanes it writes, clears those of the others, and
 * sets status Z, S, U, O from them. Every lane is computed before any is
 * written, so a destination may also be a source. Results are available at
 * once: VWAITQ and the VNOPs that wait for flags do nothing. Semantics follow
 * the PCSX2 interpreter. */
#define VU_STATUS_I      0x010u
#define VU_STATUS_D      0x020u
#define VU_STATUS_STICKY 0xFC0u /* ZS SS US OS IS DS, the only bits CTC2 writes */

typedef struct PS2Vec {
    float f[4];
} PS2Vec;

enum { PS2_VU_ADD, PS2_VU_SUB, PS2_VU_MUL, PS2_VU_MADD, PS2_VU_MSUB };

static inline PS2Vec ps2_vf(const Ctx *ctx, unsigned r) {
    PS2Vec v;
    memcpy(v.f, ctx->vf[r], sizeof v.f);
    return v;
}

/* The bits of a VF register, for LQC2/SQC2 and QMFC2/QMTC2. */
static inline U128 ps2_vf128(const Ctx *ctx, unsigned r) {
    U128 q;
    memcpy(&q, ctx->vf[r], sizeof q);
    return q;
}

static inline void ps2_set_vf128(Ctx *ctx, unsigned r, U128 q) {
    memcpy(ctx->vf[r], &q, sizeof q);
}

/* One value in every lane: a broadcast lane of ft, Q or I. */
static inline PS2Vec ps2_vu_bc(float f) {
    PS2Vec v = {{f, f, f, f}};
    return v;
}

/* (y, z, x) and (z, x, y), the operands of OPMULA and OPMSUB, which make a
 * cross product; w is left in place. */
static inline PS2Vec ps2_vu_yzx(PS2Vec v) {
    PS2Vec r = {{v.f[1], v.f[2], v.f[0], v.f[3]}};
    return r;
}

static inline PS2Vec ps2_vu_zxy(PS2Vec v) {
    PS2Vec r = {{v.f[2], v.f[0], v.f[1], v.f[3]}};
    return r;
}

/* Writes the lanes in `mask`. NULL (a write to VF0) writes nothing. */
static inline void ps2_vu_store(float *dest, unsigned mask, PS2Vec v) {
    if (!dest) return;
    for (unsigned i = 0; i < 4; i++)
        if (mask & (8u >> i)) dest[i] = v.f[i];
}

/* Flushes and clamps a result, adding the flags of `lane` to *mac: zero,
 * sign, underflow and overflow in bits 0-3, 4-7, 8-11 and 12-15, x being
 * the highest bit of each group. A flushed denormal is zero and underflow;
 * a result too small even for a denormal is already 0 here, and sets only
 * zero where the hardware would also set underflow. */
static inline float ps2_vu_result(uint32_t *mac, unsigned lane, float f) {
    uint32_t u = ps2_f2u(f), bit = 8u >> lane;
    if (u & FPU_SIGN) *mac |= bit << 4;
    switch (u & FPU_EXPONENT) {
    case 0:
        *mac |= (u & ~FPU_SIGN) ? bit | bit << 8 : bit;
        return ps2_u2f(u & FPU_SIGN);
    case FPU_EXPONENT:
        *mac |= bit << 12;
        return ps2_u2f((u & FPU_SIGN) | FPU_MAX);
    default:
        return f;
    }
}

/* Status Z, S, U, O are set if any lane has the flag, and are also ORed
 * into their sticky copies; I, D and their sticky copies are kept. */
static inline void ps2_vu_set_mac(Ctx *ctx, uint32_t mac) {
    uint32_t flags = 0;
    for (unsigned i = 0; i < 4; i++)
        if (mac & (0xFu << 4 * i)) flags |= 1u << i;
    ctx->vu_mac = mac;
    ctx->vu_status = (ctx->vu_status & 0xFF0u) | flags | flags << 6;
}

#if PS2_SIMD
/* Clamp all four operands by exponent bits. Keep the sign of flushed
 * subnormals and saturate both infinities and NaNs before arithmetic. */
static inline PS2_F4 ps2_vu_operand4(const float *src) {
    PS2_UW u;
    memcpy(&u, src, sizeof u);
    PS2_UW exp = u & FPU_EXPONENT;
    PS2_UW zero = (PS2_UW)(exp == 0);
    PS2_UW huge = (PS2_UW)(exp == FPU_EXPONENT);
    PS2_UW bits = (u & (~(zero | huge) | FPU_SIGN)) | (huge & FPU_MAX);
    return (PS2_F4)bits;
}
#endif

/* dest = s op t; for MADD and MSUB, dest = ACC + s * t or ACC - s * t. */
static inline void ps2_vu_fmac(Ctx *ctx, float *dest, unsigned mask, int op, PS2Vec s, PS2Vec t) {
    PS2Vec r = {{0}};
    uint32_t mac = 0;
#if PS2_SIMD
    PS2_F4 a = ps2_vu_operand4(s.f), b = ps2_vu_operand4(t.f), result;
    switch (op) {
    case PS2_VU_ADD: result = a + b; break;
    case PS2_VU_SUB: result = a - b; break;
    case PS2_VU_MUL: result = a * b; break;
    default: {
        PS2_F4 acc = ps2_vu_operand4(ctx->vu_acc);
        PS2_F4 product = a * b;
        result = op == PS2_VU_MADD ? acc + product : acc - product;
    }
    }
    PS2_UW u = (PS2_UW)result;
    PS2_UW exp = u & FPU_EXPONENT;
    PS2_UW zero = (PS2_UW)(exp == 0);
    PS2_UW huge = (PS2_UW)(exp == FPU_EXPONENT);
    PS2_UW under = zero & (PS2_UW)((u & ~FPU_SIGN) != 0);
    PS2_UW sign = (PS2_UW)((PS2_SW)u < 0);
    /* Each lane owns one bit in each nibble of MAC. Mask before
     * deriving status so inactive lanes never raise sticky flags. */
    PS2_UW flags = (zero & (PS2_UW){8, 4, 2, 1})
                 | (sign & (PS2_UW){128, 64, 32, 16})
                 | (under & (PS2_UW){2048, 1024, 512, 256})
                 | (huge & (PS2_UW){32768, 16384, 8192, 4096});
    mac = (flags[0] | flags[1] | flags[2] | flags[3]) & (mask * 0x1111u);
    PS2_UW bits = (u & (~(zero | huge) | FPU_SIGN)) | (huge & FPU_MAX);
    memcpy(r.f, &bits, sizeof bits);
#else
    for (unsigned i = 0; i < 4; i++) {
        if (!(mask & (8u >> i))) continue;
        float a = ps2_fpu_operand(s.f[i]), b = ps2_fpu_operand(t.f[i]), f;
        switch (op) {
        case PS2_VU_ADD: f = a + b; break;
        case PS2_VU_SUB: f = a - b; break;
        case PS2_VU_MUL: f = a * b; break;
        default: {
            /* Separate statements keep the compiler from fusing them. */
            float product = a * b;
            float acc = ps2_fpu_operand(ctx->vu_acc[i]);
            f = op == PS2_VU_MADD ? acc + product : acc - product;
        }
        }
        r.f[i] = ps2_vu_result(&mac, i, f);
    }
#endif
    ps2_vu_store(dest, mask, r);
    ps2_vu_set_mac(ctx, mac);
}

static inline PS2Vec ps2_vu_max(PS2Vec s, PS2Vec t) {
    for (unsigned i = 0; i < 4; i++) s.f[i] = ps2_fmax_bits(s.f[i], t.f[i]);
    return s;
}

static inline PS2Vec ps2_vu_min(PS2Vec s, PS2Vec t) {
    for (unsigned i = 0; i < 4; i++) s.f[i] = ps2_fmin_bits(s.f[i], t.f[i]);
    return s;
}

static inline PS2Vec ps2_vu_abs(PS2Vec v) {
    for (unsigned i = 0; i < 4; i++) v.f[i] = ps2_u2f(ps2_f2u(ps2_fpu_operand(v.f[i])) & ~FPU_SIGN);
    return v;
}

/* MR32: rotated one lane: (y, z, w, x). */
static inline PS2Vec ps2_vu_mr32(PS2Vec v) {
    PS2Vec r = {{v.f[1], v.f[2], v.f[3], v.f[0]}};
    return r;
}

/* FTOI0/4/12/15: to fixed point with `scale` = 2^(fraction bits), truncated;
 * 2^31 and over saturate. */
static inline PS2Vec ps2_vu_ftoi(PS2Vec v, float scale) {
    for (unsigned i = 0; i < 4; i++) v.f[i] = ps2_cvt_w_s(ps2_fpu_operand(v.f[i]) * scale);
    return v;
}

/* ITOF0/4/12/15: from fixed point, `scale` = 2^-(fraction bits). */
static inline PS2Vec ps2_vu_itof(PS2Vec v, float scale) {
    for (unsigned i = 0; i < 4; i++) v.f[i] = (float)(int32_t)ps2_f2u(v.f[i]) * scale;
    return v;
}

/* Sets status I or D and its sticky copy. */
static inline void ps2_vu_flag(Ctx *ctx, uint32_t flag) {
    ctx->vu_status |= flag | flag << 6;
}

/* DIV: Q = fs / ft. A zero divisor gives +/-FLT_MAX and sets D, or I for 0/0. */
static inline void ps2_vu_div(Ctx *ctx, float fs, float ft) {
    float n = ps2_fpu_operand(fs), d = ps2_fpu_operand(ft);
    ctx->vu_status &= ~(VU_STATUS_I | VU_STATUS_D);
    if (d == 0.0f) {
        ps2_vu_flag(ctx, n == 0.0f ? VU_STATUS_I : VU_STATUS_D);
        ctx->vu_q = ps2_u2f(((ps2_f2u(fs) ^ ps2_f2u(ft)) & FPU_SIGN) | FPU_MAX);
        return;
    }
    ctx->vu_q = ps2_fpu_operand(n / d);
}

/* SQRT: Q = sqrt(|ft|); a negative operand sets I. */
static inline void ps2_vu_sqrt(Ctx *ctx, float ft) {
    float x = ps2_fpu_operand(ft);
    ctx->vu_status &= ~(VU_STATUS_I | VU_STATUS_D);
    if (x < 0.0f) ps2_vu_flag(ctx, VU_STATUS_I);
    ctx->vu_q = ps2_fpu_operand(sqrtf(fabsf(x)));
}

/* RSQRT: Q = fs / sqrt(|ft|). A negative ft sets I; a zero one sets D and
 * gives +/-FLT_MAX, or +/-0 with I as well for 0/0. */
static inline void ps2_vu_rsqrt(Ctx *ctx, float fs, float ft) {
    float n = ps2_fpu_operand(fs), d = ps2_fpu_operand(ft);
    uint32_t sign = (ps2_f2u(fs) ^ ps2_f2u(ft)) & FPU_SIGN;
    ctx->vu_status &= ~(VU_STATUS_I | VU_STATUS_D);
    if (d == 0.0f) {
        ps2_vu_flag(ctx, n == 0.0f ? VU_STATUS_I | VU_STATUS_D : VU_STATUS_D);
        ctx->vu_q = ps2_u2f(n == 0.0f ? sign : sign | FPU_MAX);
        return;
    }
    if (d < 0.0f) ps2_vu_flag(ctx, VU_STATUS_I);
    float root = sqrtf(fabsf(d));
    ctx->vu_q = ps2_fpu_operand(n / root);
}

/* VU0 calls start at a pair address in CMSAR0. Execute straight-line FMAC
 * programs synchronously. Reject unsupported pairs before changing state. */
static inline void ps2_vcall(Ctx *ctx, unsigned pc) {
    int ending = 0;
    for (unsigned left = 512; left; --left, ++pc) {
        uint64_t pair = ps2_vu0_code[pc & 511];
        uint32_t upper = (uint32_t)(pair >> 32), lower = (uint32_t)pair;
        unsigned fd = (upper >> 6) & 31, fs = (upper >> 11) & 31, ft = (upper >> 16) & 31;
        unsigned op = upper & 63, mask = (upper >> 21) & 15;
        if (!(upper & 0x80000000u) && lower != 0x8000033Cu)
            rt_unimplemented(ctx, 0x11000000u + (pc & 511) * 8, lower);
        if ((upper & 0x7FF) != 0x2FF) {
            PS2Vec t = ps2_vf(ctx, ft);
            int kind;
            if (op < 16 || (op >= 24 && op < 28)) {
                static const int ops[] = {PS2_VU_ADD, PS2_VU_SUB, PS2_VU_MADD, PS2_VU_MSUB};
                kind = op < 16 ? ops[op >> 2] : PS2_VU_MUL;
                t = ps2_vu_bc(t.f[op & 3]);
            } else {
                switch (op) {
                case 0x28: kind = PS2_VU_ADD; break;
                case 0x29: kind = PS2_VU_MADD; break;
                case 0x2A: kind = PS2_VU_MUL; break;
                case 0x2C: kind = PS2_VU_SUB; break;
                case 0x2D: kind = PS2_VU_MSUB; break;
                default: rt_unimplemented(ctx, 0x11000004u + (pc & 511) * 8, upper);
                }
            }
            ps2_vu_fmac(ctx, fd ? ctx->vf[fd] : NULL, mask, kind, ps2_vf(ctx, fs), t);
        }
        if (upper & 0x80000000u) ctx->vu_i = ps2_u2f(lower);
        if (ending) return;
        ending = (upper & 0x40000000u) != 0;
    }
    rt_unimplemented(ctx, 0x11000000u + (pc & 511) * 8, 0);
}
