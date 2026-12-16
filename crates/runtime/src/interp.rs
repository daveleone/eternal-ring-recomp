//! Frame interpolation: presenting faster than the game's 60 Hz by replaying
//! each tick's display list through a correction matrix per draw.
//!
//! The VU1 microprograms already projected every vertex with tick N's
//! `WORLD_SCREEN`. A replayer rebuilds clip space from the GS vertex
//! (`w = az / (z - cz)`) and multiplies it by the matrix of the draw's
//! provenance, which reprojects it for the moment the frame is shown:
//!
//! - [`PROV_2D`]: identity (HUD, menus).
//! - [`PROV_CAMERA`]: `WS_render * WS_N^-1` (static world, other 3D).
//! - [`PROV_VIEW`]: identity (camera-attached depth-tested 3D viewmodels such
//!   as the player's first-person arm and sword).
//! - [`PROV_SKY`]: the outdoor sky disc, built in camera space; moved on screen
//!   as the game would move it for the shown yaw and pitch.
//! - `PROV_OBJECT_BASE + i`: `WS_render * M_alpha * M_N^-1 * WS_N^-1` for the
//!   `i`-th object or part matrix captured during tick N.
//!
//! The render camera's position and every object matrix lag one tick,
//! interpolated between ticks N-1 and N. Its rotation leads instead: tick N's
//! plus the look the next player update will apply ([`crate::player::Steering::peek_look`]),
//! so mouse look reaches the screen at the display rate. How yaw and pitch
//! turn the view is measured from the game's own ticks before any lead is
//! used; until then rotation lags with the rest.
//!
//! `ER_INTERP_DEBUG=1` logs cuts, calibration and prediction errors.

use crate::gs::RecordedFrame;
use crate::mem::Memory;
use crate::{Ctx, Runtime};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Identity: 2D HUD and menus, drawn as recorded.
pub const PROV_2D: u32 = 0;
/// Camera-only correction: static world, sky, unclassified depth-tested 3D.
pub const PROV_CAMERA: u32 = 1;
/// Identity for depth-tested camera-locked 3D viewmodels (first-person arm & sword).
/// Distinct from [`PROV_2D`] so GPU fallback provenance for depth-tested draws
/// never reclassifies it as [`PROV_CAMERA`].
pub const PROV_VIEW: u32 = 2;
/// The outdoor sky disc drawn by `0x0010AAA0` ([`sky_correction`]).
pub const PROV_SKY: u32 = 3;
/// First per-object / per-part provenance.
pub const PROV_OBJECT_BASE: u32 = 4;

/// Player's first-person arm & sword object (glued to the camera each tick and
/// kicked via `0x00107BF8` with a depth-biased copy of `WORLD_SCREEN`).
const VIEW_ARM_OBJ: u32 = 0x0020_4360;

/// `ViewScreen` (`0x00200000 - 3840`).
const VIEW_SCREEN: u32 = 0x001F_F100;
/// `WorldView` (`0x00200000 - 3712`).
const WORLD_VIEW: u32 = 0x001F_F180;
/// `ViewScreen * WorldView`, what VU1 projects with (`0x00200000 - 3584`).
const WORLD_SCREEN: u32 = 0x001F_F200;
const CAMERA_PITCH: u32 = 0x001F_F350;
const CAMERA_YAW: u32 = 0x001F_F354;

/// The sky disc's view-space offset (`0x003541A0`): it sits `SKY_Z` ahead and
/// `SKY_Y` along view Y, lifted by `SKY_Z * sin(pitch)` (`0x0010DD30`).
const SKY_Y: f64 = -160_000.0;
const SKY_Z: f64 = 32_768.0;
/// Current map (`gp - 21324`) and the per-map table whose word at `+12` is how
/// many pixels `0x0010AAA0` shifts the sky up (`0x0010AB44`).
const GP_MAP_ID: u32 = (-21324i32) as u32;
const MAP_TABLE: u32 = 0x001F_5910;
const MAP_STRIDE: u32 = 32;
const MAP_SKY_SHIFT: u32 = 12;

/// Object fields read at a VU1 kick.
const OBJ_PART_COUNT: u32 = 4;
const OBJ_MATRIX: u32 = 80;
/// Pointer to the parts, [`PART_STRIDE`] bytes each, world matrix first.
const OBJ_PARTS: u32 = 224;
const OBJ_PACKET: u32 = 236;
const PART_STRIDE: u32 = 160;
const MAX_PARTS: u16 = 64;
/// Provenance slots per tick before draws fall back to [`PROV_CAMERA`].
const MAX_SLOTS: usize = 4096;
/// [`ObjectKey::part`] of an object's own matrix.
pub const WHOLE_OBJECT: u16 = 0xFFFF;

const PITCH_LIMIT: f64 = crate::player::PITCH_LIMIT as f64;
/// The camera moved further in one tick: a cut.
const CUT_DISTANCE: f64 = 400.0;
/// The camera turned further in one tick than its look explains: a cut.
const CUT_ANGLE: f64 = 0.8;
/// An object moved further in one tick: shown where it landed.
const TELEPORT_DISTANCE: f64 = 400.0;
const TELEPORT_ANGLE: f64 = 2.0;
/// Longest lead rotation shown ahead of the game.
const MAX_LEAD: f64 = 0.6;
/// Longer between ticks and the previous one is not interpolated from.
const MAX_TICK_GAP: Duration = Duration::from_millis(250);
const DEFAULT_TICK: f64 = 1.0 / 60.0;
/// Ticks agreeing on a sign before look is shown ahead of the game.
const CALIBRATION_VOTES: u32 = 3;

/// Column-major, as WGSL `mat4x4<f32>`: `m[col][row]`.
pub type Mat4 = [[f32; 4]; 4];
pub const IDENTITY: Mat4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// One object, or one of its parts, across ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectKey {
    /// The object's EE address.
    pub slot: u32,
    /// Part index, or [`WHOLE_OBJECT`].
    pub part: u16,
}

/// What a replayer applies to tick N's draws for one presented frame.
#[derive(Debug, Clone)]
pub struct FrameCorrection {
    /// False on cuts, menus, FMV, area changes: replay verbatim.
    pub active: bool,
    /// How far between tick N-1 and N the lagging state is, `0..=1`.
    pub alpha: f32,
    /// `VIEW_SCREEN[3][2]`: screen `z = cz + az / w`.
    pub az: f32,
    /// `VIEW_SCREEN[2][2]`.
    pub cz: f32,
    /// By provenance: [`PROV_2D`], [`PROV_CAMERA`], [`PROV_VIEW`], then one per captured slot.
    pub matrices: Vec<Mat4>,
}

impl FrameCorrection {
    /// Draws as recorded, with `slots` captured provenance slots.
    pub fn identity(slots: usize, az: f32, cz: f32) -> Self {
        FrameCorrection {
            active: false,
            alpha: 1.0,
            az,
            cz,
            matrices: vec![IDENTITY; PROV_OBJECT_BASE as usize + slots],
        }
    }

    /// The matrix for `prov`; unknown provenances get the camera's.
    pub fn matrix(&self, prov: u32) -> &Mat4 {
        self.matrices.get(prov as usize).or_else(|| self.matrices.get(PROV_CAMERA as usize)).unwrap_or(&IDENTITY)
    }
}

/// The game's camera matrices at the end of a tick, column-major as in EE memory.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraSnap {
    pub view_screen: [f32; 16],
    pub world_view: [f32; 16],
    pub world_screen: [f32; 16],
    /// Radians, as [`crate::player`] turns them.
    pub yaw: f32,
    pub pitch: f32,
}

impl CameraSnap {
    pub fn read(mem: &Memory) -> Self {
        CameraSnap {
            view_screen: read_mat(mem, VIEW_SCREEN).unwrap_or_default(),
            world_view: read_mat(mem, WORLD_VIEW).unwrap_or_default(),
            world_screen: read_mat(mem, WORLD_SCREEN).unwrap_or_default(),
            yaw: f32::from_bits(mem.read32(CAMERA_YAW)),
            pitch: f32::from_bits(mem.read32(CAMERA_PITCH)),
        }
    }

    pub fn az(&self) -> f32 {
        self.view_screen[14]
    }

    pub fn cz(&self) -> f32 {
        self.view_screen[10]
    }
}

/// What the runtime knows about a tick besides its camera.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TickSignals {
    /// The player controls the camera: look may be shown ahead of the game.
    pub gameplay: bool,
    /// A game or PC menu is open.
    pub menu: bool,
    /// A movie is playing.
    pub fmv: bool,
    /// Loading or changing area.
    pub loading: bool,
    /// Any other discontinuity the caller knows of.
    pub cut: bool,
    /// The sky disc was drawn, shifted up this many pixels.
    pub sky_shift: Option<f32>,
}

impl TickSignals {
    fn cut_reason(&self) -> Option<&'static str> {
        [(self.menu, "menu"), (self.fmv, "fmv"), (self.loading, "loading"), (self.cut, "signalled cut")]
            .into_iter()
            .find_map(|(on, why)| on.then_some(why))
    }
}

/// Object and part matrices seen at VU1 kicks during one tick, and the
/// provenance draws get while the VIF processes them.
#[derive(Debug)]
pub struct DrawCapture {
    enabled: bool,
    current: u32,
    objects: Vec<(ObjectKey, u64, [f32; 16], u32)>,
    by_key: HashMap<ObjectKey, u32>,
    part_addrs: HashMap<u32, u32>,
    sky_shift: Option<f32>,
}

impl Default for DrawCapture {
    fn default() -> Self {
        DrawCapture {
            enabled: true,
            current: PROV_CAMERA,
            objects: Vec::new(),
            by_key: HashMap::new(),
            part_addrs: HashMap::new(),
            sky_shift: None,
        }
    }
}

impl DrawCapture {
    /// Off: kicks record nothing and every 3D draw gets [`PROV_CAMERA`].
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.begin_frame();
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The provenance for draws VU1 produces now: the last kicked object's
    /// until the VIF meets one of its part matrices, or something resets it.
    pub fn current_provenance(&self) -> u32 {
        self.current
    }

    pub fn set_current_provenance(&mut self, id: u32) {
        self.current = id;
    }

    /// The provenance of the part whose world matrix sits at `addr` (a REF
    /// the object's packet sends to VU1).
    pub fn lookup_part_matrix_addr(&self, addr: u32) -> Option<u32> {
        self.part_addrs.get(&(addr & 0x1FFF_FFFF)).copied()
    }

    pub fn begin_frame(&mut self) {
        self.objects.clear();
        self.by_key.clear();
        self.part_addrs.clear();
        self.current = PROV_CAMERA;
        self.sky_shift = None;
    }

    /// Pixels the sky disc drawn this tick is shifted up, if it was drawn.
    pub fn sky_shift(&self) -> Option<f32> {
        self.sky_shift
    }

    /// This tick's slots: `(key, generation, matrix, provenance)`, provenance
    /// `PROV_OBJECT_BASE + index`. Starts the next frame.
    pub fn take_objects(&mut self) -> Vec<(ObjectKey, u64, [f32; 16], u32)> {
        let objects = std::mem::take(&mut self.objects);
        self.begin_frame();
        objects
    }

    /// An object about to be drawn: its matrix at `obj + 80`, and each part's
    /// world matrix (`*(obj + 224) + 160 * i`, `obj + 4` parts).
    pub fn record_kick(&mut self, mem: &Memory, obj: u32) {
        if !self.enabled {
            return;
        }
        let Some(matrix) = read_mat(mem, obj.wrapping_add(OBJ_MATRIX)) else {
            self.current = PROV_CAMERA;
            return;
        };
        let parts = mem.read32(obj.wrapping_add(OBJ_PARTS));
        let count = mem.read16(obj.wrapping_add(OBJ_PART_COUNT)).min(MAX_PARTS);
        let generation = fnv1a(&[mem.read32(obj.wrapping_add(OBJ_PACKET)), parts, u32::from(count)]);
        self.current = self.slot(ObjectKey { slot: obj, part: WHOLE_OBJECT }, generation, matrix);
        for i in 0..count {
            let addr = parts.wrapping_add(PART_STRIDE * u32::from(i));
            let Some(matrix) = read_mat(mem, addr) else { break };
            let prov = self.slot(ObjectKey { slot: obj, part: i }, generation, matrix);
            if prov >= PROV_OBJECT_BASE {
                self.part_addrs.insert(addr & 0x1FFF_FFFF, prov);
            }
        }
    }

    /// A camera-attached viewmodel about to be drawn: tag both the kick and
    /// all of its part matrix `REF`s as [`PROV_VIEW`] so replay leaves them
    /// locked to the camera.
    pub fn record_view_kick(&mut self, mem: &Memory, obj: u32) {
        if !self.enabled {
            return;
        }
        self.current = PROV_VIEW;
        let parts = mem.read32(obj.wrapping_add(OBJ_PARTS));
        let count = mem.read16(obj.wrapping_add(OBJ_PART_COUNT)).min(MAX_PARTS);
        for i in 0..count {
            let addr = parts.wrapping_add(PART_STRIDE * u32::from(i));
            self.part_addrs.insert(addr & 0x1FFF_FFFF, PROV_VIEW);
        }
    }

    fn slot(&mut self, key: ObjectKey, generation: u64, matrix: [f32; 16]) -> u32 {
        if let Some(&prov) = self.by_key.get(&key) {
            let entry = &mut self.objects[(prov - PROV_OBJECT_BASE) as usize];
            entry.1 = generation;
            entry.2 = matrix;
            return prov;
        }
        if self.objects.len() >= MAX_SLOTS {
            return PROV_CAMERA;
        }
        let prov = PROV_OBJECT_BASE + self.objects.len() as u32;
        self.objects.push((key, generation, matrix, prov));
        self.by_key.insert(key, prov);
        prov
    }
}

/// The `vu1_kick_lit` hook (`0x00107F50`, object in `$t2`), run before the kick.
pub fn vu1_kick_lit(ctx: &mut Ctx, rt: &mut Runtime) {
    let obj = ctx.arg(6);
    rt.interp_capture.record_kick(&rt.mem, obj);
}

/// The `vu1_kick_basic` hook (`0x001082A0`, object in `$a3`), run before the kick.
pub fn vu1_kick_basic(ctx: &mut Ctx, rt: &mut Runtime) {
    let obj = ctx.arg(3);
    rt.interp_capture.record_kick(&rt.mem, obj);
}

/// The `vu1_kick_view` hook (`0x00107BF8`, packet in `$a0`), run before the kick.
///
/// Only tags the player's first-person arm/sword packet (`VIEW_ARM_OBJ + OBJ_PACKET`)
/// as [`PROV_VIEW`]; other callers of `0x00107BF8` draw world-anchored geometry and
/// stay on [`PROV_CAMERA`].
pub fn vu1_kick_view(ctx: &mut Ctx, rt: &mut Runtime) {
    let packet = ctx.arg(0) & 0x1FFF_FFFF;
    let arm_packet = rt.mem.read32(VIEW_ARM_OBJ + OBJ_PACKET) & 0x1FFF_FFFF;
    if packet != 0 && packet == arm_packet {
        rt.interp_capture.record_view_kick(&rt.mem, VIEW_ARM_OBJ);
    }
}

/// Entry to `0x0010AAA0`, which draws the sky disc over GIF path 3.
pub fn sky_draw(ctx: &mut Ctx, rt: &mut Runtime) {
    if !rt.interp_capture.enabled {
        return;
    }
    let gp = ctx.gpr[crate::ctx::reg::GP].lo as u32;
    let map = rt.mem.read32(gp.wrapping_add(GP_MAP_ID));
    let shift = if map < 256 { rt.mem.read32(MAP_TABLE + map * MAP_STRIDE + MAP_SKY_SHIFT) as i32 } else { 0 };
    rt.interp_capture.sky_shift = Some(shift as f32);
    rt.gs.set_gpu_provenance(PROV_SKY);
}

/// The frame loop's next call after the opaque pass that ends with the sky.
pub fn sky_drawn(_ctx: &mut Ctx, rt: &mut Runtime) {
    rt.gs.set_gpu_provenance(PROV_2D);
}

/// The interpolator, shared between the game thread (ticks) and the presenter (samples).
///
/// Bundles the tick's [`RecordedFrame`] alongside the camera/object pose under one lock
/// and runs `ack` / `peek_look` inside that same lock so the presenter can never combine
/// tick N's correction matrix or cleared in-flight look with tick N-1's recorded geometry.
#[derive(Clone, Default)]
pub struct SharedInterpolator {
    inner: Arc<Mutex<Interpolator>>,
    has_frame: Arc<AtomicBool>,
}

impl SharedInterpolator {
    /// Tick N is complete: `cam` and `objects` are what its display list was drawn with,
    /// `applied_look` what the player's update turned the camera by.
    pub fn on_tick(
        &self,
        now: Instant,
        cam: CameraSnap,
        signals: TickSignals,
        applied_look: (f32, f32),
        objects: Vec<(ObjectKey, u64, [f32; 16], u32)>,
    ) {
        self.on_tick_with_frame(now, cam, signals, applied_look, objects, None, || (0.0, 0.0));
    }

    /// Atomically publishes tick N's camera/object state together with its [`RecordedFrame`]
    /// (and display aspect ratio), executing `ack` (e.g. `Player::ack_tick` followed by
    /// post-ack `peek_look`) under the same lock.
    #[allow(clippy::too_many_arguments)]
    pub fn on_tick_with_frame(
        &self,
        now: Instant,
        cam: CameraSnap,
        signals: TickSignals,
        applied_look: (f32, f32),
        objects: Vec<(ObjectKey, u64, [f32; 16], u32)>,
        frame: Option<(Arc<RecordedFrame>, f32)>,
        ack: impl FnOnce() -> (f32, f32),
    ) {
        let mut inner = self.lock();
        let has_frame = frame.is_some();
        let post_ack_look = ack();
        inner.on_tick(now, cam, signals, applied_look, post_ack_look, objects, frame);
        self.has_frame.store(has_frame, Ordering::Release);
    }

    /// The correction for a frame presented at `now`; `pending_look` is the
    /// summed [`crate::player::Steering::peek_look`] of every source.
    pub fn sample(&self, now: Instant, pending_look: (f32, f32)) -> FrameCorrection {
        Interpolator::sample(self.lock(), now, pending_look).0
    }

    /// Atomically reads `peek_look` and returns the matching `(FrameCorrection, frame)`
    /// pair from the same tick snapshot.
    pub fn sample_with_frame(
        &self,
        now: Instant,
        peek_look: impl FnOnce() -> (f32, f32),
    ) -> (FrameCorrection, Option<(Arc<RecordedFrame>, f32)>) {
        let inner = self.lock();
        let pending = peek_look();
        Interpolator::sample(inner, now, pending)
    }

    /// Lock-free check for whether a replayable recorded frame is currently published.
    pub fn has_frame(&self) -> bool {
        self.has_frame.load(Ordering::Acquire)
    }

    /// Forget past ticks and any cached recorded frame: replay verbatim until the next one.
    pub fn reset(&self) {
        let mut inner = self.lock();
        inner.reset();
        self.has_frame.store(false, Ordering::Release);
    }

    fn lock(&self) -> MutexGuard<'_, Interpolator> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Row-major `f64` 4x4: `m[row][col]`.
type M4 = [[f64; 4]; 4];
/// Row-major `f64` 3x3.
type M3 = [[f64; 3]; 3];
type V3 = [f64; 3];

const I3: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
const I4: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// A rigid world-to-view transform: `view = r * (world - pos)`.
#[derive(Debug, Clone, Copy)]
struct Pose {
    r: M3,
    pos: V3,
}

impl Pose {
    fn from_world_view(m: &M4) -> Option<Pose> {
        let r = upper3(m);
        let rtr = mul3(&transpose3(&r), &r);
        let orthonormal = (0..3).all(|i| (0..3).all(|j| (rtr[i][j] - f64::from(u8::from(i == j))).abs() < 2e-3));
        let affine =
            m[3][0].abs() < 1e-6 && m[3][1].abs() < 1e-6 && m[3][2].abs() < 1e-6 && (m[3][3] - 1.0).abs() < 1e-6;
        if !orthonormal || !affine || det3(&r) <= 0.0 {
            return None;
        }
        let t = [m[0][3], m[1][3], m[2][3]];
        let pos = neg3(mul3v(&transpose3(&r), t));
        Some(Pose { r, pos })
    }

    #[cfg(test)]
    fn to_m4(self) -> M4 {
        let t = neg3(mul3v(&self.r, self.pos));
        compose(&self.r, t)
    }
}

/// How the game's yaw and pitch turn the view, measured from its ticks.
#[derive(Debug, Default, Clone, Copy)]
struct LookCalibration {
    /// Votes for `+1` and `-1`.
    yaw: [u32; 2],
    pitch: [u32; 2],
}

impl LookCalibration {
    fn sign(votes: [u32; 2]) -> Option<f64> {
        let [plus, minus] = votes;
        if plus >= CALIBRATION_VOTES && plus >= 3 * minus {
            Some(1.0)
        } else if minus >= CALIBRATION_VOTES && minus >= 3 * plus {
            Some(-1.0)
        } else {
            None
        }
    }

    fn yaw_sign(&self) -> Option<f64> {
        Self::sign(self.yaw)
    }

    fn pitch_sign(&self) -> Option<f64> {
        Self::sign(self.pitch)
    }

    /// Learns from a tick that went from `from` to `to` while the game's
    /// angles changed by `dyaw` and `dpitch`.
    fn observe(&mut self, from: &M3, to: &M3, dyaw: f64, dpitch: f64) -> Option<f64> {
        const MIN_ANGLE: f64 = 0.003;
        if dyaw.abs() < MIN_ANGLE && dpitch.abs() < MIN_ANGLE {
            return None;
        }
        let mut best = (f64::INFINITY, 0.0, 0.0);
        let mut by_sign = [[f64::INFINITY; 2]; 2];
        for (yi, sy) in [1.0, -1.0].into_iter().enumerate() {
            for (pi, sp) in [1.0, -1.0].into_iter().enumerate() {
                let predicted = mul3(&look_delta(from, sy * dyaw, sp * dpitch), from);
                let err = rotation_angle(&mul3(&transpose3(&predicted), to));
                by_sign[yi][pi] = err;
                if err < best.0 {
                    best = (err, sy, sp);
                }
            }
        }
        let magnitude = dyaw.abs().max(dpitch.abs());
        if best.0 > 0.25 * magnitude + 1e-3 {
            return Some(best.0);
        }
        let yaw_best = [by_sign[0][0].min(by_sign[0][1]), by_sign[1][0].min(by_sign[1][1])];
        if dyaw.abs() >= MIN_ANGLE && yaw_best[0].min(yaw_best[1]) * 2.0 < yaw_best[0].max(yaw_best[1]) {
            self.yaw[usize::from(best.1 < 0.0)] += 1;
        }
        let pitch_best = [by_sign[0][0].min(by_sign[1][0]), by_sign[0][1].min(by_sign[1][1])];
        if dpitch.abs() >= MIN_ANGLE && pitch_best[0].min(pitch_best[1]) * 2.0 < pitch_best[0].max(pitch_best[1]) {
            self.pitch[usize::from(best.2 < 0.0)] += 1;
        }
        Some(best.0)
    }
}

/// One captured slot of the current tick, ready for sampling.
#[derive(Debug, Clone, Copy)]
struct Slot {
    /// `M_N`.
    now: M4,
    /// Inverse model, view and screen transforms for this tick.
    suffix: M4,
    rigid: Option<(Rigidish, Rigidish)>,
    /// `M_{N-1}` of the same object, if it can be interpolated from.
    prev: M4,
}

#[derive(Debug, Clone)]
struct Tick {
    at: Instant,
    cam: CameraSnap,
    pose: Option<Pose>,
    /// `WorldView_N` and its inverse.
    wv: M4,

    /// `ViewScreen_N` and its inverse.
    vs: M4,
    vs_inv: Option<M4>,
    /// Why this tick replays verbatim.
    inactive: Option<&'static str>,
    /// Tick N-1's pose, when it can be interpolated from.
    prev_pose: Option<Pose>,
    /// Tick N-1's `(yaw, pitch)` when its pose is `prev_pose`.
    prev_look: Option<(f64, f64)>,
    slots: Vec<Option<Slot>>,
    matrices: HashMap<ObjectKey, (u64, M4)>,
    gameplay: bool,
    sky_shift: Option<f32>,
    frame: Option<(Arc<RecordedFrame>, f32)>,
}

#[derive(Default)]
struct Interpolator {
    cur: Option<Arc<Tick>>,
    /// EMA of the time between ticks, seconds.
    tick_dt: Option<f64>,
    calibration: LookCalibration,
    /// The lead the last sample showed, to compare with what the game did.
    last_lead: Option<(f64, f64)>,
    log: DebugLog,
}

impl Interpolator {
    #[allow(clippy::too_many_arguments)]
    fn on_tick(
        &mut self,
        now: Instant,
        cam: CameraSnap,
        signals: TickSignals,
        applied_look: (f32, f32),
        post_ack_look: (f32, f32),
        objects: Vec<(ObjectKey, u64, [f32; 16], u32)>,
        frame: Option<(Arc<RecordedFrame>, f32)>,
    ) {
        let prev = self.cur.take();
        let gap = prev.as_ref().map(|p| now.saturating_duration_since(p.at));
        if let Some(gap) = gap.filter(|g| *g <= Duration::from_millis(100) && *g >= Duration::from_millis(2)) {
            let dt = gap.as_secs_f64();
            self.tick_dt = Some(self.tick_dt.map_or(dt, |old| old + 0.2 * (dt - old)));
        }

        let reconciled = reconcile(&cam);
        match reconciled {
            Some((_, Some(rebuilt))) => {
                self.log.note(now, "reconcile", || format!("rebuilt {rebuilt:?} from WORLD_SCREEN"))
            }
            Some(_) => {}
            None => self.log.note(now, "mismatch", || {
                let (r, c, product, stored) = worst_mismatch(&cam);
                format!("VIEW_SCREEN * WORLD_VIEW [{r}][{c}] = {product} but WORLD_SCREEN holds {stored}")
            }),
        }
        let cam = reconciled.map_or(cam, |(fixed, _)| fixed);
        let wv = to_m4(&cam.world_view);
        let vs = to_m4(&cam.view_screen);
        let pose = Pose::from_world_view(&wv);
        let vs_inv = invert(&vs);
        let mut inactive = signals.cut_reason();
        if inactive.is_none() && pose.is_none() {
            inactive = Some("camera is not rigid");
        }
        if inactive.is_none() && (vs_inv.is_none() || cam.az() == 0.0) {
            inactive = Some("no projection");
        }
        if inactive.is_none() && reconciled.is_none() {
            inactive = Some("WORLD_SCREEN != VIEW_SCREEN * WORLD_VIEW");
        }

        let mut prev_pose = None;
        let mut prev_look = None;
        let usable_prev = prev
            .as_ref()
            .filter(|p| p.inactive.is_none() && gap.is_some_and(|g| g <= MAX_TICK_GAP) && inactive.is_none());
        if let (Some(p), Some(pose)) = (usable_prev, pose) {
            let p_pose = p.pose.expect("an active tick has a pose");
            let moved = dist3(p_pose.pos, pose.pos);
            let turned = rotation_angle(&mul3(&transpose3(&p_pose.r), &pose.r));
            let looked = f64::from(applied_look.0).hypot(f64::from(applied_look.1));
            if moved > CUT_DISTANCE {
                inactive = Some("camera jumped");
            } else if turned > CUT_ANGLE + looked {
                inactive = Some("camera snapped round");
            } else {
                prev_pose = Some(p_pose);
                prev_look = Some((f64::from(p.cam.yaw), f64::from(p.cam.pitch)));
                let dyaw = wrap_angle(f64::from(cam.yaw) - f64::from(p.cam.yaw));
                let dpitch = f64::from(cam.pitch) - f64::from(p.cam.pitch);
                let residual = self.calibration.observe(&p_pose.r, &pose.r, dyaw, dpitch);
                if let Some(res) = residual.filter(|r| *r > 0.01) {
                    self.log.note(now, "calibration", || {
                        format!("look did not match the view: residual {res:.4} rad for ({dyaw:.4}, {dpitch:.4})")
                    });
                }
                if p.gameplay && signals.gameplay {
                    let (ay, ap) = (f64::from(applied_look.0), f64::from(applied_look.1));
                    let (ny, np) = (f64::from(post_ack_look.0), f64::from(post_ack_look.1));
                    if let Some((ly, lp)) = self.last_lead
                        && ((ly - ay - ny).abs() > 0.025 || (lp - ap - np).abs() > 0.025)
                    {
                        self.log.note(now, "lead", || {
                            format!(
                                "lead ({ly:.4}, {lp:.4}) vs applied ({ay:.4}, {ap:.4}) + pending ({ny:.4}, {np:.4})"
                            )
                        });
                    }
                    if (dyaw - ay).abs() > 0.02 || (dpitch - ap).abs() > 0.02 {
                        self.log.note(now, "override", || {
                            format!("camera turned ({dyaw:.4}, {dpitch:.4}) for look ({ay:.4}, {ap:.4})")
                        });
                    }
                }
            }
        }
        if let Some(why) = inactive {
            self.log.note(now, "cut", || format!("replaying verbatim: {why}"));
        }

        let prev_matrices = usable_prev.filter(|_| prev_pose.is_some()).map(|p| &p.matrices);
        let mut matrices = HashMap::with_capacity(objects.len());
        let suffix = mul4(&invert(&wv).unwrap_or(I4), &vs_inv.unwrap_or(I4));
        let slots = objects
            .iter()
            .map(|&(key, generation, ref m, _)| {
                let now_m = to_m4(m);
                matrices.insert(key, (generation, now_m));
                let prev = prev_matrices
                    .and_then(|pm| pm.get(&key))
                    .filter(|(g, _)| *g == generation)
                    .map(|&(_, m)| m)
                    .filter(|p| *p != now_m)?;
                let rigid = Rigidish::of(&prev).zip(Rigidish::of(&now_m));
                if teleported(&prev, &now_m, rigid) {
                    return None;
                }
                Some(Slot { now: now_m, prev, rigid, suffix: mul4(&invert(&now_m)?, &suffix) })
            })
            .collect();

        self.cur = Some(Arc::new(Tick {
            at: now,
            cam,
            pose,
            wv,
            vs,
            vs_inv,
            inactive,
            prev_pose,
            prev_look,
            slots,
            matrices,
            gameplay: signals.gameplay,
            sky_shift: signals.sky_shift,
            frame,
        }));
        self.last_lead = None;
    }

    fn sample(
        mut inner: MutexGuard<'_, Self>,
        now: Instant,
        pending_look: (f32, f32),
    ) -> (FrameCorrection, Option<(Arc<RecordedFrame>, f32)>) {
        let Some(tick) = inner.cur.clone() else {
            return (FrameCorrection::identity(0, 0.0, 0.0), None);
        };
        let frame = tick.frame.clone();
        let (az, cz) = (tick.cam.az(), tick.cam.cz());
        let (Some(pose), Some(vs_inv), None) = (tick.pose, tick.vs_inv, tick.inactive) else {
            return (FrameCorrection::identity(tick.slots.len(), az, cz), frame);
        };
        let tick_dt = inner.tick_dt.unwrap_or(DEFAULT_TICK);
        let elapsed = now.saturating_duration_since(tick.at).as_secs_f64();
        let alpha = (elapsed / tick_dt).clamp(0.0, 1.0);

        let lead_yaw = inner.calibration.yaw_sign().filter(|_| tick.gameplay);
        let lead_pitch = inner.calibration.pitch_sign().filter(|_| tick.gameplay);
        let (mut dyaw, mut dpitch) = (f64::from(pending_look.0), f64::from(pending_look.1));
        if !dyaw.is_finite() || !dpitch.is_finite() {
            (dyaw, dpitch) = (0.0, 0.0);
        }
        let dyaw = if lead_yaw.is_some() { dyaw.clamp(-MAX_LEAD, MAX_LEAD) } else { 0.0 };
        let dpitch = match lead_pitch {
            Some(_) => {
                let pitch = f64::from(tick.cam.pitch);
                (pitch + dpitch.clamp(-MAX_LEAD, MAX_LEAD)).clamp(-PITCH_LIMIT, PITCH_LIMIT) - pitch
            }
            None => 0.0,
        };
        // Publish the lead while synchronized with the tick. The immutable
        // snapshot keeps the view, slots and recorded frame paired after unlock.
        inner.last_lead = (lead_yaw.is_some() || lead_pitch.is_some()).then_some((dyaw, dpitch));
        drop(inner);
        // The render camera relative to tick N's, in N's view space:
        // `view_render = turn * view_N + turn * R_N * (pos_N - pos_render)`.
        let (yaw, pitch) = (f64::from(tick.cam.yaw), f64::from(tick.cam.pitch));
        let sky_look = if lead_yaw.is_some() || lead_pitch.is_some() {
            (dyaw, dpitch)
        } else {
            tick.prev_look
                .map_or((0.0, 0.0), |(py, pp)| ((1.0 - alpha) * wrap_angle(py - yaw), (1.0 - alpha) * (pp - pitch)))
        };
        let sky = tick
            .sky_shift
            .and_then(|shift| sky_correction(&tick.vs, f64::from(shift), pitch, sky_look.0, sky_look.1))
            .map_or(IDENTITY, |m| to_mat4(&m));
        let turn = if lead_yaw.is_some() || lead_pitch.is_some() {
            look_delta(&pose.r, lead_yaw.unwrap_or(0.0) * dyaw, lead_pitch.unwrap_or(0.0) * dpitch)
        } else {
            match tick.prev_pose {
                Some(p) => slerp3(&I3, &mul3(&p.r, &transpose3(&pose.r)), 1.0 - alpha),
                None => I3,
            }
        };
        let back = match tick.prev_pose {
            Some(p) => std::array::from_fn(|i| (pose.pos[i] - p.pos[i]) * (1.0 - alpha)),
            None => [0.0; 3],
        };
        let delta = compose(&turn, mul3v(&turn, mul3v(&pose.r, back)));
        let conj = |inner: &M4| to_mat4(&mul4(&mul4(&tick.vs, inner), &vs_inv));
        let camera = if is_identity(&delta) { IDENTITY } else { conj(&delta) };

        let mut matrices = Vec::with_capacity(PROV_OBJECT_BASE as usize + tick.slots.len());
        matrices.push(IDENTITY);
        matrices.push(camera);
        matrices.push(IDENTITY);
        matrices.push(sky);
        let prefix = mul4(&mul4(&tick.vs, &delta), &tick.wv);
        for slot in &tick.slots {
            let Some(slot) = slot.as_ref().filter(|_| alpha < 1.0) else {
                matrices.push(camera);
                continue;
            };
            let m = interp_prepared(&slot.prev, &slot.now, alpha, slot.rigid);
            matrices.push(to_mat4(&mul4(&mul4(&prefix, &m), &slot.suffix)));
        }
        (FrameCorrection { active: true, alpha: alpha as f32, az, cz, matrices }, frame)
    }

    fn reset(&mut self) {
        self.cur = None;
        self.last_lead = None;
    }
}

/// Moves the sky disc on screen from tick N's look to `(yaw + dyaw, pitch + dpitch)`.
///
/// `0x0010DC60` places the disc's points `q` in view space at
/// `(Rz(yaw / 4) q + (0, ty(pitch)), SKY_Z)`, `ty = SKY_Y + SKY_Z sin(pitch)`,
/// so on screen (`ViewScreen` is perspective, and the disc lies at one depth)
/// it maps through the affine `s = A (R q + (0, ty)) + o`. `0x0010AAA0` then
/// draws it `shift` pixels higher. Changing the look rolls `R q` by `dyaw / 4`
/// and moves `ty`, which in screen space is another affine map.
fn sky_correction(vs: &M4, shift: f64, pitch: f64, dyaw: f64, dpitch: f64) -> Option<M4> {
    if dyaw == 0.0 && dpitch == 0.0 {
        return None;
    }
    let w0 = vs[3][2] * SKY_Z + vs[3][3];
    if vs[3][0].abs() > 1e-9 || vs[3][1].abs() > 1e-9 || w0.abs() < 1e-9 {
        return None;
    }
    let a = [[vs[0][0] / w0, vs[0][1] / w0], [vs[1][0] / w0, vs[1][1] / w0]];
    let det = a[0][0] * a[1][1] - a[0][1] * a[1][0];
    if det.abs() < 1e-12 {
        return None;
    }
    let a_inv = [[a[1][1] / det, -a[0][1] / det], [-a[1][0] / det, a[0][0] / det]];
    let o = [(vs[0][2] * SKY_Z + vs[0][3]) / w0, (vs[1][2] * SKY_Z + vs[1][3]) / w0];
    let (sn, cs) = (0.25 * dyaw).sin_cos();
    let r = [[cs, -sn], [sn, cs]];
    let mul = |x: &[[f64; 2]; 2], y: &[[f64; 2]; 2]| -> [[f64; 2]; 2] {
        std::array::from_fn(|i| std::array::from_fn(|j| x[i][0] * y[0][j] + x[i][1] * y[1][j]))
    };
    let apply = |x: &[[f64; 2]; 2], v: [f64; 2]| [x[0][0] * v[0] + x[0][1] * v[1], x[1][0] * v[0] + x[1][1] * v[1]];
    let ar = mul(&a, &r);
    let b = mul(&ar, &a_inv);
    let ty = |p: f64| SKY_Y + SKY_Z * p.sin();
    // s_true = s_drawn + (0, shift); s' = B (s_true - o) + o + A (0, ty') - A R (0, ty).
    let b_shift = apply(&b, [-o[0], shift - o[1]]);
    let from = apply(&ar, [0.0, ty(pitch)]);
    let to = apply(&a, [0.0, ty(pitch + dpitch)]);
    let t: [f64; 2] = std::array::from_fn(|i| b_shift[i] + o[i] - from[i] + to[i] - if i == 1 { shift } else { 0.0 });
    let m = [[b[0][0], b[0][1], 0.0, t[0]], [b[1][0], b[1][1], 0.0, t[1]], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    m.iter().flatten().all(|v| v.is_finite()).then_some(m)
}

/// Which factor [`reconcile`] rebuilt from `WORLD_SCREEN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rebuilt {
    ViewScreen,
    WorldView,
}

/// Factors of `WORLD_SCREEN`, which is what VU1 drew with. When the game has
/// already moved on one of `VIEW_SCREEN` or `WORLD_VIEW` (a FOV change, a camera
/// update) after building it, that one is rebuilt from `WORLD_SCREEN` and the
/// other factor. None if neither fits.
fn reconcile(cam: &CameraSnap) -> Option<(CameraSnap, Option<Rebuilt>)> {
    if consistent(cam) {
        return Some((*cam, None));
    }
    let (vs, wv, ws) = (to_m4(&cam.view_screen), to_m4(&cam.world_view), to_m4(&cam.world_screen));
    if let Some(wv_inv) = invert(&wv) {
        let used = mul4(&ws, &wv_inv);
        let fixed = CameraSnap { view_screen: from_m4(&used), ..*cam };
        if same_depth(&used, &vs) && consistent(&fixed) {
            return Some((fixed, Some(Rebuilt::ViewScreen)));
        }
    }
    if let Some(vs_inv) = invert(&vs) {
        let used = mul4(&vs_inv, &ws);
        let fixed = CameraSnap { world_view: from_m4(&used), ..*cam };
        if Pose::from_world_view(&used).is_some() && consistent(&fixed) {
            return Some((fixed, Some(Rebuilt::WorldView)));
        }
    }
    None
}

/// A `ViewScreen` whose depth rows match `vs` and whose x and y rows only
/// scale and offset, as a FOV or aspect change leaves it.
fn same_depth(m: &M4, vs: &M4) -> bool {
    let near = |a: f64, b: f64, scale: f64| (a - b).abs() <= 1e-3 * scale.max(1.0);
    let rows_kept = (2..4).all(|r| {
        let scale = vs[r].iter().fold(0.0f64, |s, v| s.max(v.abs()));
        (0..4).all(|c| near(m[r][c], vs[r][c], scale))
    });
    let zeros = [(0, 1), (0, 3), (1, 0), (1, 3)];
    rows_kept
        && zeros.iter().all(|&(r, c)| {
            let scale = m[r].iter().fold(0.0f64, |s, v| s.max(v.abs()));
            near(m[r][c], 0.0, scale)
        })
}

/// The largest mismatch between `VIEW_SCREEN * WORLD_VIEW` and `WORLD_SCREEN`,
/// for the debug log: row, column, product, stored.
fn worst_mismatch(cam: &CameraSnap) -> (usize, usize, f64, f64) {
    let ws = mul4(&to_m4(&cam.view_screen), &to_m4(&cam.world_view));
    let actual = to_m4(&cam.world_screen);
    let mut worst = (0, 0, 0.0, 0.0);
    let mut worst_err = -1.0;
    for r in 0..4 {
        let scale = (0..4).map(|c| actual[r][c].abs()).fold(1.0, f64::max);
        for c in 0..4 {
            let err = (ws[r][c] - actual[r][c]).abs() / scale;
            if err > worst_err {
                worst_err = err;
                worst = (r, c, ws[r][c], actual[r][c]);
            }
        }
    }
    worst
}

/// `WORLD_SCREEN` is what VU1 used; corrections are built from its factors.
fn consistent(cam: &CameraSnap) -> bool {
    let ws = mul4(&to_m4(&cam.view_screen), &to_m4(&cam.world_view));
    let actual = to_m4(&cam.world_screen);
    (0..4).all(|r| {
        let scale = (0..4).map(|c| actual[r][c].abs()).fold(1.0, f64::max);
        (0..4).all(|c| (ws[r][c] - actual[r][c]).abs() <= 1e-3 * scale)
    })
}

/// The view-space rotation turning a camera whose world-to-view rotation is
/// `r` by `dyaw` about world up and then `dpitch` about its own right axis.
fn look_delta(r: &M3, dyaw: f64, dpitch: f64) -> M3 {
    let up = [r[0][1], r[1][1], r[2][1]];
    mul3(&axis_angle([1.0, 0.0, 0.0], dpitch), &axis_angle(up, dyaw))
}

fn teleported(a: &M4, b: &M4, rigid: Option<(Rigidish, Rigidish)>) -> bool {
    let moved = dist3([a[0][3], a[1][3], a[2][3]], [b[0][3], b[1][3], b[2][3]]);
    if moved > TELEPORT_DISTANCE {
        return true;
    }
    match rigid {
        Some((ra, rb)) => rotation_angle(&mul3(&transpose3(&ra.r), &rb.r)) > TELEPORT_ANGLE,
        _ => false,
    }
}

/// A 3x3 that is a rotation times a per-axis scale.
#[derive(Debug, Clone, Copy)]
struct Rigidish {
    r: M3,
    scale: V3,
}

impl Rigidish {
    fn of(m: &M4) -> Option<Self> {
        let mut r = upper3(m);
        let mut scale = [0.0; 3];
        for (c, s) in scale.iter_mut().enumerate() {
            *s = (r[0][c] * r[0][c] + r[1][c] * r[1][c] + r[2][c] * r[2][c]).sqrt();
            if *s < 1e-9 {
                return None;
            }
            for row in &mut r {
                row[c] /= *s;
            }
        }
        let rtr = mul3(&transpose3(&r), &r);
        let orthogonal = (0..3).all(|i| (0..3).all(|j| i == j || rtr[i][j].abs() < 0.02));
        (orthogonal && det3(&r) > 0.0).then_some(Rigidish { r, scale })
    }
}

/// `M_alpha` between `a` (tick N-1) and `b` (tick N).
#[cfg(test)]
fn interp_matrix(a: &M4, b: &M4, alpha: f64) -> M4 {
    interp_prepared(a, b, alpha, Rigidish::of(a).zip(Rigidish::of(b)))
}
fn interp_prepared(a: &M4, b: &M4, alpha: f64, rigid: Option<(Rigidish, Rigidish)>) -> M4 {
    if alpha >= 1.0 || a == b {
        return *b;
    }
    let t = lerp3([a[0][3], a[1][3], a[2][3]], [b[0][3], b[1][3], b[2][3]], alpha);
    let affine = |m: &M4| m[3] == [0.0, 0.0, 0.0, 1.0];
    match rigid {
        Some((ra, rb)) if affine(a) && affine(b) => {
            let mut r = slerp3(&ra.r, &rb.r, alpha);
            let scale = lerp3(ra.scale, rb.scale, alpha);
            for row in &mut r {
                for (c, v) in row.iter_mut().enumerate() {
                    *v *= scale[c];
                }
            }
            compose(&r, t)
        }
        _ => std::array::from_fn(|r| std::array::from_fn(|c| a[r][c] + (b[r][c] - a[r][c]) * alpha)),
    }
}

/// Rate-limited `ER_INTERP_DEBUG` log, one line per kind per second.
#[derive(Default)]
struct DebugLog {
    last: HashMap<&'static str, (Instant, u32)>,
}

impl DebugLog {
    fn note(&mut self, now: Instant, kind: &'static str, msg: impl FnOnce() -> String) {
        if !debug_enabled() {
            return;
        }
        match self.last.get_mut(kind) {
            Some((at, suppressed)) if now.saturating_duration_since(*at) < Duration::from_secs(1) => {
                *suppressed += 1;
            }
            entry => {
                let suppressed = entry.map_or(0, |(_, s)| *s);
                let more = if suppressed > 0 { format!(" (+{suppressed} more)") } else { String::new() };
                eprintln!("[interp] {kind}: {}{more}", msg());
                self.last.insert(kind, (now, 0));
            }
        }
    }
}

pub fn debug_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ER_INTERP_DEBUG").is_ok_and(|v| v == "1"))
}

fn fnv1a(words: &[u32]) -> u64 {
    words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .fold(0xCBF2_9CE4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3))
}

/// 16 floats at `addr`, if it is RAM or scratchpad and they are all finite.
fn read_mat(mem: &Memory, addr: u32) -> Option<[f32; 16]> {
    let bytes = mem.slice(addr, 64)?;
    let m: [f32; 16] = std::array::from_fn(|i| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap()));
    m.iter().all(|v| v.is_finite()).then_some(m)
}

/// From EE column-major floats.
fn to_m4(m: &[f32; 16]) -> M4 {
    std::array::from_fn(|r| std::array::from_fn(|c| f64::from(m[c * 4 + r])))
}

/// Back to EE memory's column-major `f32`.
fn from_m4(m: &M4) -> [f32; 16] {
    std::array::from_fn(|i| m[i % 4][i / 4] as f32)
}

/// To WGSL column-major.
fn to_mat4(m: &M4) -> Mat4 {
    std::array::from_fn(|c| std::array::from_fn(|r| m[r][c] as f32))
}

fn is_identity(m: &M4) -> bool {
    (0..4).all(|r| (0..4).all(|c| (m[r][c] - I4[r][c]).abs() < 1e-9))
}

fn mul4(a: &M4, b: &M4) -> M4 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

fn mul3(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

fn mul3v(a: &M3, v: V3) -> V3 {
    std::array::from_fn(|r| (0..3).map(|k| a[r][k] * v[k]).sum())
}

fn transpose3(m: &M3) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| m[c][r]))
}

fn upper3(m: &M4) -> M3 {
    std::array::from_fn(|r| std::array::from_fn(|c| m[r][c]))
}

fn compose(r: &M3, t: V3) -> M4 {
    std::array::from_fn(|row| if row == 3 { [0.0, 0.0, 0.0, 1.0] } else { [r[row][0], r[row][1], r[row][2], t[row]] })
}

fn det3(m: &M3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

fn neg3(v: V3) -> V3 {
    v.map(|x| -x)
}

fn dist3(a: V3, b: V3) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn lerp3(a: V3, b: V3, t: f64) -> V3 {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn wrap_angle(a: f64) -> f64 {
    use std::f64::consts::{PI, TAU};
    (a + PI).rem_euclid(TAU) - PI
}

/// Angle of a rotation matrix.
fn rotation_angle(m: &M3) -> f64 {
    ((m[0][0] + m[1][1] + m[2][2] - 1.0) * 0.5).clamp(-1.0, 1.0).acos()
}

/// Rodrigues: right-handed rotation by `angle` about `axis`.
fn axis_angle(axis: V3, angle: f64) -> M3 {
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if len < 1e-12 || angle == 0.0 {
        return I3;
    }
    let [x, y, z] = axis.map(|a| a / len);
    let (s, c) = angle.sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c],
    ]
}

/// `[w, x, y, z]` of a rotation matrix.
fn quat_of(m: &M3) -> [f64; 4] {
    let tr = m[0][0] + m[1][1] + m[2][2];
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [0.25 * s, (m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [(m[2][1] - m[1][2]) / s, 0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [(m[0][2] - m[2][0]) / s, (m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [(m[1][0] - m[0][1]) / s, (m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s]
    };
    let n = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    q.map(|v| v / n)
}

fn mat_of(q: [f64; 4]) -> M3 {
    let [w, x, y, z] = q;
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - w * z), 2.0 * (x * z + w * y)],
        [2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - w * x)],
        [2.0 * (x * z - w * y), 2.0 * (y * z + w * x), 1.0 - 2.0 * (x * x + y * y)],
    ]
}

fn slerp3(a: &M3, b: &M3, t: f64) -> M3 {
    let qa = quat_of(a);
    let mut qb = quat_of(b);
    let mut dot: f64 = qa.iter().zip(&qb).map(|(x, y)| x * y).sum();
    if dot < 0.0 {
        qb = qb.map(|v| -v);
        dot = -dot;
    }
    let q: [f64; 4] = if dot > 0.9995 {
        std::array::from_fn(|i| qa[i] + (qb[i] - qa[i]) * t)
    } else {
        let theta = dot.acos();
        let (wa, wb) = (((1.0 - t) * theta).sin() / theta.sin(), (t * theta).sin() / theta.sin());
        std::array::from_fn(|i| qa[i] * wa + qb[i] * wb)
    };
    let n = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    mat_of(q.map(|v| v / n))
}

/// General 4x4 inverse; `None` when (nearly) singular.
fn invert(m: &M4) -> Option<M4> {
    let mut a = *m;
    let mut inv = I4;
    let scale = m.iter().flatten().fold(0.0f64, |s, v| s.max(v.abs()));
    if scale == 0.0 || !scale.is_finite() {
        return None;
    }
    for col in 0..4 {
        let pivot = (col..4).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() <= 1e-12 * scale {
            return None;
        }
        a.swap(col, pivot);
        inv.swap(col, pivot);
        let p = a[col][col];
        for c in 0..4 {
            a[col][c] /= p;
            inv[col][c] /= p;
        }
        for row in 0..4 {
            if row != col {
                let f = a[row][col];
                if f != 0.0 {
                    for c in 0..4 {
                        a[row][c] -= f * a[col][c];
                        inv[row][c] -= f * inv[col][c];
                    }
                }
            }
        }
    }
    Some(inv)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AX: f64 = 384.0;
    const AY: f64 = 256.0;

    fn view_screen() -> M4 {
        let (near, far, zmax) = (1.0f64, 65536.0f64, 16_777_215.0f64);
        let cz = -zmax * near / (far - near);
        let az = far * near * zmax / (far - near);
        [[AX, 0.0, 2048.0, 0.0], [0.0, AY, 2048.0, 0.0], [0.0, 0.0, cz, az], [0.0, 0.0, 1.0, 0.0]]
    }

    fn rot_x(a: f64) -> M3 {
        axis_angle([1.0, 0.0, 0.0], a)
    }

    fn rot_y(a: f64) -> M3 {
        axis_angle([0.0, 1.0, 0.0], a)
    }

    /// The game's camera, as this test models it: `Rx(-pitch) * Ry(-yaw)`.
    fn camera(yaw: f32, pitch: f32, pos: V3) -> CameraSnap {
        let r = mul3(&rot_x(-f64::from(pitch)), &rot_y(-f64::from(yaw)));
        let wv = Pose { r, pos }.to_m4();
        let vs = view_screen();
        CameraSnap { view_screen: flat(&vs), world_view: flat(&wv), world_screen: flat(&mul4(&vs, &wv)), yaw, pitch }
    }

    fn flat(m: &M4) -> [f32; 16] {
        std::array::from_fn(|i| m[i % 4][i / 4] as f32)
    }

    fn gameplay() -> TickSignals {
        TickSignals { gameplay: true, ..TickSignals::default() }
    }

    fn apply(m: &Mat4, v: [f64; 4]) -> [f64; 4] {
        std::array::from_fn(|r| (0..4).map(|c| f64::from(m[c][r]) * v[c]).sum())
    }

    fn project(ws: &M4, p: V3) -> [f64; 4] {
        std::array::from_fn(|r| ws[r][0] * p[0] + ws[r][1] * p[1] + ws[r][2] * p[2] + ws[r][3])
    }

    /// Screen x, y after the perspective divide.
    fn screen(clip: [f64; 4]) -> (f64, f64) {
        (clip[0] / clip[3], clip[1] / clip[3])
    }

    fn assert_near(a: (f64, f64), b: (f64, f64), tol: f64) {
        assert!((a.0 - b.0).abs() < tol && (a.1 - b.1).abs() < tol, "{a:?} vs {b:?}");
    }

    fn ws(cam: &CameraSnap) -> M4 {
        to_m4(&cam.world_screen)
    }

    /// Equal up to `f32` rounding of `WORLD_SCREEN` at world coordinates in the thousands.
    fn near_all(a: &[f32; 16], b: &[f32; 16]) -> bool {
        let scale = b.iter().fold(1.0f32, |s, v| s.max(v.abs()).min(4096.0));
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 1e-3 * scale.max(x.abs()))
    }

    #[test]
    fn a_view_screen_changed_after_world_screen_is_rebuilt() {
        let drawn = camera(0.4, 0.1, [3000.0, 120.0, -8000.0]);
        let mut cam = drawn;
        // The game's FOV callback rescales x and y after WORLD_SCREEN was built.
        cam.view_screen[0] *= 1.15;
        cam.view_screen[5] *= 1.15;
        assert!(!consistent(&cam));
        let (fixed, rebuilt) = reconcile(&cam).expect("explained by a stale VIEW_SCREEN");
        assert_eq!(rebuilt, Some(Rebuilt::ViewScreen));
        assert!(near_all(&fixed.view_screen, &drawn.view_screen));
        assert_eq!(fixed.world_view, drawn.world_view);

        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let dt = Duration::from_micros(16_667);
        interp.on_tick(t0, drawn, gameplay(), (0.0, 0.0), vec![]);
        interp.on_tick(t0 + dt, cam, gameplay(), (0.0, 0.0), vec![]);
        assert!(interp.sample(t0 + dt + dt / 2, (0.0, 0.0)).active);
    }

    #[test]
    fn a_world_view_changed_after_world_screen_is_rebuilt() {
        let drawn = camera(0.4, 0.1, [3000.0, 120.0, -8000.0]);
        let mut cam = drawn;
        // The camera already moved on for the next tick.
        cam.world_view = camera(0.45, 0.1, [3010.0, 120.0, -7990.0]).world_view;
        assert!(!consistent(&cam));
        let (fixed, rebuilt) = reconcile(&cam).expect("explained by a stale WORLD_VIEW");
        assert_eq!(rebuilt, Some(Rebuilt::WorldView));
        assert!(near_all(&fixed.world_view, &drawn.world_view));
        assert_eq!(fixed.view_screen, drawn.view_screen);
    }

    #[test]
    fn an_unexplained_world_screen_still_cuts() {
        let mut cam = camera(0.4, 0.1, [30.0, 12.0, -80.0]);
        // Skew no rigid camera or FOV change produces.
        cam.world_screen[4] += 0.5 * cam.world_screen[0];
        assert!(reconcile(&cam).is_none());

        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let dt = Duration::from_micros(16_667);
        interp.on_tick(t0, cam, gameplay(), (0.0, 0.0), vec![]);
        interp.on_tick(t0 + dt, cam, gameplay(), (0.0, 0.0), vec![]);
        assert!(!interp.sample(t0 + dt + dt / 2, (0.0, 0.0)).active);
    }

    #[test]
    fn a_still_scene_replays_unchanged() {
        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let cam = camera(0.3, 0.1, [10.0, 5.0, -20.0]);
        interp.on_tick(t0, cam, gameplay(), (0.0, 0.0), vec![]);
        interp.on_tick(t0 + Duration::from_millis(16), cam, gameplay(), (0.0, 0.0), vec![]);
        let fc = interp.sample(t0 + Duration::from_millis(24), (0.0, 0.0));
        assert!(fc.active);
        assert_eq!(fc.matrices, vec![IDENTITY; PROV_OBJECT_BASE as usize]);
        assert_eq!((fc.az, fc.cz), (cam.az(), cam.cz()));
        assert!((fc.cz - cam.view_screen[10]).abs() < 1e-3 && cam.view_screen[11] == 1.0);
    }

    #[test]
    fn camera_position_lags_one_tick_interpolated() {
        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let dt = Duration::from_micros(16_667);
        let a = camera(0.2, 0.0, [0.0, 0.0, 0.0]);
        let b = camera(0.2, 0.0, [0.0, 0.0, 12.0]);
        interp.on_tick(t0, a, TickSignals::default(), (0.0, 0.0), vec![]);
        interp.on_tick(t0 + dt, b, TickSignals::default(), (0.0, 0.0), vec![]);
        let fc = interp.sample(t0 + dt + dt / 2, (0.0, 0.0));
        assert!(fc.active && (fc.alpha - 0.5).abs() < 0.01, "{}", fc.alpha);
        let mid = camera(0.2, 0.0, [0.0, 0.0, 12.0 * f64::from(fc.alpha)]);
        let p = [30.0, -10.0, 300.0];
        let got = screen(apply(&fc.matrices[PROV_CAMERA as usize], project(&ws(&b), p)));
        assert_near(got, screen(project(&ws(&mid), p)), 0.05);
    }

    #[test]
    fn objects_interpolate_between_ticks() {
        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let dt = Duration::from_micros(16_667);
        let cam = camera(0.0, 0.0, [0.0, 0.0, -500.0]);
        let key = ObjectKey { slot: 0x0030_0000, part: WHOLE_OBJECT };
        let m = |x: f64, turn: f64| compose(&rot_y(turn), [x, 0.0, 0.0]);
        let (m0, m1) = (m(0.0, 0.0), m(20.0, 0.4));
        interp.on_tick(t0, cam, TickSignals::default(), (0.0, 0.0), vec![(key, 7, flat(&m0), PROV_OBJECT_BASE)]);
        interp.on_tick(t0 + dt, cam, TickSignals::default(), (0.0, 0.0), vec![(key, 7, flat(&m1), PROV_OBJECT_BASE)]);
        let fc = interp.sample(t0 + dt + dt / 4, (0.0, 0.0));
        let alpha = f64::from(fc.alpha);
        assert!((alpha - 0.25).abs() < 0.01);
        assert_eq!(fc.matrices.len(), PROV_OBJECT_BASE as usize + 1);
        assert_eq!(fc.matrices[PROV_CAMERA as usize], IDENTITY);
        let local = [10.0, 3.0, 4.0];
        let world =
            |m: &M4| -> V3 { std::array::from_fn(|r| (0..3).map(|c| m[r][c] * local[c]).sum::<f64>() + m[r][3]) };
        let expected = world(&m(20.0 * alpha, 0.4 * alpha));
        let got = screen(apply(&fc.matrices[PROV_OBJECT_BASE as usize], project(&ws(&cam), world(&m1))));
        assert_near(got, screen(project(&ws(&cam), expected)), 0.05);

        // A different generation in the same slot is a new object: not interpolated.
        interp.on_tick(
            t0 + dt * 2,
            cam,
            TickSignals::default(),
            (0.0, 0.0),
            vec![(key, 8, flat(&m0), PROV_OBJECT_BASE)],
        );
        let fc = interp.sample(t0 + dt * 2 + dt / 2, (0.0, 0.0));
        assert_eq!(fc.matrices[PROV_OBJECT_BASE as usize], IDENTITY);
    }

    #[test]
    fn look_leads_once_calibrated_from_the_games_ticks() {
        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let dt = Duration::from_micros(16_667);
        let pos = [0.0, 0.0, 0.0];
        let (mut yaw, mut pitch) = (0.0f32, 0.0f32);
        let mut at = t0;
        interp.on_tick(at, camera(yaw, pitch, pos), gameplay(), (0.0, 0.0), vec![]);
        // Not calibrated yet: pending look is not shown.
        let fc = interp.sample(at + dt / 2, (0.1, 0.0));
        assert_eq!(fc.matrices[PROV_CAMERA as usize], IDENTITY);
        for i in 0..4 {
            let look = (0.02, if i % 2 == 0 { 0.01 } else { -0.015 });
            yaw += look.0;
            pitch += look.1;
            at += dt;
            interp.on_tick(at, camera(yaw, pitch, pos), gameplay(), look, vec![]);
        }
        interp.on_tick(at + dt, camera(yaw, pitch, pos), gameplay(), (0.0, 0.0), vec![]);
        at += dt;
        let pending = (0.05f32, 0.03f32);
        let fc = interp.sample(at + dt / 2, pending);
        let cur = camera(yaw, pitch, pos);
        let ahead = camera(yaw + pending.0, pitch + pending.1, pos);
        for p in [[0.0, 0.0, 300.0], [120.0, 40.0, 500.0], [-60.0, -30.0, 90.0]] {
            let got = screen(apply(&fc.matrices[PROV_CAMERA as usize], project(&ws(&cur), p)));
            assert_near(got, screen(project(&ws(&ahead), p)), 0.05);
        }

        // Lead is bounded, and never pitches past the game's limit.
        let p = [10.0, 20.0, 300.0];
        let fc = interp.sample(at + dt / 2, (0.0, 5.0));
        let bounded = camera(yaw, pitch + MAX_LEAD as f32, pos);
        let got = screen(apply(&fc.matrices[PROV_CAMERA as usize], project(&ws(&cur), p)));
        assert_near(got, screen(project(&ws(&bounded), p)), 0.05);
        for _ in 0..3 {
            pitch += 0.3;
            at += dt;
            interp.on_tick(at, camera(yaw, pitch, pos), gameplay(), (0.0, 0.3), vec![]);
        }
        let cur = camera(yaw, pitch, pos);
        let fc = interp.sample(at + dt / 2, (0.0, 0.5));
        let limit = camera(yaw, PITCH_LIMIT as f32, pos);
        let got = screen(apply(&fc.matrices[PROV_CAMERA as usize], project(&ws(&cur), p)));
        assert_near(got, screen(project(&ws(&limit), p)), 0.05);

        // Outside gameplay nothing leads.
        interp.on_tick(at + dt, cur, TickSignals::default(), (0.0, 0.0), vec![]);
        let fc = interp.sample(at + dt + dt / 2, pending);
        assert_eq!(fc.matrices[PROV_CAMERA as usize], IDENTITY);
    }

    #[test]
    fn cuts_menus_and_resets_replay_verbatim() {
        let interp = SharedInterpolator::default();
        let t0 = Instant::now();
        let dt = Duration::from_millis(16);
        let key = ObjectKey { slot: 1, part: 0 };
        let obj = vec![(key, 1, flat(&I4), PROV_OBJECT_BASE)];
        interp.on_tick(t0, camera(0.0, 0.0, [0.0; 3]), gameplay(), (0.0, 0.0), obj.clone());
        interp.on_tick(t0 + dt, camera(0.0, 0.0, [5000.0, 0.0, 0.0]), gameplay(), (0.0, 0.0), obj.clone());
        let fc = interp.sample(t0 + dt + dt / 2, (0.0, 0.0));
        assert!(!fc.active, "teleport");
        assert_eq!(fc.matrices, vec![IDENTITY; PROV_OBJECT_BASE as usize + 1]);

        let menu = TickSignals { menu: true, ..gameplay() };
        interp.on_tick(t0 + dt * 2, camera(0.0, 0.0, [5000.0, 0.0, 0.0]), menu, (0.0, 0.0), obj.clone());
        assert!(!interp.sample(t0 + dt * 2, (0.0, 0.0)).active);

        // The tick after a cut has no previous one: the camera holds still.
        interp.on_tick(t0 + dt * 3, camera(0.0, 0.0, [5010.0, 0.0, 0.0]), gameplay(), (0.0, 0.0), obj);
        let fc = interp.sample(t0 + dt * 3 + dt / 2, (0.0, 0.0));
        assert!(fc.active);
        assert_eq!(fc.matrices, vec![IDENTITY; PROV_OBJECT_BASE as usize + 1]);

        interp.reset();
        let fc = interp.sample(t0 + dt * 4, (0.0, 0.0));
        assert!(!fc.active && fc.matrices.len() == PROV_OBJECT_BASE as usize);

        // A gap (loading) is not interpolated across either.
        interp.on_tick(t0, camera(0.0, 0.0, [0.0; 3]), gameplay(), (0.0, 0.0), vec![]);
        interp.on_tick(t0 + Duration::from_secs(1), camera(0.0, 0.0, [10.0, 0.0, 0.0]), gameplay(), (0.0, 0.0), vec![]);
        let fc = interp.sample(t0 + Duration::from_secs(1), (0.0, 0.0));
        assert!(fc.active && fc.matrices[PROV_CAMERA as usize] == IDENTITY);
    }

    #[test]
    fn a_camera_that_is_not_rigid_is_not_corrected() {
        let interp = SharedInterpolator::default();
        let mut cam = camera(0.0, 0.0, [0.0; 3]);
        cam.world_view[0] = 2.0;
        interp.on_tick(Instant::now(), cam, gameplay(), (0.0, 0.0), vec![]);
        assert!(!interp.sample(Instant::now(), (0.0, 0.0)).active);
    }

    fn write_mat(mem: &mut Memory, addr: u32, m: &M4) {
        for (i, v) in flat(m).iter().enumerate() {
            mem.write32(addr + 4 * i as u32, v.to_bits());
        }
    }

    #[test]
    fn kicks_capture_objects_and_their_parts() {
        let mut mem = Memory::new();
        let (obj, parts) = (0x0030_0000u32, 0x0031_0000u32);
        mem.write16(obj + OBJ_PART_COUNT, 2);
        mem.write32(obj + OBJ_PARTS, parts);
        mem.write32(obj + OBJ_PACKET, 0x0040_0000);
        write_mat(&mut mem, obj + OBJ_MATRIX, &compose(&rot_y(0.1), [1.0, 2.0, 3.0]));
        write_mat(&mut mem, parts, &compose(&rot_y(0.2), [4.0, 0.0, 0.0]));
        write_mat(&mut mem, parts + PART_STRIDE, &compose(&rot_y(0.3), [5.0, 0.0, 0.0]));

        let mut cap = DrawCapture::default();
        assert_eq!(cap.current_provenance(), PROV_CAMERA);
        cap.record_kick(&mem, obj);
        assert_eq!(cap.current_provenance(), PROV_OBJECT_BASE);
        assert_eq!(cap.lookup_part_matrix_addr(parts), Some(PROV_OBJECT_BASE + 1));
        assert_eq!(cap.lookup_part_matrix_addr(parts + PART_STRIDE), Some(PROV_OBJECT_BASE + 2));
        assert_eq!(cap.lookup_part_matrix_addr(parts | 0x2000_0000), Some(PROV_OBJECT_BASE + 1), "uncached mirror");
        assert_eq!(cap.lookup_part_matrix_addr(parts + 16), None);
        // Drawn again (another pass): same slots, latest matrix.
        cap.set_current_provenance(PROV_2D);
        write_mat(&mut mem, parts, &compose(&rot_y(0.25), [4.0, 0.0, 0.0]));
        cap.record_kick(&mem, obj);
        assert_eq!(cap.current_provenance(), PROV_OBJECT_BASE);

        let objects = cap.take_objects();
        assert_eq!(objects.len(), 3);
        for (i, (key, generation, _, prov)) in objects.iter().enumerate() {
            assert_eq!(*prov, PROV_OBJECT_BASE + i as u32);
            assert_eq!(key.slot, obj);
            assert_eq!(*generation, objects[0].1);
        }
        assert_eq!(objects[0].0.part, WHOLE_OBJECT);
        assert_eq!((objects[1].0.part, objects[2].0.part), (0, 1));
        assert_eq!(objects[1].2, flat(&compose(&rot_y(0.25), [4.0, 0.0, 0.0])));
        assert_eq!(cap.current_provenance(), PROV_CAMERA);
        assert_eq!(cap.lookup_part_matrix_addr(parts), None);

        // A new mesh in the slot is a new generation.
        mem.write32(obj + OBJ_PACKET, 0x0041_0000);
        cap.record_kick(&mem, obj);
        assert_ne!(cap.take_objects()[0].1, objects[0].1);

        cap.set_enabled(false);
        cap.record_kick(&mem, obj);
        assert!(cap.take_objects().is_empty());
        assert_eq!(cap.current_provenance(), PROV_CAMERA);
    }

    #[test]
    fn matrix_helpers() {
        let m = compose(&mul3(&rot_x(0.3), &rot_y(-1.1)), [3.0, -4.0, 5.0]);
        let inv = invert(&m).unwrap();
        assert!(is_identity_tol(&mul4(&m, &inv)));
        let vs = view_screen();
        assert!(is_identity_tol(&mul4(&vs, &invert(&vs).unwrap())));
        assert!(invert(&[[0.0; 4]; 4]).is_none());

        let (a, b) = (rot_y(0.2), rot_y(1.0));
        let half = slerp3(&a, &b, 0.5);
        assert!((rotation_angle(&mul3(&transpose3(&rot_y(0.6)), &half))).abs() < 1e-9);
        let q = mul3(&rot_x(2.9), &rot_y(0.4));
        assert!(rotation_angle(&mul3(&transpose3(&q), &mat_of(quat_of(&q)))) < 1e-9);
        assert!((wrap_angle(3.0 + 0.5) - (3.5 - std::f64::consts::TAU)).abs() < 1e-12);

        // Scaled objects keep their scale through interpolation.
        let s = |k: f64| -> M4 {
            std::array::from_fn(|r| std::array::from_fn(|c| if r == c && r < 3 { k } else { I4[r][c] }))
        };
        let mid = interp_matrix(&s(1.0), &s(3.0), 0.5);
        assert!((mid[0][0] - 2.0).abs() < 1e-9 && (mid[2][2] - 2.0).abs() < 1e-9);
    }

    fn is_identity_tol(m: &M4) -> bool {
        (0..4).all(|r| (0..4).all(|c| (m[r][c] - I4[r][c]).abs() < 1e-6))
    }

    #[test]
    fn view_kick_tags_viewmodel_and_stays_identity_while_camera_moves() {
        let mut mem = Memory::new();
        let parts = 0x0032_0000u32;
        mem.write16(VIEW_ARM_OBJ + OBJ_PART_COUNT, 3);
        mem.write32(VIEW_ARM_OBJ + OBJ_PARTS, parts);
        mem.write32(VIEW_ARM_OBJ + OBJ_PACKET, 0x0045_0000);

        let mut cap = DrawCapture::default();
        cap.record_view_kick(&mem, VIEW_ARM_OBJ);
        assert_eq!(cap.current_provenance(), PROV_VIEW);
        assert_eq!(cap.lookup_part_matrix_addr(parts), Some(PROV_VIEW));
        assert_eq!(cap.lookup_part_matrix_addr(parts + PART_STRIDE * 2), Some(PROV_VIEW));
        assert!(cap.take_objects().is_empty(), "viewmodels do not consume object slots");

        // Even while strafing and turning, PROV_VIEW stays IDENTITY while PROV_CAMERA moves.
        let t0 = Instant::now();
        let dt = Duration::from_secs_f64(1.0 / 60.0);
        let a = camera(0.0, 0.0, [0.0, 0.0, 0.0]);
        let b = camera(0.1, 0.0, [20.0, 0.0, 0.0]);
        let interp = SharedInterpolator::default();
        interp.on_tick(t0, a, gameplay(), (0.0, 0.0), vec![]);
        interp.on_tick(t0 + dt, b, gameplay(), (0.1, 0.0), vec![]);
        let fc = interp.sample(t0 + dt + dt / 2, (0.05, 0.0));
        assert!(fc.active);
        assert_ne!(fc.matrix(PROV_CAMERA), &IDENTITY);
        assert_eq!(fc.matrix(PROV_VIEW), &IDENTITY);
    }

    #[test]
    fn frame_correction_lookup_falls_back_to_the_camera() {
        let mut fc = FrameCorrection::identity(1, 1.0, -1.0);
        fc.matrices[PROV_CAMERA as usize][3][3] = 2.0;
        assert_eq!(fc.matrix(PROV_2D), &IDENTITY);
        assert_eq!(fc.matrix(PROV_VIEW), &IDENTITY);
        assert_eq!(fc.matrix(99)[3][3], 2.0);
        assert_eq!(fc.matrices.len(), PROV_OBJECT_BASE as usize + 1);
    }

    #[test]
    fn sky_correction_moves_the_disc_as_the_game_would() {
        // A PS2-style ViewScreen: scrz 512, centre (2048, 2048), w = view z.
        let vs: M4 =
            [[512.0, 0.0, 2048.0, 0.0], [0.0, 480.0, 2048.0, 0.0], [0.0, 0.0, -100.0, 1.0e7], [0.0, 0.0, 1.0, 0.0]];
        let shift = 37.0;
        let drawn = |yaw: f64, pitch: f64, q: [f64; 2]| {
            let (sn, cs) = (0.25 * (yaw + std::f64::consts::PI)).sin_cos();
            let p = [cs * q[0] - sn * q[1], sn * q[0] + cs * q[1] + SKY_Y + SKY_Z * pitch.sin(), SKY_Z, 1.0];
            let c: [f64; 4] = std::array::from_fn(|r| (0..4).map(|k| vs[r][k] * p[k]).sum());
            [c[0] / c[3], c[1] / c[3] - shift]
        };
        let (yaw, pitch, dyaw, dpitch) = (2.9, -0.3, 0.45, 0.2);
        let m = sky_correction(&vs, shift, pitch, dyaw, dpitch).expect("a correction");
        for q in [[0.0, 0.0], [64000.0, -20000.0], [-90000.0, 150000.0], [120000.0, 120000.0]] {
            let s = drawn(yaw, pitch, q);
            let want = drawn(yaw + dyaw, pitch + dpitch, q);
            let got: [f64; 4] = std::array::from_fn(|r| m[r][0] * s[0] + m[r][1] * s[1] + m[r][3]);
            assert!((got[0] - want[0]).abs() < 1e-6 && (got[1] - want[1]).abs() < 1e-6, "{q:?}: {got:?} vs {want:?}");
        }
        assert!(sky_correction(&vs, shift, pitch, 0.0, 0.0).is_none());
    }
}

#[test]
fn prepared_correction_matches_original_product() {
    let view = compose(&I3, [1., 2., 3.]);
    let delta = compose(&I3, [2., 3., 5.]);
    let model = compose(&I3, [4., 5., 6.]);
    let inv = invert(&model).unwrap();
    let screen = compose(&I3, [0., -2., 4.]);
    let vi = invert(&view).unwrap();
    let si = invert(&screen).unwrap();
    let prefix = mul4(&mul4(&screen, &delta), &view);
    let suffix = mul4(&inv, &mul4(&vi, &si));
    for i in 0..=16 {
        let m = interp_matrix(&I4, &model, i as f64 / 16.);
        let inner = mul4(&delta, &mul4(&view, &mul4(&mul4(&m, &inv), &vi)));
        assert_eq!(mul4(&mul4(&prefix, &m), &suffix), mul4(&mul4(&screen, &inner), &si));
    }
}
