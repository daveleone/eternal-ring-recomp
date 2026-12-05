//! Modern controls for the player's update (0x00119FE0), which reads the pad,
//! walks and turns the camera once per frame. The game has no analog
//! controls: mouse and right-stick look turn the camera directly, and WASD or
//! the left stick hold whatever its key config walks and strafes with. The
//! hook runs before the update, so the game still moves the player, clamps
//! the view and ignores all of it outside its own control (menus, events).

use crate::mem::Memory;
use crate::sif::pad::PRESSURE_ORDER;
use crate::{Ctx, Runtime};
use std::f32::consts::{PI, TAU};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
/// The buttons held this frame (`gp - 21320`), as the update reads them.
const HELD: u32 = 0x0035_B828;
/// The game's copy of the pad's pressure bytes, in [`PRESSURE_ORDER`].
const PRESSURES: u32 = 0x001F_6598;
const PRESSURE_MODE: u32 = 2;

const PITCH_LIMIT: f32 = 1.0;
/// Pitch grows looking up (L2 in the default key config).
const LOOK_UP: f32 = 1.0;
/// Longer between updates and the game was elsewhere: look moved meanwhile is dropped.
const STALE: Duration = Duration::from_millis(250);
/// Turning by stick never jumps further than this in one update.
const MAX_STEP: Duration = Duration::from_millis(50);
const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);

/// The key config's masks, by what they do.
#[derive(Debug, Clone, Copy)]
enum Key {
    Forward,
    Back,
    StrafeLeft = 4,
    StrafeRight = 6,
}

/// One source of modern input (keyboard and mouse, a gamepad), set from any
/// thread. Yaw grows turning right, pitch looking up.
#[derive(Debug, Default)]
pub struct Steering {
    /// Look not applied yet: (yaw, pitch) in radians.
    look: AtomicU64,
    /// (yaw, pitch) in radians per second.
    turn: AtomicU64,
    /// (forward, right), each within -1..=1.
    walk: AtomicU64,
}

impl Steering {
    /// Turns the view by this much at the next update.
    pub fn look(&self, yaw: f32, pitch: f32) {
        let _ = self.look.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            let (y, p) = unpack(v);
            Some(pack(y + yaw, p + pitch))
        });
    }

    /// Keeps turning the view at this rate.
    pub fn set_turn(&self, yaw: f32, pitch: f32) {
        self.turn.store(pack(yaw, pitch), Ordering::Relaxed);
    }

    pub fn set_walk(&self, forward: f32, right: f32) {
        self.walk.store(pack(forward, right), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        for v in [&self.look, &self.turn, &self.walk] {
            v.store(0, Ordering::Relaxed);
        }
    }

    fn take_look(&self) -> (f32, f32) {
        unpack(self.look.swap(0, Ordering::Relaxed))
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
}

impl Player {
    pub fn connect(&mut self, source: Arc<Steering>) {
        self.sources.push(source);
    }

    /// All sources together, for an update `since` the previous one.
    fn take(&mut self, since: Option<Duration>) -> Steer {
        let fresh = since.filter(|&d| d < STALE);
        let dt = fresh.unwrap_or(FRAME).min(MAX_STEP).as_secs_f32();
        let mut steer = Steer::default();
        for s in &self.sources {
            let (yaw, pitch) = s.take_look();
            let (turn_yaw, turn_pitch) = unpack(s.turn.load(Ordering::Relaxed));
            if fresh.is_some() {
                steer.yaw += yaw;
                steer.pitch += pitch;
            }
            steer.yaw += turn_yaw * dt;
            steer.pitch += turn_pitch * dt;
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
    let steer = rt.player.take(since);
    if !rt.pause_menu.as_ref().is_some_and(|p| p.is_menu_open()) {
        steer.apply(&mut rt.mem);
    }
}

/// What one update gets: look in radians, walking within -1..=1.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Steer {
    yaw: f32,
    pitch: f32,
    forward: f32,
    right: f32,
}

impl Steer {
    fn apply(self, mem: &mut Memory) {
        // As the update itself: BUSY reaches 0 before it reads the pad.
        let in_control =
            mem.read8(EVENT) == 0 && mem.read16(character::SCRIPTED) == 0 && mem.read32(character::BUSY) <= 1;
        if !in_control {
            return;
        }
        if self.yaw != 0.0 || self.pitch != 0.0 {
            let pitch = f32::from_bits(mem.read32(camera::PITCH)) + LOOK_UP * self.pitch;
            mem.write32(camera::PITCH, pitch.clamp(-PITCH_LIMIT, PITCH_LIMIT).to_bits());
            mem.write32(camera::YAW, wrap(f32::from_bits(mem.read32(camera::YAW)) + self.yaw).to_bits());
        }
        let keys = std::array::from_fn(|i| mem.read32(character::KEYS + 4 * i as u32) as u16);
        let held = walk_buttons(self.forward, self.right, &keys);
        if held == 0 {
            return;
        }
        mem.write32(HELD, mem.read32(HELD) | u32::from(held));
        if mem.read32(character::PAD_MODE) == PRESSURE_MODE {
            for (i, &b) in PRESSURE_ORDER.iter().enumerate() {
                if held & b != 0 {
                    mem.write8(PRESSURES + i as u32, 0xFF);
                }
            }
        }
    }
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
        let steer = Steer { yaw: 0.1, pitch: 0.1, forward: 1.0, right: 1.0 };
        for (at, value) in [(EVENT, 1), (character::SCRIPTED, 1), (character::BUSY, 2)] {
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
}
