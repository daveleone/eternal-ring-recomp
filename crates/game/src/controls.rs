//! Modern PC controls, on unless the settings say classic; F2 switches.
//! WASD moves and strafes in 3D gameplay (and navigates in-game menus), mouse
//! motion looks around once the window captures the cursor (click during
//! gameplay; Esc or F1 releases), Left Click attacks (Triangle), Right Click
//! casts magic (Square), Mouse Wheel or Q cycles Magic Rings (Circle), E
//! interacts/confirms (Cross), F uses the quick item (Select), and Tab opens
//! the inventory/camp menu (Start). On a gamepad the left stick walks and the
//! right stick looks.

use crate::config::{Action, ControlsConfig, InputCode, MouseBtn, SharedConfig, input_label};
use runtime::player::Steering;
use runtime::prompts::ActiveInput;
use runtime::sif::pad::{Input, State, button};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use winit::dpi::PhysicalPosition;
use winit::event::MouseButton;
use winit::keyboard::KeyCode;
use winit::window::{CursorGrabMode, Window};

/// Radians of look per mouse count at sensitivity 1.
const MOUSE_RADIANS: f32 = 0.0012;
/// Minimum raw mouse motion before switching prompt icons back to KB/M.
const MOUSE_WAKE_THRESHOLD: f64 = 4.0;

pub const CLASSIC_KEYS: &str = "arrows, Z cross, X circle, A square, S triangle, Q L1, W R1, 1 L2, 2 R2, \
                                Enter Start, Backspace Select";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Walk {
    Forward,
    Left,
    Back,
    Right,
}

impl Walk {
    fn dpad_bit(self) -> u16 {
        match self {
            Walk::Forward => button::UP,
            Walk::Back => button::DOWN,
            Walk::Left => button::LEFT,
            Walk::Right => button::RIGHT,
        }
    }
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
        KeyCode::Enter | KeyCode::Space | KeyCode::KeyZ => button::CROSS,
        KeyCode::Backspace | KeyCode::KeyX => button::CIRCLE,
        KeyCode::KeyI => button::START,
        _ => return None,
    })
}

fn binding(code: KeyCode, controls: &ControlsConfig) -> Option<Binding> {
    if !controls.modern {
        return classic_binding(code).map(Binding::Button);
    }
    controls.bindings.action_for(code).map(action_binding).or_else(|| menu_binding(code).map(Binding::Button))
}

fn mouse_binding(btn: MouseBtn, controls: &ControlsConfig) -> Option<Binding> {
    if !controls.modern {
        return None;
    }
    controls.bindings.action_for(InputCode::Mouse(btn)).map(action_binding)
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
    let bind = |action| input_label(controls.bindings.get(action));
    format!(
        "modern controls: {}{}{}{} move, mouse look (click in-game to capture, Esc/F1 releases), {} attack, \
         {} cast magic, {} interact/walk, {} or scroll cycle magic ring, {} quick item, {} inventory/menu, \
         {}/{} L1/R1, {}/{} L2/R2. F2 switches",
        bind(Action::MoveForward),
        bind(Action::StrafeLeft),
        bind(Action::MoveBack),
        bind(Action::StrafeRight),
        bind(Action::Triangle),
        bind(Action::Square),
        bind(Action::Cross),
        bind(Action::Circle),
        bind(Action::Select),
        bind(Action::Start),
        bind(Action::L1),
        bind(Action::R1),
        bind(Action::L2),
        bind(Action::R2),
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
    in_gameplay: Arc<AtomicBool>,
    active_input: Arc<ActiveInput>,
    keys: u16,
    mouse: u16,
    menu_walk: u16,
    walking: Vec<Walk>,
    captured: bool,
    /// True when the platform fell back to `CursorGrabMode::Confined` (Windows)
    /// rather than `Locked`, so we recenter the pointer and re-confine after
    /// resize/focus/fullscreen transitions.
    confined: bool,
}

impl Keyboard {
    pub fn new(
        config: Arc<SharedConfig>,
        pad: Arc<Input>,
        steering: Arc<Steering>,
        in_gameplay: Arc<AtomicBool>,
        active_input: Arc<ActiveInput>,
    ) -> Self {
        let generation = config.generation();
        let controls = config.snapshot().controls;
        Keyboard {
            config,
            controls,
            generation,
            pad,
            steering,
            in_gameplay,
            active_input,
            keys: 0,
            mouse: 0,
            menu_walk: 0,
            walking: Vec::new(),
            captured: false,
            confined: false,
        }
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

    fn in_gameplay(&self) -> bool {
        self.in_gameplay.load(Ordering::Relaxed)
    }

    /// Returns false for keys the controls leave to the window.
    pub fn key(&mut self, window: &Window, code: KeyCode, pressed: bool, repeat: bool) -> bool {
        self.refresh();
        if pressed {
            self.active_input.report_keyboard_mouse();
        }
        match code {
            KeyCode::F2 if pressed && !repeat => {
                self.config.update(|c| c.controls.modern = !c.controls.modern);
                self.release(window);
                eprintln!("[window] {}", self.describe());
            }
            KeyCode::F1 if pressed && !repeat && self.captured => self.set_captured(window, false),
            _ => match binding(code, &self.controls) {
                Some(Binding::Button(bit)) => {
                    self.keys = if pressed { self.keys | bit } else { self.keys & !bit };
                    self.send_buttons();
                }
                Some(Binding::Walk(walk)) => self.apply_walk(walk, pressed),
                None => return false,
            },
        }
        true
    }

    fn apply_walk(&mut self, walk: Walk, pressed: bool) {
        self.walking.retain(|&w| w != walk);
        let dpad = walk.dpad_bit();
        if pressed {
            if self.in_gameplay() {
                self.walking.push(walk);
                self.menu_walk &= !dpad;
            } else {
                self.menu_walk |= dpad;
            }
        } else {
            self.menu_walk &= !dpad;
        }
        let (forward, right) = walk_axes(&self.walking);
        self.steering.set_walk(forward, right);
        self.send_buttons();
    }

    pub fn mouse_button(&mut self, window: &Window, button: MouseButton, pressed: bool) {
        self.refresh();
        if pressed {
            self.active_input.report_keyboard_mouse();
        }
        if !self.controls.modern {
            return;
        }
        let Some(btn) = MouseBtn::from_winit(button) else {
            return;
        };
        if !self.captured {
            if self.in_gameplay() {
                // The click that captures the mouse during gameplay does not trigger an attack.
                if pressed && btn == MouseBtn::Left {
                    self.set_captured(window, true);
                }
                return;
            }
            // Outside 3D gameplay (Title screen, menus), never trap the cursor on click.
            // Ignore Left Click if bound to Cross so focusing the window won't accidentally confirm.
            if btn == MouseBtn::Left && self.controls.bindings.action_for(InputCode::Mouse(btn)) == Some(Action::Cross)
            {
                return;
            }
        }
        match mouse_binding(btn, &self.controls) {
            Some(Binding::Button(bit)) => {
                self.mouse = if pressed { self.mouse | bit } else { self.mouse & !bit };
                self.send_buttons();
            }
            Some(Binding::Walk(walk)) => self.apply_walk(walk, pressed),
            None => {}
        }
    }

    /// Raw mouse movement, in counts.
    pub fn mouse_moved(&mut self, dx: f64, dy: f64) {
        if dx.abs() + dy.abs() >= MOUSE_WAKE_THRESHOLD {
            self.active_input.report_keyboard_mouse();
        }
        if self.captured {
            self.refresh();
            let (yaw, pitch) = mouse_look(dx, dy, &self.controls);
            self.steering.look(yaw, pitch);
        }
    }

    /// Mouse wheel scroll during gameplay cycles equipped Magic Rings.
    pub fn mouse_wheel(&mut self, delta_lines: i32) {
        if delta_lines == 0 {
            return;
        }
        self.active_input.report_keyboard_mouse();
        self.refresh();
        if self.controls.modern && self.in_gameplay() {
            // Scroll down (`delta < 0`) = next ring (+1); scroll up (`delta > 0`) = previous (-1).
            self.steering.cycle_ring(-delta_lines.signum());
        }
    }

    /// Lets go of everything: keys let go of elsewhere would stay held.
    pub fn release(&mut self, window: &Window) {
        (self.keys, self.mouse, self.menu_walk) = (0, 0, 0);
        self.walking.clear();
        self.send_buttons();
        self.steering.stop();
        self.set_captured(window, false);
    }

    pub fn is_captured(&self) -> bool {
        self.captured
    }

    pub fn active_input(&self) -> Arc<ActiveInput> {
        self.active_input.clone()
    }

    fn send_buttons(&self) {
        let menu_dpad = if self.in_gameplay() { 0 } else { self.menu_walk };
        self.pad.set(State { buttons: self.keys | self.mouse | menu_dpad, ..State::default() });
    }

    fn apply_grab(&mut self, window: &Window) -> Result<(), winit::error::ExternalError> {
        // Windows only supports `Confined`; look reads raw motion either way.
        match window.set_cursor_grab(CursorGrabMode::Locked) {
            Ok(()) => {
                self.confined = false;
                Ok(())
            }
            Err(_) => {
                window.set_cursor_grab(CursorGrabMode::Confined)?;
                self.confined = true;
                self.center_cursor_now(window);
                Ok(())
            }
        }
    }

    fn center_cursor_now(&self, window: &Window) {
        let size = window.inner_size();
        if size.width >= 8 && size.height >= 8 {
            let cx = f64::from(size.width) * 0.5;
            let cy = f64::from(size.height) * 0.5;
            let _ = window.set_cursor_position(PhysicalPosition::new(cx, cy));
        }
    }

    /// Re-applies cursor confinement after OS events that silently drop `ClipCursor`
    /// on Windows (fullscreen toggle, resize, window move, focus regain, cursor escape).
    pub fn reassert_capture(&mut self, window: &Window) {
        if self.captured && window.has_focus() {
            if self.apply_grab(window).is_err() {
                self.set_captured(window, false);
            } else {
                window.set_cursor_visible(false);
            }
        }
    }

    /// Keeps a confined cursor near the window center so fast flicks cannot reach
    /// the window border or escape if the OS dropped `ClipCursor`.
    pub fn center_cursor_if_needed(&self, window: &Window, x: f32, y: f32) {
        if !self.captured || !self.confined || !window.has_focus() {
            return;
        }
        let size = window.inner_size();
        if size.width < 8 || size.height < 8 {
            return;
        }
        let w = size.width as f32;
        let h = size.height as f32;
        let cx = w * 0.5;
        let cy = h * 0.5;
        let near_edge = x <= 16.0 || y <= 16.0 || x >= w - 16.0 || y >= h - 16.0;
        if near_edge {
            let _ = window.set_cursor_grab(CursorGrabMode::Confined);
        }
        if near_edge || (x - cx).abs() > w * 0.25 || (y - cy).abs() > h * 0.25 {
            let _ = window.set_cursor_position(PhysicalPosition::new(f64::from(cx), f64::from(cy)));
        }
    }

    pub fn set_captured(&mut self, window: &Window, captured: bool) {
        if captured == self.captured {
            if captured {
                self.reassert_capture(window);
            }
            return;
        }
        let grabbed = if captured {
            self.apply_grab(window)
        } else {
            self.confined = false;
            window.set_cursor_grab(CursorGrabMode::None)
        };
        if let Err(e) = grabbed {
            eprintln!("[window] mouse capture: {e}");
            if captured {
                window.set_cursor_visible(true);
                return;
            }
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
        assert_eq!(mouse_binding(MouseBtn::Left, &controls), None);
    }

    #[test]
    fn modern_keys_match_modern_first_person_rpg_expectations() {
        let controls = modern();
        let modern = |code| binding(code, &controls);
        assert_eq!(modern(KeyCode::KeyW), Some(Binding::Walk(Walk::Forward)));
        assert_eq!(modern(KeyCode::KeyA), Some(Binding::Walk(Walk::Left)));
        assert_eq!(modern(KeyCode::KeyS), Some(Binding::Walk(Walk::Back)));
        assert_eq!(modern(KeyCode::KeyD), Some(Binding::Walk(Walk::Right)));
        assert_eq!(mouse_binding(MouseBtn::Left, &controls), Some(Binding::Button(button::TRIANGLE)));
        assert_eq!(mouse_binding(MouseBtn::Right, &controls), Some(Binding::Button(button::SQUARE)));
        assert_eq!(modern(KeyCode::KeyE), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::KeyQ), Some(Binding::Button(button::CIRCLE)));
        assert_eq!(modern(KeyCode::KeyF), Some(Binding::Button(button::SELECT)));
        assert_eq!(modern(KeyCode::Tab), Some(Binding::Button(button::START)));
        assert_eq!(modern(KeyCode::KeyI), Some(Binding::Button(button::START)));
        assert_eq!(modern(KeyCode::Digit1), Some(Binding::Button(button::L1)));
        assert_eq!(modern(KeyCode::Digit2), Some(Binding::Button(button::R1)));
        assert_eq!(modern(KeyCode::Enter), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::Space), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::Backspace), Some(Binding::Button(button::CIRCLE)));
        assert_eq!(modern(KeyCode::ArrowUp), Some(Binding::Button(button::UP)));
        assert_eq!(modern(KeyCode::ArrowLeft), Some(Binding::Button(button::LEFT)));
    }

    #[test]
    fn remapped_keys_and_mouse_buttons_take_over() {
        let mut controls = modern();
        controls.bindings.set(Action::MoveForward, KeyCode::ArrowUp);
        controls.bindings.set(Action::Cross, KeyCode::KeyX);
        controls.bindings.set(Action::Start, KeyCode::KeyP);
        controls.bindings.set(Action::Triangle, KeyCode::KeyV);
        let modern = |code| binding(code, &controls);
        assert_eq!(modern(KeyCode::ArrowUp), Some(Binding::Walk(Walk::Forward)));
        assert_eq!(modern(KeyCode::KeyW), None, "nothing is bound to the old key");
        assert_eq!(modern(KeyCode::KeyX), Some(Binding::Button(button::CROSS)));
        assert_eq!(modern(KeyCode::KeyE), None);
        assert_eq!(modern(KeyCode::KeyP), Some(Binding::Button(button::START)));
        assert_eq!(modern(KeyCode::KeyV), Some(Binding::Button(button::TRIANGLE)));
        assert_eq!(mouse_binding(MouseBtn::Left, &controls), None);
        assert_eq!(modern(KeyCode::Enter), Some(Binding::Button(button::CROSS)), "menu confirm still works");
        assert_eq!(modern(KeyCode::ArrowDown), Some(Binding::Button(button::DOWN)));
    }

    #[test]
    fn wasd_drives_dpad_in_menus_and_steering_in_gameplay() {
        let config = SharedConfig::new(Config::default());
        let pad = Arc::new(Input::default());
        let steering = Arc::new(Steering::default());
        let in_gameplay = Arc::new(AtomicBool::new(false));
        let active = Arc::new(ActiveInput::default());
        let mut kb = Keyboard::new(config, pad.clone(), steering, in_gameplay.clone(), active);

        // Outside gameplay (menus): Walk::Forward presses D-pad UP.
        kb.apply_walk(Walk::Forward, true);
        assert_eq!(pad.get().buttons, button::UP);
        kb.apply_walk(Walk::Forward, false);
        assert_eq!(pad.get().buttons, 0);

        // In gameplay: Walk::Forward steers without holding D-pad UP on the pad.
        in_gameplay.store(true, Ordering::Relaxed);
        kb.apply_walk(Walk::Forward, true);
        assert_eq!(pad.get().buttons, 0);
        assert_eq!(walk_axes(&kb.walking), (1.0, 0.0));
        kb.apply_walk(Walk::Forward, false);
        assert_eq!(walk_axes(&kb.walking), (0.0, 0.0));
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
        let mut keyboard =
            Keyboard::new(config.clone(), Arc::default(), Arc::default(), Arc::default(), Arc::default());
        assert!(keyboard.describe().starts_with("modern controls: WASD"));
        config.update(|c| {
            c.controls.bindings.set(Action::MoveForward, KeyCode::KeyI);
        });
        assert!(keyboard.describe().starts_with("modern controls: IASD"));
        config.update(|c| c.controls.modern = false);
        assert!(keyboard.describe().starts_with("classic"));
    }
}
