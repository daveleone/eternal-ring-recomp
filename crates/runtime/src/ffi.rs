//! Functions the generated C code calls. Declared in `include/ps2recomp.h`.
//!
//! Plain RAM loads and stores never reach these: the header's macros access
//! `ctx->ram` directly. These handle everything else (kernel segments,
//! scratchpad, hardware registers), plus syscalls and indirect calls.

use crate::ctx::{U128, reg};
use crate::{Ctx, Runtime};

/// # Safety
/// `ctx` must be the live context created by [`Runtime::run`].
unsafe fn rt<'a>(ctx: *mut Ctx) -> &'a mut Runtime {
    // SAFETY: guaranteed by the caller; `rt` is set before any generated code runs.
    unsafe { &mut *((*ctx).rt as *mut Runtime) }
}

macro_rules! read_fn {
    ($name:ident, $ty:ty, $method:ident) => {
        /// # Safety
        /// Called only from generated code with a valid context.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(ctx: *mut Ctx, addr: u32) -> $ty {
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
            unsafe { rt(ctx) }.mem.$method(addr, value)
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
    let v = unsafe { rt(ctx) }.mem.read128(addr);
    unsafe { *out = U128 { lo: v as u64, hi: (v >> 64) as u64 } };
}

/// # Safety
/// Called only from generated code with a valid context and `value`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_write128(ctx: *mut Ctx, addr: u32, value: *const U128) {
    let U128 { lo, hi } = unsafe { *value };
    unsafe { rt(ctx) }.mem.write128(addr, (u128::from(hi) << 64) | u128::from(lo));
}

/// SYSCALL instruction. The PS2 kernel takes the call number in $v1.
///
/// # Safety
/// Called only from generated code with a valid context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rt_syscall(ctx: *mut Ctx) {
    let rt = unsafe { rt(ctx) };
    rt.kernel.syscall(unsafe { &mut *ctx }, &mut rt.mem, &mut rt.sif);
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
    let rt = unsafe { rt(ctx) };
    let hook = rt.hook(index).unwrap_or_else(|| fatal(format_args!("no hook number {index}")));
    hook(unsafe { &mut *ctx }, rt);
    unsafe { run_callbacks(ctx) };
}

/// Runs the callbacks hooks queued, the way the kernel runs an interrupt
/// handler: on the game's stack (below its frame, so nothing live), with
/// every register put back afterwards.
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
        unsafe {
            (*ctx).gpr[reg::A0].lo = i64::from(cb.arg as i32) as u64;
            (*ctx).gpr[reg::RA].lo = 0;
            (*ctx).pc = cb.func;
            func(ctx);
            *ctx = saved;
        }
    }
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

/// Stop the game with a message. Panicking is not an option here: these
/// functions are called from C, and a panic cannot unwind through C frames
/// (it aborts with a confusing second message).
fn fatal(msg: std::fmt::Arguments) -> ! {
    eprintln!("eternal-ring: stopped: {msg}");
    std::process::exit(2);
}
