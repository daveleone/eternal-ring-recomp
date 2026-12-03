# eternal-ring-recomp

A static recompilation of *Eternal Ring* (PS2, USA, `SLUS_200.15`) into a native PC program.

> **Status:** early work. Nothing is playable yet. The recompiler translates all but five
> of the instructions in the game's functions, and the result compiles and starts running.
> Startup gets through the IOP and CD/DVD setup, reads the game's data table from
> `ERDATA.BIN`, initialises VU0 and the graphics library, runs on vertical blanks, finds
> the memory card, skips the movies (they are not played yet), then loops through the
> title screen and its demo as if nobody pressed Start. A window shows what the GS
> displays: the logos and the title screen, drawn in software (Tab shows all of GS
> memory instead). Next: controller input to get past the title screen, the VU1
> microprograms for the 3D scenes, then sound. See
> [docs/progress.md](docs/progress.md).

This repository contains **no game code or data**. You build the port from your own
copy of the game: the tools read your disc image, translate the game's code locally,
and compile it into a native executable on your machine.

## Requirements

- Rust (the version is pinned in `rust-toolchain.toml`; rustup installs it automatically)
- **Windows:** Visual Studio Build Tools with the "Desktop development with C++" workload
- **clang** (LLVM), used to compile the generated C code
- A disc image of *Eternal Ring* (USA) dumped from your own disc

## Building

```sh
# 1. Copy the game files out of your disc image (checks it is the supported version)
cargo xtask extract path/to/eternal-ring.iso

# 2. Translate the game's code into C (written to generated/)
cargo xtask recomp

# 3. Build and run
cargo xtask run
```

`cargo xtask run --headless` runs without a window, logging only.

The memory card in port 0 is the folder `saves/mc0/` (set `ER_SAVE_DIR` to keep it
elsewhere): each save is a directory in it, as on a real card.

## Layout

| Path | What it is |
|---|---|
| `crates/r5900` | R5900 (PS2 main CPU) instruction decoder and disassembler |
| `crates/formats` | Readers for ISO 9660, ELF, VU overlay sections, IRX modules, `ERDATA.BIN` |
| `crates/recomp` | The recompiler: finds functions and emits C |
| `crates/runtime` | The PS2 environment the translated code runs in (memory, kernel, graphics, audio, I/O) |
| `crates/game` | The final executable: links the runtime with the generated C |
| `crates/xtask` | Project commands (`extract`, `recomp`, `run`) |
| `include/` | C headers shared by the generated code and the runtime |
| `config/` | Per-game configuration (hashes, function overrides, jump tables, hooks) |
| `docs/` | Architecture notes, disc analysis findings, progress log |

`game/` (your extracted files) and `generated/` (recompiler output) are created locally
and are ignored by git.

## Tests

`cargo test` needs no game data: the recompiler tests assemble small instruction
sequences, translate them, and compile and run the generated C with clang.

## Legal

This project is not affiliated with or endorsed by FromSoftware or Sony. Do not commit
or distribute game files, extracted data, or generated code: all of these are derived
from copyrighted material.
