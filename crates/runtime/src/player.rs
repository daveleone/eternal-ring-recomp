//! Modern controls for the player's update (0x00119FE0), which reads the pad,
//! walks and turns the camera once per frame. The game has no analog
//! controls: mouse and right-stick look turn the camera directly, and WASD or
//! the left stick hold whatever its key config walks and strafes with. The
//! hook runs before the update, so the game still moves the player, clamps
//! the view and ignores all of it outside its own control (menus, events).

use crate::mem::Memory;
use crate::sif::pad::{PRESSURE_ORDER, button};
use crate::{Ctx, Runtime};
use std::f32::consts::{PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

mod character {
    const BASE: u32 = 0x001F_F390;
    /// Counted down at the update's start; the pad is read only at 0.
    pub const BUSY: u32 = BASE + 364;
    /// Non-zero: the update hands over to a scripted move (0x0011CB58).
    pub const SCRIPTED: u32 = BASE + 368;
    /// The key config's button masks (set by 0x00119C08), in [`super::Key`] order.
    pub const KEYS: u32 = BASE + 372;
    /// 2 when the pad reports pressures: then movement follows them.
    pub const PAD_MODE: u32 = BASE + 424;
}

mod camera {
    /// Radians, kept within ±[`super::PITCH_LIMIT`].
    pub const PITCH: u32 = 0x001F_F350;
    /// Radians, kept within ±π.
    pub const YAW: u32 = 0x001F_F354;
}

/// Non-zero while a message or an event holds the player.
const EVENT: u32 = 0x001F_FAA4;
/// Non-zero while the in-game pause / inventory menu is open (`0x001F_F890 + 620`).
const MENU_OPEN: u32 = 0x001F_FAFC;
/// Non-zero while a subscreen (Magic Lab, Save/Load) is active (`0x001F_F890 + 621`).
const SUBSCREEN: u32 = 0x001F_FAFD;
/// Equipped Magic Ring slot index (`0..=4`, `0x001F_F890 + 609`).
const RING_INDEX: u32 = 0x001F_FAF1;
/// Five equipped Magic Ring slot IDs (`0x001F_F890 + 610..615`).
const RING_SLOTS: u32 = 0x001F_FAF2;
/// Pointer to the Magic Ring table (`gp - 21140`), 256 bytes per ring entry.
const RING_TABLE_PTR: u32 = 0x0035_B8DC;
/// The buttons held this frame (`gp - 21320`), as the update reads them.
const HELD: u32 = 0x0035_B828;
/// Newly pressed buttons this frame (`gp - 21316`).
const PRESSED: u32 = 0x0035_B82C;
/// The game's copy of the pad's pressure bytes, in [`PRESSURE_ORDER`].
const PRESSURES: u32 = 0x001F_6598;
const PRESSURE_MODE: u32 = 2;
/// Vblanks without an active gameplay update before `in_gameplay` clears.
const GAMEPLAY_STALE_VBLANKS: u8 = 3;

pub(crate) const PITCH_LIMIT: f32 = 1.0;
/// Pitch grows looking up (L2 in the default key config).
const LOOK_UP: f32 = 1.0;
/// Longer between updates and the game was elsewhere: look moved meanwhile is dropped.
const STALE: Duration = Duration::from_millis(250);
/// Turning by stick never jumps further than this in one update.
const MAX_STEP: Duration = Duration::from_millis(50);
const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);
/// How much of the previous update's turn rate the next one keeps, so the
/// culling guard does not flicker while turning unevenly.
const TURN_RATE_DECAY: f32 = 0.5;

/// The key config's masks, by what they do.
#[derive(Debug, Clone, Copy)]
enum Key {
    Forward,
    Back,
    StrafeLeft = 4,
    StrafeRight = 6,
}

/// Look state kept under one lock so `take` -> `in_flight` transitions,
/// `peek_look`, and `ack_tick` never observe a torn half-consumed state.
#[derive(Debug, Default)]
struct LookState {
    /// Look not applied yet: (yaw, pitch) in radians.
    look: (f32, f32),
    /// (yaw, pitch) in radians per second.
    turn: (f32, f32),
    /// Look applied by updates whose frame has not been published to the interpolator yet.
    in_flight: (f32, f32),
    /// Timestamp of the last player update.
    updated_at: Option<Instant>,
    /// Look given now lands at the next update (3D gameplay, the player in control).
    active: bool,
}

/// One source of modern input (keyboard and mouse, a gamepad), set from any
/// thread. Yaw grows turning right, pitch looking up.
#[derive(Debug, Default)]
pub struct Steering {
    look_state: Mutex<LookState>,
    /// (forward, right), each within -1..=1.
    walk: AtomicU64,
    /// Queued Magic Ring cycle steps (`+1` next, `-1` previous, from mouse wheel).
    ring_cycle: AtomicI32,
    /// (yaw, pitch) the last update turned the camera by, as the game stores them.
    applied: AtomicU64,
    /// `f32` bits: radians per update, decaying.
    turn_rate: AtomicU32,
}

impl Steering {
    fn lock_look(&self) -> MutexGuard<'_, LookState> {
        self.look_state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Turns the view by this much at the next update.
    pub fn look(&self, yaw: f32, pitch: f32) {
        let mut s = self.lock_look();
        s.look.0 += yaw;
        s.look.1 += pitch;
    }

    /// Keeps turning the view at this rate.
    pub fn set_turn(&self, yaw: f32, pitch: f32) {
        self.lock_look().turn = (yaw, pitch);
    }

    pub fn set_walk(&self, forward: f32, right: f32) {
        self.walk.store(pack(forward, right), Ordering::Relaxed);
    }

    /// Requests switching to the next (`+1`) or previous (`-1`) equipped Magic Ring.
    pub fn cycle_ring(&self, delta: i32) {
        if delta != 0 {
            self.ring_cycle.fetch_add(delta.signum(), Ordering::Relaxed);
        }
    }

    pub fn stop(&self) {
        {
            let mut s = self.lock_look();
            s.look = (0.0, 0.0);
            s.turn = (0.0, 0.0);
        }
        self.walk.store(0, Ordering::Relaxed);
        self.ring_cycle.store(0, Ordering::Relaxed);
    }

    /// The turn the next update will apply if it came now, as the game stores
    /// it (pitch grows looking up): look not consumed yet, look already applied
    /// by an update whose frame is not shown yet, and the stick's rate since the
    /// last update. Zero when look would be dropped (menus, events, no gameplay).
    pub fn peek_look(&self) -> (f32, f32) {
        self.peek_look_at(Instant::now())
    }

    fn peek_look_at(&self, now: Instant) -> (f32, f32) {
        let s = self.lock_look();
        if !s.active {
            return (0.0, 0.0);
        }
        let Some(since) = s.updated_at.map(|at| now.saturating_duration_since(at)).filter(|&d| d < STALE) else {
            return (0.0, 0.0);
        };
        let dt = since.min(MAX_STEP).as_secs_f32();
        let (yaw, pitch) = s.look;
        let (turn_yaw, turn_pitch) = s.turn;
        let (fly_yaw, fly_pitch) = s.in_flight;
        (fly_yaw + yaw + turn_yaw * dt, fly_pitch + LOOK_UP * (pitch + turn_pitch * dt))
    }

    /// (yaw, pitch) the last update turned the camera by; zero if it did not.
    pub fn last_applied_look(&self) -> (f32, f32) {
        unpack(self.applied.load(Ordering::Relaxed))
    }

    /// How fast this source is turning the camera, in radians per update.
    pub fn turn_rate_rad_per_tick(&self) -> f32 {
        f32::from_bits(self.turn_rate.load(Ordering::Relaxed))
    }

    /// When the last update ran, if any has.
    pub fn last_update(&self) -> Option<Instant> {
        self.lock_look().updated_at
    }

    /// Atomically moves pending look into `in_flight` (when `in_control`) and
    /// records the update timestamp, eliminating any torn `(look=0, in_flight=0)` window.
    fn consume_and_publish(&self, now: Instant, dt: f32, fresh: bool, in_control: bool) -> (f32, f32) {
        let (own_yaw, own_pitch) = {
            let mut s = self.lock_look();
            let (yaw, pitch) = std::mem::replace(&mut s.look, (0.0, 0.0));
            let (turn_yaw, turn_pitch) = s.turn;
            let (mut own_yaw, mut own_pitch) = (turn_yaw * dt, turn_pitch * dt);
            if fresh {
                own_yaw += yaw;
                own_pitch += pitch;
            }
            let applied = if in_control { (own_yaw, LOOK_UP * own_pitch) } else { (0.0, 0.0) };
            s.in_flight.0 += applied.0;
            s.in_flight.1 += applied.1;
            s.updated_at = Some(now);
            s.active = in_control;
            (own_yaw, own_pitch)
        };
        let applied = if in_control { (own_yaw, LOOK_UP * own_pitch) } else { (0.0, 0.0) };
        self.applied.store(pack(applied.0, applied.1), Ordering::Relaxed);
        let rate = applied.0.hypot(applied.1);
        let rate = rate.max(self.turn_rate_rad_per_tick() * TURN_RATE_DECAY);
        let rate = if rate.is_finite() && rate > 1e-6 { rate } else { 0.0 };
        self.turn_rate.store(rate.to_bits(), Ordering::Relaxed);
        (own_yaw, own_pitch)
    }

    fn take_ring_cycle(&self) -> i32 {
        self.ring_cycle.swap(0, Ordering::Relaxed)
    }
}

fn pack(a: f32, b: f32) -> u64 {
    u64::from(a.to_bits()) | u64::from(b.to_bits()) << 32
}

fn unpack(v: u64) -> (f32, f32) {
    (f32::from_bits(v as u32), f32::from_bits((v >> 32) as u32))
}

#[derive(Debug, Default)]
pub struct Player {
    sources: Vec<Arc<Steering>>,
    last_update: Option<Instant>,
    /// True while the player is actively exploring/fighting in 3D (not in menus/dialogs/title).
    in_gameplay: Arc<AtomicBool>,
    gameplay_ttl: u8,
}

impl Player {
    pub fn connect(&mut self, source: Arc<Steering>) {
        self.sources.push(source);
    }

    /// Shared flag telling the window layer whether 3D gameplay is currently active.
    pub fn set_in_gameplay(&mut self, flag: Arc<AtomicBool>) {
        self.in_gameplay = flag;
    }

    /// Called at every vblank; clears `in_gameplay` once `player_update` stops running.
    pub fn vblank(&mut self) {
        if self.gameplay_ttl > 0 {
            self.gameplay_ttl -= 1;
        }
        if self.gameplay_ttl == 0 {
            self.in_gameplay.store(false, Ordering::Relaxed);
            for s in &self.sources {
                s.lock_look().active = false;
            }
        }
    }

    /// Whether 3D gameplay is active (the player's update runs, no menu or event).
    pub fn in_gameplay(&self) -> bool {
        self.in_gameplay.load(Ordering::Relaxed)
    }

    /// What all sources turned the camera by at the last update, as the game stores it.
    pub fn last_applied_look(&self) -> (f32, f32) {
        self.sources.iter().map(|s| s.last_applied_look()).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1))
    }

    /// How fast all sources together are turning the camera, in radians per update.
    pub fn turn_rate_rad_per_tick(&self) -> f32 {
        self.sources.iter().map(|s| s.turn_rate_rad_per_tick()).sum()
    }

    /// The frame holding every update so far has been published to the
    /// interpolator: [`Steering::peek_look`] stops counting what they applied.
    pub fn ack_tick(&self) {
        for s in &self.sources {
            s.lock_look().in_flight = (0.0, 0.0);
        }
    }

    /// Summed [`Steering::peek_look`] across all connected sources.
    pub fn peek_look(&self) -> (f32, f32) {
        self.sources.iter().fold((0.0, 0.0), |acc, s| {
            let (y, p) = s.peek_look();
            (acc.0 + y, acc.1 + p)
        })
    }

    #[cfg(test)]
    fn take(&mut self, since: Option<Duration>) -> Steer {
        self.take_at(Instant::now(), since, true)
    }

    /// All sources together, for an update `since` the previous one.
    fn take_at(&mut self, now: Instant, since: Option<Duration>, in_control: bool) -> Steer {
        let fresh = since.filter(|&d| d < STALE);
        let dt = fresh.unwrap_or(FRAME).min(MAX_STEP).as_secs_f32();
        let mut steer = Steer::default();
        for s in &self.sources {
            let (own_yaw, own_pitch) = s.consume_and_publish(now, dt, fresh.is_some(), in_control);
            let ring_cycle = s.take_ring_cycle();
            if fresh.is_some() {
                steer.ring_cycle = steer.ring_cycle.saturating_add(ring_cycle);
            }
            steer.yaw += own_yaw;
            steer.pitch += own_pitch;
            let (forward, right) = unpack(s.walk.load(Ordering::Relaxed));
            steer.forward = furthest(steer.forward, forward);
            steer.right = furthest(steer.right, right);
        }
        steer
    }
}

fn furthest(a: f32, b: f32) -> f32 {
    if b.abs() > a.abs() { b } else { a }
}

/// The `player_update` hook.
pub fn update(_: &mut Ctx, rt: &mut Runtime) {
    let now = Instant::now();
    let since = rt.player.last_update.replace(now).map(|last| now - last);
    let pc_menu_open = rt.pause_menu.as_ref().is_some_and(|p| p.is_menu_open());
    let active_3d = !pc_menu_open
        && rt.mem.read8(EVENT) == 0
        && rt.mem.read8(MENU_OPEN) == 0
        && rt.mem.read8(SUBSCREEN) == 0
        && rt.mem.read16(character::SCRIPTED) == 0;
    if active_3d {
        rt.player.gameplay_ttl = GAMEPLAY_STALE_VBLANKS;
        rt.player.in_gameplay.store(true, Ordering::Relaxed);
    } else {
        rt.player.gameplay_ttl = 0;
        rt.player.in_gameplay.store(false, Ordering::Relaxed);
    }
    let in_control = active_3d && rt.mem.read32(character::BUSY) <= 1;
    let steer = rt.player.take_at(now, since, in_control);
    if in_control {
        steer.apply(&mut rt.mem);
    }
}

/// What one update gets: look in radians, walking within -1..=1, ring scroll delta.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Steer {
    yaw: f32,
    pitch: f32,
    forward: f32,
    right: f32,
    ring_cycle: i32,
}

impl Steer {
    /// Returns whether the player is in control, so the update reads the pad.
    fn apply(self, mem: &mut Memory) -> bool {
        // As the update itself: BUSY reaches 0 before it reads the pad.
        let in_control = mem.read8(EVENT) == 0
            && mem.read8(MENU_OPEN) == 0
            && mem.read8(SUBSCREEN) == 0
            && mem.read16(character::SCRIPTED) == 0
            && mem.read32(character::BUSY) <= 1;
        if !in_control {
            return false;
        }
        if self.ring_cycle != 0 {
            apply_ring_cycle(mem, self.ring_cycle.signum());
        }
        if self.yaw != 0.0 || self.pitch != 0.0 {
            let pitch = f32::from_bits(mem.read32(camera::PITCH)) + LOOK_UP * self.pitch;
            mem.write32(camera::PITCH, pitch.clamp(-PITCH_LIMIT, PITCH_LIMIT).to_bits());
            mem.write32(camera::YAW, wrap(f32::from_bits(mem.read32(camera::YAW)) + self.yaw).to_bits());
        }
        let keys = std::array::from_fn(|i| mem.read32(character::KEYS + 4 * i as u32) as u16);
        let held = walk_buttons(self.forward, self.right, &keys);
        if held == 0 {
            return true;
        }
        mem.write32(HELD, mem.read32(HELD) | u32::from(held));
        if mem.read32(character::PAD_MODE) == PRESSURE_MODE {
            for (i, &b) in PRESSURE_ORDER.iter().enumerate() {
                if held & b != 0 {
                    mem.write8(PRESSURES + i as u32, 0xFF);
                }
            }
        }
        true
    }
}

/// Cycles to the next (`dir > 0`) or previous (`dir < 0`) occupied Magic Ring
/// slot by feeding `button::CIRCLE` into `f_00119FE0`'s native ring-switch path
/// so its SFX and HUD animation play identically.
fn apply_ring_cycle(mem: &mut Memory, dir: i32) {
    if dir < 0 {
        let table = mem.read32(RING_TABLE_PTR);
        if table != 0 {
            let cur = usize::from(mem.read8(RING_INDEX)) % 5;
            for step in 1..5 {
                let candidate = (cur + 5 - step) % 5;
                let slot_id = u32::from(mem.read8(RING_SLOTS + candidate as u32));
                if mem.read8(table.wrapping_add(slot_id << 8)) != 0xFF {
                    // Position `RING_INDEX` one slot before `candidate` so the
                    // game's `+1` loop lands directly on `candidate`.
                    mem.write8(RING_INDEX, ((candidate + 4) % 5) as u8);
                    break;
                }
            }
        }
    }
    mem.write32(HELD, mem.read32(HELD) | u32::from(button::CIRCLE));
    mem.write32(PRESSED, mem.read32(PRESSED) | u32::from(button::CIRCLE));
}

/// A game menu or subscreen (Magic Lab, Save/Load) is open.
pub fn menu_open(mem: &Memory) -> bool {
    mem.read8(MENU_OPEN) != 0 || mem.read8(SUBSCREEN) != 0
}

/// Into -π..=π, as the update keeps it.
fn wrap(yaw: f32) -> f32 {
    if yaw > PI {
        yaw - TAU
    } else if yaw < -PI {
        yaw + TAU
    } else {
        yaw
    }
}

/// The buttons that walk this way, in eight directions as on a D-pad.
fn walk_buttons(forward: f32, right: f32, keys: &[u16; 8]) -> u16 {
    // sin 22.5°: further off an axis than this and it counts.
    let threshold = forward.hypot(right) * 0.382_683_43;
    let mut held = 0;
    for (amount, positive, negative) in [(forward, Key::Forward, Key::Back), (right, Key::StrafeRight, Key::StrafeLeft)]
    {
        if amount.abs() > threshold {
            held |= keys[if amount > 0.0 { positive } else { negative } as usize];
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sif::pad::button::*;
    use crate::{Ctx, Runtime};

    /// The default key config.
    const KEYS: [u16; 8] = [UP, DOWN, LEFT, RIGHT, L1, L2, R1, R2];

    fn mem() -> Memory {
        let mut mem = Memory::new();
        for (i, k) in KEYS.iter().enumerate() {
            mem.write32(character::KEYS + 4 * i as u32, u32::from(*k));
        }
        mem
    }

    fn angles(mem: &Memory) -> (f32, f32) {
        (f32::from_bits(mem.read32(camera::YAW)), f32::from_bits(mem.read32(camera::PITCH)))
    }

    #[test]
    fn walking_presses_the_key_config_in_eight_directions() {
        assert_eq!(walk_buttons(0.0, 0.0, &KEYS), 0);
        assert_eq!(walk_buttons(1.0, 0.0, &KEYS), UP);
        assert_eq!(walk_buttons(-0.3, 0.0, &KEYS), DOWN);
        assert_eq!(walk_buttons(0.0, -1.0, &KEYS), L1);
        assert_eq!(walk_buttons(0.7, 0.7, &KEYS), UP | R1);
        assert_eq!(walk_buttons(-0.7, -0.7, &KEYS), DOWN | L1);
        // Mostly forward, a little right: still straight ahead.
        assert_eq!(walk_buttons(0.9, 0.3, &KEYS), UP);
        // Another config strafes with the D-pad.
        let pad_strafe = [UP, DOWN, L1, R1, LEFT, L2, RIGHT, R2];
        assert_eq!(walk_buttons(0.0, 1.0, &pad_strafe), RIGHT);
    }

    #[test]
    fn look_turns_the_camera_within_the_games_limits() {
        let mut mem = mem();
        mem.write32(camera::YAW, 3.0f32.to_bits());
        mem.write32(camera::PITCH, 0.9f32.to_bits());
        Steer { yaw: 0.5, pitch: 0.5, ..Steer::default() }.apply(&mut mem);
        let (yaw, pitch) = angles(&mem);
        assert!((yaw - (3.5 - TAU)).abs() < 1e-6, "{yaw}");
        assert_eq!(pitch, PITCH_LIMIT);

        Steer { yaw: -1.0, pitch: -2.5, ..Steer::default() }.apply(&mut mem);
        let (yaw2, pitch) = angles(&mem);
        assert!((yaw2 - wrap(yaw - 1.0)).abs() < 1e-6);
        assert_eq!(pitch, -PITCH_LIMIT);
        assert_eq!(wrap(-3.5), -3.5 + TAU);
    }

    #[test]
    fn walking_adds_to_the_held_buttons() {
        let mut mem = mem();
        mem.write32(HELD, u32::from(CROSS));
        Steer { forward: 1.0, right: -1.0, ..Steer::default() }.apply(&mut mem);
        assert_eq!(mem.read32(HELD), u32::from(CROSS | UP | L1));
        assert_eq!(mem.read_bytes(PRESSURES, 12), [0; 12], "no pressures in digital mode");

        mem.write32(character::PAD_MODE, PRESSURE_MODE);
        Steer { forward: -1.0, ..Steer::default() }.apply(&mut mem);
        assert_eq!(mem.read_bytes(PRESSURES, 12), [0, 0, 0, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn nothing_changes_out_of_the_players_control() {
        let steer = Steer { yaw: 0.1, pitch: 0.1, forward: 1.0, right: 1.0, ring_cycle: 1 };
        for (at, value) in [(EVENT, 1), (MENU_OPEN, 1), (SUBSCREEN, 1), (character::SCRIPTED, 1), (character::BUSY, 2)]
        {
            let mut mem = mem();
            mem.write8(at, value);
            steer.apply(&mut mem);
            assert_eq!((angles(&mem), mem.read32(HELD)), ((0.0, 0.0), 0));
        }
        // The update counts BUSY down to 0 before reading the pad.
        let mut mem = mem();
        mem.write32(character::BUSY, 1);
        steer.apply(&mut mem);
        assert_ne!(mem.read32(HELD), 0);
    }

    #[test]
    fn ring_cycle_scrolls_forward_and_backward_over_occupied_slots() {
        let mut mem = mem();
        let table = 0x0100_0000u32;
        mem.write32(RING_TABLE_PTR, table);
        // Slots: 0 = Fire (id 1), 1 = empty (id 0 -> 0xFF), 2 = Water (id 2), 3 = empty, 4 = Wind (id 3).
        mem.write8(table, 0xFF);
        mem.write8(table + (1 << 8), 10);
        mem.write8(table + (2 << 8), 20);
        mem.write8(table + (3 << 8), 30);
        mem.write_bytes(RING_SLOTS, &[1, 0, 2, 0, 3]);
        mem.write8(RING_INDEX, 2);

        // Scroll backward from slot 2 -> skips empty slot 1 -> positions at 4 so +1 lands on slot 0.
        Steer { ring_cycle: -1, ..Steer::default() }.apply(&mut mem);
        assert_eq!(mem.read8(RING_INDEX), 4);
        assert_ne!(mem.read32(HELD) & u32::from(CIRCLE), 0);
        assert_ne!(mem.read32(PRESSED) & u32::from(CIRCLE), 0);

        // Scroll forward just triggers CIRCLE without shifting RING_INDEX.
        mem.write8(RING_INDEX, 0);
        mem.write32(HELD, 0);
        mem.write32(PRESSED, 0);
        Steer { ring_cycle: 1, ..Steer::default() }.apply(&mut mem);
        assert_eq!(mem.read8(RING_INDEX), 0);
        assert_ne!(mem.read32(HELD) & u32::from(CIRCLE), 0);
        assert_ne!(mem.read32(PRESSED) & u32::from(CIRCLE), 0);
    }

    #[test]
    fn sources_merge_and_look_is_used_once() {
        let mut player = Player::default();
        let (mouse, pad) = (Arc::new(Steering::default()), Arc::new(Steering::default()));
        player.connect(mouse.clone());
        player.connect(pad.clone());
        mouse.look(0.25, -0.5);
        mouse.look(0.25, 0.0);
        mouse.set_walk(1.0, 0.0);
        pad.set_walk(0.5, -0.8);
        pad.set_turn(2.0, 1.0);

        let step = Some(Duration::from_millis(20));
        let steer = player.take(step);
        assert!((steer.yaw - 0.54).abs() < 1e-6 && (steer.pitch - -0.48).abs() < 1e-6, "{steer:?}");
        assert_eq!((steer.forward, steer.right), (1.0, -0.8));

        let steer = player.take(step);
        assert!((steer.yaw - 0.04).abs() < 1e-6 && (steer.pitch - 0.02).abs() < 1e-6, "{steer:?}");

        pad.stop();
        mouse.stop();
        assert_eq!(player.take(step), Steer::default());
    }

    #[test]
    fn look_from_while_the_game_was_elsewhere_is_dropped() {
        let mut player = Player::default();
        let mouse = Arc::new(Steering::default());
        player.connect(mouse.clone());
        mouse.look(1.0, 1.0);
        assert_eq!(player.take(Some(Duration::from_secs(2))), Steer::default());
        mouse.look(1.0, 1.0);
        assert_eq!(player.take(None), Steer::default());

        // A long stall turns by one step at most.
        mouse.set_turn(1.0, 0.0);
        assert_eq!(player.take(Some(Duration::from_millis(200))).yaw, MAX_STEP.as_secs_f32());
    }

    fn runtime_with(source: &Arc<Steering>) -> (Ctx, Runtime) {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.player.connect(source.clone());
        (Ctx::new(), rt)
    }

    #[test]
    fn peek_look_is_zero_until_an_update_puts_the_player_in_control() {
        let mouse = Arc::new(Steering::default());
        mouse.look(0.2, 0.1);
        assert_eq!(mouse.peek_look(), (0.0, 0.0));
        assert_eq!(mouse.last_update(), None);

        let (mut ctx, mut rt) = runtime_with(&mouse);
        update(&mut ctx, &mut rt);
        // The first update drops look: there is no previous one to measure from.
        assert_eq!(mouse.last_applied_look(), (0.0, 0.0));
        assert!(mouse.last_update().is_some());
        mouse.look(0.2, 0.1);
        let (yaw, pitch) = mouse.peek_look();
        assert!((yaw - 0.2).abs() < 1e-6 && (pitch - 0.1).abs() < 1e-6, "{yaw} {pitch}");

        // A menu: look would be dropped, so none is predicted.
        rt.mem.write8(MENU_OPEN, 1);
        update(&mut ctx, &mut rt);
        assert_eq!(mouse.peek_look(), (0.0, 0.0));
        assert_eq!(mouse.last_applied_look(), (0.0, 0.0));
    }

    #[test]
    fn applied_look_stays_in_flight_until_the_frame_is_published() {
        let mouse = Arc::new(Steering::default());
        let (mut ctx, mut rt) = runtime_with(&mouse);
        update(&mut ctx, &mut rt);
        mouse.look(0.3, -0.1);
        update(&mut ctx, &mut rt);
        let applied = mouse.last_applied_look();
        assert!((applied.0 - 0.3).abs() < 1e-6 && (applied.1 - -0.1).abs() < 1e-6, "{applied:?}");
        assert_eq!(rt.player.last_applied_look(), applied);
        assert!((angles(&rt.mem).0 - 0.3).abs() < 1e-6);
        // Applied, but the frame showing it is not out yet.
        assert_eq!(mouse.peek_look(), applied);
        mouse.look(0.05, 0.0);
        assert!((mouse.peek_look().0 - 0.35).abs() < 1e-6);
        rt.player.ack_tick();
        assert!((mouse.peek_look().0 - 0.05).abs() < 1e-6);
    }

    #[test]
    fn stick_turning_is_extrapolated_since_the_last_update_and_bounded() {
        let pad = Arc::new(Steering::default());
        let (mut ctx, mut rt) = runtime_with(&pad);
        update(&mut ctx, &mut rt);
        rt.player.ack_tick();
        pad.set_turn(2.0, 0.0);
        let at = pad.last_update().unwrap();
        let (yaw, _) = pad.peek_look_at(at + Duration::from_millis(10));
        assert!((yaw - 0.02).abs() < 1e-5, "{yaw}");
        let (yaw, _) = pad.peek_look_at(at + Duration::from_millis(200));
        assert!((yaw - 2.0 * MAX_STEP.as_secs_f32()).abs() < 1e-5, "{yaw}");
        // Long enough and the next update drops it all.
        assert_eq!(pad.peek_look_at(at + STALE), (0.0, 0.0));
    }

    #[test]
    fn turn_rate_follows_applied_look_and_decays() {
        let mouse = Arc::new(Steering::default());
        let (mut ctx, mut rt) = runtime_with(&mouse);
        update(&mut ctx, &mut rt);
        assert_eq!(rt.player.turn_rate_rad_per_tick(), 0.0);
        mouse.look(0.3, 0.4);
        update(&mut ctx, &mut rt);
        assert!((mouse.turn_rate_rad_per_tick() - 0.5).abs() < 1e-6);
        update(&mut ctx, &mut rt);
        assert!((rt.player.turn_rate_rad_per_tick() - 0.25).abs() < 1e-6);
        for _ in 0..40 {
            update(&mut ctx, &mut rt);
        }
        assert_eq!(rt.player.turn_rate_rad_per_tick(), 0.0);
    }
}
