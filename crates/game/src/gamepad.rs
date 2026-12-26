//! Gamepads, read through gilrs on a thread of their own. The last one used
//! drives the controller; other devices Windows lists as game controllers
//! (wheels, pedals, virtual joysticks) are left alone. With modern controls
//! its sticks also walk and look around (see `controls`), as the settings tune
//! them, and it rumbles as the game drives the DualShock 2's motors.

use crate::config::{ControlsConfig, SharedConfig};
use gilrs::ff::{self, BaseEffect, BaseEffectType, Effect, EffectBuilder};
use gilrs::{Axis, Button, Event, EventType, Gamepad, GamepadId, Gilrs, MappingSource};
use runtime::player::Steering;
use runtime::prompts::ActiveInput;
use runtime::sif::pad::{self, Input, Motors, State, button};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Radians per second with the right stick all the way at sensitivity 1: (yaw, pitch).
const LOOK_SPEED: (f32, f32) = (3.0, 2.0);
/// How far a stick must go for its gamepad to take over: more than one that
/// drifts or rests off its middle.
const WAKE: f32 = 0.5;
/// How soon a change of settings reaches a stick held still.
const POLL: Duration = Duration::from_millis(250);
/// How soon the motors follow the game on a gamepad that can rumble.
const RUMBLE_POLL: Duration = Duration::from_millis(16);
/// gilrs's force-feedback tick, with a margin.
const FF_TICK: Duration = Duration::from_millis(60);
/// How long [`Rumble::stop`] waits for the gamepad thread to let go.
const STOP_WAIT: Duration = Duration::from_millis(200);

const BUTTONS: [(Button, u16); 16] = [
    (Button::Select, button::SELECT),
    (Button::LeftThumb, button::L3),
    (Button::RightThumb, button::R3),
    (Button::Start, button::START),
    (Button::DPadUp, button::UP),
    (Button::DPadRight, button::RIGHT),
    (Button::DPadDown, button::DOWN),
    (Button::DPadLeft, button::LEFT),
    (Button::LeftTrigger2, button::L2),
    (Button::RightTrigger2, button::R2),
    (Button::LeftTrigger, button::L1),
    (Button::RightTrigger, button::R1),
    (Button::North, button::TRIANGLE),
    (Button::East, button::CIRCLE),
    (Button::South, button::CROSS),
    (Button::West, button::SQUARE),
];

/// What the rest of the game shares with the gamepad thread.
#[derive(Debug, Clone)]
pub struct Gamepads {
    pub input: Arc<Input>,
    pub menu_input: Arc<Input>,
    pub steering: Arc<Steering>,
    pub rumble: Arc<Rumble>,
}

impl Gamepads {
    /// Lets go of everything the gamepad held.
    fn release(&self) {
        self.input.set(State::default());
        self.menu_input.set(State::default());
        self.steering.stop();
    }
}

/// The motors as the game sets them, and what keeps the gamepad still anyway.
#[derive(Debug)]
pub struct Rumble {
    motors: Arc<pad::Rumble>,
    focused: AtomicBool,
    menu_open: AtomicBool,
    quit: AtomicBool,
    /// Whether a gamepad is vibrating, for [`Rumble::stop`] to wait on.
    playing: Mutex<bool>,
    stopped: Condvar,
}

impl Default for Rumble {
    fn default() -> Self {
        Rumble {
            motors: Arc::default(),
            focused: AtomicBool::new(true),
            menu_open: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            playing: Mutex::new(false),
            stopped: Condvar::new(),
        }
    }
}

impl Rumble {
    /// Where PADMAN reports the motors.
    pub fn motors(&self) -> Arc<pad::Rumble> {
        self.motors.clone()
    }

    pub fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::Relaxed);
    }

    pub fn set_menu_open(&self, open: bool) {
        self.menu_open.store(open, Ordering::Relaxed);
    }

    /// Stops the motors for good and waits a moment for the gamepad to
    /// settle: some keep vibrating after the process is gone.
    pub fn stop(&self) {
        self.quit.store(true, Ordering::Relaxed);
        let playing = self.playing.lock().unwrap_or_else(|e| e.into_inner());
        if !*playing {
            return;
        }
        let (playing, _) =
            self.stopped.wait_timeout_while(playing, STOP_WAIT, |p| *p).unwrap_or_else(|e| e.into_inner());
        drop(playing);
        // gilrs passes the change on at its next force-feedback tick.
        std::thread::sleep(FF_TICK);
    }

    /// What the gamepad should play now.
    fn wanted(&self, enabled: bool) -> Motors {
        let allowed = enabled
            && self.focused.load(Ordering::Relaxed)
            && !self.menu_open.load(Ordering::Relaxed)
            && !self.quit.load(Ordering::Relaxed);
        if allowed { self.motors.get() } else { Motors::OFF }
    }

    fn set_playing(&self, now: bool) {
        let mut playing = self.playing.lock().unwrap_or_else(|e| e.into_inner());
        if *playing != now {
            *playing = now;
            self.stopped.notify_all();
        }
    }
}

pub fn spawn(config: Arc<SharedConfig>, active_input: Arc<ActiveInput>) -> Gamepads {
    let gamepads = Gamepads {
        input: Arc::new(Input::default()),
        menu_input: Arc::default(),
        steering: Arc::new(Steering::default()),
        rumble: Arc::new(Rumble::default()),
    };
    let shared = gamepads.clone();
    let started =
        std::thread::Builder::new().name("gamepads".into()).spawn(move || poll(&shared, &config, &active_input));
    if let Err(e) = started {
        eprintln!("[pad] no gamepads: {e}");
    }
    gamepads
}

fn poll(gamepads: &Gamepads, config: &SharedConfig, active_input: &ActiveInput) {
    let Gamepads { input, menu_input, steering, rumble } = gamepads;
    let mut gilrs = match Gilrs::new() {
        Ok(gilrs) => gilrs,
        Err(e) => {
            eprintln!("[pad] no gamepads: {e}");
            return;
        }
    };
    for (_, gamepad) in gilrs.gamepads() {
        announce("gamepad", gamepad);
    }
    let mut active = None;
    let mut vibration = Vibration::default();
    let (mut generation, mut controls) = (config.generation(), config.snapshot().controls);
    loop {
        let rumbling = controls.rumble && active.is_some_and(|id| can_rumble(&gilrs, id));
        let wait = if rumbling || vibration.is_playing() { RUMBLE_POLL } else { POLL };
        let event = gilrs.next_event_blocking(Some(wait));
        if config.generation() != generation {
            (generation, controls) = (config.generation(), config.snapshot().controls);
        }
        if let Some(Event { id, event, .. }) = event {
            match event {
                EventType::Connected => announce("gamepad connected", gilrs.gamepad(id)),
                EventType::Disconnected => {
                    eprintln!("[pad] gamepad disconnected: {}", gilrs.gamepad(id).name());
                    if active == Some(id) {
                        active = None;
                        gamepads.release();
                    }
                }
                _ if active != Some(id) => {
                    let gamepad = gilrs.gamepad(id);
                    let picked_up = match event {
                        EventType::ButtonPressed(..) => true,
                        EventType::AxisChanged(..) => pushed(sticks(gamepad)),
                        _ => false,
                    };
                    if controls.gamepad && picked_up && is_gamepad(gamepad) {
                        active = Some(id);
                    }
                }
                _ => {}
            }
        }
        if !controls.gamepad && active.take().is_some() {
            gamepads.release();
        }
        if let Some(id) = active {
            let gamepad = gilrs.gamepad(id);
            let mut pad_state = state(gamepad, controls.stick_deadzone);
            // Physical navigation remains stable while bindings are being changed.
            menu_input.set(pad_state);
            pad_state.buttons = controls
                .pad_buttons
                .iter()
                .enumerate()
                .fold(0, |bits, (i, &mapped)| if pad_state.buttons & (1 << i) != 0 { bits | mapped } else { bits });
            input.set(pad_state);
            let moved = steer(steering, gamepad, &controls);
            if pad_state.buttons != 0 || moved {
                active_input.report_gamepad();
            }
        }
        // Only the active gamepad rumbles; switching away stops the last one.
        let target = active.filter(|&id| can_rumble(&gilrs, id)).map(|id| (id, rumble.wanted(controls.rumble)));
        vibration.play(&mut gilrs, target);
        rumble.set_playing(vibration.is_playing());
    }
}

fn announce(what: &str, gamepad: Gamepad) {
    let ignored = if is_gamepad(gamepad) { "" } else { " (ignored: its layout is unknown)" };
    eprintln!("[pad] {what}: {}{ignored}", gamepad.name());
}

/// Whether what gilrs calls its sticks and buttons are really those. Windows
/// also lists wheels, pedals and virtual joysticks, whose axes gilrs numbers
/// as sticks unless it knows the device; one resting at its end would be a
/// stick held all the way.
fn is_gamepad(gamepad: Gamepad) -> bool {
    // gilrs gives a nil UUID to those Windows itself maps as gamepads.
    !cfg!(windows) || gamepad.mapping_source() == MappingSource::SdlMappings || gamepad.uuid() == [0; 16]
}

/// Whether either stick is far enough out to be the player's doing.
fn pushed(sticks: [(f32, f32); 2]) -> bool {
    sticks.iter().any(|&(x, y)| x.hypot(y) >= WAKE)
}

fn can_rumble(gilrs: &Gilrs, id: GamepadId) -> bool {
    gilrs.connected_gamepad(id).is_some_and(|g| g.is_ff_supported())
}

/// The force feedback playing on a gamepad, rebuilt only when it changes.
#[derive(Default)]
struct Vibration {
    playing: Option<(GamepadId, Motors)>,
    /// Dropping it stops the gamepad.
    effect: Option<Effect>,
}

impl Vibration {
    fn is_playing(&self) -> bool {
        self.effect.is_some()
    }

    fn play(&mut self, gilrs: &mut Gilrs, target: Option<(GamepadId, Motors)>) {
        let target = target.filter(|&(_, motors)| motors != Motors::OFF);
        if target == self.playing {
            return;
        }
        self.effect = None;
        self.playing = target;
        if let Some((id, motors)) = target {
            match effect(gilrs, id, motors) {
                Ok(effect) => self.effect = Some(effect),
                Err(e) => eprintln!("[pad] rumble: {e}"),
            }
        }
    }
}

fn effect(gilrs: &mut Gilrs, id: GamepadId, motors: Motors) -> Result<Effect, ff::Error> {
    let (strong, weak) = magnitudes(motors);
    // The default replay plays without a break, repeated forever.
    let base = |kind| BaseEffect { kind, ..BaseEffect::default() };
    let effect = EffectBuilder::new()
        .add_effect(base(BaseEffectType::Strong { magnitude: strong }))
        .add_effect(base(BaseEffectType::Weak { magnitude: weak }))
        .gamepads(&[id])
        .finish(gilrs)?;
    effect.play()?;
    Ok(effect)
}

/// The large motor is the low, strong rumble; the small one the fast, weak
/// buzz, which only knows on and off.
fn magnitudes(motors: Motors) -> (u16, u16) {
    (u16::from(motors.large) * 0x101, if motors.small { u16::MAX } else { 0 })
}

/// Left stick walks, right stick looks. Returns true when either stick is outside the deadzone.
fn steer(steering: &Steering, gamepad: Gamepad, controls: &ControlsConfig) -> bool {
    let [(right, forward), right_stick] = sticks(gamepad).map(|(x, y)| deadzone(x, y, controls.stick_deadzone));
    let moved = right != 0.0 || forward != 0.0 || right_stick.0 != 0.0 || right_stick.1 != 0.0;
    if !controls.modern {
        steering.stop();
        return moved;
    }
    steering.set_walk(forward, right);
    let (yaw, pitch) = look_rate(right_stick, controls);
    steering.set_turn(yaw, pitch);
    moved
}

/// Radial: nothing within `dead` of the middle, then the rest of the travel
/// scaled to 0..=1 in the same direction. Up is positive, as in gilrs.
fn deadzone(x: f32, y: f32, dead: f32) -> (f32, f32) {
    let length = x.hypot(y);
    if length <= dead {
        return (0.0, 0.0);
    }
    let scale = ((length - dead) / (1.0 - dead)).min(1.0) / length;
    (x * scale, y * scale)
}

/// Squared for fine aim near the middle, full speed at the edge.
fn look_rate((x, y): (f32, f32), controls: &ControlsConfig) -> (f32, f32) {
    let speed = x.hypot(y) * controls.stick_sensitivity;
    let pitch = if controls.invert_stick_y { -y } else { y };
    (x * speed * LOOK_SPEED.0, pitch * speed * LOOK_SPEED.1)
}

/// Left and right.
fn sticks(gamepad: Gamepad) -> [(f32, f32); 2] {
    [(Axis::LeftStickX, Axis::LeftStickY), (Axis::RightStickX, Axis::RightStickY)]
        .map(|(x, y)| (gamepad.value(x), gamepad.value(y)))
}

fn state(gamepad: Gamepad, dead: f32) -> State {
    let buttons = BUTTONS.iter().filter(|(b, _)| gamepad.is_pressed(*b)).fold(0, |all, (_, bit)| all | bit);
    State { buttons, sticks: pad_sticks(sticks(gamepad), dead) }
}

/// As the DualShock 2 sends them. The game's menus scroll with the left
/// stick, so one that drifts must read as centred there too.
fn pad_sticks(sticks: [(f32, f32); 2], dead: f32) -> [u8; 4] {
    let [left, right] = sticks.map(|(x, y)| deadzone(x, y, dead));
    // gilrs has up positive; the PS2 has it at 0.
    [stick(right.0), stick(-right.1), stick(left.0), stick(-left.1)]
}

fn stick(value: f32) -> u8 {
    ((value + 1.0) * 127.5).round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticks_centre_on_0x80() {
        assert_eq!([stick(-1.0), stick(0.0), stick(1.0), stick(2.0)], [0, 0x80, 0xFF, 0xFF]);
    }

    #[test]
    fn a_drifting_stick_reads_as_centred() {
        assert_eq!(pad_sticks([(0.1, -0.15), (-0.19, 0.0)], 0.2), [0x80; 4]);
        assert_eq!(pad_sticks([(0.0, 1.0), (1.0, 0.0)], 0.2), [0xFF, 0x80, 0x80, 0]);
    }

    #[test]
    fn a_stick_must_be_pushed_to_pick_a_gamepad() {
        assert!(!pushed([(0.3, -0.3), (0.0, 0.0)]), "drifting");
        assert!(pushed([(0.0, 0.0), (0.0, -0.6)]));
    }

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5
    }

    #[test]
    fn deadzone_is_radial_and_rescales() {
        let dz = |x, y| deadzone(x, y, 0.2);
        assert_eq!(dz(0.0, 0.0), (0.0, 0.0));
        assert_eq!(dz(0.15, -0.1), (0.0, 0.0));
        assert!(close(dz(1.0, 0.0), (1.0, 0.0)));
        assert!(close(dz(0.0, -0.6), (0.0, -0.5)));
        // Past the edge (square gates): clamped, direction kept.
        assert!(close(dz(1.0, 1.0), (std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2)));
    }

    #[test]
    fn deadzone_follows_the_setting() {
        assert_eq!(deadzone(0.3, 0.0, 0.4), (0.0, 0.0));
        assert!(close(deadzone(0.3, 0.0, 0.05), (0.25 / 0.95, 0.0)));
        assert!(close(deadzone(0.0, 0.7, 0.4), (0.0, 0.5)));
    }

    #[test]
    fn right_stick_looks_faster_further_out() {
        let controls = ControlsConfig::default();
        let look = |stick| look_rate(stick, &controls);
        assert_eq!(look((0.0, 0.0)), (0.0, 0.0));
        assert!(close(look((1.0, 0.0)), (LOOK_SPEED.0, 0.0)));
        assert!(close(look((0.0, -1.0)), (0.0, -LOOK_SPEED.1)));
        assert!(close(look((0.5, 0.0)), (LOOK_SPEED.0 / 4.0, 0.0)));
    }

    #[test]
    fn motors_map_to_strong_and_weak_rumble() {
        assert_eq!(magnitudes(Motors::OFF), (0, 0));
        assert_eq!(magnitudes(Motors { small: true, large: 0 }), (0, u16::MAX));
        assert_eq!(magnitudes(Motors { small: false, large: 0xFF }), (u16::MAX, 0));
        assert_eq!(magnitudes(Motors { small: true, large: 0x80 }), (0x8080, u16::MAX));
    }

    #[test]
    fn rumble_stays_still_unless_enabled_focused_and_playing() {
        let rumble = Rumble::default();
        let on = Motors { small: true, large: 0xC0 };
        rumble.motors().set(on);
        assert_eq!(rumble.wanted(true), on);
        assert_eq!(rumble.wanted(false), Motors::OFF, "turned off in the settings");
        rumble.set_focused(false);
        assert_eq!(rumble.wanted(true), Motors::OFF, "window in the background");
        rumble.set_focused(true);
        rumble.set_menu_open(true);
        assert_eq!(rumble.wanted(true), Motors::OFF, "PC Options open");
        rumble.set_menu_open(false);
        assert_eq!(rumble.wanted(true), on);
        rumble.stop();
        assert_eq!(rumble.wanted(true), Motors::OFF, "shutting down");
    }

    #[test]
    fn stop_waits_for_the_gamepad_to_let_go() {
        let rumble = Arc::new(Rumble::default());
        rumble.motors().set(Motors { small: false, large: 0xFF });
        rumble.set_playing(true);
        let thread = {
            let rumble = rumble.clone();
            std::thread::spawn(move || {
                while rumble.wanted(true) != Motors::OFF {
                    std::thread::yield_now();
                }
                rumble.set_playing(false);
            })
        };
        let start = std::time::Instant::now();
        rumble.stop();
        thread.join().unwrap();
        assert!(!*rumble.playing.lock().unwrap());
        assert!(start.elapsed() < STOP_WAIT + FF_TICK * 3);
    }

    #[test]
    fn stop_returns_at_once_when_nothing_plays() {
        let start = std::time::Instant::now();
        Rumble::default().stop();
        assert!(start.elapsed() < FF_TICK);
    }

    #[test]
    fn look_follows_sensitivity_and_inversion() {
        let controls = ControlsConfig { stick_sensitivity: 2.0, invert_stick_y: true, ..ControlsConfig::default() };
        assert!(close(look_rate((1.0, 0.0), &controls), (2.0 * LOOK_SPEED.0, 0.0)));
        assert!(close(look_rate((0.0, 1.0), &controls), (0.0, -2.0 * LOOK_SPEED.1)));
        assert!(close(look_rate((0.0, -0.5), &controls), (0.0, 0.5 * LOOK_SPEED.1)));
    }
}
