<div align="center">

# eternal-ring-recomp

Static recompilation of *Eternal Ring* (PS2, USA, `SLUS_200.15`) into a native PC port.

[![CI](https://img.shields.io/github/actions/workflow/status/daveleone/eternal-ring-recomp/ci.yml?branch=main&label=CI)](https://github.com/daveleone/eternal-ring-recomp/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/daveleone/eternal-ring-recomp?label=release)](https://github.com/daveleone/eternal-ring-recomp/releases)
[![Target](https://img.shields.io/badge/PS2-SLUS__200.15-003791?logo=playstation&logoColor=white)](#legal)
[![Rust](https://img.shields.io/badge/rust-1.100.0-dea584?logo=rust&logoColor=white)](https://github.com/daveleone/eternal-ring-recomp/blob/main/rust-toolchain.toml)
[![License](https://img.shields.io/github/license/daveleone/eternal-ring-recomp)](https://github.com/daveleone/eternal-ring-recomp/blob/main/LICENSE)

[Quick Setup](#quick-setup) · [Current State](#current-state) · [Controls](#controls) · [Modding & HD Textures](#modding--hd-textures) · [Build from Source](#building-from-source)

</div>

---

**No game code or assets live in this repository.** You provide your own USA disc image of *Eternal Ring*. The tools verify the disc, extract its files, translate the PS2 binary into C and native VU1 code, and compile a native executable locally on your machine.

```text
  Your PS2 disc (.iso / .bin / .cue)
          │
          ▼  eternal-ring-setup  (or cargo xtask)
   verify SHA-256 & extract game files
          │
          ▼  recompiler (EE R5900 → C, VU1 → native)
   compile gamecode.dll / libgamecode.so  (clang or zig)
          │
          ▼
   eternal-ring  (wgpu renderer · SPU2 audio · modern input)
```

## Current State

Playable natively from start to finish. Every instruction in `SLUS_200.15`'s functions translates cleanly (0 untranslated instructions left), and both EE and VU1 microprograms compile to native code, including in prebuilt `dist` installs. See [docs/progress.md](docs/progress.md) for the milestone history.

- **Graphics (`wgpu`)**
  - Hardware GS renderer with 1×–4× internal resolution scaling, progressive output (interlace half-offset disabled), and a software fallback (`ER_SW_GS=1`).
  - GPU VU1 vertex shader offloading, compute-shader mipmap generation, MSAA 4× / FXAA / MSAA 4× + FXAA, and anisotropic filtering up to 16×.
  - High-FPS interpolated presentation (60 / 120 / 144 / 165 / 240 FPS or uncapped) on top of the original 60 Hz simulation.
  - Hor+ widescreen (`16:9`, `16:10`, `21:9`, `4:3`, or `Auto` to match the window), configurable HUD layout (`Anchored`, `4:3 Safe`, `Stretched`), and an FOV slider (`75%–135%`).
- **Controls & UI**
  - Modern controls on by default (WASD + mouse look, dual-stick gamepad with rumble), plus a toggleable Classic PS2 scheme (`F2`).
  - Dynamic PlayStation / Keyboard & Mouse button prompts in both the PC Options overlay and the game's original menus, updated to match your bindings.
  - In-game PC Options menu (`Esc` / `F9`) rendered with the game's own font and art, with persistent `settings.toml`, full keyboard/mouse and gamepad button remapping, and Quit to Desktop.
- **Audio & Cutscenes**
  - Emulated IOP + SPU2 handling music, sound effects, voice streaming, and hardware reverb through `cpal`, with selectable audio output devices.
  - `.PSS` cutscenes play out of the box using a built-in pure-Rust MPEG-2 decoder and GPU YCbCr→RGB conversion (or `ffmpeg` if installed).
- **Saves & Modding**
  - Folder-based memory card in `saves/mc0/` with full save, load, delete, and rename support.
  - HD texture pack dumping and async replacement (up to 16× / 8192 px, with automatic mipmaps and preserved high alpha), `ERDATA.BIN` unpacking, and loose-file disc overrides via `mods/`.

## Quick Setup

If you just want to play without installing Rust or Visual Studio:

1. Download **`eternal-ring-setup`** for Windows or Linux from the [Releases](https://github.com/daveleone/eternal-ring-recomp/releases) page.
2. Open it and drop your dumped *Eternal Ring* (USA) disc image (`.iso`, `.bin`, or `.cue`) onto the window, or click **Browse…**.
3. Pick an install folder and click **Install**. Setup verifies the disc, extracts the game data, compiles `gamecode.dll` / `libgamecode.so` locally (using an installed `clang` or `zig`, a compiler path you point it to, or an automatically downloaded portable Zig), and writes a standalone `eternal-ring` executable.
4. Click **Play**, or launch `eternal-ring` directly from that folder later.

A headless CLI mode is also included:

```sh
eternal-ring-setup --iso path/to/game.iso --out <output-dir> [--compiler <path>] [--keep-build]
```

## Controls

Any gamepad supported by [gilrs](https://crates.io/crates/gilrs) works as a DualShock 2 in port 1, including rumble (toggleable in Options). On Windows, controllers whose layout is unknown (wheels, pedals, virtual joysticks) are ignored; a mapping in the `SDL_GAMECONTROLLERCONFIG` environment variable makes one work. If a controller still moves you on its own, turn **Gamepad** off in Options. Prompt icons switch automatically between Keyboard & Mouse and PlayStation buttons based on whichever device you used last.

In **Modern** mode (default), WASD or the left stick moves and strafes, and the mouse or right stick looks around. Click the window during gameplay to capture the mouse. Keys bind by physical position so non-QWERTY layouts keep the same shape:

| Action (PS2) | Modern | Classic |
|---|---|---|
| Move / Menu D-pad | `WASD`, Arrow keys | Arrow keys |
| Attack (Triangle) | Left Click | `S` |
| Cast Magic (Square) | Right Click | `A` |
| Interact / Confirm / Slow Walk (Cross) | `E` (`Enter` / `Space` / `Z` in menus) | `Z` |
| Cycle Magic Ring / Cancel (Circle) | `Q`, Mouse Wheel (`Backspace` / `X` in menus) | `X` |
| Use Quick Item (Select) | `F` | `Backspace` |
| Inventory / Camp Menu (Start) | `Tab`, `I` | `Enter` |
| Prev / Next Tab (L1 / R1) | `1` / `2` | `Q` / `W` |
| Look Up / Down (L2 / R2) | `3` / `4` | `1` / `2` |

### Hotkeys

| Key | Action |
|---|---|
| `Esc` / `F9` | Open or close the PC Options menu |
| `F1` | Release mouse capture without opening the menu |
| `F2` | Switch between Modern and Classic controls |
| `F11` / `Alt+Enter` | Toggle borderless fullscreen |
| `F8` | Toggle GS VRAM debug view |

<details>
<summary><strong>What's in the PC Options menu</strong></summary>

- **Display:** Window mode, window resolution, aspect ratio (`Auto`, `16:9`, `16:10`, `21:9`, `4:3`), widescreen HUD (`Anchored`, `4:3 Safe`, `Stretched`), field of view (`75%–135%`), internal scale (`1×–4×`), anti-aliasing (`Off`, `FXAA`, `MSAA 4×`, `MSAA 4× + FXAA`), anisotropic filtering (`Off`–`16×`), custom textures toggle (rescans on enable), scaling filter, VSync, frame rate limit (`60`–`240` / `Uncapped`), FPS counter, reset defaults, Quit to Desktop.
- **Controls:** Control scheme (`Modern` / `Classic`), button prompts (`Auto`, `KB & Mouse`, `Controller`), mouse & stick sensitivity, invert Y (mouse and stick separately), gamepad on/off, stick deadzone, rumble, full keyboard/mouse & gamepad button remapping.
- **Audio:** Master volume, mute when unfocused, output device selection, reset defaults.

Settings live in `settings.toml` next to the game (or wherever `ER_CONFIG` points). Any `ER_*` environment variables apply to a single run only and will not overwrite `settings.toml`. A value that cannot be read falls back to its default without touching the others, and the file as it was is kept in `settings.toml.bak` (except for an unknown key name in the bindings, which is only logged).

</details>

## Modding & HD Textures

### HD Texture Packs

The hardware renderer names each texture by a 64-bit hash of its decoded pixels and size, so hashes stay stable wherever the game places them in GS memory.

- **Dump textures:** run with `ER_DUMP_TEXTURES=1` (or `ER_DUMP_TEXTURES=<folder>`). Each unique texture is written once on a background thread to `textures/dump/<hash>_<w>x<h>.png`.
- **Install replacements:** drop `<hash>.png` or `<hash>_<anything>.png` anywhere under `textures/` (or `ER_TEXTURE_DIR`). Subfolders are searched recursively (`dump/` is skipped), and packs decode asynchronously into an LRU cache.
- **Format & limits:** replacements must be a whole multiple of the original size (2×, 4×, 8×, up to 16× and 8192 px per side). Mipmaps are generated automatically even with anisotropic filtering off. Standard GS alpha (`0x00–0x80`) maps to PNG `0–255`; textures with alpha above `0x80` are tagged with an `er-alpha=raw` PNG text chunk so dumps round-trip losslessly.
- **Reload in-game:** toggle **PC Options → Display → Custom Textures** off and back on to rescan `textures/` without restarting. Packs are used by the hardware renderer only (`ER_SW_GS=1` ignores them).

### Loose-File Disc Overrides & Unpacking

- Drop replacement disc files into a `mods/` folder next to `game/` (or set `ER_MODS_DIR`) matching the disc's relative paths (case-insensitive) to override files without touching your extracted data.
- Run `cargo xtask unpack [dir]` to unpack `game/ERDATA.BIN` into individual `NNNN.bin` slot files (default `unpacked/`).

### Logs

If the game stops on an error, the reason is saved to `eternal-ring-crash.log` next to the executable. Installed Windows builds also write a full `eternal-ring.log`, keeping the previous run's as `eternal-ring.old.log`. Attach them when reporting a problem.

### Saves

Memory card slot 0 is stored in `saves/mc0/` (override with `ER_SAVE_DIR`). Each save is a subdirectory inside `saves/mc0/`, matching the real PS2 memory card layout. An existing file is replaced only once the game has finished writing it, and quitting waits up to 3 seconds for a save in progress.

## Building from Source

### Requirements

- **Rust:** pinned in [rust-toolchain.toml](rust-toolchain.toml) (`rustup` installs it automatically)
- **clang (LLVM):** compiles the generated C code
- **Windows:** Visual Studio Build Tools with the *Desktop development with C++* workload
- **Linux:** `libudev-dev` and `libasound2-dev` (Debian/Ubuntu) for gamepads and audio
- **macOS:** Xcode Command Line Tools (`libgamecode.dylib` and Apple Silicon/ARM64 builds are supported)
- **ffmpeg** *(optional):* accelerates `.PSS` decoding, though not required since a built-in Rust MPEG-2 decoder is used automatically
- Your own dumped USA disc image of *Eternal Ring*

### Commands

```sh
# 1. Verify your disc image and extract game files into game/
cargo xtask extract path/to/game.iso

# 2. Recompile SLUS_200.15 into C and VU1 code (written to generated/)
cargo xtask recomp

# 3. Build (release) and run
cargo xtask run

# Run headless (no window, log output only)
cargo xtask run --headless

# Build the standalone eternal-ring-setup executable (no game code embedded)
cargo xtask dist

# Optional: unpack game/ERDATA.BIN into unpacked/
cargo xtask unpack
```

<details>
<summary><strong>Environment variables reference</strong></summary>

Overrides apply for the current run only and do not modify `settings.toml`.

| Variable | Values / Purpose |
|---|---|
| `ER_RES_SCALE` | `1`–`4` (default `2`), hardware GS internal resolution multiplier |
| `ER_FPS_LIMIT` | `60`, `120`, `144`, `165`, `240`, `uncapped`, presentation frame cap |
| `ER_ASPECT` | `16:9`, `16:10`, `21:9`, `4:3`, or custom ratio (e.g. `32:9`), aspect ratio |
| `ER_HUD_ASPECT` | `anchored`, `centered`, `stretched`, widescreen 2D HUD mode |
| `ER_FOV` | `0.75`–`1.35`, field of view scale |
| `ER_ANISOTROPY` | `off`, `2x`, `4x`, `8x`, `16x`, anisotropic filtering |
| `ER_VSYNC` | `0` / `1`, toggle VSync |
| `ER_CLASSIC_CONTROLS` | `0` / `1`, start with classic PS2 keyboard controls |
| `ER_MOUSE_SENSITIVITY` | float (default `1.0`), mouse look sensitivity |
| `ER_CUSTOM_TEXTURES` | `0` / `1`, enable or disable HD texture packs |
| `ER_TEXTURE_DIR` | path, custom HD texture pack directory (default `textures/`) |
| `ER_DUMP_TEXTURES` | `1` or path, dump decoded textures as PNGs |
| `ER_MODS_DIR` | path, loose-file disc override folder (default `mods/`) |
| `ER_SAVE_DIR` | path, memory card directory (default `saves/mc0/`) |
| `ER_CONFIG` | path, custom `settings.toml` path |
| `ER_SW_GS` | `1`, force the software GS renderer |
| `ER_GPU_VU1` | `0`, disable GPU VU1 vertex shader offloading |
| `ER_SKIP_FMV` | `1`, skip `.PSS` cutscenes |
| `ER_GS_STATS` | `1`, print periodic renderer and VU1 stats |

</details>

## Repository Layout

| Path | Description |
|---|---|
| `crates/r5900` | R5900 (PS2 EE CPU) instruction decoder and disassembler |
| `crates/formats` | Parsers for ISO 9660, ELF, VU overlays, IRX modules, `ERDATA.BIN`, `.PSS` movies, and game manifests |
| `crates/recomp` | Static recompiler: function discovery, EE → C codegen, and VU1 → native compilation |
| `crates/vu1-check` | Differential test harness comparing compiled VU1 against the interpreter |
| `crates/runtime` | PS2 runtime environment: memory, EE kernel/fibers, IOP, SPU2 + reverb, SIF/MC, VIF/GIF, VU, `wgpu` + software GS, interpolation |
| `crates/game` | Native game frontend: window/presentation, FXAA, FMV playback, input/gamepad, audio, PC Options overlay, dynamic `gamecode` loader (`--features dist`) |
| `crates/setup` | Standalone drag-and-drop GUI & CLI installer (`eternal-ring-setup`) |
| `crates/xtask` | Workspace developer commands (`extract`, `unpack`, `recomp`, `run`, `dist`) |
| `include/` | C headers (`ps2ctx.h`, `ps2recomp.h`) shared between generated code and the runtime |
| `config/` | Game manifest (`slus_200.15.toml`: hashes, overrides, jump tables, hooks) |
| `docs/` | Architecture notes ([architecture.md](docs/architecture.md)), disc analysis ([findings.md](docs/findings.md)), progress log ([progress.md](docs/progress.md)) |

`game/` (extracted disc files) and `generated/` (recompiler output) are created locally and ignored by git.

## Tests

```sh
cargo test --workspace
```

No game files are needed to run the test suite. The recompiler tests assemble small MIPS/VU0/VU1 instruction sequences, translate them, compile the generated C with `clang`, and execute them. The runtime and game crates also validate WGSL shaders with `naga` and exercise the GS, audio, input, and setup code directly.

## Legal

This project is an independent work and is not affiliated with or endorsed by FromSoftware or Sony. Do not commit, upload, or distribute game discs, extracted data, or generated C/binary gamecode, as all of those are derived from copyrighted material.
