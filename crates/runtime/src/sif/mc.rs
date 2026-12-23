//! MCSERV, the IOP module that serves the EE's memory card library (libmc).
//!
//! Port 0 holds a formatted 8 MB PS2 card whose files are a folder on the
//! host; port 1 is empty. Every command finishes at once and leaves its
//! result in the receive buffer, where `sceMcSync` picks it up. Functions as
//! this game's libmc (1650) calls them, all on server 0x400:
//!
//! | Function | Call                                        |
//! |----------|---------------------------------------------|
//! | 254      | `sceMcInit`: the module versions            |
//! | 1        | `sceMcGetInfo`                              |
//! | 2        | `sceMcOpen`, and `sceMcMkdir` (mode 0x40)   |
//! | 3        | `sceMcClose`                                |
//! | 4        | `sceMcSeek`                                 |
//! | 5        | `sceMcRead`                                 |
//! | 6        | `sceMcWrite`                                |
//! | 12       | `sceMcChdir`                                |
//! | 13       | `sceMcGetDir`                               |
//! | 14       | `sceMcSetFileInfo` (rename only)             |
//! | 15       | `sceMcDelete`                               |
//! | 16, 17   | `sceMcFormat`, `sceMcUnformat`              |

use super::rpc::{Call, Reply};
use super::save_gate::SaveGate;
use crate::mem::Memory;
use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const INIT: u32 = 254;
const GET_INFO: u32 = 1;
const OPEN: u32 = 2;
const CLOSE: u32 = 3;
const SEEK: u32 = 4;
const READ: u32 = 5;
const WRITE: u32 = 6;
const CHDIR: u32 = 12;
const SET_INFO: u32 = 14;
const DELETE: u32 = 15;
const GET_DIR: u32 = 13;
const FORMAT: u32 = 16;
const UNFORMAT: u32 = 17;

/// The versions of MCSERV.IRX and MCMAN.IRX on the disc. libmc wants at
/// least 0x205 and 0x206.
const MCSERV_VERSION: u32 = 0x208;
const MCMAN_VERSION: u32 = 0x20B;

const SUCCEED: i32 = 0;
/// `sceMcGetInfo`: another card than last time, formatted.
const CHANGED_CARD: i32 = -1;
const NO_ENTRY: i32 = -4;
const DENIED: i32 = -5;
const TOO_MANY_FILES: i32 = -7;
/// `sceMcGetInfo` on an empty port: anything from -10 down. Other calls on
/// it get the same.
const NO_CARD: i32 = -10;

/// `sceMcGetInfo` card type.
const PS2_CARD: u32 = 2;
/// Free 1 KB clusters on an empty formatted 8 MB card.
const CLUSTERS: u64 = 8000;
/// Directory entries take 512 bytes, two to a cluster.
const ENTRIES_PER_CLUSTER: u64 = 2;

/// `sceMcOpen` mode bits.
const READ_ONLY: u32 = 0x1;
const WRITE_ONLY: u32 = 0x2;
const CREATE_DIR: u32 = 0x40;
const APPEND: u32 = 0x100;
const TRUNCATE: u32 = 0x400;
const CREATE: u32 = 0x200;

/// `sceMcTblGetDir.AttrFile` as on a formatted card.
const ATTR_DIR: u16 = 0x8427;
const ATTR_FILE: u16 = 0x8497;
const ENTRY_SIZE: usize = 64;
/// Longest name of one file or directory, without its terminating 0.
const NAME_MAX: usize = 31;
/// Open files at once. A cap for the host, not the hardware's limit.
const MAX_FILES: usize = 32;

/// The 48-byte packet most calls send.
mod packet {
    pub const FD: u32 = 0;
    pub const PORT: u32 = 4;
    pub const SLOT: u32 = 8;
    /// Read: bytes wanted. Write: bytes from BUFFER on.
    pub const SIZE: u32 = 12;
    pub const SEEK_OFFSET: u32 = 16;
    pub const SEEK_ORIGIN: u32 = 20;
    /// Write: bytes before the buffer's first 16-byte boundary. They travel
    /// in the packet itself, at HEAD_DATA.
    pub const HEAD_SIZE: u32 = 20;
    pub const BUFFER: u32 = 24;
    /// Where the IOP writes what the end function hands on to the caller.
    pub const END_DATA: u32 = 28;
    pub const HEAD_DATA: u32 = 32;
}

/// The 1044-byte packet of calls that take a name.
mod named {
    pub const PORT: u32 = 0;
    pub const SLOT: u32 = 4;
    /// Open: the mode. GetDir: 0 starts a listing, anything else goes on with it.
    pub const MODE: u32 = 8;
    pub const MAX_ENTRIES: u32 = 12;
    pub const TABLE: u32 = 16;
    pub const NAME: u32 = 20;
    pub const NAME_SIZE: usize = 1024;
}

/// At the packet's END_DATA address, read by the end function.
mod end_data {
    /// GetInfo.
    pub const TYPE: u32 = 0;
    pub const FREE: u32 = 4;
    pub const FORMAT: u32 = 144;
    /// Read: unaligned edges of the buffer the end function copies in.
    pub const HEAD_SIZE: u32 = 0;
    pub const TAIL_SIZE: u32 = 4;
}

#[derive(Debug, Default)]
pub struct Mc {
    /// The card in port 0.
    card: Option<Card>,
    gate: Arc<SaveGate>,
}

impl Mc {
    /// `gate` then knows when the game is saving.
    pub fn set_gate(&mut self, gate: Arc<SaveGate>) {
        self.gate = gate;
    }

    pub fn insert(&mut self, card: Card) {
        eprintln!("[mc] memory card in port 0: {}", card.root.display());
        self.card = Some(card);
    }

    pub fn call(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        let gate = self.gate.clone();
        let mut activity = gate.enter();
        let reply = self.handle(mem, call);
        if matches!(call.function, OPEN | WRITE | CLOSE | DELETE | SET_INFO) {
            activity.writing = self.card.as_ref().is_some_and(Card::is_writing);
            activity.last_use = Some(Instant::now());
        }
        reply
    }

    fn handle(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        let p = call.send;
        let result = match call.function {
            INIT => {
                let reply = [0, MCSERV_VERSION, MCMAN_VERSION];
                call.reply(mem, &reply.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
                return Reply::Done;
            }
            GET_INFO => self.get_info(mem, p),
            OPEN => {
                let (name, mode) = (read_name(mem, p), mem.read32(p + named::MODE));
                self.card_at(mem, p + named::PORT, p + named::SLOT).map_or(NO_CARD, |c| c.open_file(&name, mode))
            }
            CLOSE => self.card.as_mut().map_or(NO_ENTRY, |c| c.close(mem.read32(p + packet::FD))),
            SEEK => {
                let (offset, origin) =
                    (mem.read32(p + packet::SEEK_OFFSET) as i32, mem.read32(p + packet::SEEK_ORIGIN));
                self.card.as_mut().map_or(NO_ENTRY, |c| c.seek(mem.read32(p + packet::FD), offset, origin))
            }
            READ => self.read(mem, p),
            WRITE => self.write(mem, p),
            CHDIR | DELETE | SET_INFO => {
                let name = read_name(mem, p);
                let table = mem.read32(p + named::TABLE);
                let mode = mem.read32(p + named::MODE);
                self.card_at(mem, p + named::PORT, p + named::SLOT).map_or(NO_CARD, |card| {
                    let Some(path) = card.host_path(&name) else { return NO_ENTRY };
                    match call.function {
                        CHDIR if path.is_dir() => {
                            card.cwd = path
                                .strip_prefix(&card.root)
                                .unwrap()
                                .to_string_lossy()
                                .replace(std::path::MAIN_SEPARATOR, "/");
                            if table != 0 {
                                mem.write_bytes(table, format!("/{}\0", card.cwd).as_bytes());
                            }
                            SUCCEED
                        }
                        CHDIR => NO_ENTRY,
                        _ if !path.exists() => NO_ENTRY,
                        _ if card.root.join(&card.cwd).starts_with(&path) => DENIED,
                        DELETE => {
                            let result = if path.is_dir() { fs::remove_dir(path) } else { fs::remove_file(path) };
                            result.map_or(DENIED, |_| SUCCEED)
                        }
                        // sceMcRename sends SetFileInfo with the EntryName bit.
                        SET_INFO if mode == 0x10 && table != 0 => {
                            let bytes = mem.read_bytes(table.wrapping_add(32), 32);
                            let Ok(new) = std::str::from_utf8(bytes.split(|&v| v == 0).next().unwrap()) else {
                                return DENIED;
                            };
                            if new.is_empty() || new.contains('/') || matches!(new, "." | "..") || !valid_name(new) {
                                return DENIED;
                            }
                            let target = path.with_file_name(new);
                            if target.exists() {
                                return DENIED;
                            }
                            fs::rename(path, target).map_or(DENIED, |_| SUCCEED)
                        }
                        _ => DENIED,
                    }
                })
            }
            GET_DIR => self.get_dir(mem, p),
            FORMAT => self.card_at(mem, p + packet::PORT, p + packet::SLOT).map_or(NO_CARD, |c| c.format()),
            UNFORMAT => self.card_at(mem, p + packet::PORT, p + packet::SLOT).map_or(NO_CARD, |c| c.unformat()),
            _ => return Reply::Unhandled,
        };
        call.reply(mem, &result.to_le_bytes());
        Reply::Done
    }

    /// The card in the port and slot stored at these addresses of a packet, if there is one.
    fn card_at(&mut self, mem: &Memory, port_field: u32, slot_field: u32) -> Option<&mut Card> {
        (mem.read32(port_field) == 0 && mem.read32(slot_field) == 0).then_some(self.card.as_mut()).flatten()
    }

    fn get_info(&mut self, mem: &mut Memory, p: u32) -> i32 {
        let (result, kind, free, formatted) = match self.card_at(mem, p + packet::PORT, p + packet::SLOT) {
            Some(card) => {
                let result = if std::mem::take(&mut card.new) { CHANGED_CARD } else { SUCCEED };
                (result, PS2_CARD, card.free_clusters(), 1)
            }
            None => (NO_CARD, 0, 0, 0),
        };
        let out = mem.read32(p + packet::END_DATA);
        mem.write32(out + end_data::TYPE, kind);
        mem.write32(out + end_data::FREE, free);
        mem.write32(out + end_data::FORMAT, formatted);
        result
    }

    fn read(&mut self, mem: &mut Memory, p: u32) -> i32 {
        let (fd, size, buffer) =
            (mem.read32(p + packet::FD), mem.read32(p + packet::SIZE), mem.read32(p + packet::BUFFER));
        // The whole buffer goes straight to RAM: no edges for the end function to copy.
        let out = mem.read32(p + packet::END_DATA);
        mem.write32(out + end_data::HEAD_SIZE, 0);
        mem.write32(out + end_data::TAIL_SIZE, 0);
        match self.card.as_mut().map_or(Err(NO_ENTRY), |c| c.read(fd, size)) {
            Ok(data) => {
                mem.write_bytes(buffer, &data);
                data.len() as i32
            }
            Err(e) => e,
        }
    }

    fn write(&mut self, mem: &mut Memory, p: u32) -> i32 {
        let head = mem.read32(p + packet::HEAD_SIZE).min(16) as usize;
        let mut data = mem.read_bytes(p + packet::HEAD_DATA, head);
        data.extend(mem.read_bytes(mem.read32(p + packet::BUFFER), mem.read32(p + packet::SIZE) as usize));
        self.card.as_mut().map_or(NO_ENTRY, |c| c.write(mem.read32(p + packet::FD), &data))
    }

    fn get_dir(&mut self, mem: &mut Memory, p: u32) -> i32 {
        let name = read_name(mem, p);
        let (mode, max, table) =
            (mem.read32(p + named::MODE), mem.read32(p + named::MAX_ENTRIES), mem.read32(p + named::TABLE));
        let Some(card) = self.card_at(mem, p + named::PORT, p + named::SLOT) else { return NO_CARD };
        if mode == 0 {
            match card.list(&name) {
                Some(entries) => card.listing = entries,
                None => return NO_ENTRY,
            }
        }
        let n = card.listing.len().min(max as usize);
        for (i, entry) in card.listing.drain(..n).enumerate() {
            mem.write_bytes(table + (i * ENTRY_SIZE) as u32, &entry);
        }
        n as i32
    }
}

fn read_name(mem: &Memory, p: u32) -> String {
    let name = mem.read_bytes(p + named::NAME, named::NAME_SIZE);
    String::from_utf8_lossy(name.split(|&b| b == 0).next().unwrap_or_default()).into_owned()
}

#[derive(Debug)]
struct OpenFile {
    file: File,
    writable: bool,
    /// For a file that existed when opened for writing: `file` is a copy, and
    /// replaces the original when closed. Until then the last save is intact,
    /// whatever ends the process.
    staged: Option<Staged>,
}

#[derive(Debug)]
struct Staged {
    copy: PathBuf,
    original: PathBuf,
    changed: bool,
}

/// A memory card kept as a folder: the card's root directory is the folder.
#[derive(Debug)]
pub struct Card {
    root: PathBuf,
    /// Where files being overwritten are staged: beside the card, on the same
    /// volume, so the game does not see them.
    staging: PathBuf,
    cwd: String,
    /// Not reported by `sceMcGetInfo` yet: it says the card changed.
    new: bool,
    /// Indexed by file descriptor.
    files: Vec<Option<OpenFile>>,
    /// What is left of the last `sceMcGetDir` listing, as table entries.
    listing: Vec<[u8; ENTRY_SIZE]>,
}

impl Card {
    /// The card in `dir`, created if missing.
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let mut staging = dir.as_os_str().to_owned();
        staging.push(".tmp");
        let staging = PathBuf::from(staging);
        // Unfinished saves of a run that was cut short.
        let _ = fs::remove_dir_all(&staging);
        Ok(Card {
            cwd: String::new(),
            root: dir.to_path_buf(),
            staging,
            new: true,
            files: Vec::new(),
            listing: Vec::new(),
        })
    }

    /// Relative names start in cwd. Parent traversal stops at the card root.
    fn host_path(&self, name: &str) -> Option<PathBuf> {
        let mut parts: Vec<_> =
            if name.starts_with('/') { Vec::new() } else { self.cwd.split('/').filter(|s| !s.is_empty()).collect() };
        for part in name.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                _ if valid_name(part) => parts.push(part),
                _ => return None,
            }
        }
        let mut path = self.root.clone();
        for part in parts {
            path.push(part);
            if path.is_symlink() {
                return None;
            }
        }
        Some(path)
    }

    fn open_file(&mut self, name: &str, mode: u32) -> i32 {
        let Some(path) = self.host_path(name) else { return NO_ENTRY };
        if mode & CREATE_DIR != 0 {
            // Also when it already exists.
            return match fs::create_dir(&path) {
                Ok(()) => {
                    eprintln!("[mc] created {name}");
                    SUCCEED
                }
                Err(_) => NO_ENTRY,
            };
        }
        if path.is_dir() {
            return NO_ENTRY;
        }
        let Some(fd) = self.files.iter().position(Option::is_none).or_else(|| {
            (self.files.len() < MAX_FILES).then(|| {
                self.files.push(None);
                self.files.len() - 1
            })
        }) else {
            return TOO_MANY_FILES;
        };
        let exists = path.exists();
        let created = mode & CREATE != 0 && !exists;
        let writable = mode & (WRITE_ONLY | CREATE) != 0;
        let staged = (writable && exists).then(|| self.stage(fd, &path)).flatten();
        let file = OpenOptions::new()
            .read(mode & READ_ONLY != 0)
            .write(writable)
            .append(mode & APPEND != 0 && mode & WRITE_ONLY != 0)
            .truncate(mode & TRUNCATE != 0 && mode & WRITE_ONLY != 0 && mode & APPEND == 0)
            .create(mode & CREATE != 0)
            .open(staged.as_ref().map_or(&path, |s| &s.copy));
        match file {
            Ok(file) => {
                // OpenOptions disallows combining append and truncate.
                if mode & (APPEND | TRUNCATE | WRITE_ONLY) == (APPEND | TRUNCATE | WRITE_ONLY)
                    && file.set_len(0).is_err()
                {
                    return DENIED;
                }
                if created {
                    eprintln!("[mc] created {name}");
                }
                let truncated = mode & TRUNCATE != 0 && mode & WRITE_ONLY != 0;
                let staged = staged.map(|s| Staged { changed: truncated, ..s });
                self.files[fd] = Some(OpenFile { file, writable, staged });
                fd as i32
            }
            Err(_) => NO_ENTRY,
        }
    }

    /// None if it cannot be copied: the file is then written in place.
    fn stage(&self, fd: usize, original: &Path) -> Option<Staged> {
        let copy = self.staging.join(fd.to_string());
        match fs::create_dir_all(&self.staging).and_then(|()| fs::copy(original, &copy)) {
            Ok(_) => Some(Staged { copy, original: original.to_path_buf(), changed: false }),
            Err(e) => {
                eprintln!("[mc] writing {} in place: {e}", original.display());
                None
            }
        }
    }

    fn is_writing(&self) -> bool {
        self.files.iter().flatten().any(|f| f.writable)
    }

    fn file(&mut self, fd: u32) -> Option<&mut File> {
        self.files.get_mut(fd as usize).and_then(Option::as_mut).map(|f| &mut f.file)
    }

    fn close(&mut self, fd: u32) -> i32 {
        match self.files.get_mut(fd as usize).and_then(Option::take) {
            Some(open) => match open.finish() {
                Ok(()) => SUCCEED,
                Err(e) => {
                    eprintln!("[mc] save failed: {e}");
                    DENIED
                }
            },
            None => NO_ENTRY,
        }
    }

    fn seek(&mut self, fd: u32, offset: i32, origin: u32) -> i32 {
        let Some(file) = self.file(fd) else { return NO_ENTRY };
        let to = match origin {
            0 => SeekFrom::Start(offset.max(0) as u64),
            1 => SeekFrom::Current(offset.into()),
            _ => SeekFrom::End(offset.into()),
        };
        file.seek(to).map_or(DENIED, |pos| pos as i32)
    }

    fn read(&mut self, fd: u32, size: u32) -> Result<Vec<u8>, i32> {
        let file = self.file(fd).ok_or(NO_ENTRY)?;
        let mut data = Vec::new();
        file.take(size.into()).read_to_end(&mut data).map_err(|e| {
            eprintln!("[mc] read failed: {e}");
            DENIED
        })?;
        Ok(data)
    }

    fn write(&mut self, fd: u32, data: &[u8]) -> i32 {
        let Some(open) = self.files.get_mut(fd as usize).and_then(Option::as_mut) else { return NO_ENTRY };
        if let Some(staged) = &mut open.staged {
            staged.changed = true;
        }
        match open.file.write_all(data) {
            Ok(()) => data.len() as i32,
            Err(e) => {
                eprintln!("[mc] write failed: {e}");
                DENIED
            }
        }
    }

    /// A card that is a folder is always formatted, and formatting it keeps
    /// the files: format never deletes saves.
    fn format(&mut self) -> i32 {
        eprintln!("[mc] format: the files in {} are kept", self.root.display());
        match fs::create_dir_all(&self.root) {
            Ok(()) => SUCCEED,
            Err(_) => DENIED,
        }
    }

    fn unformat(&mut self) -> i32 {
        eprintln!("[mc] unformat refused: it would erase {}", self.root.display());
        DENIED
    }

    /// The table entries `sceMcGetDir` returns for `pattern`: a path whose
    /// last part may hold `*` and `?`. None if the directory is missing.
    fn list(&self, pattern: &str) -> Option<Vec<[u8; ENTRY_SIZE]>> {
        let (dir, wanted) = pattern.rsplit_once('/').unwrap_or(("", pattern));
        let dir = self.host_path(if dir.is_empty() && pattern.starts_with('/') { "/" } else { dir })?;
        let mut names = vec![".".to_string(), "..".to_string()];
        let mut children: Vec<String> =
            fs::read_dir(&dir).ok()?.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
        children.sort();
        names.extend(children);
        let entries = names
            .iter()
            .filter(|name| matches(wanted.as_bytes(), name.as_bytes()))
            // `.` and `..` are described as the directory listed.
            .filter_map(|name| {
                entry(&if matches!(name.as_str(), "." | "..") { dir.clone() } else { dir.join(name) }, name)
            })
            .collect();
        Some(entries)
    }

    /// Free clusters: the empty card's, less what each file and directory
    /// below the root takes. The folder can grow past what a card holds.
    fn free_clusters(&self) -> u32 {
        let used = used_clusters(&self.root).saturating_sub(1);
        CLUSTERS.saturating_sub(used) as u32
    }
}

impl OpenFile {
    fn finish(self) -> std::io::Result<()> {
        let OpenFile { file, writable, staged } = self;
        let Some(Staged { copy, original, changed }) = staged else {
            return if writable { file.sync_all() } else { Ok(()) };
        };
        // Not if the game deleted or renamed it meanwhile.
        if !changed || !original.exists() {
            drop(file);
            let _ = fs::remove_file(copy);
            return Ok(());
        }
        // The data must be on disk before the name points to it.
        file.sync_all()?;
        drop(file);
        fs::rename(&copy, &original).or_else(|_| {
            // The card is a link to another volume, or something holds the file.
            fs::copy(&copy, &original)?;
            fs::remove_file(&copy)
        })
    }
}

fn valid_name(name: &str) -> bool {
    name.len() <= NAME_MAX
        && name.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
        && !name.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
}

/// `name` against a pattern of `*` (any run) and `?` (any one).
fn matches(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => matches(&pattern[1..], name) || (!name.is_empty() && matches(pattern, &name[1..])),
        (Some(b'?'), Some(_)) => matches(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) => p == n && matches(&pattern[1..], &name[1..]),
        _ => false,
    }
}

/// Clusters of a directory's entries (with `.` and `..`) and everything below it.
fn used_clusters(dir: &Path) -> u64 {
    let Ok(children) = fs::read_dir(dir) else { return 0 };
    let mut entries = 2;
    let mut used = 0;
    for child in children.flatten() {
        entries += 1;
        match child.metadata() {
            Ok(m) if m.is_dir() => used += used_clusters(&child.path()),
            Ok(m) => used += m.len().div_ceil(1024),
            Err(_) => {}
        }
    }
    used + u64::div_ceil(entries, ENTRIES_PER_CLUSTER)
}

/// `sceMcTblGetDir` for the file or directory at `path`.
fn entry(path: &Path, name: &str) -> Option<[u8; ENTRY_SIZE]> {
    let meta = fs::metadata(path).ok()?;
    let (attr, size) = if meta.is_dir() {
        // A directory's size is its number of entries.
        (ATTR_DIR, fs::read_dir(path).map_or(0, |d| d.count()) as u32 + 2)
    } else {
        (ATTR_FILE, meta.len() as u32)
    };
    let modified = meta.modified().unwrap_or(UNIX_EPOCH);
    let mut e = [0u8; ENTRY_SIZE];
    e[0..8].copy_from_slice(&date_time(meta.created().unwrap_or(modified)));
    e[8..16].copy_from_slice(&date_time(modified));
    e[16..20].copy_from_slice(&size.to_le_bytes());
    e[20..22].copy_from_slice(&attr.to_le_bytes());
    let n = name.len().min(NAME_MAX);
    e[32..32 + n].copy_from_slice(&name.as_bytes()[..n]);
    Some(e)
}

/// `sceMcStDateTime`: unused byte, second, minute, hour, day, month, year.
/// The PS2 keeps Japan time.
fn date_time(t: SystemTime) -> [u8; 8] {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()) + 9 * 3600;
    let (days, rest) = ((secs / 86400) as i64, secs % 86400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (yoe + era * 400 + i64::from(month <= 2)) as u16;
    let [lo, hi] = year.to_le_bytes();
    [0, (rest % 60) as u8, (rest / 60 % 60) as u8, (rest / 3600) as u8, day as u8, month as u8, lo, hi]
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: u32 = 0x01B7_A340;
    const NAMED: u32 = 0x01B7_A370;
    const END: u32 = 0x01B7_A6C0;
    const RECEIVE: u32 = 0x01B7_B880;
    const TABLE: u32 = 0x001F_EC40;

    fn mc(name: &str) -> (Mc, PathBuf) {
        let dir = std::env::temp_dir().join(format!("er-mc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut mc = Mc::default();
        mc.insert(Card::open(&dir).unwrap());
        (mc, dir)
    }

    fn call(mc: &mut Mc, mem: &mut Memory, function: u32, send: u32) -> i32 {
        mem.write32(RECEIVE, 0x5555_5555);
        let call = Call { server: 0x8000_0400, function, send, send_size: 48, receive: RECEIVE, receive_size: 4 };
        assert_eq!(mc.call(mem, &call), Reply::Done);
        mem.read32(RECEIVE) as i32
    }

    fn named_call(mc: &mut Mc, mem: &mut Memory, function: u32, port: u32, name: &str, mode: u32) -> i32 {
        mem.write32(NAMED + named::PORT, port);
        mem.write32(NAMED + named::SLOT, 0);
        mem.write32(NAMED + named::MODE, mode);
        mem.write_bytes(NAMED + named::NAME, format!("{name}\0").as_bytes());
        call(mc, mem, function, NAMED)
    }

    fn get_dir(mc: &mut Mc, mem: &mut Memory, pattern: &str, mode: u32, max: u32) -> i32 {
        mem.write32(NAMED + named::MAX_ENTRIES, max);
        mem.write32(NAMED + named::TABLE, TABLE);
        named_call(mc, mem, GET_DIR, 0, pattern, mode)
    }

    fn get_info(mc: &mut Mc, mem: &mut Memory, port: u32) -> (i32, u32, u32, u32) {
        mem.write32(PACKET + packet::PORT, port);
        mem.write32(PACKET + packet::SLOT, 0);
        mem.write32(PACKET + packet::END_DATA, END);
        let result = call(mc, mem, GET_INFO, PACKET);
        (result, mem.read32(END), mem.read32(END + 4), mem.read32(END + 144))
    }

    fn entry_name(mem: &Memory, i: u32) -> String {
        let raw = mem.read_bytes(TABLE + i * 64 + 32, 32);
        String::from_utf8_lossy(raw.split(|&b| b == 0).next().unwrap()).into_owned()
    }

    #[test]
    fn init_reports_the_module_versions() {
        let (mut mc, _) = mc("init");
        let mut mem = Memory::new();
        let call = Call {
            server: 0x8000_0400,
            function: INIT,
            send: PACKET,
            send_size: 48,
            receive: RECEIVE,
            receive_size: 12,
        };
        assert_eq!(mc.call(&mut mem, &call), Reply::Done);
        assert_eq!([mem.read32(RECEIVE), mem.read32(RECEIVE + 4), mem.read32(RECEIVE + 8)], [0, 0x208, 0x20B]);
    }

    #[test]
    fn port_0_has_a_formatted_card_and_port_1_none() {
        let (mut mc, _) = mc("info");
        let mut mem = Memory::new();
        assert_eq!(get_info(&mut mc, &mut mem, 0), (CHANGED_CARD, PS2_CARD, 8000, 1), "first look at the card");
        assert_eq!(get_info(&mut mc, &mut mem, 0), (SUCCEED, PS2_CARD, 8000, 1));
        assert_eq!(get_info(&mut mc, &mut mem, 1), (NO_CARD, 0, 0, 0));
    }

    #[test]
    fn modify_save() {
        let (mut mc, dir) = mc("modify");
        let mut mem = Memory::new();
        assert_eq!(named_call(&mut mc, &mut mem, OPEN, 0, "/save", CREATE_DIR), 0);
        mem.write32(NAMED + named::TABLE, TABLE);
        assert_eq!(named_call(&mut mc, &mut mem, CHDIR, 0, "save", 0), 0);
        assert_eq!(mem.read_bytes(TABLE, 6), b"/save\0");
        for (mode, data) in [(CREATE, "long"), (TRUNCATE, "a"), (APPEND, "b")] {
            let fd = named_call(&mut mc, &mut mem, OPEN, 0, "old", mode | WRITE_ONLY);
            assert!(fd >= 0);
            let c = mc.card.as_mut().unwrap();
            assert_eq!(c.write(fd as u32, data.as_bytes()), data.len() as i32);
            c.close(fd as u32);
        }
        mem.write_bytes(TABLE + 32, b"new\0");
        assert_eq!(named_call(&mut mc, &mut mem, SET_INFO, 0, "old", 0x10), 0);
        assert_eq!(fs::read(dir.join("save/new")).unwrap(), b"ab");
        assert_eq!(named_call(&mut mc, &mut mem, DELETE, 0, "new", 0), 0);
        assert_eq!(named_call(&mut mc, &mut mem, DELETE, 0, "new", 0), NO_ENTRY);
        assert_eq!(named_call(&mut mc, &mut mem, DELETE, 0, "/", 0), DENIED);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_overwritten_file_changes_only_when_closed() {
        let (mut mc, dir) = mc("staged");
        let staging = mc.card.as_ref().unwrap().staging.clone();
        let mut mem = Memory::new();
        let path = dir.join("save");
        fs::write(&path, b"old save").unwrap();

        // Cut short: the old save is still there, and the next run cleans up.
        let fd = named_call(&mut mc, &mut mem, OPEN, 0, "save", READ_ONLY | WRITE_ONLY) as u32;
        assert!(mc.gate.enter().writing);
        assert_eq!(mc.card.as_mut().unwrap().write(fd, b"new"), 3);
        assert_eq!(fs::read(&path).unwrap(), b"old save");
        assert!(staging.join(fd.to_string()).is_file());
        mc.insert(Card::open(&dir).unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"old save");
        assert!(!staging.exists());

        let fd = named_call(&mut mc, &mut mem, OPEN, 0, "save", READ_ONLY | WRITE_ONLY) as u32;
        let card = mc.card.as_mut().unwrap();
        card.write(fd, b"new");
        assert_eq!(card.read(fd, 9).unwrap(), b" save");
        mem.write32(PACKET + packet::FD, fd);
        assert_eq!(call(&mut mc, &mut mem, CLOSE, PACKET), SUCCEED);
        assert!(!mc.gate.enter().writing);
        assert_eq!(fs::read(&path).unwrap(), b"new save");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);

        // Truncating is a change; opening is not, and a deleted file stays deleted.
        for (mode, delete, left) in [
            (WRITE_ONLY, false, Some(&b"new save"[..])),
            (WRITE_ONLY | TRUNCATE, false, Some(b"")),
            (WRITE_ONLY, true, None),
        ] {
            let fd = named_call(&mut mc, &mut mem, OPEN, 0, "save", mode) as u32;
            if delete {
                assert_eq!(mc.card.as_mut().unwrap().write(fd, b"x"), 1);
                assert_eq!(named_call(&mut mc, &mut mem, DELETE, 0, "save", 0), SUCCEED);
            }
            assert_eq!(mc.card.as_mut().unwrap().close(fd), SUCCEED);
            assert_eq!(fs::read(&path).ok().as_deref(), left);
        }
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(staging);
    }

    #[test]
    fn files_round_trip() {
        let (mut mc, dir) = mc("files");
        let mut mem = Memory::new();
        assert_eq!(named_call(&mut mc, &mut mem, OPEN, 0, "/BISLUS-2001500", CREATE_DIR), SUCCEED);
        assert_eq!(named_call(&mut mc, &mut mem, OPEN, 0, "/BISLUS-2001500", CREATE_DIR), NO_ENTRY, "exists");
        assert_eq!(named_call(&mut mc, &mut mem, OPEN, 1, "/BISLUS-2001500/icon.sys", 0x203), NO_CARD);
        let fd = named_call(&mut mc, &mut mem, OPEN, 0, "/BISLUS-2001500/icon.sys", 0x203) as u32;

        // 1500 bytes from 0x00100004: 12 bytes travel in the packet, the rest from 0x00100010.
        let data: Vec<u8> = (0..1500u32).map(|i| i as u8).collect();
        mem.write_bytes(0x0010_0004, &data);
        mem.write32(PACKET + packet::FD, fd);
        mem.write32(PACKET + packet::HEAD_SIZE, 12);
        mem.write_bytes(PACKET + packet::HEAD_DATA, &data[..12]);
        mem.write32(PACKET + packet::BUFFER, 0x0010_0010);
        mem.write32(PACKET + packet::SIZE, 1488);
        assert_eq!(call(&mut mc, &mut mem, WRITE, PACKET), 1500);
        assert_eq!(call(&mut mc, &mut mem, CLOSE, PACKET), SUCCEED);
        assert_eq!(call(&mut mc, &mut mem, CLOSE, PACKET), NO_ENTRY, "already closed");
        assert_eq!(fs::read(dir.join("BISLUS-2001500").join("icon.sys")).unwrap(), data);

        let fd = named_call(&mut mc, &mut mem, OPEN, 0, "/BISLUS-2001500/icon.sys", READ_ONLY) as u32;
        mem.write32(PACKET + packet::FD, fd);
        mem.write32(PACKET + packet::SEEK_OFFSET, 100);
        mem.write32(PACKET + packet::SEEK_ORIGIN, 0);
        assert_eq!(call(&mut mc, &mut mem, SEEK, PACKET), 100);
        mem.write32(PACKET + packet::SIZE, 2000);
        mem.write32(PACKET + packet::BUFFER, 0x0020_0003);
        mem.write32(PACKET + packet::END_DATA, END);
        mem.write32(END, 7);
        mem.write32(END + 4, 7);
        assert_eq!(call(&mut mc, &mut mem, READ, PACKET), 1400, "up to the end of the file");
        assert_eq!(mem.read_bytes(0x0020_0003, 1400), &data[100..]);
        assert_eq!((mem.read32(END), mem.read32(END + 4)), (0, 0), "no edges to copy");

        assert_eq!(named_call(&mut mc, &mut mem, OPEN, 0, "/BISLUS-2001500/none", READ_ONLY), NO_ENTRY);
        assert_eq!(named_call(&mut mc, &mut mem, OPEN, 0, "/BISLUS-2001500", READ_ONLY), NO_ENTRY, "a directory");
        // 8000, less a second cluster of root entries, and 2 each for the
        // save directory's entries and the file.
        assert_eq!(get_info(&mut mc, &mut mem, 0).2, 7995);
    }

    #[test]
    fn get_dir_lists_what_matches() {
        let (mut mc, dir) = mc("dir");
        let mut mem = Memory::new();
        for save in ["BISLUS-2001501", "BISLUS-2001500", "BISLUS-20015X", "BASLUS-2001502"] {
            fs::create_dir(dir.join(save)).unwrap();
        }
        fs::write(dir.join("BISLUS-2001500").join("icon.sys"), [0; 964]).unwrap();

        assert_eq!(get_dir(&mut mc, &mut mem, "/BISLUS-20015??", 0, 8), 2);
        assert_eq!((entry_name(&mem, 0), entry_name(&mem, 1)), ("BISLUS-2001500".into(), "BISLUS-2001501".into()));
        assert_eq!(mem.read16(TABLE + 20), ATTR_DIR);
        assert_eq!(mem.read32(TABLE + 16), 3, "., .. and icon.sys");
        assert!(mem.read16(TABLE + 14) >= 2026, "modified this year or later");

        assert_eq!(get_dir(&mut mc, &mut mem, "/BISLUS-2001500/*", 0, 2), 2);
        assert_eq!((entry_name(&mem, 0), entry_name(&mem, 1)), (".".into(), "..".into()));
        assert_eq!(get_dir(&mut mc, &mut mem, "/BISLUS-2001500/*", 1, 2), 1, "goes on");
        assert_eq!(entry_name(&mem, 0), "icon.sys");
        assert_eq!((mem.read32(TABLE + 16), mem.read16(TABLE + 20)), (964, ATTR_FILE));

        assert_eq!(get_dir(&mut mc, &mut mem, "/BESLES-*", 0, 8), 0);
        assert_eq!(get_dir(&mut mc, &mut mem, "/NONE/*", 0, 8), NO_ENTRY);
    }

    #[test]
    fn paths_stay_on_the_card() {
        let (mc, dir) = mc("paths");
        let card = mc.card.as_ref().unwrap();
        assert_eq!(card.host_path("/../a/./b"), Some(dir.join("a").join("b")));
        assert_eq!(card.host_path("a\\b"), None);
        assert_eq!(card.host_path("/c:"), None);
        assert_eq!(card.host_path(&"x".repeat(32)), None);
    }

    #[test]
    fn saves_survive_format_and_unformat() {
        let (mut mc, dir) = mc("format");
        let mut mem = Memory::new();
        fs::create_dir(dir.join("BISLUS-2001500")).unwrap();
        mem.write32(PACKET + packet::PORT, 0);
        mem.write32(PACKET + packet::SLOT, 0);
        assert_eq!(call(&mut mc, &mut mem, UNFORMAT, PACKET), DENIED);
        assert_eq!(call(&mut mc, &mut mem, FORMAT, PACKET), SUCCEED);
        assert!(dir.join("BISLUS-2001500").is_dir());
    }

    #[test]
    fn dates_are_japan_time() {
        // 2026-12-03 20:30:15 UTC is 05:30:15 the next day in Japan.
        let t = UNIX_EPOCH + std::time::Duration::from_secs(1_796_329_815);
        assert_eq!(date_time(t), [0, 15, 30, 5, 4, 12, 0xEA, 0x07]);
    }

    #[test]
    fn wildcards() {
        assert!(matches(b"BISLUS-20015??", b"BISLUS-2001503"));
        assert!(!matches(b"BISLUS-20015??", b"BISLUS-200150"));
        assert!(matches(b"*", b"."));
        assert!(matches(b"a*c", b"abbc") && !matches(b"a*c", b"abcd"));
    }
}
