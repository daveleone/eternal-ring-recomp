/* CPU state shared between the generated C code and the Rust runtime.
 *
 * Must match crates/runtime/src/ctx.rs byte for byte. The _Static_asserts
 * below and the Rust test `layout_matches_c_header` check the same offsets;
 * change one side, change the other. */
#pragma once
#include <stddef.h>
#include <stdint.h>

typedef struct U128 {
    _Alignas(16) uint64_t lo;
    uint64_t hi;
} U128;

typedef struct Ctx {
    U128 gpr[32];
    U128 hi, lo;          /* upper halves are HI1/LO1 */
    uint32_t sa;          /* QFSRV shift amount, in bytes (0-15) */
    uint32_t pc;
    uint32_t fcr31;
    uint32_t _pad0;
    float fpr[32];
    float acc;
    uint32_t _pad1[3];
    float vf[32][4];      /* VU0 float registers (COP2 macro mode) */
    float vu_acc[4];
    uint32_t vi[16];      /* VU0 integer registers */
    float vu_q;
    float vu_p;
    float vu_i;
    uint32_t vu_r;        /* random number: 1.0-2.0, as float bits */
    uint32_t vu_status;   /* Z S U O I D, then the sticky copies (bits 6-11) */
    uint32_t vu_mac;      /* Z S U O for each lane (bits 0-3, 4-7, 8-11, 12-15) */
    uint32_t vu_clip;
    uint32_t vu_cmsar0;
    uint32_t vu_fbrst;
    uint32_t _pad2;
    uint32_t cop0[32];    /* COP0 registers; see COP0_* in ps2recomp.h */
    uint8_t *ram;         /* 32 MB main RAM */
    uint8_t *scratchpad;  /* 16 KB scratchpad */
    void *rt;             /* owning Rust Runtime, opaque here */
} Ctx;

_Static_assert(offsetof(Ctx, hi) == 512, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, lo) == 528, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, sa) == 544, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, pc) == 548, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, fcr31) == 552, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, fpr) == 560, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, acc) == 688, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vf) == 704, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vu_acc) == 1216, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vi) == 1232, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vu_q) == 1296, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vu_i) == 1304, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vu_status) == 1312, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vu_clip) == 1320, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, vu_fbrst) == 1328, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, cop0) == 1336, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, ram) == 1464, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, scratchpad) == 1472, "Ctx layout drifted from ctx.rs");
_Static_assert(offsetof(Ctx, rt) == 1480, "Ctx layout drifted from ctx.rs");
_Static_assert(sizeof(Ctx) == 1488, "Ctx layout drifted from ctx.rs");
