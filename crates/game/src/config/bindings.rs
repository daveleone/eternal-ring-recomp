use super::*;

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
        pub(crate) const KEYS: &[(KeyCode, &str, &str)] = &[$((KeyCode::$code, stringify!($code), $label)),*];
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
    pub(super) fn legacy_default() -> Self {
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
    /// Off: gamepads are ignored.
    pub gamepad: bool,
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
    pub pad_buttons: [u16; 16],
    pub bindings: KeyBindings,
}

impl Default for ControlsConfig {
    fn default() -> Self {
        ControlsConfig {
            modern: true,
            button_prompts: PromptStyle::Auto,
            gamepad: true,
            mouse_sensitivity: 1.0,
            invert_mouse_y: false,
            stick_sensitivity: 1.0,
            invert_stick_y: false,
            stick_deadzone: 0.2,
            rumble: true,
            pad_buttons: std::array::from_fn(|i| 1 << i),
            bindings: KeyBindings::default(),
        }
    }
}
