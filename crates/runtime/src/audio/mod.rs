//! Audio.
//!
//! Music is MIDI played through Sony's hardware-synth modules (MODMIDI,
//! MODHSYN, LIBSD) driven by FromSoftware's FSIOPSND driver, which also
//! streams voice audio from disc (its `ads*` functions). Those modules run
//! on [`crate::iop`]; the emulated SPU2 drives voices, ADMA streams and
//! reverb, and `crates/game` outputs the mixed 48 kHz stream through cpal.

pub mod adpcm;
pub mod buffer;
pub mod envelope;
pub mod reverb;
pub mod spu2;

pub use spu2::Spu2;
