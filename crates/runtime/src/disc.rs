//! The game disc, made from the files `cargo xtask extract` copied out of it.
//!
//! The files are laid out one after another in path order, each from the
//! start of a 2048-byte sector, so every file has a sector number (LSN) as on
//! the real disc. They are not the real disc's numbers: the game only reads
//! from what `sceCdSearchFile` gave it, plus offsets of its own.

use anyhow::{Context, Result, ensure};
use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const SECTOR_SIZE: usize = 2048;
/// Where the first file starts: past where a real disc keeps its volume
/// descriptors and directories.
const FIRST_LSN: u32 = 0x200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// As on the disc: upper case, `\` between directories, no version.
    pub path: String,
    pub lsn: u32,
    pub size: u32,
}

impl Entry {
    fn sectors(&self) -> u32 {
        self.size.div_ceil(SECTOR_SIZE as u32)
    }
}

#[derive(Debug, Default)]
pub struct Disc {
    /// By LSN, which is also path order.
    entries: Vec<Entry>,
    hosts: Vec<PathBuf>,
    /// The file last read from, kept open: reads come in runs from one file.
    open: RefCell<Option<(usize, File)>>,
}

impl Disc {
    /// Merge the extracted disc with loose files from a sibling `mods/`
    /// directory or `ER_MODS_DIR`. Paths are relative to each root and
    /// case insensitive. Reopen the disc after changing files.
    pub fn open(dir: &Path) -> Result<Self> {
        let overrides =
            std::env::var_os("ER_MODS_DIR").map(PathBuf::from).unwrap_or_else(|| dir.with_file_name("mods"));
        Self::open_with_overrides(dir, &overrides)
    }
    fn open_with_overrides(dir: &Path, overrides: &Path) -> Result<Self> {
        let mut paths = std::collections::BTreeMap::new();
        collect(dir, dir, &mut paths)?;
        // Merge by ISO name before assigning sectors, retaining actual host spelling.
        if overrides.is_dir() {
            collect(overrides, overrides, &mut paths)?;
        }
        let mut hosts = Vec::new();
        let mut entries = Vec::new();
        let mut lsn = FIRST_LSN;
        for (path, (host, size)) in paths {
            hosts.push(host);
            let size = u32::try_from(size).with_context(|| format!("{path} is over 4 GB"))?;
            let entry = Entry { path, lsn, size };
            lsn += entry.sectors().max(1);
            entries.push(entry);
        }
        ensure!(!entries.is_empty(), "no game files in {}", dir.display());
        Ok(Disc { entries, hosts, open: RefCell::new(None) })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// `name` as the game writes it: `\ERDATA.BIN;1`, any case.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        let name = name.split(';').next().unwrap_or(name).trim_start_matches('\\').replace('/', "\\");
        self.entries.iter().find(|e| e.path.eq_ignore_ascii_case(&name))
    }

    /// The whole of a file, by its name as for [`Disc::find`].
    pub fn file(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(e) = self.find(name) else { return Ok(None) };
        let mut data = vec![0; e.size as usize];
        self.read(e.lsn, &mut data)?;
        Ok(Some(data))
    }

    /// Fills `out` from sector `lsn` on. Bytes outside every file (between
    /// files, past a file's end, past the disc) read as 0, as the real
    /// disc's padding does. Returns false if any sector lies outside every file.
    pub fn read(&self, lsn: u32, out: &mut [u8]) -> Result<bool> {
        out.fill(0);
        let start = u64::from(lsn) * SECTOR_SIZE as u64;
        let end = start + out.len() as u64;
        let mut inside = true;
        let mut pos = start;
        for (i, e) in self.entries.iter().enumerate() {
            let file_start = u64::from(e.lsn) * SECTOR_SIZE as u64;
            let file_end = file_start + u64::from(e.sectors()) * SECTOR_SIZE as u64;
            if file_end <= pos || file_start >= end {
                continue;
            }
            inside &= file_start <= pos;
            let from = pos.max(file_start);
            let to = end.min(file_start + u64::from(e.size));
            if from < to {
                let dest = &mut out[(from - start) as usize..(to - start) as usize];
                self.read_file(i, from - file_start, dest).with_context(|| format!("reading {}", e.path))?;
            }
            pos = file_end.min(end);
        }
        Ok(inside && pos == end)
    }

    fn read_file(&self, index: usize, offset: u64, out: &mut [u8]) -> Result<()> {
        let mut open = self.open.borrow_mut();
        if open.as_ref().is_none_or(|(i, _)| *i != index) {
            let host = &self.hosts[index];
            *open = Some((index, File::open(host).with_context(|| format!("opening {}", host.display()))?));
        }
        let (_, file) = open.as_mut().unwrap();
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(out)?;
        Ok(())
    }
}

fn collect(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, (PathBuf, u64)>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect(root, &path, out)?;
        } else {
            let relative = path.strip_prefix(root)?.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "\\");
            out.insert(relative.to_ascii_uppercase(), (path, entry.metadata()?.len()));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A disc with `A.BIN` (3000 bytes of 1s) and `SUB/B.BIN` (2048 bytes of 2s).
    pub(crate) fn sample(name: &str) -> Disc {
        let dir = std::env::temp_dir().join(format!("er-disc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("SUB")).unwrap();
        std::fs::write(dir.join("A.BIN"), [1u8; 3000]).unwrap();
        std::fs::write(dir.join("SUB").join("B.BIN"), [2u8; 2048]).unwrap();
        Disc::open_with_overrides(&dir, &dir.join("absent")).unwrap()
    }

    #[test]
    fn loose_override_applies_to_names_and_sectors() {
        let root = std::env::temp_dir().join(format!("er-mod-test-{}", std::process::id()));
        let data = root.join("game");
        let mods = root.join("mods");
        for d in [&data, &mods] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(data.join("ERDATA.BIN"), b"base").unwrap();
        std::fs::write(mods.join("erdata.bin"), b"mod").unwrap();
        let disc = Disc::open_with_overrides(&data, &mods).unwrap();
        assert_eq!(disc.entries().len(), 1);
        assert_eq!(disc.file("ERDATA.BIN;1").unwrap().unwrap(), b"mod");
        let mut bytes = [0; 4];
        disc.read(FIRST_LSN, &mut bytes).unwrap();
        assert_eq!(&bytes, b"mod\0");
        drop(disc);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn files_get_consecutive_sectors_in_path_order() {
        let disc = sample("layout");
        let e = disc.entries();
        assert_eq!(e[0], Entry { path: "A.BIN".into(), lsn: FIRST_LSN, size: 3000 });
        assert_eq!(e[1], Entry { path: "SUB\\B.BIN".into(), lsn: FIRST_LSN + 2, size: 2048 });
    }

    #[test]
    fn find_takes_the_names_the_game_uses() {
        let disc = sample("find");
        assert_eq!(disc.find("\\SUB\\B.BIN;1").unwrap().lsn, FIRST_LSN + 2);
        assert_eq!(disc.find("\\a.bin;1").unwrap().size, 3000);
        assert!(disc.find("\\C.BIN;1").is_none());
    }

    #[test]
    fn reads_pad_files_to_whole_sectors() {
        let disc = sample("read");
        let mut out = vec![0xFF; 3 * SECTOR_SIZE];
        assert!(disc.read(FIRST_LSN, &mut out).unwrap());
        assert!(out[..3000].iter().all(|&b| b == 1));
        assert!(out[3000..2 * SECTOR_SIZE].iter().all(|&b| b == 0), "padding");
        assert!(out[2 * SECTOR_SIZE..].iter().all(|&b| b == 2));

        let mut past = vec![0xFF; 2 * SECTOR_SIZE];
        assert!(!disc.read(FIRST_LSN + 2, &mut past).unwrap(), "runs past the last file");
        assert!(past[..SECTOR_SIZE].iter().all(|&b| b == 2) && past[SECTOR_SIZE..].iter().all(|&b| b == 0));
        assert!(!disc.read(0, &mut [0; 16]).unwrap(), "before the first file");
    }
}
