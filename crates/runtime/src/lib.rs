//! The PS2 environment that the recompiled game code runs inside.
//!
//! The generated C code holds no state of its own: every register lives in
//! [`Ctx`], and anything that is not plain RAM access goes through the
//! `rt_*` functions in [`ffi`]. This crate implements those functions.

pub mod audio;
pub mod ctx;
pub mod disc;
pub mod dmac;
pub mod ffi;
mod fibers;
pub mod fmv;
pub mod frustum;
pub mod gif;
pub mod gs;
pub mod hooks;
pub mod intc;
pub mod interp;
pub mod iop;
pub mod kernel;
pub mod mem;
pub mod pause_menu;
pub mod player;
pub mod prompts;
mod registers;
pub mod sif;
pub mod symbols;
pub mod tty;
pub mod video;
pub mod vif;
pub mod vu;
pub mod widescreen_ui;

pub use ctx::Ctx;

use anyhow::{Context, Result};
use mem::Memory;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// EE core clock.
const EE_CLOCK_HZ: u128 = 294_912_000;

/// A translated function: takes the CPU context, returns when the original returned.
pub type RecompFn = unsafe extern "C" fn(*mut Ctx);

/// One entry of the function table the generated code exports, sorted by address.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FuncEntry {
    pub addr: u32,
    pub func: RecompFn,
}

/// One entry of the generated hook table: a game function the runtime replaces.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HookEntry {
    pub addr: u32,
    /// NUL-terminated name of the runtime's implementation ([`hooks::find`]).
    pub name: *const core::ffi::c_char,
}

/// A game function the runtime calls with one argument when a hook returns,
/// as the kernel calls an interrupt handler: SIF RPC end functions, and
/// library setup a hook leaves to the game's own code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Callback {
    pub func: u32,
    pub arg: u32,
}

pub type VblankHook = Box<dyn FnMut(&mut gs::Gs)>;
type RuntimeVblankHook = Box<dyn FnMut(&mut gs::Gs, &mut Memory)>;
pub type FmvHook = Box<dyn FnMut(&str)>;

/// Per-second flip & recording diagnostics for `ER_INTERP_DEBUG=1`.
#[derive(Default)]
pub(crate) struct FlipDiag {
    pub(crate) window_start: Option<Instant>,
    pub(crate) ticks: u32,
    pub(crate) fresh_rec: u32,
    pub(crate) stale_rec: u32,
    pub(crate) missing_rec: u32,
    pub(crate) cur_db1_fbp: Option<u32>,
    pub(crate) cur_db2_fbp: Option<u32>,
    pub(crate) db_same: u32,
    pub(crate) db_diff: u32,
    pub(crate) last_db1_fbp: Option<u32>,
    pub(crate) last_db2_fbp: Option<u32>,
    pub(crate) last_shown_fbp: Option<u32>,
    pub(crate) rt_samples: usize,
    pub(crate) rt_samples_undrawn: usize,
    pub(crate) prov2d_ztested: usize,
}

impl FlipDiag {
    pub(crate) fn note_dispfb(&mut self, first_in_vblank: bool, fbp: u32) {
        if !interp::debug_enabled() {
            return;
        }
        if first_in_vblank {
            self.cur_db1_fbp = Some(fbp);
            self.cur_db2_fbp = None;
            self.last_db1_fbp = Some(fbp);
        } else {
            self.cur_db2_fbp = Some(fbp);
            self.last_db2_fbp = Some(fbp);
            if let Some(d1) = self.cur_db1_fbp {
                if d1 == fbp {
                    self.db_same += 1;
                } else {
                    self.db_diff += 1;
                }
            }
        }
    }

    pub(crate) fn maybe_report(&mut self, now: Instant) {
        if !interp::debug_enabled() {
            return;
        }
        let start = *self.window_start.get_or_insert(now);
        if now.saturating_duration_since(start) < Duration::from_secs(1) {
            return;
        }
        eprintln!(
            "[interp] flip: ticks={} fresh={} stale={} none={} db_eq={} db_ne={} fbp=({:?},{:?},shown={:?}) rt_samp=({},{}) prov2d_z={}",
            self.ticks,
            self.fresh_rec,
            self.stale_rec,
            self.missing_rec,
            self.db_same,
            self.db_diff,
            self.last_db1_fbp,
            self.last_db2_fbp,
            self.last_shown_fbp,
            self.rt_samples,
            self.rt_samples_undrawn,
            self.prov2d_ztested,
        );
        self.window_start = Some(now);
        self.ticks = 0;
        self.fresh_rec = 0;
        self.stale_rec = 0;
        self.missing_rec = 0;
        self.db_same = 0;
        self.db_diff = 0;
        self.rt_samples = 0;
        self.rt_samples_undrawn = 0;
        self.prov2d_ztested = 0;
    }
}

pub struct Runtime {
    pub mem: Memory,
    funcs: Vec<FuncEntry>,
    /// By index in the generated hook table.
    hooks: Vec<hooks::Hook>,
    hot_hooks: Vec<bool>,
    pub kernel: kernel::Kernel,
    pub intc: intc::Intc,
    pub video: video::Video,
    pub sif: sif::Sif,
    pub dmac: dmac::Dmac,
    pub gif: gif::Gif,
    pub vif: vif::Vif,
    pub vu1: vu::Vu1,
    pub gs: gs::Gs,
    pub tty: tty::Tty,
    pub player: player::Player,
    pub widescreen_ui: widescreen_ui::WidescreenUi,
    /// Ticks and their camera, for presenting between them.
    pub interp: interp::SharedInterpolator,
    /// Object matrices seen at VU1 kicks during the current tick.
    pub interp_capture: interp::DrawCapture,
    pub(crate) pause_menu: Option<Arc<pause_menu::PauseMenuBridge>>,
    on_vblank: Option<RuntimeVblankHook>,
    on_fmv: Option<FmvHook>,
    /// Queued by hooks; run when the hook returns.
    callbacks: VecDeque<Callback>,
    /// The kernel's threads, as coroutines.
    fibers: fibers::Fibers,
    /// Target display aspect ratio (defaults to original 4:3; e.g. 16/9 for widescreen).
    aspect_ratio: f32,
    /// `f32` bits another thread may change; followed at every vblank.
    aspect_source: Option<Arc<AtomicU32>>,
    /// User FOV multiplier (`1.0` = original game FOV; `> 1.0` = wider).
    fov_scale: f32,
    /// `f32` bits another thread may change; followed at every vblank.
    fov_source: Option<Arc<AtomicU32>>,
    /// [`widescreen_ui::HudAspect`] discriminant another thread may change; followed at vblank.
    hud_aspect_source: Option<Arc<AtomicU32>>,
    started: Instant,
    last_iop_sync: Option<Duration>,
    iop_cycle_rem: u128,
    /// Set when `DISPFB1`/`DISPFB2` is written after a vblank; fires
    /// [`Runtime::on_frame_flip`] on the paired `DISPLAY1`/`DISPLAY2` write.
    pub(crate) disp_flip_armed: bool,
    /// Vblanks elapsed since the last `DISPFB` flip (`> 0` allows the next flip
    /// to fire; `>= 3` falls back to presenting on vblank for static screens/tests).
    pub(crate) vblanks_since_flip: u8,
    /// `RecordedFrame::id` of the most recent tick published to `self.interp`,
    /// preventing a stale frame from ever being paired with a newer camera.
    pub(crate) last_recorded_id: Option<u64>,
    pub(crate) flip_diag: FlipDiag,
}

impl Runtime {
    /// `hooks` are the generated table's `(address, name)` pairs, in its
    /// order. `boot_path` is the game's `argv[0]`: the BOOT2 path from SYSTEM.CNF.
    pub fn new(funcs: &[FuncEntry], hooks: &[(u32, &str)], boot_path: &str) -> Result<Self> {
        let mut funcs = funcs.to_vec();
        funcs.sort_by_key(|f| f.addr);
        let hot_hooks = hooks
            .iter()
            .map(|&(_, name)| {
                matches!(
                    name,
                    "frustum_cull_map"
                        | "frustum_cull_prop"
                        | "frustum_cull_object"
                        | "ui_emitter_enter"
                        | "vu1_kick_lit"
                        | "vu1_kick_basic"
                        | "vu1_kick_view"
                )
            })
            .collect();
        let hooks = hooks
            .iter()
            .map(|&(addr, name)| {
                hooks::find(name).with_context(|| {
                    format!("the config hooks 0x{addr:08X} to `{name}`, which the runtime does not implement")
                })
            })
            .collect::<Result<_>>()?;
        Ok(Runtime {
            mem: Memory::new(),
            funcs,
            hooks,
            hot_hooks,
            kernel: kernel::Kernel::new(boot_path),
            intc: intc::Intc::default(),
            video: video::Video::default(),
            sif: sif::Sif::default(),
            dmac: dmac::Dmac::default(),
            gif: gif::Gif::default(),
            vif: vif::Vif::default(),
            vu1: vu::Vu1::default(),
            gs: gs::Gs::default(),
            tty: tty::Tty::default(),
            player: player::Player::default(),
            widescreen_ui: widescreen_ui::WidescreenUi::default(),
            interp: interp::SharedInterpolator::default(),
            interp_capture: interp::DrawCapture::default(),
            pause_menu: None,
            on_vblank: None,
            on_fmv: None,
            callbacks: VecDeque::new(),
            fibers: fibers::Fibers::default(),
            aspect_ratio: 4.0 / 3.0,
            aspect_source: None,
            fov_scale: 1.0,
            fov_source: None,
            hud_aspect_source: None,
            started: Instant::now(),
            last_iop_sync: None,
            iop_cycle_rem: 0,
            disp_flip_armed: false,
            vblanks_since_flip: 3,
            last_recorded_id: None,
            flip_diag: FlipDiag::default(),
        })
    }

    /// Runs at every vblank with the GS and EE memory.
    pub fn on_vblank(&mut self, hook: impl FnMut(&mut gs::Gs, &mut Memory) + 'static) {
        self.on_vblank = Some(Box::new(hook));
    }

    pub fn on_fmv(&mut self, hook: impl FnMut(&str) + 'static) {
        self.on_fmv = Some(Box::new(hook));
    }

    pub fn set_pause_menu(&mut self, bridge: Arc<pause_menu::PauseMenuBridge>) {
        self.sif.pad.set_muted(bridge.open_flag());
        self.pause_menu = Some(bridge);
    }

    /// Also rescales the projection the game has already set up.
    pub fn set_aspect_ratio(&mut self, aspect: f32) {
        if !aspect.is_finite() || aspect <= 0.0 {
            return;
        }
        let aspect = aspect.clamp(0.5, 4.0);
        if aspect != self.aspect_ratio {
            self.aspect_ratio = aspect;
            gs::apply_live_projection(&mut self.mem, aspect, self.fov_scale, self.fov_scale);
        }
    }

    /// Follows the aspect ratio stored in `source` as `f32` bits from now on.
    pub fn set_aspect_source(&mut self, source: Arc<AtomicU32>) {
        self.set_aspect_ratio(f32::from_bits(source.load(Ordering::Relaxed)));
        self.aspect_source = Some(source);
    }

    pub fn aspect_ratio(&self) -> f32 {
        self.aspect_ratio
    }

    /// Sets the user FOV multiplier (`1.0` = original) and rescales active projections.
    pub fn set_fov_scale(&mut self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let scale = scale.clamp(gs::FOV_SCALE_MIN, gs::FOV_SCALE_MAX);
        if scale != self.fov_scale {
            let prev = self.fov_scale;
            self.fov_scale = scale;
            gs::apply_live_projection(&mut self.mem, self.aspect_ratio, prev, scale);
        }
    }

    /// Follows the FOV multiplier stored in `source` as `f32` bits from now on.
    pub fn set_fov_source(&mut self, source: Arc<AtomicU32>) {
        self.set_fov_scale(f32::from_bits(source.load(Ordering::Relaxed)));
        self.fov_source = Some(source);
    }

    pub fn fov_scale(&self) -> f32 {
        self.fov_scale
    }

    pub fn set_hud_aspect(&mut self, mode: widescreen_ui::HudAspect) {
        self.widescreen_ui.set_mode(mode);
    }

    pub fn set_hud_aspect_source(&mut self, source: Arc<AtomicU32>) {
        self.widescreen_ui.set_mode(widescreen_ui::HudAspect::from_u32(source.load(Ordering::Relaxed)));
        self.hud_aspect_source = Some(source);
    }

    /// The interpolator, for the presenter to sample.
    pub fn interpolator(&self) -> interp::SharedInterpolator {
        self.interp.clone()
    }

    /// What the runtime knows about the current tick; callers add what they
    /// know besides (FMV, loading, cuts).
    pub fn interp_signals(&self) -> interp::TickSignals {
        let pc_menu = self.pause_menu.as_ref().is_some_and(|p| p.is_menu_open());
        interp::TickSignals {
            gameplay: self.player.in_gameplay(),
            menu: pc_menu || player::menu_open(&self.mem),
            sky_shift: self.interp_capture.sky_shift(),
            ..interp::TickSignals::default()
        }
    }

    /// The tick's display list is complete: publishes its camera and object
    /// matrices to the interpolator and starts capturing the next tick.
    pub fn interp_end_tick(&mut self, now: Instant, signals: interp::TickSignals) {
        let cam = interp::CameraSnap::read(&self.mem);
        let objects = self.interp_capture.take_objects();
        let applied = self.player.last_applied_look();
        self.interp.on_tick_with_frame(now, cam, signals, applied, objects, None, || {
            self.player.ack_tick();
            self.player.peek_look()
        });
    }

    pub(crate) fn play_fmv(&mut self, name: &str) {
        self.interp.reset();
        if let Some(hook) = &mut self.on_fmv {
            hook(name);
            self.last_iop_sync = None;
            self.iop_cycle_rem = 0;
        } else {
            eprintln!("[fmv] {name}: skipped");
        }
    }

    pub(crate) fn on_frame_flip(&mut self) {
        self.vblanks_since_flip = 0;
        let recording = self.gs.is_gpu_recording();
        self.interp_capture.set_enabled(recording);
        let snap = recording.then(|| {
            (
                interp::CameraSnap::read(&self.mem),
                self.interp_signals(),
                self.player.last_applied_look(),
                self.interp_capture.take_objects(),
                self.aspect_ratio,
            )
        });
        // Flush & finalize the just-finished framebuffer first so `last_recorded_frame()`
        // holds tick N's RecordedFrame, then publish `(tick N, frame N)` and clear
        // in-flight look atomically under one lock.
        self.run_vblank_hook();
        self.interp_capture.set_enabled(self.gs.is_gpu_recording());
        if let Some((cam, signals, applied_look, objects, aspect)) = snap {
            let now = Instant::now();
            self.flip_diag.ticks += 1;
            let raw_rec = self.gs.last_recorded_frame();
            let rec = match raw_rec {
                Some(r) if Some(r.id()) != self.last_recorded_id => {
                    self.last_recorded_id = Some(r.id());
                    self.flip_diag.fresh_rec += 1;
                    self.flip_diag.last_shown_fbp = Some(r.shown_fbp());
                    if interp::debug_enabled() {
                        let (rts, undrawn, p2d) = r.debug_counts();
                        self.flip_diag.rt_samples += rts;
                        self.flip_diag.rt_samples_undrawn += undrawn;
                        self.flip_diag.prov2d_ztested += p2d;
                    }
                    Some((r, aspect))
                }
                Some(_) => {
                    self.flip_diag.stale_rec += 1;
                    None
                }
                None => {
                    self.flip_diag.missing_rec += 1;
                    None
                }
            };
            self.interp.on_tick_with_frame(now, cam, signals, applied_look, objects, rec, || {
                self.player.ack_tick();
                self.player.peek_look()
            });
            self.flip_diag.maybe_report(now);
        } else {
            self.last_recorded_id = None;
            self.interp.reset();
        }
    }

    fn run_vblank_hook(&mut self) {
        if let Some(hook) = &mut self.on_vblank {
            let t_hook = gs::stats_enabled().then(Instant::now);
            hook(&mut self.gs, &mut self.mem);
            if let Some(t0) = t_hook {
                fibers::add_vblank_hook_ns(t0.elapsed().as_nanos() as u64);
            }
        }
    }

    fn vblank(&mut self, now: Duration) {
        if let Some(source) = &self.aspect_source {
            let aspect = f32::from_bits(source.load(Ordering::Relaxed));
            self.set_aspect_ratio(aspect);
        }
        if let Some(source) = &self.fov_source {
            let fov = f32::from_bits(source.load(Ordering::Relaxed));
            self.set_fov_scale(fov);
        }
        if let Some(source) = &self.hud_aspect_source {
            self.widescreen_ui.set_mode(widescreen_ui::HudAspect::from_u32(source.load(Ordering::Relaxed)));
        }
        self.player.vblank();
        self.sif.pad.vblank(&mut self.mem);
        let timed = gs::stats_enabled();
        let cycles = self.iop_cycles(now);
        let t_iop = timed.then(Instant::now);
        self.sif.iop.run_vblank(cycles);
        self.sif.copy_to_ee(&mut self.mem);
        if let Some(t0) = t_iop {
            fibers::add_iop_ns(t0.elapsed().as_nanos() as u64);
        }
        self.vblanks_since_flip = self.vblanks_since_flip.saturating_add(1);
        if self.vblanks_since_flip >= 3 {
            self.run_vblank_hook();
        }
    }

    /// IOP cycles elapsed since the previous blank, clamped to absorb stalls
    /// without losing fractional precision.
    fn iop_cycles(&mut self, now: Duration) -> u64 {
        const MAX_DT: Duration = Duration::from_millis(100);
        let Some(last) = self.last_iop_sync.replace(now) else {
            return iop::CLOCK_HZ / 60;
        };
        let dt = now.saturating_sub(last).min(MAX_DT);
        let scaled = dt.as_nanos() * u128::from(iop::CLOCK_HZ) + self.iop_cycle_rem;
        self.iop_cycle_rem = scaled % 1_000_000_000;
        (scaled / 1_000_000_000) as u64
    }

    pub fn hook(&self, index: u32) -> Option<hooks::Hook> {
        self.hooks.get(index as usize).copied()
    }

    /// Calls `func(arg)` when the running hook returns, before the game goes on.
    pub fn queue_callback(&mut self, func: u32, arg: u32) {
        self.callbacks.push_back(Callback { func, arg });
    }

    pub fn next_callback(&mut self) -> Option<Callback> {
        self.callbacks.pop_front()
    }

    /// Load the executable's segments into RAM. Code is already translated;
    /// data and .bss still have to be in memory exactly as on the PS2.
    pub fn load_elf(&mut self, elf: &formats::elf::Elf) -> Result<()> {
        for seg in &elf.segments {
            self.mem.load(seg.vaddr, &seg.data, seg.mem_size).context("loading ELF segment")?;
        }
        Ok(())
    }

    pub fn lookup(&self, addr: u32) -> Option<RecompFn> {
        self.funcs.binary_search_by_key(&addr, |f| f.addr).ok().map(|i| self.funcs[i].func)
    }

    /// EE cycles since the runtime was created, wrapping like the 32-bit Count register.
    pub fn cycles(&self) -> u32 {
        cycles_in(self.started.elapsed())
    }

    /// Run the game from `entry`, in the main thread. Returns only if the
    /// game exits.
    pub fn run(&mut self, entry: u32) -> Result<()> {
        self.lookup(entry).with_context(|| format!("no translated function at entry point 0x{entry:08X}"))?;
        self.kernel.threads.set_main_entry(entry);
        // SAFETY: `self` outlives the call, and nothing else borrows it meanwhile.
        unsafe { fibers::run(self) }
    }
}

fn cycles_in(elapsed: Duration) -> u32 {
    (elapsed.as_nanos() * EE_CLOCK_HZ / 1_000_000_000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_count_at_the_ee_clock_and_wrap() {
        assert_eq!(cycles_in(Duration::from_millis(1)), 294_912);
        assert_eq!(cycles_in(Duration::from_secs(1)), 294_912_000);
        // 2^32 cycles take about 14.56 s.
        assert_eq!(cycles_in(Duration::from_secs(15)), (15 * 294_912_000u64 - (1 << 32)) as u32);
    }

    #[test]
    fn aspect_source_is_followed_at_vblank() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        // A 4:3 projection as the game sets it up: m[0][0] = 2 * m[1][1].
        rt.mem.write32(0x001F_F100, 512.0f32.to_bits());
        rt.mem.write32(0x001F_F114, 256.0f32.to_bits());
        let source = Arc::new(AtomicU32::new((4.0f32 / 3.0).to_bits()));
        rt.set_aspect_source(source.clone());
        assert_eq!(rt.aspect_ratio(), 4.0 / 3.0);
        source.store((16.0f32 / 9.0).to_bits(), Ordering::Relaxed);
        assert_eq!(rt.aspect_ratio(), 4.0 / 3.0, "only at vblank");
        rt.vblank(Duration::ZERO);
        assert_eq!(rt.aspect_ratio(), 16.0 / 9.0);
        assert_eq!(f32::from_bits(rt.mem.read32(0x001F_F100)), 384.0);
        source.store(f32::NAN.to_bits(), Ordering::Relaxed);
        rt.vblank(Duration::from_millis(16));
        assert_eq!(rt.aspect_ratio(), 16.0 / 9.0, "nonsense is ignored");
    }

    #[test]
    fn fov_source_is_followed_at_vblank() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.mem.write32(0x001F_F100, 512.0f32.to_bits());
        rt.mem.write32(0x001F_F114, 256.0f32.to_bits());
        let source = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        rt.set_fov_source(source.clone());
        assert_eq!(rt.fov_scale(), 1.0);
        source.store(1.25f32.to_bits(), Ordering::Relaxed);
        assert_eq!(rt.fov_scale(), 1.0, "only at vblank");
        rt.vblank(Duration::ZERO);
        assert_eq!(rt.fov_scale(), 1.25);
        assert!((f32::from_bits(rt.mem.read32(0x001F_F100)) - 409.6).abs() < 1e-3);
        assert!((f32::from_bits(rt.mem.read32(0x001F_F114)) - 204.8).abs() < 1e-3);
        source.store(f32::NAN.to_bits(), Ordering::Relaxed);
        rt.vblank(Duration::from_millis(16));
        assert_eq!(rt.fov_scale(), 1.25, "nonsense is ignored");
    }
}
