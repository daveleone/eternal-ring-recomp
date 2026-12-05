//! Modern controls, on unless `ER_CLASSIC_CONTROLS=1`; F2 switches. WASD
//! walks and strafes and the mouse looks around once the window holds it
//! (click it; Esc or F1 lets go). On a gamepad the left stick walks and the
//! right stick looks. They steer the player directly (`runtime::player`);
//! buttons still go through the pad, so arrows, Enter, Z and X work in menus
//! as before.

use runtime::player::Steering;
use runtime::sif::pad::{Input, State, button};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;
use winit::window::{CursorGrabMode, Window};

/// Radians of look per mouse count, before `ER_MOUSE_SENSITIVITY`.
const MOUSE_RADIANS: f32 = 0.0012;

pub const CLASSIC_KEYS: &str = "arrows, Z cross, X circle, A square, S triangle, Q L1, W R1, 1 L2, 2 R2, \
                                Enter Start, Backspace Select";
pub const MODERN_KEYS: &str = "WASD walk, mouse look (click to capture, Esc releases), left click or E/Space \
                               cross, right click or F square, R circle, Q triangle, 1 L2, 2 R2, 3 L1, 4 R1, \
                               arrows, Z cross, X circle, Enter Start, Backspace Select";

/// Shared by the window and the gamepad thread.
#[derive(Debug)]
pub struct Settings {
    modern: AtomicBool,
    mouse_radians: f32,
}

impl Settings {
    pub fn from_env() -> Arc<Self> {
        let classic = std::env::var("ER_CLASSIC_CONTROLS").is_ok_and(|v| v == "1");
        let scale = std::env::var("ER_MOUSE_SENSITIVITY").ok().and_then(|s| s.parse::<f32>().ok());
        Arc::new(Settings {
            modern: AtomicBool::new(!classic),
            mouse_radians: MOUSE_RADIANS * scale.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0),
        })
    }

    pub fn modern(&self) -> bool {
        self.modern.load(Ordering::Relaxed)
    }

    /// Returns whether the controls are now modern.
    fn toggle(&self) -> bool {
        !self.modern.fetch_xor(true, Ordering::Relaxed)
    }

    pub fn describe(&self) -> String {
        let (name, keys) = if self.modern() { ("modern", MODERN_KEYS) } else { ("classic", CLASSIC_KEYS) };
        format!("{name} controls: {keys}. F2 switches")
    }
}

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

/// By position, so other layouts get the same shape.
fn binding(code: KeyCode, modern: bool) -> Option<Binding> {
    use Binding::{Button, Walk as W};
    let shared = match code {
        KeyCode::ArrowUp => Some(button::UP),
        KeyCode::ArrowDown => Some(button::DOWN),
        KeyCode::ArrowLeft => Some(button::LEFT),
        KeyCode::ArrowRight => Some(button::RIGHT),
        KeyCode::KeyZ => Some(button::CROSS),
        KeyCode::KeyX => Some(button::CIRCLE),
        KeyCode::Digit1 => Some(button::L2),
        KeyCode::Digit2 => Some(button::R2),
        KeyCode::Enter => Some(button::START),
        KeyCode::Backspace => Some(button::SELECT),
        _ => None,
    };
    if let Some(bit) = shared {
        return Some(Button(bit));
    }
    if !modern {
        return Some(Button(match code {
            KeyCode::KeyA => button::SQUARE,
            KeyCode::KeyS => button::TRIANGLE,
            KeyCode::KeyQ => button::L1,
            KeyCode::KeyW => button::R1,
            _ => return None,
        }));
    }
    Some(match code {
        KeyCode::KeyW => W(Walk::Forward),
        KeyCode::KeyA => W(Walk::Left),
        KeyCode::KeyS => W(Walk::Back),
        KeyCode::KeyD => W(Walk::Right),
        KeyCode::KeyE | KeyCode::Space => Button(button::CROSS),
        KeyCode::KeyF => Button(button::SQUARE),
        KeyCode::KeyR => Button(button::CIRCLE),
        KeyCode::KeyQ => Button(button::TRIANGLE),
        KeyCode::Digit3 => Button(button::L1),
        KeyCode::Digit4 => Button(button::R1),
        _ => return None,
    })
}

fn mouse_button(button: MouseButton) -> Option<u16> {
    match button {
        MouseButton::Left => Some(button::CROSS),
        MouseButton::Right => Some(button::SQUARE),
        _ => None,
    }
}

/// (forward, right) from the walking keys held.
fn walk_axes(held: &[Walk]) -> (f32, f32) {
    let axis = |plus, minus| f32::from(i8::from(held.contains(&plus)) - i8::from(held.contains(&minus)));
    (axis(Walk::Forward, Walk::Back), axis(Walk::Right, Walk::Left))
}

/// The keyboard and mouse, fed from the window's events.
pub struct Keyboard {
    settings: Arc<Settings>,
    pad: Arc<Input>,
    steering: Arc<Steering>,
    keys: u16,
    mouse: u16,
    walking: Vec<Walk>,
    captured: bool,
}

impl Keyboard {
    pub fn new(settings: Arc<Settings>, pad: Arc<Input>, steering: Arc<Steering>) -> Self {
        Keyboard { settings, pad, steering, keys: 0, mouse: 0, walking: Vec::new(), captured: false }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Returns false for keys the controls leave to the window.
    pub fn key(&mut self, window: &Window, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        match code {
            KeyCode::F2 if pressed && !repeat => {
                self.settings.toggle();
                self.release(window);
                eprintln!("[window] {}", self.settings.describe());
            }
            KeyCode::Escape | KeyCode::F1 if self.captured => self.capture(window, false),
            _ => match binding(code, self.settings.modern()) {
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
        if !self.settings.modern() {
            return;
        }
        if !self.captured {
            // The click that captures the mouse is not an attack.
            if pressed && button == MouseButton::Left {
                self.capture(window, true);
            }
            return;
        }
        if let Some(bit) = mouse_button(button) {
            self.mouse = if pressed { self.mouse | bit } else { self.mouse & !bit };
            self.send_buttons();
        }
    }

    /// Raw mouse movement, in counts.
    pub fn mouse_moved(&self, dx: f64, dy: f64) {
        if self.captured {
            let radians = self.settings.mouse_radians;
            self.steering.look(dx as f32 * radians, -dy as f32 * radians);
        }
    }

    /// Lets go of everything: keys let go of elsewhere would stay held.
    pub fn release(&mut self, window: &Window) {
        (self.keys, self.mouse) = (0, 0);
        self.walking.clear();
        self.send_buttons();
        self.steering.stop();
        self.capture(window, false);
    }

    fn send_buttons(&self) {
        self.pad.set(State { buttons: self.keys | self.mouse, ..State::default() });
    }

    fn capture(&mut self, window: &Window, capture: bool) {
        if capture == self.captured {
            return;
        }
        let grabbed = if capture {
            // Windows can only confine the cursor; the look reads raw motion either way.
            window.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
        } else {
            window.set_cursor_grab(CursorGrabMode::None)
        };
        if let Err(e) = grabbed {
            eprintln!("[window] mouse capture: {e}");
        }
        window.set_cursor_visible(!capture);
        self.captured = capture;
        if !capture {
            self.mouse = 0;
            self.send_buttons();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_keys_are_the_controller() {
        let classic = |code| binding(code, false);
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
        let modern = |code| binding(code, true);
        assert_eq!(modern(KeyCode::KeyW), Some(Binding::Walk(Walk::Forward)));
        assert_eq!(modern(KeyCode::KeyA), Some(Binding::Walk(Walk::Left)));
        assert_eq!(modern(KeyCode::KeyS), Some(Binding::Walk(Walk::Back)));
        assert_eq!(modern(KeyCode::KeyD), Some(Binding::Walk(Walk::Right)));
        assert_eq!(modern(KeyCode::KeyE), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::KeyF), Some(Binding::Button(button::SQUARE)));
        for code in [KeyCode::ArrowUp, KeyCode::ArrowLeft, KeyCode::Enter, KeyCode::KeyZ, KeyCode::KeyX] {
            assert_eq!(modern(code), binding(code, false), "{code:?}");
        }
        // Left to the window: Tab shows GS memory.
        assert_eq!(modern(KeyCode::Tab), None);
        assert_eq!(mouse_button(MouseButton::Left), Some(button::CROSS));
        assert_eq!(mouse_button(MouseButton::Right), Some(button::SQUARE));
    }

    #[test]
    fn opposite_walking_keys_cancel() {
        assert_eq!(walk_axes(&[]), (0.0, 0.0));
        assert_eq!(walk_axes(&[Walk::Forward, Walk::Left]), (1.0, -1.0));
        assert_eq!(walk_axes(&[Walk::Forward, Walk::Back, Walk::Right]), (0.0, 1.0));
    }

    #[test]
    fn toggling_switches_between_modern_and_classic() {
        let settings = Settings { modern: AtomicBool::new(true), mouse_radians: MOUSE_RADIANS };
        assert!(!settings.toggle());
        assert!(settings.describe().starts_with("classic"));
        assert!(settings.toggle());
        assert!(settings.describe().contains("WASD"));
    }
}
