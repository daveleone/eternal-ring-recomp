//! Modern controls, on unless the settings say classic; F2 switches. The
//! bound keys walk and strafe and the mouse looks around once the window
//! holds it (click it; Esc or F1 lets go). On a gamepad the left stick walks
//! and the right stick looks. They steer the player directly
//! (`runtime::player`); buttons still go through the pad, so arrows, Enter, Z
//! and X work in menus as before unless rebound.

use crate::config::{Action, ControlsConfig, SharedConfig, key_label};
use runtime::player::Steering;
use runtime::sif::pad::{Input, State, button};
use std::sync::Arc;
use winit::event::MouseButton;
use winit::keyboard::KeyCode;
use winit::window::{CursorGrabMode, Window};

/// Radians of look per mouse count at sensitivity 1.
const MOUSE_RADIANS: f32 = 0.0012;

pub const CLASSIC_KEYS: &str = "arrows, Z cross, X circle, A square, S triangle, Q L1, W R1, 1 L2, 2 R2, \
                                Enter Start, Backspace Select";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Walk {
    Forward,
    Left,
    Back,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Binding {
    Button(u16),
    Walk(Walk),
}

fn action_binding(action: Action) -> Binding {
    use Binding::{Button, Walk as W};
    match action {
        Action::MoveForward => W(Walk::Forward),
        Action::MoveBack => W(Walk::Back),
        Action::StrafeLeft => W(Walk::Left),
        Action::StrafeRight => W(Walk::Right),
        Action::Cross => Button(button::CROSS),
        Action::Square => Button(button::SQUARE),
        Action::Circle => Button(button::CIRCLE),
        Action::Triangle => Button(button::TRIANGLE),
        Action::L1 => Button(button::L1),
        Action::R1 => Button(button::R1),
        Action::L2 => Button(button::L2),
        Action::R2 => Button(button::R2),
        Action::Start => Button(button::START),
        Action::Select => Button(button::SELECT),
    }
}

/// By position, so other layouts get the same shape.
fn classic_binding(code: KeyCode) -> Option<u16> {
    Some(match code {
        KeyCode::ArrowUp => button::UP,
        KeyCode::ArrowDown => button::DOWN,
        KeyCode::ArrowLeft => button::LEFT,
        KeyCode::ArrowRight => button::RIGHT,
        KeyCode::KeyZ => button::CROSS,
        KeyCode::KeyX => button::CIRCLE,
        KeyCode::KeyA => button::SQUARE,
        KeyCode::KeyS => button::TRIANGLE,
        KeyCode::KeyQ => button::L1,
        KeyCode::KeyW => button::R1,
        KeyCode::Digit1 => button::L2,
        KeyCode::Digit2 => button::R2,
        KeyCode::Enter => button::START,
        KeyCode::Backspace => button::SELECT,
        _ => return None,
    })
}

/// Menu keys that keep working with modern controls unless bound to something else.
fn menu_binding(code: KeyCode) -> Option<u16> {
    Some(match code {
        KeyCode::ArrowUp => button::UP,
        KeyCode::ArrowDown => button::DOWN,
        KeyCode::ArrowLeft => button::LEFT,
        KeyCode::ArrowRight => button::RIGHT,
        KeyCode::KeyZ | KeyCode::Space => button::CROSS,
        KeyCode::KeyX => button::CIRCLE,
        KeyCode::Enter => button::START,
        KeyCode::Backspace => button::SELECT,
        _ => return None,
    })
}

fn binding(code: KeyCode, controls: &ControlsConfig) -> Option<Binding> {
    if !controls.modern {
        return classic_binding(code).map(Binding::Button);
    }
    controls.bindings.action_for(code).map(action_binding).or_else(|| menu_binding(code).map(Binding::Button))
}

fn mouse_button(button: MouseButton) -> Option<u16> {
    match button {
        MouseButton::Left => Some(button::CROSS),
        MouseButton::Right => Some(button::SQUARE),
        _ => None,
    }
}

/// (yaw, pitch) in radians for a raw mouse movement; up looks up.
fn mouse_look(dx: f64, dy: f64, controls: &ControlsConfig) -> (f32, f32) {
    let radians = MOUSE_RADIANS * controls.mouse_sensitivity;
    let pitch = if controls.invert_mouse_y { dy } else { -dy };
    (dx as f32 * radians, pitch as f32 * radians)
}

/// (forward, right) from the walking keys held.
fn walk_axes(held: &[Walk]) -> (f32, f32) {
    let axis = |plus, minus| f32::from(i8::from(held.contains(&plus)) - i8::from(held.contains(&minus)));
    (axis(Walk::Forward, Walk::Back), axis(Walk::Right, Walk::Left))
}

pub fn describe(controls: &ControlsConfig) -> String {
    if !controls.modern {
        return format!("classic controls: {CLASSIC_KEYS}. F2 switches");
    }
    let key = |action| key_label(controls.bindings.get(action));
    format!(
        "modern controls: {}{}{}{} walk, mouse look (click to capture, Esc releases), left click or {} cross, \
         right click or {} square, {} circle, {} triangle, {} L1, {} R1, {} L2, {} R2, {} Start, {} Select, \
         arrows, Z/Space cross, X circle. F2 switches",
        key(Action::MoveForward),
        key(Action::StrafeLeft),
        key(Action::MoveBack),
        key(Action::StrafeRight),
        key(Action::Cross),
        key(Action::Square),
        key(Action::Circle),
        key(Action::Triangle),
        key(Action::L1),
        key(Action::R1),
        key(Action::L2),
        key(Action::R2),
        key(Action::Start),
        key(Action::Select),
    )
}

/// The keyboard and mouse, fed from the window's events.
pub struct Keyboard {
    config: Arc<SharedConfig>,
    /// The settings as of `generation`, so events take no lock.
    controls: ControlsConfig,
    generation: u64,
    pad: Arc<Input>,
    steering: Arc<Steering>,
    keys: u16,
    mouse: u16,
    walking: Vec<Walk>,
    captured: bool,
}

impl Keyboard {
    pub fn new(config: Arc<SharedConfig>, pad: Arc<Input>, steering: Arc<Steering>) -> Self {
        let generation = config.generation();
        let controls = config.snapshot().controls;
        Keyboard {
            config,
            controls,
            generation,
            pad,
            steering,
            keys: 0,
            mouse: 0,
            walking: Vec::new(),
            captured: false,
        }
    }

    #[allow(dead_code)]
    pub fn config(&self) -> &Arc<SharedConfig> {
        &self.config
    }

    pub fn describe(&mut self) -> String {
        self.refresh();
        describe(&self.controls)
    }

    fn refresh(&mut self) {
        let generation = self.config.generation();
        if generation != self.generation {
            self.generation = generation;
            self.controls = self.config.snapshot().controls;
        }
    }

    /// Returns false for keys the controls leave to the window.
    pub fn key(&mut self, window: &Window, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        self.refresh();
        match code {
            KeyCode::F2 if pressed && !repeat => {
                self.config.update(|c| c.controls.modern = !c.controls.modern);
                self.release(window);
                eprintln!("[window] {}", self.describe());
            }
            KeyCode::Escape | KeyCode::F1 if self.captured => self.set_captured(window, false),
            _ => match binding(code, &self.controls) {
                Some(Binding::Button(bit)) => {
                    self.keys = if pressed { self.keys | bit } else { self.keys & !bit };
                    self.send_buttons();
                }
                Some(Binding::Walk(walk)) => {
                    self.walking.retain(|&w| w != walk);
                    if pressed {
                        self.walking.push(walk);
                    }
                    let (forward, right) = walk_axes(&self.walking);
                    self.steering.set_walk(forward, right);
                }
                None => return false,
            },
        }
        true
    }

    pub fn mouse_button(&mut self, window: &Window, button: MouseButton, pressed: bool) {
        self.refresh();
        if !self.controls.modern {
            return;
        }
        if !self.captured {
            // The click that captures the mouse is not an attack.
            if pressed && button == MouseButton::Left {
                self.set_captured(window, true);
            }
            return;
        }
        if let Some(bit) = mouse_button(button) {
            self.mouse = if pressed { self.mouse | bit } else { self.mouse & !bit };
            self.send_buttons();
        }
    }

    /// Raw mouse movement, in counts.
    pub fn mouse_moved(&mut self, dx: f64, dy: f64) {
        if self.captured {
            self.refresh();
            let (yaw, pitch) = mouse_look(dx, dy, &self.controls);
            self.steering.look(yaw, pitch);
        }
    }

    /// Lets go of everything: keys let go of elsewhere would stay held.
    pub fn release(&mut self, window: &Window) {
        (self.keys, self.mouse) = (0, 0);
        self.walking.clear();
        self.send_buttons();
        self.steering.stop();
        self.set_captured(window, false);
    }

    #[allow(dead_code)]
    pub fn is_captured(&self) -> bool {
        self.captured
    }

    fn send_buttons(&self) {
        self.pad.set(State { buttons: self.keys | self.mouse, ..State::default() });
    }

    pub fn set_captured(&mut self, window: &Window, captured: bool) {
        if captured == self.captured {
            return;
        }
        let grabbed = if captured {
            // Windows can only confine the cursor; the look reads raw motion either way.
            window.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
        } else {
            window.set_cursor_grab(CursorGrabMode::None)
        };
        if let Err(e) = grabbed {
            eprintln!("[window] mouse capture: {e}");
        }
        window.set_cursor_visible(!captured);
        self.captured = captured;
        if !captured {
            self.mouse = 0;
            self.send_buttons();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn modern() -> ControlsConfig {
        ControlsConfig::default()
    }

    #[test]
    fn classic_keys_are_the_controller() {
        let controls = ControlsConfig { modern: false, ..ControlsConfig::default() };
        let classic = |code| binding(code, &controls);
        assert_eq!(classic(KeyCode::KeyZ), Some(Binding::Button(button::CROSS)));
        assert_eq!(classic(KeyCode::KeyA), Some(Binding::Button(button::SQUARE)));
        assert_eq!(classic(KeyCode::KeyS), Some(Binding::Button(button::TRIANGLE)));
        assert_eq!(classic(KeyCode::KeyW), Some(Binding::Button(button::R1)));
        assert_eq!(classic(KeyCode::ArrowUp), Some(Binding::Button(button::UP)));
        assert_eq!(classic(KeyCode::KeyD), None);
        assert_eq!(classic(KeyCode::KeyE), None);
    }

    #[test]
    fn modern_keys_walk_and_keep_the_menu_keys() {
        let controls = modern();
        let modern = |code| binding(code, &controls);
        assert_eq!(modern(KeyCode::KeyW), Some(Binding::Walk(Walk::Forward)));
        assert_eq!(modern(KeyCode::KeyA), Some(Binding::Walk(Walk::Left)));
        assert_eq!(modern(KeyCode::KeyS), Some(Binding::Walk(Walk::Back)));
        assert_eq!(modern(KeyCode::KeyD), Some(Binding::Walk(Walk::Right)));
        assert_eq!(modern(KeyCode::KeyE), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::Space), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::KeyF), Some(Binding::Button(button::SQUARE)));
        assert_eq!(modern(KeyCode::Digit3), Some(Binding::Button(button::L1)));
        let classic = ControlsConfig { modern: false, ..ControlsConfig::default() };
        for code in [KeyCode::ArrowUp, KeyCode::ArrowLeft, KeyCode::Enter, KeyCode::KeyZ, KeyCode::KeyX] {
            assert_eq!(modern(code), binding(code, &classic), "{code:?}");
        }
        // Left to the window: Tab shows GS memory.
        assert_eq!(modern(KeyCode::Tab), None);
        assert_eq!(mouse_button(MouseButton::Left), Some(button::CROSS));
        assert_eq!(mouse_button(MouseButton::Right), Some(button::SQUARE));
    }

    #[test]
    fn remapped_keys_take_over() {
        let mut controls = modern();
        controls.bindings.set(Action::MoveForward, KeyCode::ArrowUp);
        controls.bindings.set(Action::Cross, KeyCode::KeyX);
        controls.bindings.set(Action::Start, KeyCode::KeyP);
        let modern = |code| binding(code, &controls);
        assert_eq!(modern(KeyCode::ArrowUp), Some(Binding::Walk(Walk::Forward)));
        assert_eq!(modern(KeyCode::KeyW), None, "nothing is bound to the old key");
        assert_eq!(modern(KeyCode::KeyX), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::KeyE), None);
        assert_eq!(modern(KeyCode::KeyP), Some(Binding::Button(button::START)));
        assert_eq!(modern(KeyCode::Enter), Some(Binding::Button(button::START)), "menu key still works");
        assert_eq!(modern(KeyCode::ArrowDown), Some(Binding::Button(button::DOWN)));
    }

    #[test]
    fn mouse_look_follows_sensitivity_and_inversion() {
        let mut controls = modern();
        let (yaw, pitch) = mouse_look(10.0, -5.0, &controls);
        assert!((yaw - 10.0 * MOUSE_RADIANS).abs() < 1e-7);
        assert!((pitch - 5.0 * MOUSE_RADIANS).abs() < 1e-7, "moving up looks up");
        controls.mouse_sensitivity = 2.0;
        controls.invert_mouse_y = true;
        let (yaw, pitch) = mouse_look(10.0, -5.0, &controls);
        assert!((yaw - 20.0 * MOUSE_RADIANS).abs() < 1e-7);
        assert!((pitch + 10.0 * MOUSE_RADIANS).abs() < 1e-7);
    }

    #[test]
    fn opposite_walking_keys_cancel() {
        assert_eq!(walk_axes(&[]), (0.0, 0.0));
        assert_eq!(walk_axes(&[Walk::Forward, Walk::Left]), (1.0, -1.0));
        assert_eq!(walk_axes(&[Walk::Forward, Walk::Back, Walk::Right]), (0.0, 1.0));
    }

    #[test]
    fn keyboard_picks_up_setting_changes() {
        let config = SharedConfig::new(Config::default());
        let mut keyboard = Keyboard::new(config.clone(), Arc::default(), Arc::default());
        assert!(keyboard.describe().starts_with("modern controls: WASD"));
        config.update(|c| {
            c.controls.bindings.set(Action::MoveForward, KeyCode::KeyI);
        });
        assert!(keyboard.describe().starts_with("modern controls: IASD"));
        config.update(|c| c.controls.modern = false);
        assert!(keyboard.describe().starts_with("classic"));
    }
}
