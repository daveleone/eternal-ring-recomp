//! CDVDFSV, the IOP module that serves the EE's CD/DVD library (libcdvd).
//!
//! The console has booted with the disc in the drive, and every command
//! finishes at once. Reads come from [`Disc`]. Server IDs and functions as
//! this game's libcdvd calls them:
//!
//! | Server | Function | Call                                            |
//! |--------|----------|-------------------------------------------------|
//! | 0x592  | 0        | `sceCdInit`                                     |
//! | 0x593  | 3, 4, 22, 34 | S-commands: disc type, error, break, media mode |
//! | 0x595  | 1, 5-8, 14 | N-commands: read, seek, standby, stop, pause, ready |
//! | 0x596  | 1        | held by the IOP until an event (see [`Reply::Pending`]) |
//! | 0x597  | 0        | `sceCdSearchFile`                               |
//! | 0x59A  | 0        | `sceCdDiskReady`                                |

use super::rpc::{Call, Reply};
use crate::disc::{Disc, SECTOR_SIZE};
use crate::mem::Memory;
use std::collections::BTreeSet;
use std::rc::Rc;

const INIT: u32 = 0x8000_0592;
const S_COMMAND: u32 = 0x8000_0593;
const N_COMMAND: u32 = 0x8000_0595;
const EVENT: u32 = 0x8000_0596;
const SEARCH_FILE: u32 = 0x8000_0597;
const DISK_READY: u32 = 0x8000_059A;

/// `sceCdDiskReady` and N-command 14: `SCECdComplete`, ready.
const READY: u32 = 2;
/// `sceCdGetDiskType`: `SCECdPS2DVD`. The files add up to more than a CD holds.
const PS2_DVD: u32 = 0x14;

/// Read packet (N-command 1): LSN, sectors, EE buffer, mode, then two EE
/// addresses: the area for the buffer's unaligned edges, and the read position.
mod read {
    pub const LSN: u32 = 0;
    pub const SECTORS: u32 = 4;
    pub const BUFFER: u32 = 8;
    /// `sceCdRMode.datapattern`: 0 for 2048-byte sectors.
    pub const DATA_PATTERN: u32 = 14;
    pub const EDGES: u32 = 16;
    pub const POSITION: u32 = 20;
}

/// Search packet: the `sceCdlFILE` the IOP fills, the name, and where in EE
/// memory to write the filled `sceCdlFILE` (the packet itself).
mod search {
    pub const NAME: u32 = 32;
    pub const NAME_SIZE: usize = 256;
    pub const DEST: u32 = 288;
}

#[derive(Debug, Default)]
pub struct Cdvd {
    disc: Rc<Disc>,
    /// Files already found, for the log.
    found: BTreeSet<String>,
}

impl Cdvd {
    pub fn insert(&mut self, disc: Disc) {
        self.disc = Rc::new(disc);
    }

    /// The IOP's modules read it too.
    pub fn disc(&self) -> &Rc<Disc> {
        &self.disc
    }

    pub fn call(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        let result = match (call.server, call.function) {
            (INIT, 0) => Some(0),
            (S_COMMAND, 3) => Some(PS2_DVD),
            // GetError: none.
            (S_COMMAND, 4) => Some(0),
            // Break, media mode: done.
            (S_COMMAND, 22 | 34) => Some(1),
            (N_COMMAND, 1) => return self.read(mem, call.send),
            // Seek, standby, stop, pause: nothing moves.
            (N_COMMAND, 5..=8) => None,
            (N_COMMAND, 14) | (DISK_READY, 0) => Some(READY),
            (SEARCH_FILE, 0) => Some(self.search(mem, call.send)),
            // The client asks again each time the IOP answers, with command
            // 11 for the callback thread: it waits for an event.
            (EVENT, 1) => return Reply::Pending,
            _ => return Reply::Unhandled,
        };
        if let Some(value) = result {
            call.reply(mem, &value.to_le_bytes());
        }
        Reply::Done
    }

    fn read(&mut self, mem: &mut Memory, packet: u32) -> Reply {
        let lsn = mem.read32(packet + read::LSN);
        let sectors = mem.read32(packet + read::SECTORS);
        let buffer = mem.read32(packet + read::BUFFER);
        let pattern = mem.read8(packet + read::DATA_PATTERN);
        if pattern != 0 {
            eprintln!("[cdvd] read of {sectors} sectors at {lsn} with data pattern {pattern}: not supported");
            return Reply::Unhandled;
        }
        let mut data = vec![0; sectors as usize * SECTOR_SIZE];
        match self.disc.read(lsn, &mut data) {
            Ok(true) => {}
            Ok(false) => eprintln!("[cdvd] read of {sectors} sectors at {lsn}: outside every file, zeros"),
            Err(e) => eprintln!("[cdvd] read of {sectors} sectors at {lsn} failed: {e:#}"),
        }
        mem.write_bytes(buffer, &data);
        // The whole buffer went straight to RAM: no unaligned edges for the
        // end function to copy.
        let edges = mem.read32(packet + read::EDGES);
        mem.write32(edges, 0);
        mem.write32(edges + 4, 0);
        mem.write32(mem.read32(packet + read::POSITION), data.len() as u32);
        Reply::Done
    }

    /// 1 if found, else 0.
    fn search(&mut self, mem: &mut Memory, packet: u32) -> u32 {
        let name = mem.read_bytes(packet + search::NAME, search::NAME_SIZE);
        let name = String::from_utf8_lossy(name.split(|&b| b == 0).next().unwrap_or_default()).into_owned();
        let Some(entry) = self.disc.find(&name) else {
            eprintln!("[cdvd] search: {name} not on the disc");
            return 0;
        };
        if self.found.insert(entry.path.clone()) {
            eprintln!("[cdvd] found {name} at LSN {} ({} bytes)", entry.lsn, entry.size);
        }
        // `sceCdlFILE`: LSN, size, name as in the directory, date (left 0).
        let mut file = [0u8; 32];
        file[0..4].copy_from_slice(&entry.lsn.to_le_bytes());
        file[4..8].copy_from_slice(&entry.size.to_le_bytes());
        let base = entry.path.rsplit('\\').next().unwrap_or(&entry.path);
        let dir_name = format!("{base};1");
        let n = dir_name.len().min(15);
        file[8..8 + n].copy_from_slice(&dir_name.as_bytes()[..n]);
        mem.write_bytes(mem.read32(packet + search::DEST), &file);
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc;

    const PACKET: u32 = 0x01B7_7180;
    const RECEIVE: u32 = 0x01B7_72C0;

    fn call(server: u32, function: u32, send_size: u32) -> Call {
        Call { server, function, send: PACKET, send_size, receive: RECEIVE, receive_size: 4 }
    }

    fn cdvd(name: &str) -> Cdvd {
        let mut cdvd = Cdvd::default();
        cdvd.insert(disc::tests::sample(name));
        cdvd
    }

    #[test]
    fn search_fills_the_file_entry() {
        let mut cdvd = cdvd("cdvd-search");
        let mut mem = Memory::new();
        mem.write_bytes(PACKET + search::NAME, b"\\SUB\\B.BIN;1\0");
        mem.write32(PACKET + search::DEST, PACKET);
        mem.write32(RECEIVE, 7);

        assert_eq!(cdvd.call(&mut mem, &call(SEARCH_FILE, 0, 292)), Reply::Done);
        assert_eq!(mem.read32(RECEIVE), 1);
        assert_eq!(mem.read32(PACKET), 0x202, "LSN");
        assert_eq!(mem.read32(PACKET + 4), 2048, "size");
        assert_eq!(mem.read_bytes(PACKET + 8, 16), b"B.BIN;1\0\0\0\0\0\0\0\0\0");

        mem.write_bytes(PACKET + search::NAME, b"\\NOPE.BIN;1\0");
        cdvd.call(&mut mem, &call(SEARCH_FILE, 0, 292));
        assert_eq!(mem.read32(RECEIVE), 0);
    }

    #[test]
    fn read_goes_straight_to_the_buffer() {
        let mut cdvd = cdvd("cdvd-read");
        let mut mem = Memory::new();
        let (buffer, edges, position) = (0x0010_0004, 0x01B7_7380, 0x01B7_77C0);
        for (offset, value) in [(0, 0x201), (4, 2), (8, buffer), (16, edges), (20, position)] {
            mem.write32(PACKET + offset, value);
        }
        mem.write32(edges, 5);
        mem.write32(edges + 4, 5);

        assert_eq!(cdvd.call(&mut mem, &call(N_COMMAND, 1, 24)), Reply::Done);
        // Sector 0x201 is the second of A.BIN: 952 bytes of 1s, then padding.
        assert!(mem.read_bytes(buffer, 952).iter().all(|&b| b == 1));
        assert!(mem.read_bytes(buffer + 952, 1096).iter().all(|&b| b == 0));
        assert!(mem.read_bytes(buffer + 2048, 2048).iter().all(|&b| b == 2));
        assert_eq!((mem.read32(edges), mem.read32(edges + 4)), (0, 0));
        assert_eq!(mem.read32(position), 4096);
    }

    #[test]
    fn drive_is_ready_with_a_dvd() {
        let mut cdvd = cdvd("cdvd-ready");
        let mut mem = Memory::new();
        for (server, function, expected) in [(DISK_READY, 0, READY), (N_COMMAND, 14, READY), (S_COMMAND, 3, PS2_DVD)] {
            assert_eq!(cdvd.call(&mut mem, &call(server, function, 4)), Reply::Done);
            assert_eq!(mem.read32(RECEIVE), expected, "0x{server:X} function {function}");
        }
        assert_eq!(cdvd.call(&mut mem, &call(EVENT, 1, 0)), Reply::Pending);
        assert_eq!(cdvd.call(&mut mem, &call(N_COMMAND, 99, 0)), Reply::Unhandled);
    }
}
