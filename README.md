# eternal-ring-recomp

A static recompilation of *Eternal Ring* (PS2, USA, `SLUS_200.15`) into a native PC program.

> **Status:** playable work in progress. The recompiler translates all but five
> of the instructions in the game's functions, and the result compiles and runs
> natively. Startup gets through the IOP and CD/DVD setup, reads `ERDATA.BIN`,
> initialises VU0/VU1 and the graphics library, finds the memory card (`saves/mc0/`),
> and plays the `.PSS` cutscenes out of the box with a built-in MPEG-2 decoder
> (or `ffmpeg` if installed). A `wgpu` hardware GS renderer
> draws at integer-scaled resolution (`ER_RES_SCALE=1..=4`, default `2`, with
> `ER_SW_GS=1` software fallback) and progressive output (interlace half-offset
> disabled), offloading VU1 vertex batches to a native GPU vertex shader and
> supporting high-FPS interpolated rendering (up to 240 Hz / uncapped over the
> 60 Hz simulation). Widescreen (16:9 Hor+, with aspect-correct 2D and HUD), anisotropic
> filtering, an FOV slider, modern controls (WASD + mouse look,
> dual-stick gamepad), and an in-game PC Options overlay (`Esc` / `F9`) with
> persistent settings (`settings.toml`) are included, and music, sound effects,
> voice streaming, and hardware reverb are synthesised by an emulated IOP + SPU2
> through `cpal`. See [docs/progress.md](docs/progress.md).

This repository contains **no game code or data**. You build the port from your own
copy of the game: the tools read your disc image, translate the game's code locally,
and compile it into a native executable on your machine.

## Quick Setup (Prebuilt Release)

If you just want to play without installing Rust or Visual Studio:

1. Download **`eternal-ring-setup`** for your OS from the [Releases](https://github.com/daveleone/eternal-ring-recomp/releases) page.
2. Open it and drop your dumped *Eternal Ring* (USA) disc image (`.iso`, `.bin`, or `.cue`) into the window, or click **Browse…**.
3. Pick an output folder and click **Install**. Setup verifies the disc, extracts the game files, recompiles the PS2 code locally into `gamecode.dll` / `libgamecode.so` (using an installed `clang`/`zig`, or automatically downloading portable Zig on first run), and places a ready-to-play `eternal-ring` executable in your chosen folder.
4. Click **Play** (or run `eternal-ring` directly from that folder later).

A headless CLI mode is also available: `eternal-ring-setup --iso path/to/game.iso --out <output-dir>`.

## Building from Source

### Requirements

- Rust (the version is pinned in `rust-toolchain.toml`; rustup installs it automatically)
- **Windows:** Visual Studio Build Tools with the "Desktop development with C++" workload
- **Linux:** libudev's development files (`libudev-dev` on Debian and Ubuntu), for gamepads
- **clang** (LLVM), used to compile the generated C code
- **ffmpeg** on `PATH` (optional), accelerates `.PSS` cutscene decoding; built-in pure-Rust MPEG-2 decoding is used automatically if absent
- A disc image of *Eternal Ring* (USA) dumped from your own disc

### Commands

```sh
# 1. Copy the game files out of your disc image (checks it is the supported version)
cargo xtask extract path/to/game.iso

# 2. Translate the game's code into C, and its VU1 programs into Rust (written to generated/)
cargo xtask recomp

# 3. Build and run
cargo xtask run

# Or build the standalone distributable setup executable (no game code embedded)
cargo xtask dist

# Optional: unpack game/ERDATA.BIN into unpacked/ (or a folder you name), one NNNN.bin per slot
cargo xtask unpack
```

`cargo xtask run --headless` runs without a window, logging only. Useful environment variables: `ER_RES_SCALE=1..4` (default `2`) sets the hardware GS internal resolution multiplier, `ER_SW_GS=1` forces the software GS renderer, `ER_GPU_VU1=0` disables the GPU VU1 vertex shader, `ER_FPS_LIMIT=60|120|144|165|240|uncapped` sets the presentation frame-rate cap, `ER_ANISOTROPY=off|2x|4x|8x|16x` sets anisotropic filtering, `ER_FOV=0.75..1.35` scales the field of view, `ER_HUD_ASPECT=anchored|centered|stretched` picks how 2D UI fits a wide screen, `ER_VSYNC=0` turns VSync off, and `ER_SKIP_FMV=1` skips `.PSS` cutscenes.

## Controls

A DualShock 2 in the first controller port. Any gamepad works through [gilrs](https://crates.io/crates/gilrs);
the last one used drives the controller, its buttons as on a DualShock 2. When the game
rumbles the DualShock 2, that gamepad rumbles too, if it can (the Rumble setting turns it off).

Modern controls are on by default. The left stick, or WASD, walks and strafes in 3D
gameplay (and navigates in-game menus); the right stick, or the mouse, looks around
smoothly. Click the window during gameplay to capture the mouse; Esc or F1 lets it go.
Button prompt icons in both the PC Options overlay and Eternal Ring's in-game menus
automatically switch between Keyboard & Mouse icons (matching your bindings) and
PlayStation controller icons based on the last device used (configurable via Controls
-> Button Prompts). Keys go by position, so other layouts get the same shape:

| Action (PS2) | Modern | Classic |
|---|---|---|
| Move / Menu D-pad | WASD, arrow keys | arrow keys |
| Attack (Triangle) | Left Click | S |
| Cast Magic (Square) | Right Click | A |
| Interact / Confirm / Slow Walk (Cross) | E (plus Enter / Space / Z in menus) | Z |
| Cycle Magic Ring / Cancel (Circle) | Q, Mouse Wheel (plus Backspace / X in menus) | X |
| Use Quick Item (Select) | F | Backspace |
| Inventory / Camp Menu (Start) | Tab, I | Enter |
| Prev / Next Tab (L1 / R1) | 1 / 2 | Q / W |
| Look Up / Down (L2 / R2) | 3 / 4 | 1 / 2 |

F2 switches between modern and classic controls; `ER_CLASSIC_CONTROLS=1` starts with
classic ones. `ER_MOUSE_SENSITIVITY` scales mouse look (default `1`).

Press Esc or F9 to open the in-game PC Options menu (Display: fullscreen, window
resolution, aspect ratio, widescreen HUD (Anchored / 4:3 Safe / Stretched),
field of view 75%–135%, internal scaling 1×–4×, FXAA / MSAA 4× anti-aliasing,
anisotropic filtering up to 16×, scaling filter, frame rate (60–240 / Uncapped),
VSync, FPS counter; Controls: scheme,
button prompts (Auto / KB & Mouse / Controller), mouse/stick sensitivity, invert Y,
deadzone, rumble, keyboard & mouse remapping; Audio: master volume, mute in background).
The menu draws with the game's own font and menu art once the game has loaded them. F1
releases mouse capture without opening the menu, and F11 or Alt+Enter toggles
borderless fullscreen.

Settings live in `settings.toml` at the top of the checkout, or wherever `ER_CONFIG`
points, and are saved whenever they change. The environment variables above override
it for one run.

F8 switches the window between the picture and all of GS memory.

### HD texture packs

The hardware renderer can dump the game's textures and replace them with
higher-resolution PNGs. Each texture is named by a 64-bit hash of its decoded
pixels and size, so a name stays the same wherever the game puts it in GS memory.

- **Dump:** run with `ER_DUMP_TEXTURES=1` and every new texture is written once as
  `textures/dump/<hash>_<w>x<h>.png` (or set `ER_DUMP_TEXTURES=<folder>`).
  Writing happens on a background thread.
- **Replace:** put `<hash>.png` or `<hash>_<anything>.png` anywhere under
  `textures/` (next to `game/`, or in `ER_TEXTURE_DIR`). Subfolders are searched,
  so each pack can keep its own folder; `dump/` folders are skipped, and when two
  files share a hash the first in name order wins. A replacement must be a whole
  multiple of the original size (for example 2×, 4× or 8×, up to 16× and
  8192 px per side). It is drawn at its full resolution with every PS2 filter
  and wrap mode, mipmaps and anisotropic filtering.
- PNG alpha 255 is the PS2's fully opaque (`0x80`); dumps are written that way.
- PC Options → Display → **Custom Textures** (default On, `custom_textures` in
  `settings.toml`, `ER_CUSTOM_TEXTURES=0|1`) turns replacements off and on; turning
  it on again rescans `textures/`, so you can add packs while playing. The
  software renderer (`ER_SW_GS=1`) does not use packs.

The memory card in port 0 is the folder `saves/mc0/` (set `ER_SAVE_DIR` to keep it
elsewhere): each save is a directory in it, as on a real card.

## Layout

| Path | What it is |
|---|---|
| `crates/r5900` | R5900 (PS2 main CPU) instruction decoder and disassembler |
| `crates/formats` | Readers for ISO 9660, ELF, VU overlay sections, IRX modules, `ERDATA.BIN`, `.PSS` movies |
| `crates/recomp` | The recompiler: finds functions and emits C, and turns the VU1 programs into Rust |
| `crates/vu1-check` | Random VU1 programs, compiled and checked against the interpreter |
| `crates/runtime` | The PS2 environment the translated code runs in (memory, kernel, graphics, audio, I/O) |
| `crates/game` | The final executable: links the runtime with generated code (or loads `gamecode.dll` / `libgamecode.so` in `--features dist` builds) |
| `crates/setup` | Standalone drag-and-drop GUI & CLI setup app (`eternal-ring-setup`) that recompiles a user's disc image locally |
| `crates/xtask` | Project commands (`extract`, `recomp`, `run`, `dist`) |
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
