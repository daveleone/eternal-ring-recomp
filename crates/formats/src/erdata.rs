//! `ERDATA.BIN`, the game's main data archive (~420 MB).
//!
//! From the first look at the disc: it starts with a table of little-endian
//! `(offset, size)` u32 pairs where each entry's offset is the previous entry's
//! offset + size, with `(0, 0)` pairs as empty slots. The unit (bytes, 2 KB
//! sectors, or something else) is not confirmed yet: see docs/findings.md.

use anyhow::{Result, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TocEntry {
    pub index: usize,
    pub offset: u32,
    pub size: u32,
}

/// Parse the table of contents from the start of the archive.
/// `header` must contain at least the table itself.
pub fn parse_toc(header: &[u8]) -> Result<Vec<TocEntry>> {
    ensure!(header.len() >= 8, "ERDATA.BIN header too short");
    // The first entry describes the table itself: (0, table_size).
    let table_units = u32::from_le_bytes(header[4..8].try_into()?);
    let mut entries = Vec::new();
    for (index, pair) in header.as_chunks::<8>().0.iter().enumerate() {
        let offset = u32::from_le_bytes(pair[0..4].try_into()?);
        let size = u32::from_le_bytes(pair[4..8].try_into()?);
        if index > 0 && offset == 0 && size == 0 {
            continue;
        }
        if index > 0 && offset < table_units {
            break; // ran past the table into data
        }
        entries.push(TocEntry { index, offset, size });
    }
    Ok(entries)
}
