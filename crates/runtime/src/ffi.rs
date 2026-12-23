//! Functions the generated C code calls. Declared in `include/ps2recomp.h`.
//!
//! Plain RAM loads and stores never reach these: the header's macros access
//! `ctx->ram` directly. These handle everything else (kernel segments,
//! scratchpad, hardware registers), plus syscalls and indirect calls.
//!
//! Interrupts are taken before hardware reads and hooks, and around hardware
//! writes and syscalls: the devices catch up first, and the write or call may
//! enable an interrupt that is already latched. Threads switch at the same
//! points, after the interrupts, when the kernel says another should run.

use crate::ctx::{COP0_STATUS, U128, reg};
use crate::intc::HANDLER_STACK;
use crate::mem::Memory;
use crate::{Ctx, FuncEntry, HookEntry, Runtime, fibers};
use std::sync::OnceLock;

/// # Safety
/// `ctx` must be the live context created by [`Runtime::run`].
pub(crate) unsafe fn rt<'a>(ctx: *mut Ctx) -> &'a mut Runtime {
    // SAFETY: guaranteed by the caller; `rt` is set before any generated code runs.
    unsafe { &mut *((*ctx).rt as *mut Runtime) }
}

macro_rules! read_fn {
    ($name:ident, $ty:ty, $method:ident) => {
        /// # Safety
        /// Called only from generated code with a valid context.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(ctx: *mut Ctx, addr: u32) -> $ty {
            if Memory::is_hardware(addr) {
                unsafe { take_interrupts(ctx) };
                if let Some(value) = unsafe { rt(ctx) }.read_register(addr) {
                    return value as $ty;
                }
            }
            unsafe { rt(ctx) }.mem.$method(addr)
        }
    };
}
macro_rules! write_fn {
    ($name:ident, $ty:ty, $method:ident) => {
        /// # Safety
        /// Called only from generated code with a valid context.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(ctx: *mut Ctx, addr: u32, value: $ty) {
            if !Memory::is_hardware(addr) {
                return unsafe { rt(ctx) }.mem.$method(addr, value);
            }
            unsafe { take_interrupts(ctx) };
            let rt = unsafe { rt(ctx) };
            if !rt.write_register(addr, u64::from(value)) {
                rt.mem.$method(addr, value);
            }
            unsafe { take_interrupts(ctx) };
        }
    };
}

read_fn!(rt_read8, u8, read8);
read_fn!(rt_read16, u16, read16);
read_fn!(rt_read32, u32, read32);
read_fn!(rt_read64, u64, read64);
write_fn!(rt_write8, u8, write8);
write_fn!(rt_write16, u16, write16);
write_fn!(rt_write32, u32, write32);
write_fn!(rt_write64, u64, write64);

/// # Safety
/// Called only from generated code with a valid context and `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_read128(ctx: *mut Ctx, addr: u32, out: *mut U128) {
    let register = if Memory::is_hardware(addr) {
        unsafe { take_interrupts(ctx) };
        unsafe { rt(ctx) }.read_register128(addr)
    } else {
        None
    };
    let v = register.unwrap_or_else(|| unsafe { rt(ctx) }.mem.read128(addr));
    unsafe { *out = U128 { lo: v as u64, hi: (v >> 64) as u64 } };
}

/// # Safety
/// Called only from generated code with a valid context and `value`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_write128(ctx: *mut Ctx, addr: u32, value: *const U128) {
    let U128 { lo, hi } = unsafe { *value };
    let value = (u128::from(hi) << 64) | u128::from(lo);
    if !Memory::is_hardware(addr) {
        return unsafe { rt(ctx) }.mem.write128(addr, value);
    }
    unsafe { take_interrupts(ctx) };
    let rt = unsafe { rt(ctx) };
    if !rt.write_register128(addr, value) {
        rt.mem.write128(addr, value);
    }
    unsafe { take_interrupts(ctx) };
}

/// SYSCALL instruction. The PS2 kernel takes the call number in $v1.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_syscall(ctx: *mut Ctx) {
    unsafe { take_interrupts(ctx) };
    let rt = unsafe { rt(ctx) };
    rt.kernel.syscall(unsafe { &mut *ctx }, &mut rt.mem, &mut rt.sif, &mut rt.video);
    unsafe { take_interrupts(ctx) };
}

/// Jumps and calls the recompiler could not resolve. `ctx.pc` is the jump's address.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_call_indirect(ctx: *mut Ctx, addr: u32) {
    let func = unsafe { rt(ctx) }.lookup(addr).unwrap_or_else(|| {
        fatal(format_args!(
            "jump from 0x{:08X} to 0x{addr:08X}: no translated function starts there.\n\
             If it is a function, add it to config/slus_200.15.toml under [[recomp.function]];\n\
             if it is a switch statement, under [[recomp.jump_table]].",
            unsafe { (*ctx).pc }
        ))
    });
    unsafe { func(ctx) }
}

/// A hooked function: `index` is its place in the generated `recomp_hooks`.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_hook(ctx: *mut Ctx, index: u32) {
    // These before-hooks only inspect or update draw state and never queue guest work.
    if unsafe { rt(ctx) }.hot_hooks.get(index as usize) == Some(&true) {
        let rt = unsafe { rt(ctx) };
        rt.hooks[index as usize](unsafe { &mut *ctx }, rt);
        return;
    }
    unsafe { take_interrupts(ctx) };
    let rt = unsafe { rt(ctx) };
    let hook = rt.hook(index).unwrap_or_else(|| fatal(format_args!("no hook number {index}")));
    hook(unsafe { &mut *ctx }, rt);
    unsafe { run_callbacks(ctx) };
    unsafe { fibers::switch(ctx) };
}

/// Runs the callbacks hooks queued, the way the kernel runs an interrupt
/// handler: on the game's stack (below its frame, so nothing live), with
/// interrupts off and every register put back afterwards.
///
/// # Safety
/// `ctx` must be the live context created by [`Runtime::run`].
pub(crate) unsafe fn run_callbacks(ctx: *mut Ctx) {
    // Each `rt(ctx)` borrow ends before game code runs, as that code makes its own.
    while let Some(cb) = unsafe { rt(ctx) }.next_callback() {
        let func = unsafe { rt(ctx) }
            .lookup(cb.func)
            .unwrap_or_else(|| fatal(format_args!("callback 0x{:08X}: no translated function starts there", cb.func)));
        let saved = unsafe { (*ctx).clone() };
        // Hooks can be called from interrupt handlers.
        let was_busy = std::mem::replace(&mut unsafe { rt(ctx) }.intc.busy, true);
        unsafe {
            (*ctx).gpr[reg::A0].lo = i64::from(cb.arg as i32) as u64;
            (*ctx).gpr[reg::RA].lo = 0;
            (*ctx).pc = cb.func;
            func(ctx);
            *ctx = saved;
        }
        unsafe { rt(ctx) }.intc.busy = was_busy;
    }
}

/// Calls the handlers of the interrupts that are due as the kernel does:
/// `handler(cause, arg, pc)` on the kernel's stack, registers put back after.
/// Then switches threads if another should run: a handler may have woken
/// one, or the call the game just made may have to wait.
///
/// # Safety
/// `ctx` must be the live context created by [`Runtime::run`].
pub(crate) unsafe fn take_interrupts(ctx: *mut Ctx) {
    loop {
        let status = unsafe { (*ctx).cop0[COP0_STATUS] };
        let Some(handler) = unsafe { rt(ctx) }.next_interrupt(status) else { break };
        let func = unsafe { rt(ctx) }.lookup(handler.func).unwrap_or_else(|| {
            fatal(format_args!(
                "interrupt handler 0x{:08X} (INTC cause or DMA channel {}): no translated function starts there",
                handler.func, handler.source
            ))
        });
        let saved = unsafe { (*ctx).clone() };
        unsafe { rt(ctx) }.intc.busy = true;
        unsafe {
            (*ctx).gpr[reg::A0].lo = u64::from(handler.source);
            (*ctx).gpr[reg::A1].lo = i64::from(handler.arg as i32) as u64;
            (*ctx).gpr[reg::A2].lo = i64::from(saved.pc as i32) as u64;
            (*ctx).gpr[reg::SP].lo = u64::from(HANDLER_STACK);
            (*ctx).gpr[reg::RA].lo = 0;
            (*ctx).pc = handler.func;
            func(ctx);
            *ctx = saved;
        }
        unsafe { rt(ctx) }.intc.busy = false;
    }
    unsafe { fibers::switch(ctx) };
}

/// Instructions the recompiler does not translate yet.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_unimplemented(_ctx: *mut Ctx, pc: u32, word: u32) -> ! {
    fatal(format_args!(
        "unimplemented instruction 0x{word:08X} at 0x{pc:08X}: {}",
        r5900::disassemble(r5900::Insn(word), pc)
    ));
}

/// BREAK instruction: a trap the game only reaches when something went wrong.
/// GCC emits `break 7` after a division whose divisor turned out to be zero.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_break(_ctx: *mut Ctx, pc: u32, code: u32) -> ! {
    let reason = match code {
        6 => " (overflow check)",
        7 => " (division by zero check)",
        _ => "",
    };
    fatal(format_args!("break {code} at 0x{pc:08X}{reason}"));
}

/// EE cycles since the runtime started, for the COP0 Count register.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_cycles(ctx: *mut Ctx) -> u32 {
    unsafe { rt(ctx) }.cycles()
}

/// Bumped whenever [`RtApi`] or [`GameCodeInfo`] change; `PS2RT_API_VERSION`
/// in `include/ps2recomp.h`.
pub const PS2RT_API_VERSION: u32 = 1;

/// The runtime's entry points, as a gamecode library built with
/// `PS2RECOMP_DYNAMIC` calls them. Mirrors `RtApi` in `include/ps2recomp.h`.
#[repr(C)]
pub struct RtApi {
    pub version: u32,
    pub size: u32,
    pub read8: unsafe extern "C" fn(*mut Ctx, u32) -> u8,
    pub read16: unsafe extern "C" fn(*mut Ctx, u32) -> u16,
    pub read32: unsafe extern "C" fn(*mut Ctx, u32) -> u32,
    pub read64: unsafe extern "C" fn(*mut Ctx, u32) -> u64,
    pub write8: unsafe extern "C" fn(*mut Ctx, u32, u8),
    pub write16: unsafe extern "C" fn(*mut Ctx, u32, u16),
    pub write32: unsafe extern "C" fn(*mut Ctx, u32, u32),
    pub write64: unsafe extern "C" fn(*mut Ctx, u32, u64),
    pub read128: unsafe extern "C" fn(*mut Ctx, u32, *mut U128),
    pub write128: unsafe extern "C" fn(*mut Ctx, u32, *const U128),
    pub syscall: unsafe extern "C" fn(*mut Ctx),
    pub call_indirect: unsafe extern "C" fn(*mut Ctx, u32),
    pub hook: unsafe extern "C" fn(*mut Ctx, u32),
    pub unimplemented: unsafe extern "C" fn(*mut Ctx, u32, u32) -> !,
    pub brk: unsafe extern "C" fn(*mut Ctx, u32, u32) -> !,
    pub cycles: unsafe extern "C" fn(*mut Ctx) -> u32,
}

pub static RT_API: RtApi = RtApi {
    version: PS2RT_API_VERSION,
    size: size_of::<RtApi>() as u32,
    read8: rt_read8,
    read16: rt_read16,
    read32: rt_read32,
    read64: rt_read64,
    write8: rt_write8,
    write16: rt_write16,
    write32: rt_write32,
    write64: rt_write64,
    read128: rt_read128,
    write128: rt_write128,
    syscall: rt_syscall,
    call_indirect: rt_call_indirect,
    hook: rt_hook,
    unimplemented: rt_unimplemented,
    brk: rt_break,
    cycles: rt_cycles,
};

/// A VU1 program in a gamecode library. Mirrors `Vu1ProgramDesc`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vu1ProgramDesc {
    /// In instructions.
    pub addr: u32,
    pub len: u32,
    pub code: *const u64,
    pub starts: *const u16,
    pub start_count: u32,
}

/// What `gamecode_init` returns. Mirrors `GameCodeInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GameCodeInfo {
    pub version: u32,
    pub size: u32,
    pub funcs: *const FuncEntry,
    pub func_count: usize,
    pub hooks: *const HookEntry,
    pub hook_count: usize,
    pub vu1: *const Vu1ProgramDesc,
    pub vu1_count: usize,
    /// NUL-terminated lowercase hex.
    pub elf_sha256: *const core::ffi::c_char,
}

/// `gamecode_init`, the one symbol a gamecode library exports.
pub type GameCodeInit = unsafe extern "C" fn(*const RtApi) -> *const GameCodeInfo;

static FATAL_HANDLER: OnceLock<fn(&str)> = OnceLock::new();

/// Has `handler` called with the message before a fatal error ends the
/// process. Only the first one set counts.
pub fn set_fatal_handler(handler: fn(&str)) {
    let _ = FATAL_HANDLER.set(handler);
}

/// Stop the game with a message. Panicking is not an option here: these
/// functions are called from C, and a panic cannot unwind through C frames
/// (it aborts with a confusing second message).
fn fatal(msg: std::fmt::Arguments) -> ! {
    eprintln!("eternal-ring: stopped: {msg}");
    if let Some(handler) = FATAL_HANDLER.get() {
        handler(&msg.to_string());
    }
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::STATUS_EIE;
    use crate::intc::{self, cause};
    use std::time::Duration;

    const HANDLER: u32 = 0x001C_6E30;
    const START: u32 = 1 << cause::VBLANK_START;
    const POLL_PC: u32 = 0x001D_05E0;
    const GAME_SP: u64 = 0x01FF_0000;

    /// Records $a0-$a2, $sp, INTC_STAT and a call count at 0x1000, then clobbers registers.
    unsafe extern "C" fn handler(ctx: *mut Ctx) {
        let (ram, regs) = unsafe { ((*ctx).ram, (*ctx).gpr) };
        let record = |offset: usize, value: u64| unsafe { *(ram.add(0x1000 + offset) as *mut u64) = value };
        for (i, r) in [reg::A0, reg::A1, reg::A2, reg::SP].into_iter().enumerate() {
            record(8 * i, regs[r].lo);
        }
        record(32, u64::from(unsafe { rt_read32(ctx, intc::STAT) }));
        unsafe { *(ram.add(0x1028) as *mut u64) += 1 };
        unsafe {
            (*ctx).gpr[reg::V0].lo = 0xBAD;
            (*ctx).gpr[reg::SP].lo = 0;
        }
    }

    /// The first blank started 0.3 ms ago. Tests only check VBLANK_START:
    /// its end, 1.1 ms later, may come while they run.
    fn runtime() -> Runtime {
        let funcs = [FuncEntry { addr: HANDLER, func: handler }];
        let mut rt = Runtime::new(&funcs, &[], "").unwrap();
        rt.started = std::time::Instant::now() - Duration::from_millis(17);
        rt
    }

    fn context(rt: &mut Runtime, status: u32) -> Ctx {
        let mut ctx = Ctx::new();
        ctx.ram = rt.mem.ram_ptr();
        ctx.cop0[COP0_STATUS] |= status;
        ctx.pc = POLL_PC;
        ctx.gpr[reg::SP].lo = GAME_SP;
        ctx.gpr[reg::V0].lo = 7;
        ctx
    }

    #[test]
    fn handler_runs_when_the_game_reads_a_register() {
        let mut rt = runtime();
        rt.kernel.intc.add(cause::VBLANK_START, HANDLER, 0, 0x55);
        rt.kernel.intc.enable(cause::VBLANK_START);
        let mut ctx = context(&mut rt, STATUS_EIE);
        ctx.rt = &mut rt as *mut Runtime as *mut core::ffi::c_void;
        let stat = unsafe { rt_read32(&mut ctx, 0xB000_F000) };

        assert_eq!(stat & START, 0);
        let recorded: Vec<u64> = (0..6).map(|i| rt.mem.read64(0x1000 + 8 * i)).collect();
        let args = [u64::from(cause::VBLANK_START), 0x55, u64::from(POLL_PC), u64::from(intc::HANDLER_STACK)];
        assert_eq!(recorded[..4], args);
        assert_eq!(recorded[4] & u64::from(START), 0);
        assert_eq!(recorded[5], 1);
        assert_eq!((ctx.gpr[reg::V0].lo, ctx.gpr[reg::SP].lo), (7, GAME_SP));
        assert!(!rt.intc.busy);
    }

    /// libgraph's vsync wait (0x001D05D0): acknowledge, then poll.
    #[test]
    fn acknowledging_clears_a_blank_that_came_before_the_write() {
        let mut rt = runtime();
        let mut ctx = context(&mut rt, 0);
        ctx.rt = &mut rt as *mut Runtime as *mut core::ffi::c_void;
        unsafe { rt_write32(&mut ctx, intc::STAT, 1 << cause::VBLANK_START) };
        let stat = unsafe { rt_read32(&mut ctx, intc::STAT) };
        assert_eq!(stat & START, 0);
    }

    /// Offsets as C lays out the structs in `include/ps2recomp.h`: each
    /// field at the next multiple of its alignment.
    #[test]
    fn abi_structs_match_the_c_header() {
        use std::mem::{align_of, offset_of};
        let ptr = size_of::<usize>();
        let up = |n: usize, a: usize| n.div_ceil(a) * a;

        assert_eq!(offset_of!(RtApi, read8), 8);
        assert_eq!(offset_of!(RtApi, cycles), 8 + 15 * ptr);
        assert_eq!(size_of::<RtApi>(), 8 + 16 * ptr);
        assert_eq!(RT_API.size as usize, size_of::<RtApi>());

        assert_eq!(offset_of!(Vu1ProgramDesc, code), 8);
        assert_eq!(offset_of!(Vu1ProgramDesc, starts), 8 + ptr);
        assert_eq!(offset_of!(Vu1ProgramDesc, start_count), 8 + 2 * ptr);
        assert_eq!(size_of::<Vu1ProgramDesc>(), up(12 + 2 * ptr, ptr));

        assert_eq!(offset_of!(GameCodeInfo, funcs), 8);
        assert_eq!(offset_of!(GameCodeInfo, elf_sha256), 8 + 6 * ptr);
        assert_eq!(size_of::<GameCodeInfo>(), 8 + 7 * ptr);
        assert_eq!(align_of::<GameCodeInfo>(), ptr);

        assert_eq!(offset_of!(FuncEntry, func), ptr.max(4));
        assert_eq!(offset_of!(HookEntry, name), ptr.max(4));
    }
}
