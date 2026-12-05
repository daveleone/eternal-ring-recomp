# Architecture

```
your ISO ──xtask extract──► game/            (SLUS_200.15, IRX modules, ERDATA.BIN, videos)
game/SLUS_200.15 + config ──recomp──► generated/*.c, generated/vu1.rs
generated/*.c ──clang──┐
generated/vu1.rs ──────┤
crates/runtime (Rust) ─┴─► eternal-ring executable
```

## The recompiler (`crates/recomp`)

1. **Analysis** finds function boundaries. Starts come from JAL targets, the
   entry point and the config; each function is then followed to the return or
   jump that nothing branches past, and the code after it starts a new function
   (reached by a pointer or a tail call), as does every `j` target. Jump tables
   are found by running the code before each `jr` with symbolic values; the
   config can add any the analysis misses.
2. **Codegen** turns each function into `void f_XXXXXXXX(Ctx *ctx)`, one C label
   per instruction. Instructions it cannot translate yet become
   `rt_unimplemented(ctx, pc, word)`, so the output always compiles and the
   runtime names the next instruction to implement.
3. `generated/table.c` lists every function, sorted by address, for indirect calls.
4. **VU1 programs** are taken from the MPG packets the game uploads at startup
   and written to `generated/vu1.rs`, a block for each place a run can start:
   the program's start, branch targets, and the pair after a branch or an end.
   Each pair is a call to the interpreter's own code with the pair decoded at
   compile time, so rustc keeps only what that pair does. A block runs to its
   branch or end, and the next one is found by its address.

## The boundary between C and Rust

- All CPU state lives in `Ctx` (`crates/runtime/src/ctx.rs` = `include/ps2ctx.h`).
  Both sides check the layout.
- RAM accesses below 32 MB are done inline in C against `ctx->ram`.
- Everything else calls `rt_*` functions exported by `crates/runtime/src/ffi.rs`:
  other memory regions and hardware registers, syscalls, indirect calls,
  `break` traps and the clock behind the COP0 Count register.

## The runtime (`crates/runtime`)

| Module | Job | Approach |
|---|---|---|
| `mem` | EE memory map | RAM + scratchpad; implemented hardware registers are routed to their devices first |
| `kernel` | EE kernel syscalls | Reimplemented in Rust (threads, semaphores, interrupt handlers) |
| `intc` | Interrupt controller | Interrupts taken when translated code enters the runtime; handlers run like the kernel's |
| `video` | Vertical blank timing, GS CSR | Host clock at the TV standard's field rate |
| `dmac`, `vif`, `gif` | Data paths to the vector units and GS | Run instantly when started; VIF1 fills VU1's memories, as much of a code's data at a time as a transfer holds, starts its programs, passes DIRECT data on, and reads GS memory back when FDR turns it around |
| `vu` | VU1 microprograms (4 of them) | Compiled by recomp, and run that way while code memory holds them; otherwise an interpreter of instruction pairs decoded as they are loaded. No pipeline; XGKICK feeds GIF path 1 |
| `gs` | Graphics | Local memory, transfers, a `wgpu` hardware GS renderer (`gs::gpu`, integer scaling `1×–4×`, MSAA/FXAA) and a multithreaded software rasterizer fallback (`ER_SW_GS=1`). The window, overlays and FXAA pass live in `crates/game` |
| `sif` | I/O processor services | Reimplemented: disc reads, controllers, memory card. Keyboard and gamepad (gilrs) input is read in `crates/game`. Module loads and the IOP heap go to `iop` |
| `iop` | I/O processor, for sound | The game's own sound modules on an R3000A interpreter, linked as the IOP's loader links them; the kernel they call (threads, interrupts, timers, memory, SIF RPC) is written in Rust. Runs in step with the host clock at each vblank, and when the game calls one of its servers |
| `audio` | Music, sound effects, voice | 2-core, 48-voice SPU2 (ADPCM, Gaussian interpolation, ADSR, volume sweeps, auto-DMA streaming, 24 kHz hardware reverb) clocked at 48 kHz from `iop`; output through cpal in `crates/game` |
| `fmv` | .PSS cutscenes | Hooked in `runtime::fmv`; `formats::pss` demuxes the `SShd`/`SSbd` PCM audio and `crates/game/src/fmv.rs` decodes MPEG-2 video with `ffmpeg` into the window + `cpal` buffer |

## Why C output

Translated code is ~600k instructions of flat register shuffling. rustc is
slow on code shaped like that, and Rust's checks add nothing there. clang (not
MSVC) because of 128-bit integers and vector extensions.

## Rules

- Game-specific facts live in `config/`, not in code.
- Nothing derived from the disc is committed: `game/` and `generated/` are ignored.
- CI builds and tests without any game data.
