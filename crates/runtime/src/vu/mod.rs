//! Vector units.
//!
//! * **VU0** is only used in macro mode (COP2 instructions inline in EE code,
//!   about 1,700 of them). The recompiler translates those directly against
//!   `Ctx::vf`/`Ctx::vi`, so nothing lives here for VU0 yet.
//! * **VU1** runs the game's 4 microprograms, linked into the executable as
//!   `.DVP.overlay..*` sections at VU addresses 0x0000, 0x1000, 0x2000 and
//!   0x3000 (about 680 instructions in total). VIF1 loads them and their data
//!   into [`Vu1`]; they do not run yet.

/// In 64-bit instructions.
pub const CODE_SIZE: usize = 2048;
/// In quadwords.
pub const DATA_SIZE: usize = 1024;

pub struct Vu1 {
    pub code: Box<[u64; CODE_SIZE]>,
    pub data: Box<[[u32; 4]; DATA_SIZE]>,
}

impl Default for Vu1 {
    fn default() -> Self {
        Vu1 { code: Box::new([0; CODE_SIZE]), data: Box::new([[0; 4]; DATA_SIZE]) }
    }
}
