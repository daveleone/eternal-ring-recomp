//! Minimal ISO 9660 reader: enough to list and read files from a PS2 disc image.
//!
//! PS2 discs are ISO 9660 (with a UDF bridge on DVDs). We only use the ISO 9660
//! primary volume descriptor, which every PS2 disc has. Supports standard
//! 2048-byte `.iso` images, raw 2352-byte `.bin` dumps (Mode 1 and Mode 2/XA),
//! and `.cue` sheets pointing to a `.bin`.

use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SECTOR: u64 = 2048;

/// Candidate `(sector_stride, user_data_offset)` layouts for ISO 9660 images.
const LAYOUTS: &[(u64, u64)] = &[
    (2048, 0),  // Standard ISO
    (2352, 16), // Raw Mode 1 (.bin)
    (2352, 24), // Raw Mode 2 Form 1 / XA (.bin)
];

#[derive(Debug, Clone)]
pub struct Entry {
    /// Path with `/` separators and the `;1` version suffix removed, e.g. `IOP/LIBSD.IRX`.
    pub path: String,
    pub lba: u32,
    pub size: u32,
    pub is_dir: bool,
}

pub struct Iso {
    file: File,
    sector_stride: u64,
    data_offset: u64,
}

impl Iso {
    pub fn open(path: &Path) -> Result<Self> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "chd" {
            bail!("CHD images are not supported yet; convert to ISO first with `chdman extractdvd -i input.chd -o output.iso`.");
        }
        if matches!(ext.as_str(), "zip" | "7z" | "rar" | "gz" | "xz" | "zst") {
            bail!("This file is a compressed archive (.{ext}); extract the disc image first.");
        }

        let image_path = if ext == "cue" {
            resolve_cue_bin(path)?
        } else {
            path.to_path_buf()
        };

        let mut file = File::open(&image_path).with_context(|| format!("opening {}", image_path.display()))?;

        // Sniff common non-ISO formats for clearer user errors.
        let mut head = [0u8; 8];
        if file.read_exact(&mut head).is_ok() {
            if &head == b"MComprHD" {
                bail!("CHD images are not supported yet; convert to ISO first with `chdman extractdvd -i input.chd -o output.iso`.");
            }
            if &head[..2] == b"PK" || &head[..6] == b"7z\xBC\xAF\x27\x1C" || &head[..4] == b"Rar!" {
                bail!("This file is a compressed archive; extract the disc image first.");
            }
        }

        for &(stride, offset) in LAYOUTS {
            if file.seek(SeekFrom::Start(16 * stride + offset)).is_err() {
                continue;
            }
            let mut pvd_head = [0u8; 6];
            if file.read_exact(&mut pvd_head).is_ok() && pvd_head[0] == 1 && &pvd_head[1..6] == b"CD001" {
                return Ok(Iso { file, sector_stride: stride, data_offset: offset });
            }
        }

        bail!("not an ISO 9660 image (no primary volume descriptor)");
    }

    pub fn read_sectors(&mut self, lba: u32, count: u32) -> Result<Vec<u8>> {
        let mut buf = vec![0; (count as u64 * SECTOR) as usize];
        if self.sector_stride == SECTOR && self.data_offset == 0 {
            self.file.seek(SeekFrom::Start(lba as u64 * SECTOR))?;
            self.file.read_exact(&mut buf).context("reading past end of image")?;
            return Ok(buf);
        }
        for i in 0..count as u64 {
            let pos = (lba as u64 + i) * self.sector_stride + self.data_offset;
            self.file.seek(SeekFrom::Start(pos))?;
            let dst = (i * SECTOR) as usize;
            self.file.read_exact(&mut buf[dst..dst + SECTOR as usize]).context("reading past end of image")?;
        }
        Ok(buf)
    }

    /// Read a whole file into memory.
    pub fn read(&mut self, e: &Entry) -> Result<Vec<u8>> {
        ensure!(!e.is_dir, "{} is a directory", e.path);
        let mut buf = Vec::with_capacity(e.size as usize);
        self.copy_to(e, &mut buf).with_context(|| format!("reading {}", e.path))?;
        Ok(buf)
    }

    /// Copy a file to `out` without holding it all in memory (ERDATA.BIN is 400+ MB).
    pub fn copy_to(&mut self, e: &Entry, out: &mut impl std::io::Write) -> Result<()> {
        self.copy_to_with_progress(e, out, |_| Ok(()))
    }

    /// Copy a file to `out`, invoking `on_chunk(bytes_just_written)` periodically.
    /// Returning an error from `on_chunk` aborts the copy (used for cancellation).
    pub fn copy_to_with_progress(
        &mut self,
        e: &Entry,
        out: &mut impl std::io::Write,
        mut on_chunk: impl FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        ensure!(!e.is_dir, "{} is a directory", e.path);
        let mut remaining = e.size as u64;
        if self.sector_stride == SECTOR && self.data_offset == 0 {
            self.file.seek(SeekFrom::Start(e.lba as u64 * SECTOR))?;
            let mut buf = vec![0u8; 256 * 1024];
            while remaining > 0 {
                let want = remaining.min(buf.len() as u64) as usize;
                let n = self.file.read(&mut buf[..want])?;
                ensure!(n > 0, "{}: image truncated", e.path);
                out.write_all(&buf[..n])?;
                remaining -= n as u64;
                on_chunk(n as u64)?;
            }
            return Ok(());
        }

        let mut sector_buf = [0u8; SECTOR as usize];
        let mut sector = e.lba as u64;
        while remaining > 0 {
            let want = remaining.min(SECTOR) as usize;
            let pos = sector * self.sector_stride + self.data_offset;
            self.file.seek(SeekFrom::Start(pos))?;
            self.file
                .read_exact(&mut sector_buf[..want])
                .with_context(|| format!("{}: image truncated", e.path))?;
            out.write_all(&sector_buf[..want])?;
            remaining -= want as u64;
            sector += 1;
            on_chunk(want as u64)?;
        }
        Ok(())
    }

    /// Recursively list every file and directory.
    pub fn list(&mut self) -> Result<Vec<Entry>> {
        let pvd = self.read_sectors(16, 1)?;
        let root = parse_record(&pvd[156..190]).context("bad root directory record")?;
        let mut out = Vec::new();
        self.walk(root.0, root.1, "", &mut out, 0)?;
        Ok(out)
    }

    pub fn find(&mut self, path: &str) -> Result<Entry> {
        let want = path.replace('\\', "/").to_ascii_uppercase();
        self.list()?.into_iter().find(|e| e.path == want).with_context(|| format!("{path} not found in disc image"))
    }

    fn walk(&mut self, lba: u32, size: u32, prefix: &str, out: &mut Vec<Entry>, depth: u32) -> Result<()> {
        if depth > 8 {
            bail!("directory nesting too deep");
        }
        let data = self.read_sectors(lba, size.div_ceil(SECTOR as u32))?;
        let mut pos = 0;
        while pos < data.len() {
            let len = data[pos] as usize;
            if len == 0 {
                // Records never cross sectors; skip to the next one.
                pos = (pos / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            let rec = data.get(pos..pos + len).context("truncated directory record")?;
            let (rlba, rsize, flags, name) = parse_record(rec).context("bad directory record")?;
            pos += len;
            if name == [0] || name == [1] {
                continue; // "." and ".."
            }
            let name = String::from_utf8_lossy(&name);
            let name = name.split(';').next().unwrap_or_default();
            let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
            let is_dir = flags & 2 != 0;
            out.push(Entry { path: path.clone(), lba: rlba, size: rsize, is_dir });
            if is_dir {
                self.walk(rlba, rsize, &path, out, depth + 1)?;
            }
        }
        Ok(())
    }
}

/// Returns (lba, size, flags, name) from a directory record.
fn parse_record(r: &[u8]) -> Option<(u32, u32, u8, Vec<u8>)> {
    let lba = u32::from_le_bytes(r.get(2..6)?.try_into().ok()?);
    let size = u32::from_le_bytes(r.get(10..14)?.try_into().ok()?);
    let flags = *r.get(25)?;
    let name_len = *r.get(32)? as usize;
    let name = r.get(33..33 + name_len)?.to_vec();
    Some((lba, size, flags, name))
}

/// Resolve the first `FILE "..."` target from a `.cue` sheet relative to its directory.
fn resolve_cue_bin(cue_path: &Path) -> Result<PathBuf> {
    let text = std::fs::read_to_string(cue_path).with_context(|| format!("reading {}", cue_path.display()))?;
    for line in text.lines() {
        let trimmed = line.trim();
        let rest = if let Some(r) = trimmed.strip_prefix("FILE ").or_else(|| trimmed.strip_prefix("file ")) {
            r.trim()
        } else {
            continue;
        };
        let target = if let Some(after_quote) = rest.strip_prefix('"') {
            after_quote.split('"').next().unwrap_or("")
        } else {
            rest.split_whitespace().next().unwrap_or("")
        };
        if !target.is_empty() {
            let candidate = cue_path.parent().unwrap_or_else(|| Path::new(".")).join(target);
            ensure!(
                candidate.exists(),
                "CUE sheet {} references missing file {}",
                cue_path.display(),
                candidate.display()
            );
            return Ok(candidate);
        }
    }
    bail!("CUE sheet {} contains no FILE entry", cue_path.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_fake_image(stride: usize, offset: usize) -> Vec<u8> {
        let mut data = vec![0u8; 18 * stride];
        let pvd = &mut data[16 * stride + offset..16 * stride + offset + 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        // Root directory record at PVD+156 pointing to LBA 17, size 2048
        let rec = &mut pvd[156..190];
        rec[0] = 34;
        rec[2..6].copy_from_slice(&17u32.to_le_bytes());
        rec[10..14].copy_from_slice(&2048u32.to_le_bytes());
        rec[25] = 2; // directory
        rec[32] = 1;
        rec[33] = 0;
        data
    }

    #[test]
    fn opens_raw_mode2_bin_and_cue() {
        let dir = std::env::temp_dir().join(format!("er-iso-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("disc.bin");
        let cue = dir.join("disc.cue");
        std::fs::write(&bin, make_fake_image(2352, 24)).unwrap();
        std::fs::write(&cue, "FILE \"disc.bin\" BINARY\n  TRACK 01 MODE2/2352\n").unwrap();

        let mut iso = Iso::open(&bin).expect("open raw mode2 bin");
        assert_eq!(iso.sector_stride, 2352);
        assert_eq!(iso.data_offset, 24);
        assert!(iso.list().unwrap().is_empty());

        let iso2 = Iso::open(&cue).expect("open via cue");
        assert_eq!(iso2.sector_stride, 2352);

        let chd = dir.join("disc.chd");
        std::fs::File::create(&chd).unwrap().write_all(b"MComprHD").unwrap();
        let err = Iso::open(&chd).err().unwrap().to_string();
        assert!(err.contains("chdman"), "unexpected err: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
