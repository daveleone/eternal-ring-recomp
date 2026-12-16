//! Runs each kernel thread on a host stack of its own, one at a time, as the
//! kernel's scheduling says.
//!
//! Every thread is a coroutine. [`run`] resumes the one that should run; it
//! suspends itself in [`switch`] when the game enters the runtime and
//! another thread should run instead. Translated code cannot be stopped
//! anywhere else, so a thread switch, like an interrupt, waits for the game
//! to make a syscall, touch a hardware register or call a hooked function.

use crate::ctx::{COP0_STATUS, STATUS_EIE, reg};
use crate::ffi::{rt, take_interrupts};
use crate::kernel::threads::MAIN;
use crate::{Ctx, Runtime};
use anyhow::{Context, Result, bail};
use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult, Yielder};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static IDLE_SLEEP_NS: AtomicU64 = AtomicU64::new(0);
static VIF_DMA_NS: AtomicU64 = AtomicU64::new(0);
static VIF_UNPACK_NS: AtomicU64 = AtomicU64::new(0);
static VU1_RUN_NS: AtomicU64 = AtomicU64::new(0);
static XGKICK_NS: AtomicU64 = AtomicU64::new(0);
static VU1_CALLS: AtomicU64 = AtomicU64::new(0);
static VU1_INTERP_INSNS: AtomicU64 = AtomicU64::new(0);
static VU1_GPU_BATCHES: AtomicU64 = AtomicU64::new(0);
static GIF_DMA_NS: AtomicU64 = AtomicU64::new(0);
static IOP_RUN_NS: AtomicU64 = AtomicU64::new(0);
static VBLANK_HOOK_NS: AtomicU64 = AtomicU64::new(0);

/// Returns nanoseconds spent sleeping in [`idle`] or vsync-poll waits since the previous call.
pub(crate) fn take_idle_ns() -> u64 {
    IDLE_SLEEP_NS.swap(0, Ordering::Relaxed)
}

pub(crate) fn add_vif_ns(ns: u64) {
    VIF_DMA_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn add_vif_unpack_ns(ns: u64) {
    VIF_UNPACK_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn add_vu1_ns(ns: u64) {
    VU1_RUN_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn add_xgkick_ns(ns: u64) {
    XGKICK_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn add_vu1_counts(calls: u64, interp_insns: u64) {
    VU1_CALLS.fetch_add(calls, Ordering::Relaxed);
    if interp_insns > 0 {
        VU1_INTERP_INSNS.fetch_add(interp_insns, Ordering::Relaxed);
    }
}

pub(crate) fn add_vu1_gpu_batch() {
    VU1_GPU_BATCHES.fetch_add(1, Ordering::Relaxed);
}

/// Why VU1 batches did not go to the GPU, for `ER_GS_STATS`: by reason, then
/// a sample of what failed the check.
pub(crate) const VU1_FALLBACK_REASONS: [&str; 5] = ["entry", "tag", "bounds", "preamble", "draw"];
static VU1_FALLBACKS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static VU1_FALLBACK_SAMPLE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn add_vu1_gpu_fallback(reason: usize, sample: u64) {
    VU1_FALLBACKS[reason].fetch_add(1, Ordering::Relaxed);
    VU1_FALLBACK_SAMPLE[reason].store(sample, Ordering::Relaxed);
}

pub(crate) fn take_vu1_gpu_fallbacks() -> [(u64, u64); 5] {
    std::array::from_fn(|k| {
        (VU1_FALLBACKS[k].swap(0, Ordering::Relaxed), VU1_FALLBACK_SAMPLE[k].load(Ordering::Relaxed))
    })
}

pub(crate) fn add_gif_ns(ns: u64) {
    GIF_DMA_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn add_iop_ns(ns: u64) {
    IOP_RUN_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn add_vblank_hook_ns(ns: u64) {
    VBLANK_HOOK_NS.fetch_add(ns, Ordering::Relaxed);
}

pub(crate) fn take_subsystem_ns() -> (u64, u64, u64, u64) {
    (
        VIF_DMA_NS.swap(0, Ordering::Relaxed),
        GIF_DMA_NS.swap(0, Ordering::Relaxed),
        IOP_RUN_NS.swap(0, Ordering::Relaxed),
        VBLANK_HOOK_NS.swap(0, Ordering::Relaxed),
    )
}

pub(crate) fn take_vif_detail_ns() -> (u64, u64, u64, u64, u64, u64) {
    (
        VIF_UNPACK_NS.swap(0, Ordering::Relaxed),
        VU1_RUN_NS.swap(0, Ordering::Relaxed),
        XGKICK_NS.swap(0, Ordering::Relaxed),
        VU1_CALLS.swap(0, Ordering::Relaxed),
        VU1_INTERP_INSNS.swap(0, Ordering::Relaxed),
        VU1_GPU_BATCHES.swap(0, Ordering::Relaxed),
    )
}

/// Sleeps precisely until `started.elapsed() >= target` and records the slept
/// duration for `ER_GS_STATS=1`.
pub(crate) fn sleep_until_recorded(started: &Instant, target: Duration) {
    let t0 = Instant::now();
    sleep_until(started, target);
    IDLE_SLEEP_NS.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Host stack per thread. Pages are committed as the stack grows.
const STACK_SIZE: usize = 16 << 20;

type Co = Coroutine<(), (), (), DefaultStack>;

pub struct Fibers {
    by_thread: BTreeMap<u32, Fiber>,
    /// The running coroutine's way back to [`run`].
    yielder: *const Yielder<(), ()>,
    /// What the threads share (VU0, most of COP0), between two of them.
    shared: Box<Ctx>,
    /// Runs interrupt handlers while every thread waits.
    idle: Option<Box<Ctx>>,
}

impl Default for Fibers {
    fn default() -> Self {
        let mut idle = Box::new(Ctx::new());
        idle.cop0[COP0_STATUS] |= STATUS_EIE;
        Fibers { by_thread: BTreeMap::new(), yielder: std::ptr::null(), shared: Box::new(Ctx::new()), idle: Some(idle) }
    }
}

struct Fiber {
    /// The kernel thread's run this coroutine is.
    run: u32,
    /// Owned; the coroutine's code holds it.
    ctx: *mut Ctx,
    /// Kept stable while ownership moves between the scheduler and the map.
    co: Box<Co>,
}

impl Drop for Fiber {
    fn drop(&mut self) {
        // SAFETY: the thread is not running, and nothing on its stack needs
        // dropping: it is all translated C and the runtime's entry points,
        // which hold no owned values across a switch. Unwinding it instead
        // would cross C frames.
        unsafe { self.co.force_reset() };
        // SAFETY: from Box::into_raw in `start`, and the coroutine is gone.
        drop(unsafe { Box::from_raw(self.ctx) });
    }
}

/// Runs the game's threads until the main one returns from its entry point.
///
/// # Safety
/// `rt` must be valid for the whole call, and not otherwise borrowed.
pub(crate) unsafe fn run(rt: *mut Runtime) -> Result<()> {
    loop {
        let Some(id) = (unsafe { &*rt }).kernel.threads.next() else {
            unsafe { idle(rt) }?;
            continue;
        };
        let mut fiber = unsafe { prepare(rt, id) }?;
        // Guest callbacks may borrow all of Runtime. Keep the active stack outside it.
        let result = fiber.co.resume(());
        let ctx = fiber.ctx;
        let rt = unsafe { &mut *rt };
        rt.fibers.by_thread.insert(id, fiber);
        rt.kernel.threads.set_current(None);
        rt.fibers.shared.copy_shared_state(unsafe { &*ctx });
        if let CoroutineResult::Return(()) = result {
            if id == MAIN {
                return Ok(());
            }
            rt.kernel.threads.exit(id, false);
        }
        let threads = &rt.kernel.threads;
        rt.fibers.by_thread.retain(|&id, f| threads.is_live(id, f.run));
    }
}

/// Makes `id` the running thread, starting its coroutine if this run has none.
unsafe fn prepare(rt: *mut Runtime, id: u32) -> Result<Fiber> {
    let r = unsafe { &mut *rt };
    let thread = r.kernel.threads.get(id).context("the kernel picked a thread that does not exist")?.clone();
    if r.fibers.by_thread.get(&id).is_none_or(|f| f.run != thread.run) {
        let func = r.lookup(thread.entry).with_context(|| {
            format!("thread {id} starts at 0x{:08X}: no translated function starts there", thread.entry)
        })?;
        let mut ctx = Box::new(Ctx::new());
        ctx.ram = r.mem.ram_ptr();
        ctx.scratchpad = r.mem.scratchpad_ptr();
        ctx.rt = rt.cast();
        ctx.pc = thread.entry;
        ctx.gpr[reg::A0].lo = u64::from(thread.arg);
        ctx.gpr[reg::SP].lo = u64::from(thread.stack_pointer());
        ctx.gpr[reg::GP].lo = u64::from(thread.gp);
        // The main thread starts with interrupts off, until crt0's EI.
        if id != MAIN {
            ctx.cop0[COP0_STATUS] |= STATUS_EIE;
        }
        let ctx = Box::into_raw(ctx);
        let stack = DefaultStack::new(STACK_SIZE).context("allocating a thread's stack")?;
        let co = Coroutine::with_stack(stack, move |yielder: &Yielder<(), ()>, ()| {
            // SAFETY: `rt` and `ctx` outlive the coroutine (see `Fiber`'s drop).
            unsafe {
                (*rt).fibers.yielder = yielder;
                func(ctx);
            }
        });
        r.fibers.by_thread.insert(id, Fiber { run: thread.run, ctx, co: Box::new(co) });
    }
    let fiber = r.fibers.by_thread.remove(&id).expect("just made");
    let ctx = unsafe { &mut *fiber.ctx };
    if let Some(result) = r.kernel.threads.take_result(id) {
        ctx.set_return(result);
    }
    ctx.copy_shared_state(&r.fibers.shared);
    r.kernel.threads.set_current(Some(id));
    Ok(fiber)
}

/// Every thread waits, so only an interrupt handler can wake one: runs those
/// that are due, then sleeps until the next blank.
unsafe fn idle(rt: *mut Runtime) -> Result<()> {
    let r = unsafe { &mut *rt };
    let handlers = &r.kernel.intc;
    if !handlers.list.iter().any(|h| handlers.is_enabled(h.source)) {
        bail!("every thread waits ({}), and no interrupt handler is enabled to wake one", r.kernel.threads.waits());
    }
    let mut context = r.fibers.idle.take().expect("non-recursive idle");
    let idle: *mut Ctx = &mut *context;
    unsafe {
        (*idle).ram = r.mem.ram_ptr();
        (*idle).scratchpad = r.mem.scratchpad_ptr();
        (*idle).rt = rt.cast();
        (*idle).copy_shared_state(&r.fibers.shared);
        take_interrupts(idle);
    }
    let r = unsafe { &mut *rt };
    r.fibers.shared.copy_shared_state(&context);
    r.fibers.idle = Some(context);
    if r.kernel.threads.next().is_none() {
        sleep_until_recorded(&r.started, r.video.next_change());
    }
    Ok(())
}

/// Sleeps precisely until `started.elapsed() >= target` without oversleeping on
/// Windows' default 15.6 ms system timer tick.
fn sleep_until(started: &Instant, target: Duration) {
    let now = started.elapsed();
    let Some(remaining) = target.checked_sub(now) else {
        return;
    };
    if remaining.is_zero() {
        return;
    }
    #[cfg(windows)]
    {
        const SPIN_HEADROOM: Duration = Duration::from_micros(1200);
        if let Some(sleep_dur) = remaining.checked_sub(SPIN_HEADROOM)
            && !win_high_res_sleep(sleep_dur)
        {
            // Fallback on pre-Windows 10 1803: leave a wider spin margin only if very short.
            std::thread::sleep(sleep_dur);
        }
    }
    #[cfg(not(windows))]
    {
        const SPIN_HEADROOM: Duration = Duration::from_millis(2);
        if let Some(sleep_dur) = remaining.checked_sub(SPIN_HEADROOM) {
            std::thread::sleep(sleep_dur);
        }
    }
    while started.elapsed() < target {
        std::hint::spin_loop();
    }
}

#[cfg(windows)]
fn win_high_res_sleep(duration: Duration) -> bool {
    use std::cell::Cell;
    use std::ffi::c_void;

    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
    const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateWaitableTimerExW(
            lp_timer_attributes: *const c_void,
            lp_timer_name: *const u16,
            dw_flags: u32,
            dw_desired_access: u32,
        ) -> *mut c_void;
        fn SetWaitableTimer(
            h_timer: *mut c_void,
            lp_due_time: *const i64,
            l_period: i32,
            pfn_completion_routine: *const c_void,
            lp_arg_to_completion_routine: *const c_void,
            f_resume: i32,
        ) -> i32;
        fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    struct TimerHandle(Cell<*mut c_void>);
    impl Drop for TimerHandle {
        fn drop(&mut self) {
            let h = self.0.get();
            if !h.is_null() {
                unsafe { CloseHandle(h) };
            }
        }
    }

    thread_local! {
        static HIGH_RES_TIMER: TimerHandle = TimerHandle(Cell::new(unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        }));
    }

    HIGH_RES_TIMER.with(|cell| {
        let handle = cell.0.get();
        if handle.is_null() {
            return false;
        }
        // Negative value means relative time in 100-nanosecond intervals.
        let ticks = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks;
        let ok = unsafe { SetWaitableTimer(handle, &due_time, 0, std::ptr::null(), std::ptr::null(), 0) };
        if ok == 0 {
            return false;
        }
        unsafe { WaitForSingleObject(handle, INFINITE) };
        true
    })
}

/// Suspends the running thread if another should run, until it is its turn
/// again. Never inside an interrupt handler or callback: those finish first.
///
/// # Safety
/// `ctx` must be the live context of the running thread, with no borrow of
/// the runtime held across the call.
pub(crate) unsafe fn switch(ctx: *mut Ctx) {
    let r = unsafe { rt(ctx) };
    if r.intc.busy || !r.kernel.threads.must_switch() {
        return;
    }
    let yielder = r.fibers.yielder;
    // SAFETY: set when this coroutine started, and it lives as long as it.
    unsafe { (*yielder).suspend(()) };
    unsafe { rt(ctx) }.fibers.yielder = yielder;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FuncEntry;
    use crate::ctx::reg::{A0, V0, V1};
    use crate::ffi::rt_syscall;
    use crate::intc::cause;

    const MAIN_ENTRY: u32 = 0x0010_0000;
    const WORKER: u32 = 0x0010_1000;
    const HANDLER: u32 = 0x0010_2000;
    /// A count, then the values logged.
    const LOG: u32 = 0x1000;
    const PARAM: u32 = 0x2000;
    const SEMA: u32 = 0x3000;
    const STACK: u32 = 0x0100_0000;

    unsafe fn syscall(ctx: *mut Ctx, num: i32, args: &[u32]) -> i32 {
        unsafe {
            (*ctx).gpr[V1].lo = num as i64 as u64;
            for (i, &a) in args.iter().enumerate() {
                (*ctx).gpr[A0 + i].lo = u64::from(a);
            }
            rt_syscall(ctx);
            (*ctx).gpr[V0].lo as i32
        }
    }

    fn mem<'a>(ctx: *mut Ctx) -> &'a mut crate::mem::Memory {
        &mut unsafe { rt(ctx) }.mem
    }

    fn log(ctx: *mut Ctx, value: u32) {
        let mem = mem(ctx);
        let n = mem.read32(LOG);
        mem.write32(LOG + 4 + 4 * n, value);
        mem.write32(LOG, n + 1);
    }

    fn logged(rt: &Runtime) -> Vec<u32> {
        (0..rt.mem.read32(LOG)).map(|i| rt.mem.read32(LOG + 4 + 4 * i)).collect()
    }

    unsafe fn create_sema(ctx: *mut Ctx, init: u32) -> u32 {
        mem(ctx).write32(PARAM + 8, init);
        let sema = unsafe { syscall(ctx, 64, &[PARAM]) } as u32;
        mem(ctx).write32(SEMA, sema);
        sema
    }

    /// Shares the CPU with `worker` through a semaphore and the ready queue.
    unsafe extern "C" fn main_entry(ctx: *mut Ctx) {
        unsafe {
            log(ctx, 1);
            let sema = create_sema(ctx, 0);
            let m = mem(ctx);
            for (offset, value) in [(4, WORKER), (8, STACK), (12, 0x1000), (16, 0x0036_0B70), (20, 0)] {
                m.write32(PARAM + offset, value);
            }
            let id = syscall(ctx, 32, &[PARAM]) as u32;
            syscall(ctx, 34, &[id, sema]);
            log(ctx, 2);
            let waited = syscall(ctx, 68, &[sema]);
            log(ctx, if waited == sema as i32 { 3 } else { 0 });
            log(ctx, (*ctx).vi[1]);
            syscall(ctx, 43, &[0]);
            log(ctx, syscall(ctx, 48, &[id, 0]) as u32);
        }
    }

    unsafe extern "C" fn worker(ctx: *mut Ctx) {
        unsafe {
            log(ctx, 10);
            let sema = (*ctx).gpr[A0].lo as u32;
            let sp_ok = (*ctx).gpr[reg::SP].lo == u64::from(STACK + 0x1000 - 0x2A0);
            log(ctx, if sema == mem(ctx).read32(SEMA) && sp_ok { 11 } else { 0 });
            syscall(ctx, 66, &[sema]);
            (*ctx).vi[1] = 12;
            log(ctx, 12);
            syscall(ctx, 43, &[0]);
            log(ctx, 13);
        }
    }

    /// Waits for a semaphore that only the vblank handler signals.
    unsafe extern "C" fn waits_for_vblank(ctx: *mut Ctx) {
        unsafe {
            let sema = create_sema(ctx, 0);
            syscall(ctx, 16, &[cause::VBLANK_START, HANDLER, 0, 0]);
            syscall(ctx, 20, &[cause::VBLANK_START]);
            log(ctx, 1);
            syscall(ctx, 68, &[sema]);
            log(ctx, 2);
        }
    }

    unsafe extern "C" fn signals(ctx: *mut Ctx) {
        unsafe {
            let sema = mem(ctx).read32(SEMA);
            syscall(ctx, -67, &[sema]);
            log(ctx, 100);
        }
    }

    unsafe extern "C" fn waits_forever(ctx: *mut Ctx) {
        unsafe {
            let sema = create_sema(ctx, 0);
            syscall(ctx, 68, &[sema]);
        }
    }

    fn runtime(entry: crate::RecompFn) -> Runtime {
        let funcs = [
            FuncEntry { addr: MAIN_ENTRY, func: entry },
            FuncEntry { addr: WORKER, func: worker },
            FuncEntry { addr: HANDLER, func: signals },
        ];
        Runtime::new(&funcs, &[], "").unwrap()
    }

    #[test]
    fn threads_take_turns_on_their_own_stacks() {
        let mut rt = runtime(main_entry);
        rt.run(MAIN_ENTRY).unwrap();
        // 3: main's wait ended; 12: VU0 is shared; 0x10: the worker returned, so it is dormant.
        assert_eq!(logged(&rt), [1, 2, 10, 11, 12, 3, 12, 13, 0x10]);
        assert_eq!(rt.fibers.by_thread.keys().collect::<Vec<_>>(), [&MAIN], "the worker's stack is freed");
    }

    #[test]
    fn an_interrupt_handler_wakes_a_waiting_thread() {
        let mut rt = runtime(waits_for_vblank);
        rt.run(MAIN_ENTRY).unwrap();
        assert_eq!(logged(&rt), [1, 100, 2]);
        assert!(rt.started.elapsed() >= std::time::Duration::from_millis(16), "slept until the blank");
    }

    #[test]
    fn waiting_with_nothing_to_wake_stops() {
        let mut rt = runtime(waits_forever);
        let err = rt.run(MAIN_ENTRY).unwrap_err().to_string();
        assert_eq!(
            err,
            "every thread waits (thread 1 waits for semaphore 1), and no interrupt handler is enabled to wake one"
        );
    }
}
