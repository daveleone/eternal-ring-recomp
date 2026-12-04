//! Gamepads, read through gilrs on a thread of their own. The last one used
//! drives the controller.

use gilrs::{Axis, Button, Event, EventType, Gamepad, Gilrs};
use runtime::sif::pad::{Input, State, button};
use std::sync::Arc;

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

pub fn spawn() -> Arc<Input> {
    let input = Arc::new(Input::default());
    let shared = input.clone();
    if let Err(e) = std::thread::Builder::new().name("gamepads".into()).spawn(move || poll(&shared)) {
        eprintln!("[pad] no gamepads: {e}");
    }
    input
}

fn poll(input: &Input) {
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
        let Some(Event { id, event, .. }) = gilrs.next_event_blocking(None) else { continue };
        match event {
            EventType::Connected => eprintln!("[pad] gamepad connected: {}", gilrs.gamepad(id).name()),
            EventType::Disconnected => {
                eprintln!("[pad] gamepad disconnected: {}", gilrs.gamepad(id).name());
                if active == Some(id) {
                    active = None;
                    input.set(State::default());
                }
            }
            _ => active = Some(id),
        }
        if let Some(id) = active {
            input.set(state(gilrs.gamepad(id)));
        }
    }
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
}
