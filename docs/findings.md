# Disc analysis: Eternal Ring (USA)

First look at the disc, before any code was written.

## Executable: `SLUS_200.15`

- SHA-256 `fd87861406402f113329a2b05d267528b8d51f48c20024239cf6d5b91c8e4a6d`, 2,485,924 bytes
- Entry point `0x00100008`; one loadable segment at `0x00100000`
- `.text` is `0x00100000`–`0x001F0354` (~960 KB, ~618k instructions)
- **No symbol table** (stripped). Section headers are still present.
- ~1,740 distinct JAL targets (rough function count)
- ~360 non-return `jr` (jump tables / tail calls), ~210 `jalr` (function pointers)
- Instruction mix: ~23,100 FPU (COP1), ~1,700 VU0 macro (COP2), ~630 MMI, ~450 `lq`/`sq`
- Built with Sony's SDK 1.6 (2000): libgraph, libdma, libkernl, libpad, libmc,
  libcdvd, libipu, libmpeg, libsdr. No third-party engine.
- No `LoadExecPS2` or other executables on disc: **no code overlays**.

## VU1 microprograms

Four, linked in as `.DVP.overlay..*` sections:

| VU address | Size | Instructions |
|---|---|---|
| 0x0000 | 0x4A0 | 148 |
| 0x1000 | 0x538 | 167 |
| 0x2000 | 0x6E0 | 220 |
| 0x3000 | 0x490 | 146 |

All four fit in VU1 micro memory at once. The game uploads them with VIF1 MPG
at startup, from copies in `.vudata` (0x003527A0 to 0x00353D90). The overlay
sections' own bytes in the file are not the code, so recomp takes each
program from those MPG packets.

They look compiler-scheduled and software-pipelined, the way VCL writes them.
The one the opening scene uses, at 0x1000, transforms a batch at TOP by a
matrix, divides by w, clips against a ±2047 guard band and 24-bit Z, sets
the ADC bit of clipped vertices, and kicks two packets: GS settings unpacked
at TOP + 256, then the vertices behind a tag copied from the batch header. It
ends with `B 0x1140` after the E bit, so MSCNT starts the next batch. Across
all four, Q is read at least 7 instructions after DIV, P at least 18 after
ELENG, and the clip flag at least 4 after CLIP: the latencies, never less.

## IOP modules (`IOP/`)

| Module | Origin | Plan |
|---|---|---|
| PADMAN, SIO2MAN | Sony | Replace (controllers) |
| MCMAN, MCSERV | Sony | Replace (memory card → files) |
| LIBSD, SDRDRV, MODHSYN, MODMIDI | Sony | Run on IOP interpreter (audio) |
| FSIOPSND | FromSoftware | Run on IOP interpreter (audio). Kept its function names: `fsSnd_Init`, `fsSnd_Loop`, `adsOpen`, `adsStart`, `seFlush`… |

Also `IOPRP165.IMG` (IOP kernel module replacement image).

The game loads them in this order: SIO2MAN, PADMAN, MCMAN, MCSERV, LIBSD,
MODMIDI, MODHSYN, SDRDRV, FSIOPSND, after rebooting the IOP with
`IOPRP165.IMG`. The five sound modules import, by function index:

| Library | Functions |
|---|---|
| intrman | 4-9 (handlers, enable, CPU interrupts on/off), 17, 18 (suspend, resume) |
| loadcore | 4, 5 (cache flushes), 6 (RegisterLibraryEntries) |
| sifman | 5, 7, 8, 29 (init, SIF DMA and its status, init check) |
| sifcmd | 14-17, 19, 22 (RPC: init, bind, call, register, queue, loop) |
| thbase | 4-6, 8, 14, 20, 24-27, 34, 40 (threads, sleep and wakeup, system time) |
| timrman | 4, 6-8, 11, 16 (hardware timers) |
| sysmem | 4, 5 (memory) |
| stdio, sysclib | 4 (`printf`), 23 (`strcpy`) |
| cdvdman, ioman | 6, 11, 13; 4-6, 8, 9 (FSIOPSND's voice streaming) |

LIBSD exports libsd to the others, MODMIDI and MODHSYN their own
libraries. SDRDRV serves RPC 0x80000701 and FSIOPSND 0x1010. LIBSD's
handlers take DMA channels 4 and 7 (interrupts 36 and 40, one per SPU2
core) and the SPU2's own interrupt (9); FSIOPSND ticks on hardware timer 1,
which counts horizontal blanks (interrupt 5). FSIOPSND streams voice from
the disc with cdvdman into two 32 KB halves of IOP memory, which LIBSD's
block transfer feeds to SPU2 core 1 in auto-DMA, one half after the other.

## Data

- `ERDATA.BIN` (422 MB): a 16-sector (32 KB) header holding a table of 4096
  `(offset, size)` u32 pairs, `(0, 0)` for empty slots (469 used), then the
  data. Offsets and sizes are in 2048-byte sectors, offsets counted from the
  end of the header: the game reads entry `i` with
  `sceCdRead(lsn + 16 + offset, size, ...)` (0x001C16C0), and the last entry
  ends exactly at the end of the file. Entry 0 is data (1,312 sectors), not
  the table, as first assumed (`formats::erdata` still assumes it).
- `VOICE/VOICEALL.ADX` (446 MB): CRI ADX audio, streamed.
- Six `.PSS` videos (Sony MPEG-2).
