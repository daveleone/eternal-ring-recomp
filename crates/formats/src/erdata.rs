//! `ERDATA.BIN`, the game's main data archive (~420 MB).
//!
//! A 16-sector (32 KB) header holds 4096 little-endian `(offset, size)` u32
//! pairs, `(0, 0)` for empty slots. Both are in 2048-byte sectors, offsets
//! counted from the end of the header: the game reads entry `i` with
//! `sceCdRead(lsn + 16 + offset, size, ...)`. See docs/findings.md.

use anyhow::{Context, Result, ensure};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const SECTOR: u64 = 2048;
pub const HEADER_SECTORS: u64 = 16;
pub const HEADER_BYTES: usize = (HEADER_SECTORS * SECTOR) as usize;
pub const SLOTS: usize = HEADER_BYTES / 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TocEntry {
    /// Slot in the table, the number the game asks for.
    pub index: usize,
    /// Sectors after the header.
    pub offset: u32,
    /// Length in sectors.
    pub size: u32,
}

impl TocEntry {
    pub fn byte_offset(&self) -> u64 {
        (HEADER_SECTORS + u64::from(self.offset)) * SECTOR
    }

    pub fn byte_len(&self) -> u64 {
        u64::from(self.size) * SECTOR
    }

    /// File name used by the unpacker: the slot number.
    pub fn file_name(&self) -> String {
        format!("{:04}.bin", self.index)
    }
}

/// Parse the used slots of the table of contents. `header` must hold the
/// whole 32 KB header.
pub fn parse_toc(header: &[u8]) -> Result<Vec<TocEntry>> {
    ensure!(header.len() >= HEADER_BYTES, "ERDATA.BIN header too short ({} bytes)", header.len());
    let pairs = header[..HEADER_BYTES].as_chunks::<8>().0;
    Ok(pairs
        .iter()
        .enumerate()
        .filter_map(|(index, pair)| {
            let offset = u32::from_le_bytes(pair[0..4].try_into().unwrap());
            let size = u32::from_le_bytes(pair[4..8].try_into().unwrap());
            (offset != 0 || size != 0).then_some(TocEntry { index, offset, size })
        })
        .collect())
}

/// Check every entry lies inside an archive of `file_len` bytes.
pub fn validate(entries: &[TocEntry], file_len: u64) -> Result<()> {
    for e in entries {
        let end = e.byte_offset() + e.byte_len();
        ensure!(
            end <= file_len,
            "ERDATA.BIN entry {} (sectors {}+{}) ends at byte {end}, past the end of the file ({file_len})",
            e.index,
            e.offset,
            e.size
        );
    }
    Ok(())
}

/// Read and check the table of contents of an archive.
pub fn read_toc<R: Read + Seek>(archive: &mut R) -> Result<Vec<TocEntry>> {
    let file_len = archive.seek(SeekFrom::End(0))?;
    archive.seek(SeekFrom::Start(0))?;
    let mut header = vec![0u8; HEADER_BYTES];
    archive.read_exact(&mut header).context("reading the ERDATA.BIN header")?;
    let entries = parse_toc(&header)?;
    validate(&entries, file_len)?;
    Ok(entries)
}

/// Copy one entry's bytes into `out`.
pub fn copy_entry<R: Read + Seek, W: Write>(archive: &mut R, entry: &TocEntry, out: &mut W) -> Result<()> {
    archive.seek(SeekFrom::Start(entry.byte_offset()))?;
    let copied = std::io::copy(&mut archive.by_ref().take(entry.byte_len()), out)?;
    ensure!(copied == entry.byte_len(), "ERDATA.BIN entry {} truncated", entry.index);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnpackStats {
    pub entries: usize,
    pub bytes: u64,
}

/// Write every entry of the archive to `out_dir` as `NNNN.bin`, named by slot.
pub fn unpack<R: Read + Seek>(archive: &mut R, out_dir: &Path) -> Result<UnpackStats> {
    let entries = read_toc(archive)?;
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let mut stats = UnpackStats::default();
    for entry in &entries {
        let path = out_dir.join(entry.file_name());
        let mut f = std::io::BufWriter::new(
            std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?,
        );
        copy_entry(archive, entry, &mut f)?;
        f.flush()?;
        stats.entries += 1;
        stats.bytes += entry.byte_len();
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// An archive with the given `(slot, size_in_sectors)` entries packed back to
    /// back; each entry's sectors are filled with its slot number.
    fn archive(entries: &[(usize, u32)]) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_BYTES];
        let mut next = 0u32;
        for &(slot, size) in entries {
            out[slot * 8..slot * 8 + 4].copy_from_slice(&next.to_le_bytes());
            out[slot * 8 + 4..slot * 8 + 8].copy_from_slice(&size.to_le_bytes());
            out.resize(out.len() + (size as u64 * SECTOR) as usize, slot as u8);
            next += size;
        }
        out
    }

    #[test]
    fn entry_zero_is_data_and_empty_slots_are_skipped() {
        let data = archive(&[(0, 3), (2, 1), (4095, 2)]);
        let toc = parse_toc(&data).unwrap();
        assert_eq!(
            toc,
            [
                TocEntry { index: 0, offset: 0, size: 3 },
                TocEntry { index: 2, offset: 3, size: 1 },
                TocEntry { index: 4095, offset: 4, size: 2 },
            ]
        );
        assert_eq!(toc[0].byte_offset(), 32768);
        assert_eq!(toc[1].byte_offset(), 32768 + 3 * 2048);
        assert_eq!(toc[2].byte_len(), 4096);
        // The last entry ends exactly at the end of the file, as on the disc.
        assert_eq!(toc[2].byte_offset() + toc[2].byte_len(), data.len() as u64);
    }

    #[test]
    fn short_headers_and_out_of_range_entries_are_errors() {
        assert!(parse_toc(&[0u8; 8]).is_err());
        let mut data = archive(&[(0, 2)]);
        data.truncate(data.len() - 1);
        assert!(read_toc(&mut Cursor::new(&data)).is_err());
        // A huge offset must not overflow.
        let mut data = vec![0u8; HEADER_BYTES];
        data[0..8].copy_from_slice(&[0xFF; 8]);
        assert!(read_toc(&mut Cursor::new(&data)).is_err());
    }

    #[test]
    fn unpack_writes_each_entry_by_slot() {
        let data = archive(&[(0, 1), (7, 2)]);
        let dir = std::env::temp_dir().join(format!("erdata-unpack-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stats = unpack(&mut Cursor::new(&data), &dir).unwrap();
        assert_eq!(stats, UnpackStats { entries: 2, bytes: 3 * 2048 });
        let e0 = std::fs::read(dir.join("0000.bin")).unwrap();
        let e7 = std::fs::read(dir.join("0007.bin")).unwrap();
        assert_eq!(e0, vec![0u8; 2048]);
        assert_eq!(e7, vec![7u8; 4096]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
