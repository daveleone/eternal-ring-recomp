# Progress

## Step 0: setup
- [x] Repository skeleton, crates, C headers, CI
- [x] ISO reader + `cargo xtask extract` with hash check
- [x] ELF reader incl. VU overlay sections
- [x] First-pass function finder, C emitter skeleton (small integer subset)
- [x] First full `extract → recomp → build` run on a real machine
  (1,718 functions, 38.6% of instructions translated; stops at
  `sq zero, 0(v0)` at 0x00100020, the first instruction of the startup code)
- [ ] Confirm `ERDATA.BIN` table units, write an unpacker

## Step 1: recompiler ← current
- [x] Branches and delay slots (incl. branch-likely), calls, tail calls, syscalls
  (53.1% of instructions translated; tests compile and run the generated C)
- [x] Full integer + 64-bit ops, HI/LO, mult/div, loads/stores incl. `lq`/`sq` and
  unaligned (81.7% translated; startup runs until `ei` (COP0) at 0x0010008C;
  93% of what is left is FPU: COP1 arithmetic and `lwc1`/`swc1`)
- [x] FPU (COP1) with PS2 operand/result clamping, denormal flushing and flags
  (98.7% translated). Rounds to nearest, while the hardware rounds toward zero.
  Left: VU0 macro ops (COP2 incl. `lqc2`/`sqc2`), MMI, COP0, `break`, `mtsab`
- [x] COP0: EI/DI, MFC0/MTC0 (Count runs at the EE clock from host time), plus
  `break` (stops with its code) and the SA register (`mfsa`/`mtsa`/`mtsab`/`mtsah`).
  ERET, TLB ops and the debug/performance counter registers stay unimplemented
- [x] MMI: every 128-bit parallel instruction, plus MADD/MADDU and the second
  multiply pipeline (MULT1, DIV1, MADD1..., HI1/LO1). The HI/LO words that
  PHMADH/PHMSBH leave undefined are kept unchanged. 411 more instructions
  (98.9% translated). Of the 2,595 left, 2,225 are VU0 (COP2, `lqc2`/`sqc2`)
  and 369 are `break 7` in branch-likely delay slots, which the delay-slot code
  does not translate yet. Startup stops at the tail call `j 0x001E6560`
  (0x001E6620): no known function starts there. It already runs on a bad stack,
  as SetupThread (syscall 60) is not implemented
- [ ] VU0 macro ops (COP2 incl. `lqc2`/`sqc2`)
- [ ] Jump tables, function-pointer discovery
- Milestone: compiles, reaches the main loop with stubbed syscalls

## Step 2: kernel and I/O replacements
## Step 3: graphics
## Step 4: audio
## Step 5: cutscenes, widescreen, frame rate, controls
