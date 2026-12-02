//! Audio.
//!
//! Music is MIDI played through Sony's hardware-synth modules (MODMIDI,
//! MODHSYN, LIBSD) driven by FromSoftware's FSIOPSND driver, which also
//! streams voice audio from disc (its `ads*` functions). Plan: run those
//! original IOP modules on a small R3000 interpreter with an SPU2 emulation,
//! for audio only, and output through cpal.
