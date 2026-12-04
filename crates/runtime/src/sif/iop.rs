//! The RPC servers that reach the emulated IOP: LOADFILE, which loads
//! modules; the IOP heap; and the servers of the modules that run there.

use super::Sif;
use super::rpc::{Call, Reply};
use crate::mem::Memory;

pub const HEAP: u32 = 0x8000_0003;
pub const LOADFILE: u32 = 0x8000_0006;

/// The modules that run on the IOP. The game's others are replaced by Rust.
const RUN: [&str; 5] = ["LIBSD", "MODMIDI", "MODHSYN", "SDRDRV", "FSIOPSND"];

/// LOADFILE's packet: the arguments' length (the result, on the way back),
/// the start function's result, the path, and the arguments.
mod load {
    pub const ARG_LEN: u32 = 0;
    pub const PATH: u32 = 8;
    pub const ARGS: u32 = 260;
    pub const TEXT_SIZE: usize = 252;
}

/// IOP kernel errors.
const KE_NOFILE: i32 = -203;
const KE_FILEERR: i32 = -204;

impl Sif {
    pub fn loadfile(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        if call.function != 0 {
            return Reply::Unhandled;
        }
        let path = text(&mem.read_bytes(call.send + load::PATH, load::TEXT_SIZE));
        let arg_len = (mem.read32(call.send + load::ARG_LEN) as usize).min(load::TEXT_SIZE);
        let args = mem.read_bytes(call.send + load::ARGS, arg_len);
        let result = self.load_module(&path, &args);
        call.reply(mem, &result.to_le_bytes());
        Reply::Done
    }

    /// The module's ID, or a kernel error.
    fn load_module(&mut self, path: &str, args: &[u8]) -> i32 {
        // cdrom0:\IOP\LIBSD.IRX;1
        let file = path.split_once(':').map_or(path, |(_, f)| f);
        let name = file.rsplit('\\').next().unwrap_or(file).split('.').next().unwrap_or("");
        if !RUN.contains(&name) {
            eprintln!("[sif] {path}: replaced by Rust");
            return self.iop.replaced(name) as i32;
        }
        let data = match self.cdvd.disc().file(file) {
            Ok(Some(data)) => data,
            Ok(None) => {
                eprintln!("[sif] {path}: not on the disc");
                return KE_NOFILE;
            }
            Err(e) => {
                eprintln!("[sif] {path}: {e:#}");
                return KE_FILEERR;
            }
        };
        match self.iop.load(path, &data, args) {
            Ok(id) => id as i32,
            Err(e) => {
                eprintln!("[iop] {e:#}");
                KE_FILEERR
            }
        }
    }

    /// `sceSifAllocIopHeap` (1) and `sceSifFreeIopHeap` (2).
    pub fn iop_heap(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        let arg = mem.read32(call.send);
        let result = match call.function {
            1 => self.iop.alloc(arg),
            2 => {
                if self.iop.free(arg) {
                    0
                } else {
                    -1i32 as u32
                }
            }
            _ => return Reply::Unhandled,
        };
        call.reply(mem, &result.to_le_bytes());
        Reply::Done
    }

    /// A call to a server a module on the IOP registered; Unhandled if none did.
    pub fn iop_call(&mut self, mem: &mut Memory, call: &Call) -> Reply {
        if !self.iop.has_server(call.server) {
            return Reply::Unhandled;
        }
        let send = mem.read_bytes(call.send, call.send_size as usize);
        if let Some(reply) = self.iop.call(call.server, call.function, &send, call.receive_size) {
            call.reply(mem, &reply);
        }
        self.copy_to_ee(mem);
        Reply::Done
    }

    /// What modules sent to EE memory by SIF DMA.
    pub fn copy_to_ee(&mut self, mem: &mut Memory) {
        for (addr, data) in self.iop.take_ee_writes() {
            mem.write_bytes(addr, &data);
        }
    }
}

/// A NUL-terminated string from a fixed-size field.
fn text(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}
