//! Gamepads, read through gilrs on a thread of their own. The last one used
//! drives the controller. With modern controls its sticks also walk and
//! look around (see `controls`).

use crate::controls::Settings;
use gilrs::{Axis, Button, Event, EventType, Gamepad, Gilrs};
use runtime::player::Steering;
use runtime::sif::pad::{Input, State, button};
use std::sync::Arc;
use std::time::Duration;

/// Of the stick's travel, what is ignored around the middle.
const DEADZONE: f32 = 0.2;
/// Radians per second with the right stick all the way: (yaw, pitch).
const LOOK_SPEED: (f32, f32) = (3.0, 2.0);
/// How soon a switch between modern and classic controls reaches a stick held still.
const POLL: Duration = Duration::from_millis(250);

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

pub fn spawn(settings: Arc<Settings>) -> (Arc<Input>, Arc<Steering>) {
    let input = Arc::new(Input::default());
    let steering = Arc::new(Steering::default());
    let (shared_input, shared_steering) = (input.clone(), steering.clone());
    let started = std::thread::Builder::new()
        .name("gamepads".into())
        .spawn(move || poll(&shared_input, &shared_steering, &settings));
    if let Err(e) = started {
        eprintln!("[pad] no gamepads: {e}");
    }
    (input, steering)
}

fn poll(input: &Input, steering: &Steering, settings: &Settings) {
    let mut gilrs = match Gilrs::new() {
        Ok(gilrs) => gilrs,
        Err(e) => {
            eprintln!("[pad] no gamepads: {e}");
            return;
        }
    };
    for (_, gamepad) in gilrs.gamepads() {
        eprintln!("[pad] gamepad: {}", gamepad.name());
    }
    let mut active = None;
    loop {
        if let Some(Event { id, event, .. }) = gilrs.next_event_blocking(Some(POLL)) {
            match event {
                EventType::Connected => eprintln!("[pad] gamepad connected: {}", gilrs.gamepad(id).name()),
                EventType::Disconnected => {
                    eprintln!("[pad] gamepad disconnected: {}", gilrs.gamepad(id).name());
                    if active == Some(id) {
                        active = None;
                        input.set(State::default());
                        steering.stop();
                    }
                }
                _ => active = Some(id),
            }
        }
        if let Some(id) = active {
            let gamepad = gilrs.gamepad(id);
            input.set(state(gamepad));
            steer(steering, gamepad, settings.modern());
        }
    }
}

/// Left stick walks, right stick looks.
fn steer(steering: &Steering, gamepad: Gamepad, modern: bool) {
    if !modern {
        steering.stop();
        return;
    }
    let stick = |x, y| deadzone(gamepad.value(x), gamepad.value(y));
    let (right, forward) = stick(Axis::LeftStickX, Axis::LeftStickY);
    steering.set_walk(forward, right);
    let (yaw, pitch) = look_rate(stick(Axis::RightStickX, Axis::RightStickY));
    steering.set_turn(yaw, pitch);
}

/// Radial: nothing within [`DEADZONE`] of the middle, then the rest of the
/// travel scaled to 0..=1 in the same direction. Up is positive, as in gilrs.
fn deadzone(x: f32, y: f32) -> (f32, f32) {
    let length = x.hypot(y);
    if length <= DEADZONE {
        return (0.0, 0.0);
    }
    let scale = ((length - DEADZONE) / (1.0 - DEADZONE)).min(1.0) / length;
    (x * scale, y * scale)
}

/// Squared for fine aim near the middle, full speed at the edge.
fn look_rate((x, y): (f32, f32)) -> (f32, f32) {
    let length = x.hypot(y);
    (x * length * LOOK_SPEED.0, y * length * LOOK_SPEED.1)
}

fn state(gamepad: Gamepad) -> State {
    let buttons = BUTTONS.iter().filter(|(b, _)| gamepad.is_pressed(*b)).fold(0, |all, (_, bit)| all | bit);
    // gilrs has up positive; the PS2 has it at 0.
    let x = |axis| stick(gamepad.value(axis));
    let y = |axis| stick(-gamepad.value(axis));
    State { buttons, sticks: [x(Axis::RightStickX), y(Axis::RightStickY), x(Axis::LeftStickX), y(Axis::LeftStickY)] }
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

    fn close(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5
    }

    #[test]
    fn deadzone_is_radial_and_rescales() {
        assert_eq!(deadzone(0.0, 0.0), (0.0, 0.0));
        assert_eq!(deadzone(0.15, -0.1), (0.0, 0.0));
        assert!(close(deadzone(1.0, 0.0), (1.0, 0.0)));
        assert!(close(deadzone(0.0, -0.6), (0.0, -0.5)));
        // Past the edge (square gates): clamped, direction kept.
        assert!(close(deadzone(1.0, 1.0), (std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2)));
    }

    #[test]
    fn right_stick_looks_faster_further_out() {
        assert_eq!(look_rate((0.0, 0.0)), (0.0, 0.0));
        assert!(close(look_rate((1.0, 0.0)), (LOOK_SPEED.0, 0.0)));
        assert!(close(look_rate((0.0, -1.0)), (0.0, -LOOK_SPEED.1)));
        assert!(close(look_rate((0.5, 0.0)), (LOOK_SPEED.0 / 4.0, 0.0)));
    }
}
