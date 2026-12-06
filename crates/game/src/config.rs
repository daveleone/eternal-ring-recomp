//! Player settings, kept in a TOML file and shared between the window, the
//! gamepad thread and the game thread. Environment variables still override
//! the file for one run.

use anyhow::{Context, Result};
use runtime::prompts::{MouseIcon, PromptBindingSet, PromptIcon, PromptMode};
use serde::de::Deserializer;
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AntiAliasing {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "fxaa")]
    Fxaa,
    #[serde(rename = "msaa4x")]
    Msaa4x,
    #[serde(rename = "msaa4x+fxaa")]
    Msaa4xFxaa,
}

impl AntiAliasing {
    pub const ALL: [AntiAliasing; 4] = [Self::Off, Self::Fxaa, Self::Msaa4x, Self::Msaa4xFxaa];

    pub fn msaa_samples(self) -> u32 {
        match self {
            Self::Msaa4x | Self::Msaa4xFxaa => 4,
            Self::Off | Self::Fxaa => 1,
        }
    }

    pub fn fxaa(self) -> bool {
        matches!(self, Self::Fxaa | Self::Msaa4xFxaa)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fxaa => "FXAA",
            Self::Msaa4x => "MSAA 4x",
            Self::Msaa4xFxaa => "MSAA 4x + FXAA",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectPreset {
    #[serde(rename = "16:9")]
    Ratio16x9,
    #[serde(rename = "16:10")]
    Ratio16x10,
    #[serde(rename = "21:9")]
    Ratio21x9,
    #[serde(rename = "4:3")]
    Ratio4x3,
}

impl AspectPreset {
    pub const ALL: [AspectPreset; 4] = [Self::Ratio16x9, Self::Ratio16x10, Self::Ratio21x9, Self::Ratio4x3];

    pub fn ratio(self) -> f32 {
        match self {
            Self::Ratio16x9 => 16.0 / 9.0,
            Self::Ratio16x10 => 16.0 / 10.0,
            Self::Ratio21x9 => 21.0 / 9.0,
            Self::Ratio4x3 => 4.0 / 3.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ratio16x9 => "16:9",
            Self::Ratio16x10 => "16:10",
            Self::Ratio21x9 => "21:9",
            Self::Ratio4x3 => "4:3",
        }
    }

    pub fn from_ratio(ratio: f32) -> Option<Self> {
        Self::ALL.into_iter().find(|p| (p.ratio() - ratio).abs() < 0.01)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Anisotropy {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "2x")]
    X2,
    #[serde(rename = "4x")]
    X4,
    #[serde(rename = "8x")]
    X8,
    #[serde(rename = "16x")]
    X16,
}

impl Anisotropy {
    pub const ALL: [Anisotropy; 5] = [Self::Off, Self::X2, Self::X4, Self::X8, Self::X16];

    pub fn level(self) -> u16 {
        match self {
            Self::Off => 1,
            Self::X2 => 2,
            Self::X4 => 4,
            Self::X8 => 8,
            Self::X16 => 16,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::X2 => "2x",
            Self::X4 => "4x",
            Self::X8 => "8x",
            Self::X16 => "16x",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "1" | "off" | "none" | "false" => Some(Self::Off),
            "2" | "2x" => Some(Self::X2),
            "4" | "4x" => Some(Self::X4),
            "8" | "8x" => Some(Self::X8),
            "16" | "16x" => Some(Self::X16),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HudAspectPreset {
    #[serde(rename = "anchored")]
    Anchored,
    #[serde(rename = "centered")]
    Centered,
    #[serde(rename = "stretched")]
    Stretched,
}

impl HudAspectPreset {
    pub const ALL: [HudAspectPreset; 3] = [Self::Anchored, Self::Centered, Self::Stretched];

    pub fn runtime_mode(self) -> runtime::widescreen_ui::HudAspect {
        match self {
            Self::Anchored => runtime::widescreen_ui::HudAspect::Anchored,
            Self::Centered => runtime::widescreen_ui::HudAspect::Centered,
            Self::Stretched => runtime::widescreen_ui::HudAspect::Stretched,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Anchored => "Anchored",
            Self::Centered => "4:3 Safe",
            Self::Stretched => "Stretched",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anchored" | "widescreen" | "edge" => Some(Self::Anchored),
            "centered" | "4:3" | "safe" => Some(Self::Centered),
            "stretched" | "off" | "0" => Some(Self::Stretched),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FpsLimit {
    #[serde(rename = "60")]
    Fps60,
    #[serde(rename = "120")]
    Fps120,
    #[serde(rename = "144")]
    Fps144,
    #[serde(rename = "165")]
    Fps165,
    #[serde(rename = "240")]
    Fps240,
    #[default]
    #[serde(rename = "uncapped")]
    Uncapped,
}

impl FpsLimit {
    pub const ALL: [FpsLimit; 6] =
        [Self::Fps60, Self::Fps120, Self::Fps144, Self::Fps165, Self::Fps240, Self::Uncapped];

    pub fn target_fps(self) -> Option<u32> {
        match self {
            Self::Fps60 => Some(60),
            Self::Fps120 => Some(120),
            Self::Fps144 => Some(144),
            Self::Fps165 => Some(165),
            Self::Fps240 => Some(240),
            Self::Uncapped => None,
        }
    }

    pub fn allows_high_fps(self) -> bool {
        self != Self::Fps60
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fps60 => "60 FPS",
            Self::Fps120 => "120 FPS",
            Self::Fps144 => "144 FPS",
            Self::Fps165 => "165 FPS",
            Self::Fps240 => "240 FPS",
            Self::Uncapped => "Uncapped",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "60" | "60fps" => Some(Self::Fps60),
            "120" | "120fps" => Some(Self::Fps120),
            "144" | "144fps" => Some(Self::Fps144),
            "165" | "165fps" => Some(Self::Fps165),
            "240" | "240fps" => Some(Self::Fps240),
            "0" | "uncapped" | "unlimited" | "max" | "auto" => Some(Self::Uncapped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub fullscreen: bool,
    pub window_width: u32,
    pub window_height: u32,
    pub aspect: AspectPreset,
    pub hud_aspect: HudAspectPreset,
    #[serde(serialize_with = "short_f32")]
    pub fov_scale: f32,
    pub res_scale: u32,
    pub anti_aliasing: AntiAliasing,
    pub anisotropy: Anisotropy,
    /// HD texture packs from `textures/` (or `ER_TEXTURE_DIR`).
    pub custom_textures: bool,
    pub sharp_filter: bool,
    pub vsync: bool,
    pub fps_limit: FpsLimit,
    pub show_fps: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        DisplayConfig {
            fullscreen: false,
            window_width: 1280,
            window_height: 720,
            aspect: AspectPreset::Ratio16x9,
            hud_aspect: HudAspectPreset::Anchored,
            fov_scale: 1.0,
            res_scale: 2,
            anti_aliasing: AntiAliasing::Off,
            anisotropy: Anisotropy::Off,
            custom_textures: true,
            sharp_filter: false,
            vsync: true,
            fps_limit: FpsLimit::Uncapped,
            show_fps: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PromptStyle {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "kbm")]
    KeyboardMouse,
    #[serde(rename = "gamepad")]
    Gamepad,
}

impl PromptStyle {
    pub const ALL: [PromptStyle; 3] = [Self::Auto, Self::KeyboardMouse, Self::Gamepad];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::KeyboardMouse => "KB & Mouse",
            Self::Gamepad => "Controller",
        }
    }

    pub fn runtime_mode(self) -> PromptMode {
        match self {
            Self::Auto => PromptMode::Auto,
            Self::KeyboardMouse => PromptMode::KeyboardMouse,
            Self::Gamepad => PromptMode::Gamepad,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseBtn {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseBtn {
    pub fn from_winit(button: MouseButton) -> Option<Self> {
        Some(match button {
            MouseButton::Left => Self::Left,
            MouseButton::Right => Self::Right,
            MouseButton::Middle => Self::Middle,
            MouseButton::Back => Self::Back,
            MouseButton::Forward => Self::Forward,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "MouseLeft",
            Self::Right => "MouseRight",
            Self::Middle => "MouseMiddle",
            Self::Back => "MouseBack",
            Self::Forward => "MouseForward",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "MouseLeft" => Self::Left,
            "MouseRight" => Self::Right,
            "MouseMiddle" => Self::Middle,
            "MouseBack" => Self::Back,
            "MouseForward" => Self::Forward,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "LMB",
            Self::Right => "RMB",
            Self::Middle => "MMB",
            Self::Back => "MOUSE4",
            Self::Forward => "MOUSE5",
        }
    }

    pub fn icon(self) -> MouseIcon {
        match self {
            Self::Left => MouseIcon::Left,
            Self::Right => MouseIcon::Right,
            Self::Middle => MouseIcon::Middle,
            Self::Back => MouseIcon::Back,
            Self::Forward => MouseIcon::Forward,
        }
    }
}

/// A bindable keyboard key or mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputCode {
    Key(KeyCode),
    Mouse(MouseBtn),
}

impl From<KeyCode> for InputCode {
    fn from(code: KeyCode) -> Self {
        Self::Key(code)
    }
}

impl From<MouseBtn> for InputCode {
    fn from(btn: MouseBtn) -> Self {
        Self::Mouse(btn)
    }
}

impl InputCode {
    pub fn to_prompt_icon(self) -> PromptIcon {
        match self {
            Self::Key(code) => PromptIcon::Key(key_label(code)),
            Self::Mouse(btn) => PromptIcon::Mouse(btn.icon()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    MoveForward,
    MoveBack,
    StrafeLeft,
    StrafeRight,
    Cross,
    Square,
    Circle,
    Triangle,
    L1,
    R1,
    L2,
    R2,
    Start,
    Select,
}

impl Action {
    pub const ALL: [Action; 14] = [
        Self::MoveForward,
        Self::MoveBack,
        Self::StrafeLeft,
        Self::StrafeRight,
        Self::Cross,
        Self::Square,
        Self::Circle,
        Self::Triangle,
        Self::L1,
        Self::R1,
        Self::L2,
        Self::R2,
        Self::Start,
        Self::Select,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::MoveForward => "Move Forward",
            Self::MoveBack => "Move Back",
            Self::StrafeLeft => "Strafe Left",
            Self::StrafeRight => "Strafe Right",
            Self::Cross => "Interact / Walk",
            Self::Square => "Cast Magic",
            Self::Circle => "Cycle Ring / Back",
            Self::Triangle => "Attack",
            Self::L1 => "Prev Tab (L1)",
            Self::R1 => "Next Tab (R1)",
            Self::L2 => "Look Up (L2)",
            Self::R2 => "Look Down (R2)",
            Self::Start => "Inventory / Menu",
            Self::Select => "Use Quick Item",
        }
    }

    /// The name in the config file.
    fn key(self) -> &'static str {
        match self {
            Self::MoveForward => "move_forward",
            Self::MoveBack => "move_back",
            Self::StrafeLeft => "strafe_left",
            Self::StrafeRight => "strafe_right",
            Self::Cross => "cross",
            Self::Square => "square",
            Self::Circle => "circle",
            Self::Triangle => "triangle",
            Self::L1 => "l1",
            Self::R1 => "r1",
            Self::L2 => "l2",
            Self::R2 => "r2",
            Self::Start => "start",
            Self::Select => "select",
        }
    }

    fn from_key(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.key() == name)
    }
}

macro_rules! keys {
    ($($code:ident => $label:literal),* $(,)?) => {
        /// `(key, name in the config file, label on screen)`.
        const KEYS: &[(KeyCode, &str, &str)] = &[$((KeyCode::$code, stringify!($code), $label)),*];
    };
}

keys! {
    KeyA => "A", KeyB => "B", KeyC => "C", KeyD => "D", KeyE => "E", KeyF => "F", KeyG => "G", KeyH => "H",
    KeyI => "I", KeyJ => "J", KeyK => "K", KeyL => "L", KeyM => "M", KeyN => "N", KeyO => "O", KeyP => "P",
    KeyQ => "Q", KeyR => "R", KeyS => "S", KeyT => "T", KeyU => "U", KeyV => "V", KeyW => "W", KeyX => "X",
    KeyY => "Y", KeyZ => "Z",
    Digit0 => "0", Digit1 => "1", Digit2 => "2", Digit3 => "3", Digit4 => "4",
    Digit5 => "5", Digit6 => "6", Digit7 => "7", Digit8 => "8", Digit9 => "9",
    Space => "SPACE", Enter => "ENTER", Backspace => "BACKSPACE", Tab => "TAB", Escape => "ESC",
    ShiftLeft => "LSHIFT", ShiftRight => "RSHIFT", ControlLeft => "LCTRL", ControlRight => "RCTRL",
    AltLeft => "LALT", AltRight => "RALT", CapsLock => "CAPS",
    ArrowUp => "UP", ArrowDown => "DOWN", ArrowLeft => "LEFT", ArrowRight => "RIGHT",
    Minus => "-", Equal => "=", BracketLeft => "[", BracketRight => "]", Backslash => "\\",
    Semicolon => ";", Quote => "'", Backquote => "`", Comma => ",", Period => ".", Slash => "/",
    Insert => "INS", Delete => "DEL", Home => "HOME", End => "END", PageUp => "PGUP", PageDown => "PGDN",
    Numpad0 => "NUM0", Numpad1 => "NUM1", Numpad2 => "NUM2", Numpad3 => "NUM3", Numpad4 => "NUM4",
    Numpad5 => "NUM5", Numpad6 => "NUM6", Numpad7 => "NUM7", Numpad8 => "NUM8", Numpad9 => "NUM9",
    NumpadEnter => "NUM ENTER", NumpadAdd => "NUM+", NumpadSubtract => "NUM-", NumpadMultiply => "NUM*",
    NumpadDivide => "NUM/", NumpadDecimal => "NUM.",
    F1 => "F1", F2 => "F2", F3 => "F3", F4 => "F4", F5 => "F5", F6 => "F6",
    F7 => "F7", F8 => "F8", F9 => "F9", F10 => "F10", F11 => "F11", F12 => "F12",
}

fn key_entry(code: KeyCode) -> Option<&'static (KeyCode, &'static str, &'static str)> {
    KEYS.iter().find(|(k, ..)| *k == code)
}

/// The key's name in the config file, such as `"KeyW"` or `"Space"`.
fn parse_on_off(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

pub fn key_name(code: KeyCode) -> Option<&'static str> {
    key_entry(code).map(|&(_, name, _)| name)
}

pub fn parse_key(name: &str) -> Option<KeyCode> {
    KEYS.iter().find(|(_, n, _)| *n == name).map(|&(k, ..)| k)
}

/// A short label for menus: `"W"`, `"SPACE"`, `"1"`, `"LSHIFT"`.
pub fn key_label(code: KeyCode) -> String {
    key_entry(code).map_or_else(|| format!("{code:?}").to_uppercase(), |&(_, _, label)| label.to_owned())
}

/// A short label for menus: `"W"`, `"SPACE"`, `"LMB"`, `"RMB"`.
pub fn input_label(code: InputCode) -> String {
    match code {
        InputCode::Key(k) => key_label(k),
        InputCode::Mouse(m) => m.label().to_owned(),
    }
}

pub fn input_name(code: InputCode) -> Option<&'static str> {
    match code {
        InputCode::Key(k) => key_name(k),
        InputCode::Mouse(m) => Some(m.name()),
    }
}

pub fn parse_input(name: &str) -> Option<InputCode> {
    MouseBtn::parse(name).map(InputCode::Mouse).or_else(|| parse_key(name).map(InputCode::Key))
}

/// Escape belongs to the window/menu and the function keys to shortcuts.
pub fn bindable(code: KeyCode) -> bool {
    use KeyCode::*;
    key_entry(code).is_some() && !matches!(code, Escape | F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11 | F12)
}

pub fn bindable_input(code: InputCode) -> bool {
    match code {
        InputCode::Key(k) => bindable(k),
        InputCode::Mouse(_) => true,
    }
}

/// One keyboard key or mouse button per action, never the same input twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyBindings {
    inputs: [InputCode; Action::ALL.len()],
}

impl Default for KeyBindings {
    fn default() -> Self {
        use InputCode::{Key, Mouse};
        use KeyCode::*;
        KeyBindings {
            inputs: [
                Key(KeyW),              // MoveForward
                Key(KeyS),              // MoveBack
                Key(KeyA),              // StrafeLeft
                Key(KeyD),              // StrafeRight
                Key(KeyE),              // Cross (Interact / Confirm / Walk)
                Mouse(MouseBtn::Right), // Square (Cast Magic)
                Key(KeyQ),              // Circle (Cycle Magic Ring / Cancel)
                Mouse(MouseBtn::Left),  // Triangle (Sword Attack)
                Key(Digit1),            // L1 (Prev Tab)
                Key(Digit2),            // R1 (Next Tab)
                Key(Digit3),            // L2
                Key(Digit4),            // R2
                Key(Tab),               // Start (Inventory / Menu)
                Key(KeyF),              // Select (Use Quick Item)
            ],
        }
    }
}

impl KeyBindings {
    /// Original pre-overhaul defaults, used to upgrade untouched `settings.toml` files.
    fn legacy_default() -> Self {
        use InputCode::Key;
        use KeyCode::*;
        KeyBindings {
            inputs: [
                Key(KeyW),
                Key(KeyS),
                Key(KeyA),
                Key(KeyD),
                Key(KeyE),
                Key(KeyF),
                Key(KeyR),
                Key(KeyQ),
                Key(Digit3),
                Key(Digit4),
                Key(Digit1),
                Key(Digit2),
                Key(Enter),
                Key(Backspace),
            ],
        }
    }

    pub fn get(&self, action: Action) -> InputCode {
        self.inputs[action as usize]
    }

    /// Binds `input` to `action`; an action that had the input takes the old one.
    /// Returns false, changing nothing, for inputs that cannot be bound.
    pub fn set(&mut self, action: Action, input: impl Into<InputCode>) -> bool {
        let input = input.into();
        if !bindable_input(input) {
            return false;
        }
        let old = self.get(action);
        if let Some(other) = self.action_for(input) {
            self.inputs[other as usize] = old;
        }
        self.inputs[action as usize] = input;
        true
    }

    pub fn action_for(&self, input: impl Into<InputCode>) -> Option<Action> {
        let input = input.into();
        Action::ALL.into_iter().find(|&a| self.get(a) == input)
    }

    /// Builds the prompt icon set used for in-game `Sprite::Buttons` replacement.
    pub fn prompt_bindings(&self, modern: bool) -> PromptBindingSet {
        if !modern {
            return PromptBindingSet {
                circle: PromptIcon::Key("X".into()),
                cross: PromptIcon::Key("Z".into()),
                triangle: PromptIcon::Key("S".into()),
                square: PromptIcon::Key("A".into()),
                select: PromptIcon::Key("BS".into()),
                move_keys: None,
            };
        }
        let move_char = |action: Action, fallback: char| match self.get(action) {
            InputCode::Key(k) => {
                let lbl = key_label(k);
                let mut chars = lbl.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => c,
                    _ => fallback,
                }
            }
            InputCode::Mouse(_) => fallback,
        };
        PromptBindingSet {
            circle: self.get(Action::Circle).to_prompt_icon(),
            cross: self.get(Action::Cross).to_prompt_icon(),
            triangle: self.get(Action::Triangle).to_prompt_icon(),
            square: self.get(Action::Square).to_prompt_icon(),
            select: self.get(Action::Select).to_prompt_icon(),
            move_keys: Some([
                move_char(Action::MoveForward, '^'),
                move_char(Action::StrafeLeft, '<'),
                move_char(Action::MoveBack, 'v'),
                move_char(Action::StrafeRight, '>'),
            ]),
        }
    }
}

impl Serialize for KeyBindings {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(Action::ALL.len()))?;
        for action in Action::ALL {
            map.serialize_entry(action.key(), input_name(self.get(action)).unwrap_or("Unidentified"))?;
        }
        map.end()
    }
}

/// Leniently: unknown actions or keys keep the default and warn.
impl<'de> Deserialize<'de> for KeyBindings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(deserializer)?;
        let mut bindings = KeyBindings::default();
        for (action, key) in raw {
            let bound = match (Action::from_key(&action), parse_input(&key)) {
                (Some(action), Some(input)) => bindings.set(action, input),
                _ => false,
            };
            if !bound {
                eprintln!("[config] ignoring key binding {action} = {key:?}");
            }
        }
        Ok(bindings)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlsConfig {
    pub modern: bool,
    pub button_prompts: PromptStyle,
    #[serde(serialize_with = "short_f32")]
    pub mouse_sensitivity: f32,
    pub invert_mouse_y: bool,
    #[serde(serialize_with = "short_f32")]
    pub stick_sensitivity: f32,
    pub invert_stick_y: bool,
    #[serde(serialize_with = "short_f32")]
    pub stick_deadzone: f32,
    /// Lets the game vibrate the gamepad.
    pub rumble: bool,
    pub bindings: KeyBindings,
}

impl Default for ControlsConfig {
    fn default() -> Self {
        ControlsConfig {
            modern: true,
            button_prompts: PromptStyle::Auto,
            mouse_sensitivity: 1.0,
            invert_mouse_y: false,
            stick_sensitivity: 1.0,
            invert_stick_y: false,
            stick_deadzone: 0.2,
            rumble: true,
            bindings: KeyBindings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Percent.
    pub volume: u32,
    /// Silence while another window has the focus.
    pub mute_in_background: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig { volume: 100, mute_in_background: false }
    }
}

impl AudioConfig {
    /// What samples are scaled by: the volume on a squared curve, which
    /// sounds even across the slider.
    pub fn gain(&self) -> f32 {
        let level = self.volume.min(100) as f32 / 100.0;
        level * level
    }
}

/// Writes `0.2`, not the `0.20000000298023224` a widened `f32` gives.
fn short_f32<S: Serializer>(value: &f32, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_f64(value.to_string().parse().unwrap_or(f64::from(*value)))
}

pub const RES_SCALE: std::ops::RangeInclusive<u32> = 1..=4;
pub const FOV_SCALE: std::ops::RangeInclusive<f32> = runtime::gs::FOV_SCALE_MIN..=runtime::gs::FOV_SCALE_MAX;
pub const MOUSE_SENSITIVITY: std::ops::RangeInclusive<f32> = 0.2..=3.0;
pub const STICK_SENSITIVITY: std::ops::RangeInclusive<f32> = 0.5..=2.5;
pub const STICK_DEADZONE: std::ops::RangeInclusive<f32> = 0.05..=0.40;

fn clamp_f32(value: f32, range: &std::ops::RangeInclusive<f32>, default: f32) -> f32 {
    if value.is_finite() { value.clamp(*range.start(), *range.end()) } else { default }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub display: DisplayConfig,
    #[serde(default)]
    pub controls: ControlsConfig,
    #[serde(default)]
    pub audio: AudioConfig,
}

impl Config {
    fn read(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
            Err(e) => {
                eprintln!("[config] {}: {e}; using the defaults", path.display());
                return Config::default();
            }
        };
        match toml::from_str::<Config>(&text) {
            Ok(mut config) => {
                if config.controls.bindings == KeyBindings::legacy_default() {
                    config.controls.bindings = KeyBindings::default();
                }
                config.clamp();
                config
            }
            Err(e) => {
                eprintln!("[config] {}: {e}; using the defaults", path.display());
                Config::default()
            }
        }
    }

    /// Returns an `ER_ASPECT` that no preset matches.
    fn apply_env(&mut self, var: impl Fn(&str) -> Option<String>) -> Option<f32> {
        let mut custom_aspect = None;
        if let Some(ratio) = var("ER_ASPECT").as_deref().and_then(parse_aspect) {
            match AspectPreset::from_ratio(ratio) {
                Some(preset) => self.display.aspect = preset,
                None => custom_aspect = Some(ratio),
            }
        } else if var("ER_WIDESCREEN")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
        {
            self.display.aspect = AspectPreset::Ratio4x3;
        }
        if let Some(scale) = var("ER_RES_SCALE").and_then(|s| s.trim().parse::<u32>().ok()) {
            self.display.res_scale = scale;
        }
        if let Some(fov) = var("ER_FOV").and_then(|s| s.trim().parse::<f32>().ok()) {
            self.display.fov_scale = fov;
        }
        if let Some(hud) = var("ER_HUD_ASPECT").as_deref().and_then(HudAspectPreset::parse) {
            self.display.hud_aspect = hud;
        }
        if let Some(af) = var("ER_ANISOTROPY").as_deref().and_then(Anisotropy::parse) {
            self.display.anisotropy = af;
        }
        if let Some(on) = var("ER_VSYNC").as_deref().and_then(parse_on_off) {
            self.display.vsync = on;
        }
        if let Some(on) = var("ER_CUSTOM_TEXTURES").as_deref().and_then(parse_on_off) {
            self.display.custom_textures = on;
        }
        if let Some(limit) = var("ER_FPS_LIMIT").as_deref().and_then(FpsLimit::parse) {
            self.display.fps_limit = limit;
        }
        match var("ER_CLASSIC_CONTROLS").as_deref().map(str::trim) {
            Some("1") => self.controls.modern = false,
            Some("0") => self.controls.modern = true,
            _ => {}
        }
        if let Some(scale) = var("ER_MOUSE_SENSITIVITY").and_then(|s| s.trim().parse::<f32>().ok()) {
            self.controls.mouse_sensitivity = scale;
        }
        self.clamp();
        custom_aspect
    }

    pub fn clamp(&mut self) {
        let (d, d_defaults) = (&mut self.display, DisplayConfig::default());
        d.res_scale = d.res_scale.clamp(*RES_SCALE.start(), *RES_SCALE.end());
        d.fov_scale = clamp_f32(d.fov_scale, &FOV_SCALE, d_defaults.fov_scale);
        d.window_width = d.window_width.clamp(320, 16384);
        d.window_height = d.window_height.clamp(240, 16384);
        let (c, defaults) = (&mut self.controls, ControlsConfig::default());
        c.mouse_sensitivity = clamp_f32(c.mouse_sensitivity, &MOUSE_SENSITIVITY, defaults.mouse_sensitivity);
        c.stick_sensitivity = clamp_f32(c.stick_sensitivity, &STICK_SENSITIVITY, defaults.stick_sensitivity);
        c.stick_deadzone = clamp_f32(c.stick_deadzone, &STICK_DEADZONE, defaults.stick_deadzone);
        self.audio.volume = self.audio.volume.min(100);
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let text = toml::to_string_pretty(self).context("writing the settings as TOML")?;
        // Through a temporary file, so a crash never leaves half a file.
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, text).with_context(|| format!("writing {}", temp.display()))?;
        std::fs::rename(&temp, path).with_context(|| format!("replacing {}", path.display()))
    }
}

/// `"16:9"`, `"1.6"`; clamped to 0.5..=4.
pub fn parse_aspect(raw: &str) -> Option<f32> {
    let s = raw.trim();
    let ratio = if let Some((w, h)) = s.split_once(':') {
        let w: f32 = w.trim().parse().ok()?;
        let h: f32 = h.trim().parse().ok()?;
        if h <= 0.0 {
            return None;
        }
        w / h
    } else {
        s.parse::<f32>().ok()?
    };
    (ratio.is_finite() && ratio > 0.0).then(|| ratio.clamp(0.5, 4.0))
}

/// `ER_CONFIG`, else `settings.toml` in [`crate::paths::base_dir`].
pub fn default_path() -> PathBuf {
    std::env::var_os("ER_CONFIG").map(PathBuf::from).unwrap_or_else(|| crate::paths::base_dir().join("settings.toml"))
}

struct State {
    config: Config,
    /// From `ER_ASPECT`, until an aspect is picked.
    aspect_override: Option<f32>,
}

impl State {
    fn effective_aspect(&self) -> f32 {
        self.aspect_override.unwrap_or_else(|| self.config.display.aspect.ratio())
    }
}

/// The settings every thread sees. Readers poll [`SharedConfig::generation`]
/// and take a [`SharedConfig::snapshot`] only when it moves.
pub struct SharedConfig {
    state: RwLock<State>,
    path: Option<PathBuf>,
    generation: AtomicU64,
    aspect: Arc<AtomicU32>,
    fov: Arc<AtomicU32>,
    hud_aspect: Arc<AtomicU32>,
}

impl SharedConfig {
    /// From the file at `path`, saved back there on every change.
    pub fn load(path: PathBuf) -> Arc<Self> {
        let mut config = Config::read(&path);
        let aspect_override = config.apply_env(|name| std::env::var(name).ok());
        Self::with(config, aspect_override, Some(path))
    }

    /// Never saved.
    #[cfg(test)]
    pub fn new(config: Config) -> Arc<Self> {
        Self::with(config, None, None)
    }

    fn with(mut config: Config, aspect_override: Option<f32>, path: Option<PathBuf>) -> Arc<Self> {
        config.clamp();
        let fov_bits = config.display.fov_scale.to_bits();
        let hud_mode = config.display.hud_aspect.runtime_mode() as u32;
        let state = State { config, aspect_override };
        let aspect = Arc::new(AtomicU32::new(state.effective_aspect().to_bits()));
        let fov = Arc::new(AtomicU32::new(fov_bits));
        let hud_aspect = Arc::new(AtomicU32::new(hud_mode));
        Arc::new(SharedConfig {
            state: RwLock::new(state),
            path,
            generation: AtomicU64::new(0),
            aspect,
            fov,
            hud_aspect,
        })
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> Config {
        self.read().config.clone()
    }

    #[cfg(test)]
    pub fn effective_aspect(&self) -> f32 {
        self.read().effective_aspect()
    }

    /// The effective aspect as `f32` bits, kept current for `Runtime::set_aspect_source`.
    pub fn aspect_source(&self) -> Arc<AtomicU32> {
        self.aspect.clone()
    }

    /// The FOV scale as `f32` bits, kept current for `Runtime::set_fov_source`.
    pub fn fov_source(&self) -> Arc<AtomicU32> {
        self.fov.clone()
    }

    /// The HUD aspect mode discriminant, kept current for `Runtime::set_hud_aspect_source`.
    pub fn hud_aspect_source(&self) -> Arc<AtomicU32> {
        self.hud_aspect.clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Changes the settings, then saves them; a failed save is only logged.
    pub fn update(&self, f: impl FnOnce(&mut Config)) {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        let aspect_before = state.config.display.aspect;
        f(&mut state.config);
        state.config.clamp();
        if state.config.display.aspect != aspect_before {
            state.aspect_override = None;
        }
        self.aspect.store(state.effective_aspect().to_bits(), Ordering::Relaxed);
        self.fov.store(state.config.display.fov_scale.to_bits(), Ordering::Relaxed);
        self.hud_aspect.store(state.config.display.hud_aspect.runtime_mode() as u32, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(path) = &self.path
            && let Err(e) = state.config.save(path)
        {
            eprintln!("[config] saving the settings: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("er-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> = vars.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
        move |name| vars.get(name).cloned()
    }

    #[test]
    fn toml_round_trips() {
        let mut config = Config::default();
        config.display.fullscreen = true;
        config.display.aspect = AspectPreset::Ratio21x9;
        config.display.hud_aspect = HudAspectPreset::Centered;
        config.display.fov_scale = 1.2;
        config.display.anti_aliasing = AntiAliasing::Msaa4xFxaa;
        config.display.anisotropy = Anisotropy::X8;
        config.display.vsync = false;
        config.display.custom_textures = false;
        config.display.fps_limit = FpsLimit::Fps144;
        config.display.res_scale = 3;
        config.controls.mouse_sensitivity = 0.2;
        config.controls.invert_stick_y = true;
        config.controls.rumble = false;
        config.controls.button_prompts = PromptStyle::KeyboardMouse;
        config.controls.bindings.set(Action::Cross, KeyCode::Space);
        config.controls.bindings.set(Action::Triangle, MouseBtn::Middle);
        config.audio = AudioConfig { volume: 35, mute_in_background: true };
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(
            text.contains(
                "[audio]
volume = 35
mute_in_background = true"
            ),
            "{text}"
        );
        assert!(text.contains("aspect = \"21:9\""), "{text}");
        assert!(text.contains("hud_aspect = \"centered\""), "{text}");
        assert!(text.contains("fov_scale = 1.2\n"), "{text}");
        assert!(text.contains("anti_aliasing = \"msaa4x+fxaa\""), "{text}");
        assert!(text.contains("anisotropy = \"8x\""), "{text}");
        assert!(text.contains("vsync = false\n"), "{text}");
        assert!(text.contains("custom_textures = false\n"), "{text}");
        assert!(text.contains("fps_limit = \"144\"\n"), "{text}");
        assert!(text.contains("mouse_sensitivity = 0.2\n"), "{text}");
        assert!(text.contains("rumble = false\n"), "{text}");
        assert!(text.contains("button_prompts = \"kbm\"\n"), "{text}");
        assert!(text.contains("cross = \"Space\""), "{text}");
        assert!(text.contains("triangle = \"MouseMiddle\""), "{text}");
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }

    #[test]
    fn saves_and_loads_through_a_file() {
        let dir = temp_dir("save");
        let path = dir.join("nested").join("settings.toml");
        let mut config = Config::default();
        config.display.sharp_filter = true;
        config.display.show_fps = true;
        config.controls.bindings.set(Action::MoveForward, KeyCode::ArrowUp);
        config.save(&path).unwrap();
        assert_eq!(Config::read(&path), config);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_partial_and_corrupt_files_fall_back_to_defaults() {
        let dir = temp_dir("fallback");
        assert_eq!(Config::read(&dir.join("none.toml")), Config::default());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "[display]\nres_scale = 9\n[controls.bindings]\ncross = \"KeyJ\"\nl1 = \"Nope\"\n")
            .unwrap();
        let config = Config::read(&path);
        assert_eq!(config.display.res_scale, 4);
        assert_eq!(config.display.aspect, AspectPreset::Ratio16x9);
        assert_eq!(config.controls.bindings.get(Action::Cross), InputCode::Key(KeyCode::KeyJ));
        assert_eq!(config.controls.bindings.get(Action::L1), InputCode::Key(KeyCode::Digit1));
        assert!(config.controls.rumble, "settings from before rumble turn it on");
        assert_eq!(config.controls.button_prompts, PromptStyle::Auto);
        // Untouched pre-overhaul defaults migrate automatically to the new modern bindings.
        let mut legacy = Config::default();
        legacy.controls.bindings = KeyBindings::legacy_default();
        legacy.save(&path).unwrap();
        assert_eq!(Config::read(&path).controls.bindings, KeyBindings::default());
        std::fs::write(&path, "[controls]\nrumble = false\n").unwrap();
        assert!(!Config::read(&path).controls.rumble);
        std::fs::write(&path, "display = [").unwrap();
        assert_eq!(Config::read(&path), Config::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn environment_overrides_the_file() {
        let mut config = Config::default();
        let custom = config.apply_env(env(&[
            ("ER_ASPECT", "4:3"),
            ("ER_HUD_ASPECT", "stretched"),
            ("ER_FOV", "1.25"),
            ("ER_ANISOTROPY", "16x"),
            ("ER_VSYNC", "off"),
            ("ER_CUSTOM_TEXTURES", "0"),
            ("ER_FPS_LIMIT", "120"),
            ("ER_RES_SCALE", "3"),
            ("ER_CLASSIC_CONTROLS", "1"),
            ("ER_MOUSE_SENSITIVITY", "9"),
        ]));
        assert_eq!(custom, None);
        assert_eq!(config.display.aspect, AspectPreset::Ratio4x3);
        assert_eq!(config.display.hud_aspect, HudAspectPreset::Stretched);
        assert_eq!(config.display.fov_scale, 1.25);
        assert_eq!(config.display.anisotropy, Anisotropy::X16);
        assert!(!config.display.vsync);
        assert!(!config.display.custom_textures);
        assert_eq!(config.display.fps_limit, FpsLimit::Fps120);
        assert_eq!(config.display.res_scale, 3);
        assert!(!config.controls.modern);
        assert_eq!(config.controls.mouse_sensitivity, 3.0);

        let mut config = Config::default();
        assert_eq!(config.apply_env(env(&[("ER_WIDESCREEN", "off")])), None);
        assert_eq!(config.display.aspect, AspectPreset::Ratio4x3);

        let mut config = Config::default();
        assert_eq!(config.apply_env(env(&[("ER_ASPECT", "2.0"), ("ER_WIDESCREEN", "0")])), Some(2.0));
        assert_eq!(config.display.aspect, AspectPreset::Ratio16x9);
        assert_eq!(config.apply_env(env(&[("ER_ASPECT", "1.6")])), None);
        assert_eq!(config.display.aspect, AspectPreset::Ratio16x10);
    }

    #[test]
    fn volume_follows_a_squared_curve() {
        let gain = |volume| AudioConfig { volume, mute_in_background: false }.gain();
        assert_eq!(gain(100), 1.0);
        assert_eq!(gain(50), 0.25);
        assert_eq!(gain(0), 0.0);
    }

    #[test]
    fn values_are_clamped() {
        let mut config = Config::default();
        config.display.res_scale = 0;
        config.display.fov_scale = 9.0;
        config.controls.mouse_sensitivity = 0.01;
        config.controls.stick_sensitivity = f32::NAN;
        config.controls.stick_deadzone = 0.9;
        config.audio.volume = 250;
        config.clamp();
        assert_eq!(config.audio.volume, 100);
        assert_eq!(config.display.res_scale, 1);
        assert_eq!(config.display.fov_scale, *FOV_SCALE.end());
        assert_eq!(config.controls.mouse_sensitivity, 0.2);
        assert_eq!(config.controls.stick_sensitivity, 1.0);
        assert_eq!(config.controls.stick_deadzone, 0.4);
    }

    #[test]
    fn rebinding_a_taken_key_swaps() {
        let mut bindings = KeyBindings::default();
        assert_eq!(bindings.action_for(KeyCode::KeyW), Some(Action::MoveForward));
        assert_eq!(bindings.action_for(MouseBtn::Left), Some(Action::Triangle));
        assert_eq!(bindings.action_for(MouseBtn::Right), Some(Action::Square));
        assert!(bindings.set(Action::Cross, KeyCode::KeyF));
        assert_eq!(bindings.get(Action::Cross), InputCode::Key(KeyCode::KeyF));
        assert_eq!(bindings.get(Action::Select), InputCode::Key(KeyCode::KeyE));
        assert!(bindings.set(Action::Start, KeyCode::KeyP));
        assert_eq!(bindings.action_for(KeyCode::Tab), None);
        assert!(bindings.set(Action::Start, KeyCode::Tab));
        assert!(!bindings.set(Action::Start, KeyCode::Escape));
        assert!(!bindings.set(Action::Start, KeyCode::F2));
        assert_eq!(bindings.get(Action::Start), InputCode::Key(KeyCode::Tab));
        let keys: std::collections::HashSet<_> = Action::ALL.iter().map(|&a| bindings.get(a)).collect();
        assert_eq!(keys.len(), Action::ALL.len());
    }

    #[test]
    fn keys_have_names_and_labels() {
        for &(code, name, _) in KEYS {
            assert_eq!(parse_key(name), Some(code));
            assert_eq!(format!("{code:?}"), name);
        }
        assert_eq!(key_label(KeyCode::KeyW), "W");
        assert_eq!(key_label(KeyCode::Space), "SPACE");
        assert_eq!(key_label(KeyCode::Digit1), "1");
        assert_eq!(key_label(KeyCode::ShiftLeft), "LSHIFT");
        assert_eq!(key_label(KeyCode::Pause), "PAUSE");
        assert_eq!(key_name(KeyCode::Enter), Some("Enter"));
    }

    #[test]
    fn presets_and_aspect_parsing() {
        for preset in AspectPreset::ALL {
            assert_eq!(AspectPreset::from_ratio(preset.ratio()), Some(preset));
        }
        assert_eq!(AspectPreset::from_ratio(2.0), None);
        assert_eq!(AntiAliasing::Msaa4x.msaa_samples(), 4);
        assert_eq!(AntiAliasing::Fxaa.msaa_samples(), 1);
        assert!(AntiAliasing::Msaa4xFxaa.fxaa() && !AntiAliasing::Msaa4x.fxaa());
        assert!((parse_aspect("16:9").unwrap() - 16.0 / 9.0).abs() < 1e-6);
        assert!((parse_aspect(" 21 : 9 ").unwrap() - 21.0 / 9.0).abs() < 1e-6);
        assert!((parse_aspect("1.6").unwrap() - 1.6).abs() < 1e-6);
        assert_eq!(parse_aspect("100:1"), Some(4.0));
        assert_eq!(parse_aspect("1:10"), Some(0.5));
        assert_eq!(parse_aspect("16:0"), None);
        assert_eq!(parse_aspect("-4:3"), None);
        assert_eq!(parse_aspect("wide"), None);
    }

    #[test]
    fn shared_updates_bump_the_generation_and_save() {
        let dir = temp_dir("shared");
        let path = dir.join("settings.toml");
        let shared = SharedConfig::with(Config::default(), Some(2.0), Some(path.clone()));
        assert_eq!(shared.effective_aspect(), 2.0);
        assert_eq!(f32::from_bits(shared.aspect_source().load(Ordering::Relaxed)), 2.0);
        let generation = shared.generation();
        shared.update(|c| c.controls.stick_deadzone = 0.3);
        assert_eq!(shared.generation(), generation + 1);
        assert_eq!(shared.effective_aspect(), 2.0, "an unrelated change keeps the override");
        assert_eq!(Config::read(&path).controls.stick_deadzone, 0.3);

        shared.update(|c| {
            c.display.aspect = AspectPreset::Ratio4x3;
            c.display.res_scale = 7;
        });
        assert_eq!(shared.effective_aspect(), 4.0 / 3.0);
        assert_eq!(f32::from_bits(shared.aspect_source().load(Ordering::Relaxed)), 4.0 / 3.0);
        assert_eq!(shared.snapshot().display.res_scale, 4);
        assert_eq!(Config::read(&path), shared.snapshot());
        let _ = std::fs::remove_dir_all(dir);
    }
}
