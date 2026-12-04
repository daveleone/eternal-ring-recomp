//! The SDK's SIF RPC client, hooked: `sceSifInitRpc`, `sceSifBindRpc` and
//! `sceSifCallRpc`. The game reaches every IOP module through these.
//!
//! On the PS2 a call goes to the IOP as a command and the reply arrives later,
//! by DMA, in an interrupt. Here every call is answered before it returns, by
//! the service for its server ID: the client structure is left as the reply
//! would leave it, and the end function, if any, runs as the interrupt would
//! run it.

use crate::mem::Memory;
use crate::{Ctx, Runtime, ctx::reg};
use std::collections::BTreeSet;

/// One `sceSifCallRpc`, as a service sees it. Buffers are EE addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub server: u32,
    pub function: u32,
    pub send: u32,
    pub send_size: u32,
    pub receive: u32,
    pub receive_size: u32,
}

impl Call {
    /// Writes a result into the receive buffer, cut to its size.
    pub fn reply(&self, mem: &mut Memory, data: &[u8]) {
        let n = data.len().min(self.receive_size as usize);
        if self.receive != 0 {
            mem.write_bytes(self.receive, &data[..n]);
        }
    }
}

/// How a service answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Done,
    /// The IOP holds the call until something happens that nothing here
    /// emulates: its end function does not run.
    Pending,
    /// No service for it yet: logged, then treated as done with the receive
    /// buffer untouched.
    Unhandled,
}

/// `sceSifClientData` fields the reply sets.
mod client {
    /// The packet of the call in flight; 0 when none is (`sceSifCheckStatRpc` reads it).
    pub const PACKET: u32 = 0;
    pub const COMMAND: u32 = 16;
    /// The server's receive buffers, in IOP memory.
    pub const BUFF: u32 = 20;
    pub const CBUFF: u32 = 24;
    pub const END_FUNC: u32 = 28;
    pub const END_PARAM: u32 = 32;
    /// The IOP's server structure. The EE only checks that it is not 0.
    pub const SERVER: u32 = 36;
}

/// The system register the library sets once the IOP's RPC layer is up.
const RPC_INIT: u32 = 0x8000_0002;
/// `sceSifInitCmd` in this game.
const SIF_INIT_CMD: u32 = 0x001D_4028;
/// The library's own "initialised" flag, in this game's RAM. `sceSifExitRpc`
/// clears it, so the next init (after an IOP reboot) runs again.
const INITIALISED: u32 = 0x0035_1280;

/// What is known of the calls the game makes, for the log.
#[derive(Debug, Default)]
pub struct Rpc {
    /// Server IDs, and (server ID, function) pairs, already logged.
    logged: BTreeSet<(u32, Option<u32>)>,
}

impl Rpc {
    fn first_time(&mut self, server: u32, function: Option<u32>) -> bool {
        self.logged.insert((server, function))
    }
}

/// `sceSifInitRpc(mode)`. The IOP is always ready.
///
/// Once per initialisation, the original sets up the command library, whose
/// handler table other libraries add to; the game's own `sceSifInitCmd`
/// still does that, run when this returns. It does not wait: the IOP has booted.
pub fn init(_ctx: &mut Ctx, rt: &mut Runtime) {
    if rt.mem.read32(INITIALISED) != 0 {
        return;
    }
    rt.mem.write32(INITIALISED, 1);
    rt.queue_callback(SIF_INIT_CMD, 0);
    rt.sif.set_reg(RPC_INIT, 1);
}

/// `sceSifBindRpc(client, server_id, mode)`: always succeeds at once.
pub fn bind(ctx: &mut Ctx, rt: &mut Runtime) {
    let (client, server) = (ctx.arg(0), ctx.arg(1));
    let mem = &mut rt.mem;
    for field in [client::PACKET, client::COMMAND, client::BUFF, client::CBUFF] {
        mem.write32(client + field, 0);
    }
    // The server ID stands in for the server structure: `call` reads it back.
    mem.write32(client + client::SERVER, server);
    if rt.sif.rpc.first_time(server, None) {
        eprintln!("[sif] bound RPC server 0x{server:08X} ({})", module(server));
    }
    ctx.set_return(0);
}

/// `sceSifCallRpc(client, function, mode, send, send_size, receive,
/// receive_size, end_func, end_param)`: done when it returns, whatever the
/// mode asks.
pub fn call(ctx: &mut Ctx, rt: &mut Runtime) {
    let client = ctx.arg(0);
    let end_func = ctx.arg(7);
    // The ninth argument is on the stack.
    let end_param = rt.mem.read32(ctx.gpr[reg::SP].lo as u32);
    let call = Call {
        server: rt.mem.read32(client + client::SERVER),
        function: ctx.arg(1),
        send: ctx.arg(3),
        send_size: ctx.arg(4),
        receive: ctx.arg(5),
        receive_size: ctx.arg(6),
    };
    rt.mem.write32(client + client::PACKET, 0);
    rt.mem.write32(client + client::END_FUNC, end_func);
    rt.mem.write32(client + client::END_PARAM, end_param);

    let reply = match call.server {
        0x8000_0100 | 0x8000_0101 => rt.sif.pad.call(&mut rt.mem, &call),
        0x8000_0400 => rt.sif.mc.call(&mut rt.mem, &call),
        0x8000_0592..=0x8000_059A => rt.sif.cdvd.call(&mut rt.mem, &call),
        super::iop::HEAP => rt.sif.iop_heap(&mut rt.mem, &call),
        super::iop::LOADFILE => rt.sif.loadfile(&mut rt.mem, &call),
        _ => rt.sif.iop_call(&mut rt.mem, &call),
    };
    if reply == Reply::Unhandled && rt.sif.rpc.first_time(call.server, Some(call.function)) {
        eprintln!(
            "[sif] RPC 0x{:08X} ({}) function {}: not implemented (sends {} bytes, receives {})",
            call.server,
            module(call.server),
            call.function,
            call.send_size,
            call.receive_size
        );
    }

    if end_func != 0 && reply != Reply::Pending {
        rt.queue_callback(end_func, end_param);
    }
    ctx.set_return(0);
}

/// The IOP module that registers an RPC server ID.
fn module(server: u32) -> &'static str {
    match server {
        0x8000_0001 => "FILEIO",
        0x8000_0003 => "IOP heap",
        0x8000_0006 => "LOADFILE",
        0x8000_0100 | 0x8000_0101 => "PADMAN",
        0x8000_0400 => "MCSERV",
        0x8000_0592..=0x8000_059A => "CDVDFSV",
        0x8000_0701 => "SDRDRV",
        0x1010 => "FSIOPSND",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FuncEntry;

    const CLIENT: u32 = 0x0035_0000;
    const SP: u32 = 0x01F0_0000;

    fn runtime() -> Runtime {
        Runtime::new(&[], &[], "cdrom0:\\SLUS_200.15;1").unwrap()
    }

    fn ctx(args: &[u32]) -> Ctx {
        let mut ctx = Ctx::new();
        for (i, &a) in args.iter().enumerate() {
            ctx.gpr[reg::A0 + i].lo = u64::from(a);
        }
        ctx.gpr[reg::SP].lo = u64::from(SP);
        ctx
    }

    #[test]
    fn init_sets_up_commands_once_per_initialisation() {
        let mut rt = runtime();
        init(&mut ctx(&[0]), &mut rt);
        assert_eq!(rt.sif.get_reg(RPC_INIT), 1);
        assert_eq!(rt.next_callback(), Some(crate::Callback { func: SIF_INIT_CMD, arg: 0 }));

        init(&mut ctx(&[0]), &mut rt);
        assert_eq!(rt.next_callback(), None, "already initialised");

        // `sceSifExitRpc`
        rt.mem.write32(INITIALISED, 0);
        init(&mut ctx(&[0]), &mut rt);
        assert_eq!(rt.next_callback(), Some(crate::Callback { func: SIF_INIT_CMD, arg: 0 }));
    }

    #[test]
    fn bind_succeeds_at_once() {
        let mut rt = runtime();
        rt.mem.write32(CLIENT + client::PACKET, 0x0036_0000);
        let mut c = ctx(&[CLIENT, 0x8000_0592, 0]);
        c.gpr[reg::V0].lo = 5;
        bind(&mut c, &mut rt);
        assert_eq!(c.gpr[reg::V0].lo, 0);
        assert_eq!(rt.mem.read32(CLIENT + client::SERVER), 0x8000_0592);
        assert_eq!(rt.mem.read32(CLIENT + client::PACKET), 0, "nothing in flight");
    }

    #[test]
    fn call_finishes_and_queues_the_end_function() {
        let mut rt = runtime();
        bind(&mut ctx(&[CLIENT, 0x8000_0595, 0]), &mut rt);
        rt.mem.write32(SP, 0x0035_1420);
        // The CD library's nowait read.
        call(&mut ctx(&[CLIENT, 5, 1, 0x01B7_8010, 4, 0, 0, 0x001D_8090]), &mut rt);
        assert_eq!(rt.next_callback(), Some(crate::Callback { func: 0x001D_8090, arg: 0x0035_1420 }));
        assert_eq!(rt.next_callback(), None);
        assert_eq!(rt.mem.read32(CLIENT + client::PACKET), 0);

        call(&mut ctx(&[CLIENT, 5, 0, 0, 0, 0, 0, 0]), &mut rt);
        assert_eq!(rt.next_callback(), None, "no end function");
    }

    #[test]
    fn pending_call_keeps_its_end_function() {
        let mut rt = runtime();
        bind(&mut ctx(&[CLIENT, 0x8000_0596, 0]), &mut rt);
        call(&mut ctx(&[CLIENT, 1, 1, 0, 0, 0, 0, 0x001D_8090]), &mut rt);
        assert_eq!(rt.next_callback(), None);
    }

    #[test]
    fn calls_reach_the_service() {
        let mut rt = runtime();
        bind(&mut ctx(&[CLIENT, 0x8000_059A, 0]), &mut rt);
        rt.mem.write32(0x0001_0000, 0);
        call(&mut ctx(&[CLIENT, 0, 0, 0x0001_0010, 4, 0x0001_0000, 4, 0]), &mut rt);
        assert_eq!(rt.mem.read32(0x0001_0000), 2, "sceCdDiskReady: ready");

        bind(&mut ctx(&[CLIENT, 0x8000_0100, 0]), &mut rt);
        rt.mem.write32(0x0001_0100, 18);
        call(&mut ctx(&[CLIENT, 1, 0, 0x0001_0100, 128, 0x0001_0100, 128, 0]), &mut rt);
        assert!(rt.mem.read32(0x0001_010C) >= 0x204, "libpad's version check");
    }

    #[test]
    fn reply_is_cut_to_the_receive_size() {
        let mut mem = Memory::new();
        let call = Call { server: 0, function: 0, send: 0, send_size: 0, receive: 0x100, receive_size: 2 };
        call.reply(&mut mem, &[1, 2, 3, 4]);
        assert_eq!(mem.read32(0x100), 0x0201);
    }

    /// Adds its argument to $s0 and clobbers what an interrupt handler may.
    unsafe extern "C" fn end_func(ctx: *mut Ctx) {
        let ctx = unsafe { &mut *ctx };
        ctx.gpr[16].lo += ctx.gpr[reg::A0].lo;
        let s0 = ctx.gpr[16].lo;
        // $s0 lives in RAM here, so the test can see it after the registers are restored.
        unsafe { *(ctx.ram.add(0x1000) as *mut u64) = s0 };
        ctx.gpr[reg::V0].lo = 0xBAD;
        ctx.gpr[reg::SP].lo = 0;
    }

    #[test]
    fn end_function_runs_with_registers_put_back() {
        let funcs = [FuncEntry { addr: 0x001D_8090, func: end_func }];
        let mut rt = Runtime::new(&funcs, &[], "").unwrap();
        rt.queue_callback(0x001D_8090, 41);
        rt.queue_callback(0x001D_8090, 100);
        let mut c = ctx(&[]);
        c.ram = rt.mem.ram_ptr();
        c.gpr[16].lo = 1;
        c.gpr[reg::V0].lo = 7;
        // Last: `rt` is only reached through this pointer until the callbacks are done.
        c.rt = &mut rt as *mut Runtime as *mut core::ffi::c_void;
        unsafe { crate::ffi::run_callbacks(&mut c) };
        assert_eq!(rt.mem.read64(0x1000), 101, "each call starts from the saved registers");
        assert_eq!((c.gpr[16].lo, c.gpr[reg::V0].lo, c.gpr[reg::SP].lo), (1, 7, u64::from(SP)));
    }
}
