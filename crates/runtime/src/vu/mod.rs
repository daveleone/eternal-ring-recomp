//! Vector units.
//!
//! * **VU0** is only used in macro mode (COP2 instructions inline in EE code,
//!   about 1,700 of them). The recompiler translates those directly against
//!   `Ctx::vf`/`Ctx::vi`, so nothing lives here for VU0 yet.
//! * **VU1** runs the game's 4 microprograms, linked into the executable as
//!   `.DVP.overlay..*` sections at VU addresses 0x0000, 0x1000, 0x2000 and
//!   0x3000 (about 680 instructions in total). Plan: translate each one by
//!   hand into Rust here (or into GPU shaders later), verified against an
//!   interpreter run on captured inputs.
