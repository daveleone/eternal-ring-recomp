//! Audio.
//!
//! Music is MIDI played through Sony's hardware-synth modules (MODMIDI,
//! MODHSYN, LIBSD) driven by FromSoftware's FSIOPSND driver, which also
//! streams voice audio from disc (its `ads*` functions). Those modules run
//! on [`crate::iop`]; what is left is an SPU2 for them to drive, and output
//! through cpal.
