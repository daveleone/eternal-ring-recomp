# Progress

## Step 0: setup
- [x] Repository skeleton, crates, C headers, CI
- [x] ISO reader + `cargo xtask extract` with hash check
- [x] ELF reader incl. VU overlay sections
- [x] First-pass function finder, C emitter skeleton (small integer subset)
- [x] First full `extract → recomp → build` run on a real machine
  (1,718 functions, 38.6% of instructions translated; stops at
  `sq zero, 0(v0)` at 0x00100020, the first instruction of the startup code)
- [x] Confirm `ERDATA.BIN` table units: sectors, after a 16-sector header (see findings)
- [x] `ERDATA.BIN` unpacker: `cargo xtask unpack [dir]` (469 entries, `NNNN.bin` by slot)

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
- [x] VU0 macro ops (COP2): every upper (FMAC) instruction with its broadcast,
  Q, I and ACC forms, OPMULA/OPMSUB, FTOI/ITOF, MOVE/MR32/ABS, DIV/SQRT/RSQRT,
  `lqc2`/`sqc2`, QMFC2/QMTC2 and CFC2/CTC2. Floats follow the FPU's clamping
  (and round to nearest). Arithmetic sets the MAC flags and status Z/S/U/O with
  their sticky copies, which libvu0's clip test reads (0x001D7EB8; a test runs
  it word for word); CTC2 writes only the sticky bits of status. Results are
  ready at once, so VWAITQ and VNOP do nothing. 243,956 instructions
  translated, 5 left: one `beq` in a delay slot and four VU0 instructions that
  run microprograms or use VU0 memory (`vcallmsr`, `vlqi`, `vsqi`, `ctc2` to
  CMSAR1), in libvu0 functions the game does not call. Startup gets past the
  VU0 reset and libgraph's setup (GsPutIMR and SetGsCrt, syscalls 113 and 2,
  are not implemented; GIF DMA and GS register writes are dropped), binds
  FSIOPSND (0x1010; its RPCs are not answered) and loops in the vsync wait at
  0x001D05D0, which polls INTC_STAT (0x1000F000) for the start of vblank
- Milestone: compiles, reaches the main loop with stubbed syscalls

## Step 2: kernel and I/O replacements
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
- [x] Hooks: a `[[hook]]` function becomes a stub calling `rt_hook`, so direct
  calls and calls through pointers reach the runtime; names are checked at
  startup. Callbacks a hook queues (RPC end functions) run when it returns,
  with the game's registers put back, like an interrupt handler
- [x] SIF RPC client hooked: `sceSifInitRpc` (0x001D1BC0; still runs the game's
  `sceSifInitCmd` once per initialisation), `sceSifBindRpc` (0x001D21F8),
  `sceSifCallRpc` (0x001D23A8). Calls finish at once and are logged by server
  ID: CDVDFSV, LOADFILE, FILEIO, IOP heap, PADMAN, MCSERV, SDRDRV, FSIOPSND
  (0x1010). SifSetDma/SifDmaStat (119/118) finish at once: commands to the IOP
  are logged, other data is dropped until IOP memory exists. The console
  `write` (0x001D0660, Deci2 on a dev kit) prints the game's `printf` as
  `[game]` lines. Startup gets through the IOP reboot (`sceSifResetIop`,
  0x001D3A98) and module loading, then loops on `sceCdSearchFile`
  (0x001D8700) for `\ERDATA.BIN;1` in 0x001C1580: no service answers yet
- [x] CDVDFSV: a disc made from the files in `game/`, laid out in path order
  (not the real disc's sector numbers: the game only reads relative to what
  `sceCdSearchFile` returns). Init, disk ready, disc type (PS2 DVD), file
  search, 2048-byte sector reads straight into the EE buffer, seek/standby/
  stop/pause; server 0x596 (held until an event) stays pending. The game finds
  `\ERDATA.BIN;1` and loads its table, gets through libmc's init (MCSERV's
  version check fails: "libmc: too old release of mcserv.irx") and stops at
  the first VU0 instruction, `cfc2 v0, $28` (VU0 FBRST) at 0x001D5218
- [x] Vsync: vertical blanks at the NTSC field rate (60000/1001 Hz; PAL
  after `SetGsCrt` mode 3), kept in step with the host's clock. INTC_STAT
  and INTC_MASK, the GS CSR's VSINT and FIELD bits, `SetVSyncFlag`,
  `GsGetIMR`/`GsPutIMR`. INTC interrupts are taken when the game enters the
  runtime (a hardware register access, a syscall, a hook) and COP0 Status
  lets them through. Handlers run as the kernel runs them: on the kernel's
  stack, with interrupts off and every register put back afterwards. Loops
  that never enter the runtime take no interrupt. libgraph's `sceGsSyncV`
  (0x001CEBE8) gets through, and startup runs on to the memory card check:
  `main` calls 0x001C1E38 (0x00100158) until it has looked at the two ports
  five times, and every libmc call fails, as libmc's init did. libpad's
  init fails too ("libpad: Module version mismatch"), but startup does not
  wait for a controller. The game's own vblank handler (0x001C6E30,
  installed at 0x001C5688 after `CreateThread`) is not reached yet
- [x] MCSERV: a formatted 8 MB card in port 0, kept as a folder
  (`saves/mc0/`, or `mc0` in `ER_SAVE_DIR`); port 1 is empty. Init reports
  the disc's module versions (MCSERV 0x208, MCMAN 0x20B). GetInfo (a
  changed card the first time, then the same card; free space from the
  folder's files), GetDir with `*`/`?` and dates in Japan time, Open/Mkdir,
  Close, Seek, Read, Write. Format keeps the files and Unformat is refused:
  nothing deletes saves. The memory card check finds the card, no saves and
  8000 KB free. Startup then creates and starts a thread (syscalls 32 and
  34, unimplemented), calls FILEIO, installs its vblank handler 0x001C6E30
  and GIF DMA handler 0x001C6F50, and logs nothing more after WaitSema (68)
  and RotateThreadReadyQueue (43)
- [x] Threads and semaphores: each thread is a coroutine on a host stack
  of its own, and one runs at a time. The most urgent ready thread runs;
  threads of one priority take turns when one waits or rotates the queue.
  Switches happen where interrupts are taken (syscalls, hardware registers,
  hooks), never inside a handler. Create/start/exit/terminate/delete,
  priorities, `RotateThreadReadyQueue`, sleep/wakeup, suspend/resume,
  thread status; semaphores, woken in the order threads started waiting.
  VU0 and COP0 (but Status) are shared, as the kernel saves only the GPRs,
  HI/LO and FPRs of a thread. When every thread waits, the runtime sleeps
  until the next blank. Startup now runs the player of the first logo
  movie: `main` opens `AGETEC.PSS` through FILEIO (not answered), starts a
  thread that only yields (0x001C5798) and the decoder thread (0x001C8B48),
  which polls the IPU (`IPU_CMD`, `IPU_CTRL`) for MPEG data that never
  comes. The game's vblank handler 0x001C6E30 runs at the field rate
- [x] Movies skipped: the game's movie player (0x001C4FF0, `play(name,
  buffer, size, flag)`) is hooked and returns as if the movie had ended;
  every caller goes on the same way. Startup gets through the logo
  (`AGETEC.PSS`) and, 5 s later, the intro (`EROPEN.PSS`), then waits 22 s
  as a title screen does when nobody presses Start, and starts over: the
  logo and the demo (`ERDEMO.PSS`), then the logo and the intro. It draws
  all along (GIF and VIF1 DMA, GS registers), which nothing shows yet.
  Sound setup sends SDRDRV and FSIOPSND calls that nothing answers
- [x] PADMAN: a DualShock 2 in port 0, slot 0; the other ports are empty.
  libpad's calls are answered (module version 0x204, init and end, port
  open and close, main mode, actuators, button info for pressure mode, port
  and slot counts). At every vblank the older of each open port's two
  frames is rewritten as the newer: the buttons, the sticks in analog mode
  (0x73), the pressures in 0x79 mode, the mode table and actuator info,
  state Stable, requests complete. Input comes from the keyboard in the
  window and from gamepads through gilrs. libpad's init no longer fails.
  The game's pad driver (0x001CAB10) finds a digital controller and reads
  it; nothing on the title screen asks for analog mode. Start on the title
  screen picks CONTINUE, which opens the Load Data screen (memory card
  slots 1 and 2); Up, then Start picks NEWGAME, which plays the opening
  scene on the boat. Both transitions read the screen back from the GS,
  which is not supported yet (GS to EE transfer, VIF1 to memory). BUSDIR
  (0x12001040) is stored, which silences 1,664 log lines in 30 s
- [x] SIF LOADFILE (loads sound IRX modules into IOP RAM in Step 4; FILEIO remains stubbed since `.PSS` playback is hooked directly)
## Step 3: graphics
- [x] DMA to the GS, GS memory and a window. DMAC registers: D_CTRL, D_STAT
  (its mask bits are the kernel's enabled DMAC handlers) and every
  channel's. GIF (channel 2) and VIF1 (channel 1) transfers run to the end
  when CHCR starts them, normal or source chain (cnt, next, ref/refs,
  call/ret, end/refe, IRQ with TIE), then raise the channel's interrupt on
  INT1; other channels end at once. The game also starts chains with QWC set
  and CHCR's TAG at 0 (refe), to send one packet from scratchpad. GIF
  packets (PACKED, REGLIST, IMAGE) become GS register writes, each path
  keeping its place across transfers; VIF1 passes DIRECT/DIRECTHL on to the
  GIF and skips the rest at its size. GS: privileged display registers,
  general registers, SIGNAL/FINISH into CSR, uploads into the 4 MB local
  memory in every format (swizzling checked against PCSX2's tables), and
  local-to-local copies. The window (winit + wgpu; the game runs on a thread
  of its own, `--headless` runs without a window) shows what circuit 2 reads
  at every vblank, here 640x448 PSMCT32 at page 0 in interlaced frame mode;
  Tab shows all of GS memory instead. The title screen uploads PSMCT32,
  PSMT8 and PSMT4 textures, which appear in the memory view, and draws
  sprites (untextured; PSMCT32, or PSMT8 with a PSMCT32 CLUT; STQ
  coordinates; blended (Cs-0)*As+Cd or (0-Cs)*As+Cd) and gouraud triangles.
  Nothing draws them yet, so the picture stays black. VIF1 gets one MPG
  (VU1 code) at startup, and no VU1 calls on the title screen
- [x] Sprites and triangles drawn into GS memory, in software: points, lines,
  triangles (strips and fans, flat or gouraud, top-left fill rule) and
  sprites, with the vertex queue (XYZ3 queues without drawing). Textures in
  every format, UV or STQ, point or bilinear, the four wrap modes, the
  texture functions, and CLUTs loaded on TEX0/TEX2 writes as CLD asks (CSM1
  and CSM2, CSA). Scissor, alpha test, destination alpha test, depth test
  in every Z format, alpha blending with PABE, COLCLAMP and FBA, fog, and
  FBMSK. Drawing uses per-format address tables (a row part plus a column
  part), checked against the swizzle formulas. The game draws 640x224
  fields (SMODE2 frame mode), and the display reads them at that height.
  The FROM SOFTWARE logo and the title screen now show: the background
  streams in as eight 640x32 strips, the menu is drawn subtractively.
  Drawing costs about 6 ms a frame there, and the title keeps its 60 frames
  a second
- [x] GS to EE transfers: TRXDIR 1 packs the rectangle as uploads arrive
  (24-bit pixels in 3 bytes, 4-bit ones two to a byte) into quadwords
  that wait in the GS. libgraph's `sceGsExecStoreImage` (0x001CF440) sets
  FDR in VIF1_STAT and BUSDIR, reads whole multiples of 8 quadwords with a
  normal VIF1 DMA toward memory, then the rest with `lq` from the VIF1
  FIFO while VIF1_STAT's FQC says some are waiting. Both ways out of the
  title screen capture it (640x224 PSMCT32) and fade the capture to white,
  then to black, where they used to cut to grey. The opening scene also
  reads back a PSMT8 area
- [x] VIF1 into VU1 memory. MPG loads VU1's 16 KB of code and UNPACK its
  16 KB of data, in every format (S, V2, V3 and V4 in 32, 16 or 8 bits,
  signed or not, and V4-5), with the write mask (ROW, COL, write-protect),
  the offset and difference modes, and skipping or filling write cycles.
  BASE, OFFSET and ITOP set up the double buffer: each MSCAL, MSCALF or
  MSCNT moves TOPS to TOP and ITOPS to ITOP and points TOPS at the other
  half (DBF in VIF1_STAT), and UNPACK's FLG adds TOPS. VIF1's registers
  read back. At startup the game loads its 4 programs, which match the
  ELF's copies. The opening scene only unpacks V4-32, unmasked: it starts
  the program at 0x1000 on 62 quadwords, then continues it with MSCNT
- [x] VU1 microprograms, interpreted. MSCAL, MSCALF and MSCNT run a
  program to its end at once (the instruction after the E bit included);
  MSCNT continues after the last end. Every upper and lower instruction:
  FMAC with ACC, Q and I, MAC, status and clip flags, the PS2's floats (no
  infinities, NaNs or denormals), integer registers, loads and stores,
  branches with their delay slot, DIV/SQRT/RSQRT, the EFU into P, the
  random register, XTOP/XITOP, and XGKICK, which sends the packet at its
  address down GIF path 1. The two halves of a pair read the registers
  from before it, and an upper instruction beside LOI sees the old I.
  There is no pipeline: the game's programs read Q, P and the clip flag
  no sooner than the hardware latency after writing them (7, 18 and 4
  instructions at least), so this gives the same results. The opening
  scene now shows its sea, coast and surf, drawn by the program at 0x1000
- [x] Speed. The opening scene draws about 30,000 vertices a frame through
  VU1 and holds a steady 29–30 frames a second with SPU2 audio and reverb
  running (up from 11, then 15, 20, 25 and 28). The window
  reads the picture only when it changed: the GS notes the pages drawing,
  uploads and copies write into, so a vblank between two frames reads
  nothing, and reuses its GPU upload buffer across frames. A read takes about
  0.9 ms where it took 2, in all 24 ms a second where it took 119. The GS work
  for one of its frames takes about 15 ms where it took 50: drawing runs on
  threads of its own, one per core but two, up to 8, while the game goes on.
  Primitives wait in a batch, sorted into bins of 4 rows; the threads take the
  bins, fullest first, and each draws its bin's primitives in order, clipped to
  those rows. No word of a frame or Z buffer holds pixels of two rows, so the
  picture is the one a single thread draws. A batch goes to the threads when it
  is full, or when a primitive samples pages it draws into or draws into pages
  it samples, and starts once the batch before is drawn; each keeps the CLUT
  entries its primitives were queued with and deduplicates its `Draw` state in
  `Batch::draws` instead of rebuilding or cloning it per triangle. Triangles
  reject failing pixels with early-Z before shading, step attributes
  incrementally along scanlines, round interpolated channels to nearest (fixing
  cutout alpha speckles in the sky), and skip `log2` LOD work when min/mag
  filters match. An upload into pages the batch being drawn samples or draws
  into does not wait for it: its data is held and written once that batch is
  drawn, before the next one starts. CLUT loads and the display wait only for
  batches that touch their pages, or for held data, and help draw them; a
  primitive that samples what it draws is drawn alone. The game's four VU1
  programs are compiled by recomp, and the scene's takes about 7.5 ms a frame
  where interpreting it takes 12.5 (it took 23 before pairs were decoded as
  they are loaded), leaving out the drawing its XGKICKs start. Each block is
  the interpreter's code for its pairs, decoded at compile time, so the
  compiler keeps only what each pair does; VU1 runs it where code memory still
  holds the program it was compiled from, and interprets anything else
  (`ER_VU1_INTERPRET=1` interprets everything). The interpreter decodes each
  instruction pair once, when VIF1 loads it, with its branch target worked out,
  and FMAC operations work on their four fields without branches. VIF1 unpacks
  a frame's 2.3 MB in about 0.5 ms where it took 8: UNPACK, MPG and DIRECT
  take as much of their data as a transfer holds at once, not one word at a
  time, and V4-32 vectors, nearly all of it, are copied as they are. SPU2 and
  reverb skip idle off voices, skip ADPCM decoding while a voice's envelope is
  off, and use a 64-entry bitmask ring buffer with an unrolled 11-tap FIR
  (bringing IOP/SPU2 cost from 60–105 ms to 24–39 ms per 60 vblanks)
## Step 4: audio
- [x] The sound modules run on an emulated IOP (`runtime::iop`): an R3000A
  interpreter (MIPS I, without load delays), IRX loading at 64 KB
  boundaries with its relocations, and modules linked to each other's
  exports as the IOP's loader links them. Calls into the kernel's libraries
  end in a `syscall` answered in Rust: intrman, loadcore, sifman, sifcmd,
  stdio, sysclib, sysmem, thbase and timrman, as far as the modules call
  them. Threads run by priority, interrupt handlers on a stack of their
  own; hardware timers raise their interrupts as IOP time passes, and time
  jumps ahead when every thread waits. LOADFILE loads LIBSD, MODMIDI,
  MODHSYN, SDRDRV and FSIOPSND from the disc (the other modules stay
  replaced), the IOP heap hands out IOP memory, the EE's SIF DMA writes IOP
  memory and the modules' SIF DMA writes EE memory. The game's SDRDRV
  (0x80000701) and FSIOPSND (0x1010) calls run the server's function on
  its thread. DMA moves a word a cycle, or, to an SPU2 core in auto-DMA,
  as fast as the core plays it (a 4-byte sample at 48 kHz); a transfer
  stopped on the way ends without an interrupt. STATX says the core's
  transfer is done, which LIBSD's DMA handler waits for.
  Timers count what their mode says: FSIOPSND's tick counts 66 lines (about
  240 a second), and its handler reads "compare reached" from the status.
  cdvdman's reads, for FSIOPSND's voice streaming, come from the disc at
  once. FSIOPSND's init, the sound data going to SPU2 memory in 16 KB
  pieces and the per-frame commands are all answered
- [x] SPU2: two cores of 24 voices in 2 MB of sound RAM at 48 kHz, clocked
  every 768 IOP cycles with drift-free wall-clock pacing across vblanks.
  ADPCM decoding with loop flags and the 512-entry hardware Gaussian
  interpolation table, ADSR envelopes and voice/master volume sweeps, pitch
  modulation, noise, IRQA interrupts (IOP IRQ 9), Core 0 into Core 1 routing,
  DMA transfers between IOP RAM and sound RAM, and host output through cpal
  via a bounded resampling ring buffer (`crates/game/src/audio.rs`, skipped
  under `--headless`). The opening scene loads its sound banks and plays
  MODMIDI/MODHSYN music across both cores
- [x] Voice streaming into the SPU2 and hardware reverb: split-stereo
  auto-DMA input FIFO (256-sample left/right halves mixed through BVOL) and
  per-core 24 kHz Schroeder reverb in sound RAM with a 39-tap symmetric FIR
  resampler, driven by `VMIXEL`/`VMIXER`, `MMIX`, `EVOL` and `ATTR` bit 7
## Step 5: cutscenes, widescreen, frame rate, controls
- [x] Movies played with ffmpeg from the movie player's hook: `formats::pss`
  parses the `.PSS` MPEG-2 sequence header and streams the `SShd`/`SSbd`
  48 kHz stereo PCM audio out of `private_stream_1` packets, while
  `crates/game/src/fmv.rs` decodes the MPEG-2 video via `ffmpeg` into the
  window and feeds audio through the shared `cpal` ring buffer, synced to
  the host clock. Start, Cross or Circle skips a cutscene; `--headless` and
  `ER_SKIP_FMV=1` skip automatically, and missing `ffmpeg` falls back to
  skipping without failing
- [x] Progressive output without interlace shake: `sceGsSetHalfOffset`
  (0x001CFAD8) is hooked (`gs_set_half_offset`) so both fields use the
  unshifted integer `XYOFFSET` instead of adding `+8` subpixels on odd fields
- [x] Hardware `wgpu` GS renderer and native 60 fps (`crates/runtime/src/gs/gpu.rs`):
  per-framebuffer `Rgba8Unorm` render targets with integer resolution scaling
  (`ER_RES_SCALE=1..=4`, default `2`) and `Depth32Float` reverse-Z depth buffers,
  presented zero-copy straight from the GPU texture in `crates/game/src/window.rs`
  (`ER_SW_GS=1` falls back to the multithreaded software renderer). Implements
  screen-space linear interpolation with fragment STQ divide, exact PS2 wrap
  modes (`REPEAT`, `CLAMP`, `REGION_CLAMP`, `REGION_REPEAT`), 4-bit PS2 bilinear
  filtering, `TFX`/`TCC`, fog, `ATST`/`AREF`/`AFAIL`, `FBMSK`, `FBA`, hardware
  blend states, content-hashed CLUT texture caching, direct sub-region RT
  sampling, zero-copy DMA/GIF Path 3 uploads, row-batched swizzle read/write,
  and a `ST+RGBAQ+XYZF2` packed vertex fast path. Raises the heavy opening boat
  scene from 29–30 fps at 1× to 56–60 fps at 2× internal resolution (`1280×448`)
  while keeping menus at a locked 60 fps
- [x] Widescreen (16:9) aspect ratio and projection fix: hooks
  `sceVu0ViewScreenMatrix` (0x001D7B18) and the dynamic FOV script callback
  (0x001BF260) to scale horizontal 3D projection by `(4/3) / aspect` for Hor+
  widescreen while the window defaults to 16:9 (`1280×720`, configurable via
  `ER_ASPECT=W:H` or `ER_WIDESCREEN=0` for 4:3) and keeps 4:3 `.PSS` movies
  pillarboxed
- [x] Modern controls (WASD + mouse look, dual-stick gamepad): adds `before = true`
  hook support in the recompiler and hooks the player update (0x00119FE0) via
  `crates/runtime/src/player.rs` so WASD / left-stick walk and strafe using the
  active key config while captured mouse look and right-stick turn the camera
  smoothly in radians during active gameplay (`ER_CLASSIC_CONTROLS=1` or F2
  switches back to classic bindings, `ER_MOUSE_SENSITIVITY` tunes mouse look)
- [x] Native-styled PC Options overlay menu (`F9` / `Esc`, also accessible from
  the in-game pause menu) and persistent config (`settings.toml` / `ER_CONFIG`):
  rendered using the game's own font and menu art once loaded, supporting live
  borderless fullscreen (`F11` / `Alt+Enter`), window resolution, aspect ratio
  (`16:9` / `16:10` / `21:9` / `4:3`), internal GS scaling (`1×–4×`),
  anti-aliasing (`Off`, `FXAA`, `MSAA 4×`, `MSAA 4× + FXAA`), scaling filter,
  FPS counter, sensitivity / invert Y / deadzone tuning, full key remapping,
  and an Audio tab (master volume, mute in background) with keyboard, mouse,
  and gamepad navigation
- [x] Anisotropic filtering with mipmaps (`Off`/`2x`/`4x`/`8x`/`16x`,
  `ER_ANISOTROPY`): decoded textures in the GPU GS's cache get a generated
  mipmap chain, and bilinear `REPEAT`/`CLAMP` textures sample with
  `textureSampleGrad` when AF is on. AF off, point filtering,
  `REGION_CLAMP`/`REGION_REPEAT` and render-target sampling keep the exact
  PS2 `textureLoad` path
- [x] Widescreen 2D/HUD aspect (`crates/runtime/src/widescreen_ui.rs`,
  `ER_HUD_ASPECT`): `before = true` hooks on the UI emitters, the text helpers
  (0x00177858, 0x00178028) and the scratchpad GIF Path 3 send (0x00104478)
  rewrite the X coordinates of UI sprites. `Anchored` (default) keeps 2D art
  aspect-correct and pins the HUD to the screen edges, `4:3 Safe` keeps menus
  and HUD in the centred 4:3 area, `Stretched` leaves them stretched.
  Full-width fades, clears, letterbox bars and EE-projected 3D effects are left
  alone, and sprites pushed fully off-screen are culled
- [x] Live field-of-view slider (75%–135%, default 100%, `ER_FOV` as a
  multiplier such as `1.2`): scales the `sceVu0ViewScreenMatrix`, dynamic FOV
  and active view-screen matrices on top of the Hor+ aspect correction, without
  drift when aspect or FOV change live
- [x] Live VSync toggle (`ER_VSYNC=0` turns it off): reconfigures the swapchain
  between `Fifo` and `Immediate`, falling back to `Mailbox` or `FifoRelaxed`
- [x] PC Options Display tab gains Widescreen HUD, Field of View, Anisotropic
  Filtering and VSync rows, saved in `settings.toml`; option descriptions
  word-wrap inside the menu frame
- [x] Rumble: PADMAN keeps the `scePadSetActAlign` alignment and maps
  `scePadSetActDirect` onto the small (on/off) and large (0–255) motors, which
  play on the active gamepad through gilrs force feedback. Stops on pad close,
  focus loss, the PC Options menu and exit; a Controls tab toggle turns it off
- [x] Widescreen/FOV frustum culling (`crates/runtime/src/frustum.rs`): hooks
  the EE map chunk (0x0010FF30), static prop (0x00110198) and dynamic object
  (0x00110418) cullers to widen their 4:3 screen-space bounds, near-camera
  bypass radii and behind-camera tolerances symmetrically for Hor+ widescreen
  and higher FOV so edge geometry does not pop out
- [x] FPS counter moves to the top-right corner, drawn as a small PC Options
  box in the game's own font, scaling with the window like the menu
- [x] Modern PC controls overhaul and dynamic Keyboard/Mouse vs. Controller
  button prompts (`crates/runtime/src/prompts.rs`, `player.rs`, `controls.rs`,
  `config.rs`, `menu.rs`): remaps defaults to match Eternal Ring's actual
  actions (`LMB` sword attack / Triangle, `RMB` cast magic / Square, `Mouse
  Wheel` & `Q` cycle Magic Rings / Circle, `E` interact/walk / Cross, `F` quick
  item / Select, `Tab` inventory / Start, moving GS memory view to `F8`), lets
  `WASD` navigate in-game menus when not in 3D gameplay, adds mouse button
  remapping, and automatically swaps both PC Options prompts and Eternal Ring's
  in-game button sprite sheet (`Sprite::Buttons`, index 41 in EE RAM) between
  procedural KB/M keycap/mouse icons and the original PlayStation sprites based
  on the last-used input device (with an `Auto / KB & Mouse / Controller`
  setting in PC Options)
- [x] Steady 60 FPS GPU GS, VU1, VIF1/GIF, and vsync-pacing performance
  optimizations (`crates/runtime/src/gs/gpu.rs`, `gs/mod.rs`, `gs/texture.rs`,
  `gs/memory.rs`, `gif.rs`, `dmac.rs`, `vif.rs`, `vu/`, `fibers.rs`,
  `registers.rs`, `intc.rs`, `crates/recomp/src/vu1.rs`, `Cargo.toml`):
  eliminates mid-frame flushes via pooled texture retirement, coalesced
  deferred RT upload blits, lazy 3D-only batched mipmap generation under AF,
  depth-attachment retention across `ZTST=ALWAYS`/no-write draws, reusable
  dirty-rect-tracked RT feedback snapshots, and single-submit present copies;
  skips redundant GS state writes and caches `CLD=1` CLUT reloads; adds a
  packed `ST+RGBAQ+XYZF2` triangle-strip batch path, zero-copy VIF1/XGKICK
  transfers, SSE2-vectorized VU1 FMAC/`FTOI`/`ITOF`/`CLIP`/masked `set`,
  self-looping compiled VU1 blocks with bit-exact deferred sticky flags,
  thin LTO, high-resolution Windows waitable-timer vsync sleeping (including
  `sceGsSyncV`'s direct `INTC_STAT` poll loop), and `ER_GS_STATS=1` frame
  profiling telemetry
- [x] High-FPS interpolated rendering (`60` / `120` / `144` / `165` / `240` /
  `Uncapped` Hz at 60 Hz simulation speed, `ER_FPS_LIMIT`, PC Options Display →
  Frame Rate): decouples GPU presentation from the 60 Hz EE simulation via
  `RecordedFrame` and `SceneReplayer` (`crates/runtime/src/gs/gpu.rs`),
  reprojecting 3D draws in homogeneous clip space with per-camera (`PROV_CAMERA`)
  and per-object/part (`PROV_OBJECT_BASE + i`) correction matrices while keeping
  2D HUD/menus (`PROV_2D`) and camera-locked first-person viewmodels (`PROV_VIEW`,
  via `vu1_kick_view` at `0x00107BF8`) fixed (`crates/runtime/src/interp.rs`,
  `dmac.rs`, `vif.rs`, `hooks.rs`, `config/slus_200.15.toml`); adds zero-latency mouse-look
  lead (`Steering::peek_look()` / atomic `LookState` in `player.rs`) with
  auto-calibrated yaw/pitch sign, turn-rate angular culling guard in
  `frustum.rs`, single-flip-per-vblank `DISPFB`/`DISPLAY` gating in
  `registers.rs` (ignoring Eternal Ring's secondary `db2` swap), stale-frame
  rejection, `ER_INTERP_DEBUG=1` diagnostics, and resilient Windows cursor
  confinement across resize/move/fullscreen/focus transitions (`controls.rs`,
  `window.rs`)
- [x] Native GPU VU1 vertex shader (`vs_vu1` in `crates/runtime/src/gs/gpu.rs`):
  `CODE_000` (unlit), `CODE_200` (3 directional lights + ambient) and `CODE_400`
  (+ point light) batches skip CPU VU1 and GIF Path 1 entirely. The MSCAL set-up
  block still runs on the CPU, the validated A+D preamble is kicked through Path 1,
  and the raw input quadwords go straight to the GPU, which does projection,
  lighting, fog, `ADC` strip/list/fan rejection and triangle expansion
  (`crates/runtime/src/vu/mod.rs`). High-FPS replay reprojects these draws from
  raw clip space. `CODE_600`, unvalidated packets, `ER_SW_GS=1`,
  `ER_VU1_INTERPRET=1` and `ER_GPU_VU1=0` fall back to the CPU path; offloaded
  batches show as `g` in `ER_GS_STATS=1`. Accepts `PRE`-flagged A+D preambles so
  real VU1 batches reach `vs_vu1`, reports fallback reasons in `ER_GS_STATS=1`,
  and adds `ER_AUDIO_DEBUG=1` IOP/SPU2 telemetry
- [x] HD texture packs (`crates/runtime/src/gs/texpack.rs`): stable 64-bit
  content hashes of decoded textures, `ER_DUMP_TEXTURES` dumps
  (`<hash>_<w>x<h>.png`, background writer), and PNG replacements found
  recursively under `textures/` (`ER_TEXTURE_DIR`) uploaded at their native
  size. The shader scales texel coordinates per axis (`tex_hd`), so point,
  bilinear, `REPEAT`/`CLAMP`/`REGION_CLAMP`/`REGION_REPEAT` and
  `textureSampleGrad` all sample the HD image. PC Options → Display →
  Custom Textures (`ER_CUSTOM_TEXTURES`)
- [x] High-FPS replay & texture-churn fixes (`crates/runtime/src/interp.rs`,
  `crates/runtime/src/gs/gpu.rs`, `crates/runtime/src/hooks.rs`,
  `config/slus_200.15.toml`): rebuilds stale `ViewScreen`/`WorldView` matrices
  from `WORLD_SCREEN` so village scenes stay on the interpolated high-FPS path,
  skips mipmap chain generation for textures rewritten on consecutive frames,
  and updates the outdoor sky disc transform as the game does during high-FPS
  replay
