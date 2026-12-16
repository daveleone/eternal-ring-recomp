//! Minimal ISO 9660 reader: enough to list and read files from a PS2 disc image.
//!
//! PS2 discs are ISO 9660 (with a UDF bridge on DVDs). We only use the ISO 9660
//! primary volume descriptor, which every PS2 disc has. Supports standard
//! 2048-byte `.iso` images, raw 2352-byte `.bin` dumps (Mode 1 and Mode 2/XA),
//! and `.cue` sheets pointing to a `.bin`.

use anyhow::{Context, Result, bail, ensure};
use std::collections::HashMap;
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

const MAX_READ: u64 = 512 * 1024 * 1024;

pub(crate) fn validate_path(path: &str) -> Result<()> {
    for part in path.split(['/', '\\']) {
        ensure!(
            !matches!(part, "" | "." | "..")
                && !part.contains(':')
                && !part.chars().any(char::is_control)
                && !part.ends_with(' '),
            "unsafe disc path {path:?}"
        );
    }
    Ok(())
}

struct Directory {
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
}

pub struct Iso {
    directory: Option<Directory>,
    sectors: u64,
    file: File,
    sector_stride: u64,
    data_offset: u64,
}

impl Iso {
    pub fn open(path: &Path) -> Result<Self> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "chd" {
            bail!(
                "CHD images are not supported yet; convert to ISO first with `chdman extractdvd -i input.chd -o output.iso`."
            );
        }
        if matches!(ext.as_str(), "zip" | "7z" | "rar" | "gz" | "xz" | "zst") {
            bail!("This file is a compressed archive (.{ext}); extract the disc image first.");
        }

        let image_path = if ext == "cue" { resolve_cue_bin(path)? } else { path.to_path_buf() };

        let mut file = File::open(&image_path).with_context(|| format!("opening {}", image_path.display()))?;

        // Sniff common non-ISO formats for clearer user errors.
        let mut head = [0u8; 8];
        if file.read_exact(&mut head).is_ok() {
            if &head == b"MComprHD" {
                bail!(
                    "CHD images are not supported yet; convert to ISO first with `chdman extractdvd -i input.chd -o output.iso`."
                );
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
                return Ok(Iso {
                    directory: None,
                    sectors: file.metadata()?.len() / stride,
                    file,
                    sector_stride: stride,
                    data_offset: offset,
                });
            }
        }

        bail!("not an ISO 9660 image (no primary volume descriptor)");
    }

    fn check_extent(&self, lba: u32, bytes: u64) -> Result<()> {
        ensure!(u64::from(lba) + bytes.div_ceil(SECTOR) <= self.sectors, "extent outside disc image");
        Ok(())
    }

    fn buffer(&self, lba: u32, bytes: u64) -> Result<Vec<u8>> {
        self.check_extent(lba, bytes)?;
        ensure!(bytes <= MAX_READ, "extent too large for in-memory read; use copy_to");
        let mut buf = Vec::new();
        buf.try_reserve_exact(usize::try_from(bytes)?)?;
        Ok(buf)
    }

    pub fn read_sectors(&mut self, lba: u32, count: u32) -> Result<Vec<u8>> {
        let bytes = u64::from(count) * SECTOR;
        let mut buf = self.buffer(lba, bytes)?;
        self.transfer(lba, bytes, &mut buf, |_| Ok(()))?;
        Ok(buf)
    }

    /// Read a whole file into memory.
    pub fn read(&mut self, e: &Entry) -> Result<Vec<u8>> {
        ensure!(!e.is_dir, "{} is a directory", e.path);
        let mut buf = self.buffer(e.lba, e.size.into())?;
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
        on_chunk: impl FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        ensure!(!e.is_dir, "{} is a directory", e.path);
        validate_path(&e.path)?;
        self.check_extent(e.lba, e.size.into())?;
        self.transfer(e.lba, e.size.into(), out, on_chunk)
    }

    fn transfer(
        &mut self,
        lba: u32,
        mut remaining: u64,
        out: &mut impl std::io::Write,
        mut progress: impl FnMut(u64) -> Result<()>,
    ) -> Result<()> {
        self.file.seek(SeekFrom::Start(u64::from(lba) * self.sector_stride))?;
        let stride = self.sector_stride as usize;
        let offset = self.data_offset as usize;
        let mut batch = vec![0; remaining.div_ceil(SECTOR).min(128) as usize * stride];
        while remaining > 0 {
            let count = remaining.div_ceil(SECTOR).min(128) as usize;
            let raw = &mut batch[..count * stride];
            self.file.read_exact(raw).context("truncated disc image")?;
            // Compact in place. Each destination ends before the next sector starts.
            if self.sector_stride != SECTOR {
                for i in 0..count {
                    let start = i * stride + offset;
                    raw.copy_within(start..start + SECTOR as usize, i * SECTOR as usize);
                }
            }
            let n = remaining.min(count as u64 * SECTOR);
            out.write_all(&raw[..n as usize])?;
            remaining -= n;
            progress(n)?;
        }
        Ok(())
    }

    /// Recursively list every file and directory.
    pub fn list(&mut self) -> Result<Vec<Entry>> {
        Ok(self.directory()?.entries.clone())
    }

    pub fn find(&mut self, path: &str) -> Result<Entry> {
        validate_path(path)?;
        let want = path.replace('\\', "/").to_ascii_uppercase();
        let directory = self.directory()?;
        let i = directory.index.get(&want).with_context(|| format!("{path} not found in disc image"))?;
        Ok(directory.entries[*i].clone())
    }

    fn directory(&mut self) -> Result<&Directory> {
        if self.directory.is_none() {
            let pvd = self.read_sectors(16, 1)?;
            let blocks = u32::from_le_bytes(pvd[80..84].try_into()?);
            let block_size = u16::from_le_bytes(pvd[128..130].try_into()?);
            ensure!(pvd[6] == 1 && u64::from(block_size) == SECTOR, "unsupported ISO volume descriptor");
            ensure!((17..=self.sectors).contains(&u64::from(blocks)), "invalid ISO volume size");
            self.sectors = blocks.into();
            let (lba, size, flags, name) = parse_record(&pvd[156..190]).context("bad root directory record")?;
            ensure!(flags & 2 != 0 && name == [0], "invalid root directory");
            let mut entries = Vec::new();
            let mut budget = 32 * 1024 * 1024u32;
            self.walk(lba, size, "", &mut entries, 0, &mut budget)?;
            let mut index = HashMap::new();
            for (i, e) in entries.iter().enumerate() {
                index.entry(e.path.to_ascii_uppercase()).or_insert(i);
            }
            self.directory = Some(Directory { entries, index });
        }
        self.directory.as_ref().context("missing directory")
    }

    fn walk(
        &mut self,
        lba: u32,
        size: u32,
        prefix: &str,
        out: &mut Vec<Entry>,
        depth: u32,
        budget: &mut u32,
    ) -> Result<()> {
        if depth > 8 {
            bail!("directory nesting too deep");
        }
        ensure!(size > 0, "empty directory extent");
        let count = size.div_ceil(SECTOR as u32);
        *budget = budget
            .checked_sub(count.checked_mul(SECTOR as u32).context("directory size overflow")?)
            .context("directory tree too large")?;
        let mut data = self.read_sectors(lba, count)?;
        data.truncate(size as usize);
        let mut pos = 0;
        while pos < data.len() {
            let len = data[pos] as usize;
            if len == 0 {
                // Records never cross sectors; skip to the next one.
                pos = (pos / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            ensure!(pos % SECTOR as usize + len <= SECTOR as usize, "directory record crosses sector");
            let rec = data.get(pos..pos + len).context("truncated directory record")?;
            let (rlba, rsize, flags, name) = parse_record(rec).context("bad directory record")?;
            pos += len;
            self.check_extent(rlba, rsize.into())?;
            if name == [0] || name == [1] {
                continue; // "." and ".."
            }
            let name = std::str::from_utf8(&name)?;
            ensure!(!name.contains(['/', '\\']), "separator in disc name");
            validate_path(name)?;
            let name = name.split(';').next().unwrap_or_default();
            validate_path(name)?;
            let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
            let is_dir = flags & 2 != 0;
            ensure!(out.len() < 65536 && path.len() <= 512, "directory index too large");
            out.push(Entry { path: path.clone(), lba: rlba, size: rsize, is_dir });
            if is_dir {
                self.walk(rlba, rsize, &path, out, depth + 1, budget)?;
            }
        }
        Ok(())
    }
}

/// Returns (lba, size, flags, name) from a directory record.
fn parse_record(r: &[u8]) -> Option<(u32, u32, u8, Vec<u8>)> {
    if r.len() < 34 || r[0] as usize != r.len() || r[32] == 0 {
        return None;
    }
    let lba = u32::from_le_bytes(r.get(2..6)?.try_into().ok()?);
    let size = u32::from_le_bytes(r.get(10..14)?.try_into().ok()?);
    let flags = *r.get(25)?;
    let name_len = *r.get(32)? as usize;
    let name = r.get(33..33 + name_len)?.to_vec();
    Some((lba, size, flags, name))
}

/// Resolve the first `FILE "..."` target from a `.cue` sheet relative to its directory.
fn resolve_cue_bin(cue_path: &Path) -> Result<PathBuf> {
    let mut text = String::new();
    File::open(cue_path)?.take(1024 * 1024 + 1).read_to_string(&mut text)?;
    ensure!(text.len() <= 1024 * 1024, "CUE sheet too large");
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
            validate_path(target)?;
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
        pvd[6] = 1;
        pvd[80..84].copy_from_slice(&18u32.to_le_bytes());
        pvd[128..130].copy_from_slice(&2048u16.to_le_bytes());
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

    fn with_image(data: &[u8], test: impl FnOnce(&mut Iso)) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "er-{}-{}.bin",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&path, data).unwrap();
        test(&mut Iso::open(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    fn image_with(name: &[u8]) -> Vec<u8> {
        let mut data = make_fake_image(2048, 0);
        let rec = &mut data[17 * 2048..];
        rec[0] = (33 + name.len()).next_multiple_of(2) as u8;
        rec[32] = name.len() as u8;
        rec[33..33 + name.len()].copy_from_slice(name);
        data
    }

    #[test]
    fn caches_index_and_checks_paths() {
        with_image(&image_with(b"TEST;1"), |iso| {
            assert_eq!(iso.find("test").unwrap().path, "TEST");
            iso.sectors = 0; // A second traversal would fail.
            assert_eq!(iso.list().unwrap().len(), 1);
            assert!(iso.find("TEST").is_ok());
        });
        for name in ["..", "../a", "/a", "C:\\a", "a\\..\\b", "a\0", "a\n", "..;1"] {
            with_image(&image_with(name.as_bytes()), |iso| assert!(iso.list().is_err()));
            if name != "..;1" {
                assert!(validate_path(name).is_err());
            }
        }
    }

    #[test]
    fn rejects_bad_records_and_extents() {
        for at in [
            16 * 2048 + 6,
            16 * 2048 + 83,
            16 * 2048 + 129,
            16 * 2048 + 156,
            16 * 2048 + 169,
            17 * 2048 + 5,
            17 * 2048 + 32,
        ] {
            let mut data = image_with(b"A");
            data[at] = 255;
            with_image(&data, |iso| {
                assert!(iso.list().is_err());
                assert!(iso.read_sectors(0, u32::MAX).is_err());
            });
        }
    }

    #[test]
    fn raw_batches_skip_sector_headers_and_trim_last_sector() {
        for offset in [16, 24] {
            let mut data = make_fake_image(2352, offset);
            let mut expected = Vec::new();
            for i in 0..130 {
                let mut sector = [255; 2352];
                sector[offset..offset + 2048].fill(i);
                expected.extend_from_slice(&sector[offset..offset + 2048]);
                data.extend_from_slice(&sector);
            }
            with_image(&data, |iso| {
                assert_eq!(iso.read_sectors(18, 130).unwrap(), expected);
                let e = Entry { path: "A".into(), size: expected.len() as u32 - 7, lba: 18, is_dir: false };
                let mut out = Vec::new();
                let mut chunks = Vec::new();
                iso.copy_to_with_progress(&e, &mut out, |n| {
                    chunks.push(n);
                    Ok(())
                })
                .unwrap();
                assert_eq!(chunks, [128 * 2048, 4096 - 7]);
                assert_eq!(out, expected[..expected.len() - 7]);
            });
        }
    }
}
