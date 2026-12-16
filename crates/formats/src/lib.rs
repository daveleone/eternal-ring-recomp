//! Readers for the file formats on the Eternal Ring disc.
//!
//! Everything here parses bytes the user supplies from their own disc, so every
//! reader must reject malformed input with an error rather than panic.

pub mod elf;
pub mod erdata;
pub mod irx;
pub mod iso;
pub mod manifest;
pub mod pss;
pub mod system_cnf;
