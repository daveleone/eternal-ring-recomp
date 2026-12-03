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

## Step 1: recompiler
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
- [x] Function discovery: each function is followed to the return or jump
  that nothing branches past; the code after it starts a new function, and so
  does every `j` target (this GCC only uses `j` for tail calls). 3,612 functions
  (was 1,718): 1,717 called, 48 tail called, 1,846 found after a return. Of the
  1,895 not called, 1,333 are referenced by a pointer in data or code. All 80 jump tables are
  resolved and become a C `switch`. `break` in delay slots is translated.
  2,226 instructions left: 2,225 VU0, and one `beq` in the delay slot of an
  empty function at 0x001D46DC. Startup now gets past the C++ constructors and
  stops on the kernel: syscalls 60, 61, 100, 120, 18, 22 and 122 are not
  implemented, and it loops calling syscall 122 (SifGetReg) in 0x001D4028,
  waiting for the IOP
- [ ] VU0 macro ops (COP2 incl. `lqc2`/`sqc2`)
- Milestone: compiles, reaches the main loop with stubbed syscalls

## Step 2: kernel and I/O replacements ← current
- [x] Startup syscalls: SetupThread (stack at the top of RAM, `argv` from the
  BOOT2 line of SYSTEM.CNF), SetupHeap, EndOfHeap, FlushCache, GetMemorySize.
  INTC and DMAC handlers and enable masks are recorded, not delivered yet.
  Unimplemented syscalls are logged by name. `main` now runs on a real stack;
  startup stops in the SIF setup: it reads D_STAT and the SIF0 DMA channel,
  calls SifSetDChain (120), then loops on SifGetReg (122) in 0x001D4028
- [x] SIF registers: SifGetReg/SifSetReg (122/121) on the four hardware registers
  and the kernel's 32 system registers; the IOP has always finished booting
  (SMFLAG keeps its boot bits, so a reset completes at once). SifSetDChain (120)
  does nothing. `sceSifInitCmd` gets through; startup stops in `sceSifInitRpc`
  (0x001D1BC0): it sends the IOP the RPC init command through SifSetDma (119,
  unimplemented) and loops on `sceSifGetSreg(0)` (0x001D3FE0), waiting for the
  IOP's reply
- [ ] SIF: the SDK's RPC calls replaced in Rust (hooks)
- [ ] Threads, semaphores, the vsync interrupt
## Step 3: graphics
## Step 4: audio
## Step 5: cutscenes, widescreen, frame rate, controls
