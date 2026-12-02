//! SIF: the link between the EE and the IOP (the I/O processor).
//!
//! The game reaches the IOP through SIF RPC calls into these modules:
//!
//! | Module             | Replacement                                    |
//! |--------------------|------------------------------------------------|
//! | cdvdman (kernel)   | reads from the extracted files in `game/`      |
//! | PADMAN + SIO2MAN   | controllers via gilrs / keyboard              |
//! | MCMAN + MCSERV     | memory card as files in `saves/`               |
//! | FSIOPSND, LIBSD, SDRDRV, MODHSYN, MODMIDI | forwarded to `audio` |
//!
//! Everything except audio is replaced by plain Rust, so no IOP code runs
//! for them.
