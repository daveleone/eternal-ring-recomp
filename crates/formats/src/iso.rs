//! Minimal ISO 9660 reader: enough to list and read files from a PS2 DVD image.
//!
//! PS2 discs are ISO 9660 (with a UDF bridge on DVDs). We only use the ISO 9660
//! primary volume descriptor, which every PS2 disc has.

use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const SECTOR: u64 = 2048;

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
}

impl Iso {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut iso = Iso { file };
        let pvd = iso.read_sectors(16, 1)?;
        ensure!(pvd[0] == 1 && &pvd[1..6] == b"CD001", "not an ISO 9660 image (no primary volume descriptor)");
        Ok(iso)
    }

    pub fn read_sectors(&mut self, lba: u32, count: u32) -> Result<Vec<u8>> {
        let mut buf = vec![0; (count as u64 * SECTOR) as usize];
        self.file.seek(SeekFrom::Start(lba as u64 * SECTOR))?;
        self.file.read_exact(&mut buf).context("reading past end of image")?;
        Ok(buf)
    }

    /// Read a whole file into memory.
    pub fn read(&mut self, e: &Entry) -> Result<Vec<u8>> {
        ensure!(!e.is_dir, "{} is a directory", e.path);
        let mut buf = vec![0; e.size as usize];
        self.file.seek(SeekFrom::Start(e.lba as u64 * SECTOR))?;
        self.file.read_exact(&mut buf).with_context(|| format!("reading {}", e.path))?;
        Ok(buf)
    }

    /// Copy a file to `out` without holding it all in memory (ERDATA.BIN is 400+ MB).
    pub fn copy_to(&mut self, e: &Entry, out: &mut impl std::io::Write) -> Result<()> {
        self.file.seek(SeekFrom::Start(e.lba as u64 * SECTOR))?;
        let copied = std::io::copy(&mut (&mut self.file).take(e.size as u64), out)?;
        ensure!(copied == e.size as u64, "{}: image truncated", e.path);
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
