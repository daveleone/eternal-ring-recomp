use super::*;

/// Common windowed resolutions offered in the Display tab.
pub(super) const WINDOW_RESOLUTIONS: [(u32, u32); 5] =
    [(960, 540), (1280, 720), (1600, 900), (1920, 1080), (2560, 1440)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Display,
    Controls,
    Audio,
}

impl Tab {
    pub(super) const ALL: [Tab; 3] = [Tab::Display, Tab::Controls, Tab::Audio];

    pub(super) fn index(self) -> usize {
        Tab::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Tab::Display => "Display",
            Tab::Controls => "Controls",
            Tab::Audio => "Audio",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowKind {
    WindowMode,
    WindowResolution,
    AspectRatio,
    HudAspect,
    FieldOfView,
    InternalScale,
    AntiAliasing,
    AnisotropicFiltering,
    CustomTextures,
    SharpFilter,
    Vsync,
    FpsLimit,
    ShowFps,
    ResetDisplay,
    ControlScheme,
    ButtonPrompts,
    MouseSensitivity,
    InvertMouseY,
    StickSensitivity,
    InvertStickY,
    StickDeadzone,
    Gamepad,
    Rumble,
    Bind(Action),
    ResetControls,
    Volume,
    MuteInBackground,
    ResetAudio,
    Device,
    Quit,
    Pad(usize),
    /// A divider with a heading; never selected.
    Section(&'static str),
}

pub(super) const DISPLAY_ROWS: &[RowKind] = &[
    RowKind::WindowMode,
    RowKind::WindowResolution,
    RowKind::AspectRatio,
    RowKind::HudAspect,
    RowKind::FieldOfView,
    RowKind::InternalScale,
    RowKind::AntiAliasing,
    RowKind::AnisotropicFiltering,
    RowKind::CustomTextures,
    RowKind::SharpFilter,
    RowKind::Vsync,
    RowKind::FpsLimit,
    RowKind::ShowFps,
    RowKind::ResetDisplay,
    RowKind::Quit,
];

pub(super) const CONTROLS_ROWS: &[RowKind] = &[
    RowKind::ControlScheme,
    RowKind::ButtonPrompts,
    RowKind::MouseSensitivity,
    RowKind::InvertMouseY,
    RowKind::Gamepad,
    RowKind::StickSensitivity,
    RowKind::InvertStickY,
    RowKind::StickDeadzone,
    RowKind::Rumble,
    RowKind::Section("Key Bindings"),
    RowKind::Bind(Action::MoveForward),
    RowKind::Bind(Action::MoveBack),
    RowKind::Bind(Action::StrafeLeft),
    RowKind::Bind(Action::StrafeRight),
    RowKind::Bind(Action::Triangle),
    RowKind::Bind(Action::Square),
    RowKind::Bind(Action::Cross),
    RowKind::Bind(Action::Circle),
    RowKind::Bind(Action::Select),
    RowKind::Bind(Action::Start),
    RowKind::Bind(Action::L1),
    RowKind::Bind(Action::R1),
    RowKind::Bind(Action::L2),
    RowKind::Bind(Action::R2),
    RowKind::Section("Gamepad Buttons"),
    RowKind::Pad(0),
    RowKind::Pad(1),
    RowKind::Pad(2),
    RowKind::Pad(3),
    RowKind::Pad(4),
    RowKind::Pad(5),
    RowKind::Pad(6),
    RowKind::Pad(7),
    RowKind::Pad(8),
    RowKind::Pad(9),
    RowKind::Pad(10),
    RowKind::Pad(11),
    RowKind::Pad(12),
    RowKind::Pad(13),
    RowKind::Pad(14),
    RowKind::Pad(15),
    RowKind::ResetControls,
];

pub(super) const AUDIO_ROWS: &[RowKind] =
    &[RowKind::Volume, RowKind::MuteInBackground, RowKind::Device, RowKind::ResetAudio];

pub(super) fn is_steppable(row: RowKind) -> bool {
    !matches!(
        row,
        RowKind::Quit
            | RowKind::Bind(_)
            | RowKind::ResetDisplay
            | RowKind::ResetControls
            | RowKind::ResetAudio
            | RowKind::Section(_)
    )
}

pub(super) fn is_selectable(row: RowKind) -> bool {
    !matches!(row, RowKind::Section(_))
}

pub(super) fn is_dimmed(row: RowKind, cfg: &Config) -> bool {
    match row {
        RowKind::WindowResolution => cfg.display.fullscreen,
        RowKind::HudAspect => cfg.display.aspect == AspectPreset::Ratio4x3,
        RowKind::MouseSensitivity | RowKind::InvertMouseY | RowKind::Bind(_) => !cfg.controls.modern,
        RowKind::StickSensitivity | RowKind::InvertStickY => !cfg.controls.modern || !cfg.controls.gamepad,
        RowKind::StickDeadzone | RowKind::Rumble | RowKind::Pad(_) => !cfg.controls.gamepad,
        _ => false,
    }
}

pub(super) fn cycle_index(cur: usize, len: usize, dir: i32) -> usize {
    if dir >= 0 { (cur + 1) % len } else { (cur + len - 1) % len }
}

pub(super) const PAD_LABELS: [&str; 16] = [
    "Select",
    "L3",
    "R3",
    "Start",
    "D-pad Up",
    "D-pad Right",
    "D-pad Down",
    "D-pad Left",
    "L2",
    "R2",
    "L1",
    "R1",
    "Triangle",
    "Circle",
    "Cross",
    "Square",
];
pub(super) enum Adjustment {
    Steps(i32),
    Fraction(f32),
}
struct Gauge {
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    set: fn(&mut Config, f32),
}
impl Gauge {
    fn fraction(&self) -> f32 {
        (self.value - self.range.start()) / (self.range.end() - self.range.start())
    }
}
fn gauge(row: RowKind, cfg: &Config) -> Option<Gauge> {
    use crate::config::*;
    match row {
        RowKind::FieldOfView => Some(Gauge {
            value: cfg.display.fov_scale,
            range: FOV_SCALE,
            step: FOV_STEP,
            set: |c, v| c.display.fov_scale = v,
        }),
        RowKind::MouseSensitivity => Some(Gauge {
            value: cfg.controls.mouse_sensitivity,
            range: MOUSE_SENSITIVITY,
            step: SENSITIVITY_STEP,
            set: |c, v| c.controls.mouse_sensitivity = v,
        }),
        RowKind::StickSensitivity => Some(Gauge {
            value: cfg.controls.stick_sensitivity,
            range: STICK_SENSITIVITY,
            step: SENSITIVITY_STEP,
            set: |c, v| c.controls.stick_sensitivity = v,
        }),
        RowKind::StickDeadzone => Some(Gauge {
            value: cfg.controls.stick_deadzone,
            range: STICK_DEADZONE,
            step: DEADZONE_STEP,
            set: |c, v| c.controls.stick_deadzone = v,
        }),
        RowKind::Volume => Some(Gauge {
            value: cfg.audio.volume as f32,
            range: VOLUME,
            step: VOLUME_STEP,
            set: |c, v| c.audio.volume = v as u32,
        }),

        _ => None,
    }
}
pub(super) fn adjust_gauge(row: RowKind, cfg: &mut Config, adjust: Adjustment) {
    let Some(g) = gauge(row, cfg) else { return };
    let min = *g.range.start();
    let max = *g.range.end();
    let value = match adjust {
        Adjustment::Steps(dir) => g.value + dir as f32 * g.step,
        Adjustment::Fraction(f) => min + f * (max - min),
    };
    let snapped = (value / g.step).round() / (1. / g.step);
    (g.set)(cfg, snapped.clamp(min, max));
}
pub(super) fn row_label(row: RowKind) -> &'static str {
    match row {
        RowKind::WindowMode => "Window Mode",
        RowKind::WindowResolution => "Window Resolution",
        RowKind::AspectRatio => "Aspect Ratio",
        RowKind::HudAspect => "Widescreen HUD",
        RowKind::FieldOfView => "Field of View",
        RowKind::InternalScale => "Internal Resolution",
        RowKind::AntiAliasing => "Anti-Aliasing",
        RowKind::AnisotropicFiltering => "Anisotropic Filtering",
        RowKind::SharpFilter => "Scaling Filter",
        RowKind::Vsync => "VSync",
        RowKind::CustomTextures => "Custom Textures",
        RowKind::FpsLimit => "Frame Rate",
        RowKind::ShowFps => "FPS Counter",
        RowKind::ResetDisplay => "Reset Display Defaults",
        RowKind::ControlScheme => "Control Scheme",
        RowKind::ButtonPrompts => "Button Prompts",
        RowKind::MouseSensitivity => "Mouse Sensitivity",
        RowKind::InvertMouseY => "Invert Mouse Y",
        RowKind::StickSensitivity => "Right Stick Sensitivity",
        RowKind::InvertStickY => "Invert Right Stick Y",
        RowKind::StickDeadzone => "Stick Deadzone",
        RowKind::Gamepad => "Gamepad",
        RowKind::Rumble => "Rumble",
        RowKind::Bind(action) => action.label(),
        RowKind::ResetControls => "Reset Controls Defaults",
        RowKind::Volume => "Master Volume",
        RowKind::MuteInBackground => "Mute in Background",
        RowKind::Pad(i) => PAD_LABELS[i],
        RowKind::Device => "Output Device",
        RowKind::Quit => "Quit to Desktop",
        RowKind::ResetAudio => "Reset Audio Defaults",
        RowKind::Section(title) => title,
    }
}

pub(super) enum ValueWidget {
    OnOff(bool),
    Pair(&'static str, &'static str, bool),
    Gauge(f32),
    Stepper(String),
    Input(InputCode, Action),
    Action(&'static str),
}

pub(super) fn row_widget(row: RowKind, cfg: &Config) -> ValueWidget {
    match row {
        RowKind::WindowMode => ValueWidget::Pair("Windowed", "Fullscreen", cfg.display.fullscreen),
        RowKind::WindowResolution => {
            if cfg.display.fullscreen {
                ValueWidget::Stepper("Native".into())
            } else {
                ValueWidget::Stepper(format!("{} x {}", cfg.display.window_width, cfg.display.window_height))
            }
        }
        RowKind::AspectRatio => ValueWidget::Stepper(cfg.display.aspect.label().into()),
        RowKind::HudAspect => ValueWidget::Stepper(cfg.display.hud_aspect.label().into()),
        RowKind::InternalScale => {
            let s = cfg.display.res_scale;
            ValueWidget::Stepper(format!("{s}x  ({}x{})", 640 * s, 224 * s))
        }
        RowKind::AntiAliasing => ValueWidget::Stepper(cfg.display.anti_aliasing.label().into()),
        RowKind::AnisotropicFiltering => ValueWidget::Stepper(cfg.display.anisotropy.label().into()),
        RowKind::SharpFilter => ValueWidget::Pair("Smooth", "Sharp", cfg.display.sharp_filter),
        RowKind::Vsync => ValueWidget::OnOff(cfg.display.vsync),
        RowKind::CustomTextures => ValueWidget::OnOff(cfg.display.custom_textures),
        RowKind::FpsLimit => ValueWidget::Stepper(cfg.display.fps_limit.label().into()),
        RowKind::ShowFps => ValueWidget::OnOff(cfg.display.show_fps),
        RowKind::ResetDisplay => ValueWidget::Action("Confirm"),
        RowKind::ControlScheme => ValueWidget::Pair("Classic", "Modern", cfg.controls.modern),
        RowKind::ButtonPrompts => ValueWidget::Stepper(cfg.controls.button_prompts.label().into()),
        RowKind::InvertMouseY => ValueWidget::OnOff(cfg.controls.invert_mouse_y),
        RowKind::InvertStickY => ValueWidget::OnOff(cfg.controls.invert_stick_y),
        RowKind::Gamepad => ValueWidget::OnOff(cfg.controls.gamepad),
        RowKind::Rumble => ValueWidget::OnOff(cfg.controls.rumble),
        RowKind::Bind(action) => ValueWidget::Input(cfg.controls.bindings.get(action), action),
        RowKind::ResetControls => ValueWidget::Action("Confirm"),
        RowKind::MuteInBackground => ValueWidget::OnOff(cfg.audio.mute_in_background),
        RowKind::Pad(i) => {
            ValueWidget::Stepper(PAD_LABELS[cfg.controls.pad_buttons[i].trailing_zeros() as usize].into())
        }
        RowKind::Device => {
            ValueWidget::Stepper(cfg.audio.device.as_deref().unwrap_or("System Default").chars().take(20).collect())
        }
        RowKind::Quit => ValueWidget::Action("Quit"),
        RowKind::ResetAudio => ValueWidget::Action("Confirm"),
        RowKind::Section(_) => ValueWidget::Action(""),
        RowKind::FieldOfView
        | RowKind::MouseSensitivity
        | RowKind::StickSensitivity
        | RowKind::StickDeadzone
        | RowKind::Volume => ValueWidget::Gauge(gauge(row, cfg).unwrap().fraction()),
    }
}

pub(super) fn row_description(row: RowKind, cfg: &Config) -> (String, &'static str) {
    match row {
        RowKind::WindowMode => {
            if cfg.display.fullscreen {
                ("[Fullscreen]".into(), "Borderless fullscreen matching your desktop.")
            } else {
                ("[Windowed]".into(), "Runs in a resizable window at the chosen size.")
            }
        }
        RowKind::WindowResolution => {
            if cfg.display.fullscreen {
                ("[Native]".into(), "Switch to Windowed mode to pick a custom size.")
            } else {
                (
                    format!("[{} x {}]", cfg.display.window_width, cfg.display.window_height),
                    "Sets the window size in Windowed mode.",
                )
            }
        }
        RowKind::AspectRatio => {
            (format!("[{}]", cfg.display.aspect.label()), "Adjusts horizontal field of view and aspect.")
        }
        RowKind::HudAspect => (
            format!("[{}]", cfg.display.hud_aspect.label()),
            match cfg.display.hud_aspect {
                HudAspectPreset::Anchored => "Keeps 2D UI aspect-correct; anchors HUD to edges.",
                HudAspectPreset::Centered => "Keeps 2D menus and HUD in the centered 4:3 area.",
                HudAspectPreset::Stretched => "Stretches 2D UI to fill the widescreen frame.",
            },
        ),
        RowKind::FieldOfView => {
            (format!("[{:.0}%]", cfg.display.fov_scale * 100.0), "Adjusts the 3D camera field of view (100% base).")
        }
        RowKind::InternalScale => {
            let s = cfg.display.res_scale;
            (format!("[{s}x ({}x{})]", 640 * s, 224 * s), "Changes the internal 3D rendering resolution.")
        }
        RowKind::AntiAliasing => (
            format!("[{}]", cfg.display.anti_aliasing.label()),
            match cfg.display.anti_aliasing {
                AntiAliasing::Off => "Disables anti-aliasing for raw geometry edges.",
                AntiAliasing::Fxaa => "Fast post-process edge smoothing.",
                AntiAliasing::Msaa4x => "Hardware 4x multisampling on 3D geometry.",
                AntiAliasing::Msaa4xFxaa => "Combines 4x hardware MSAA with FXAA.",
            },
        ),
        RowKind::AnisotropicFiltering => {
            (format!("[{}]", cfg.display.anisotropy.label()), "Sharpens angled floors and walls with mipmaps.")
        }
        RowKind::SharpFilter => {
            if cfg.display.sharp_filter {
                ("[Sharp]".into(), "Uses nearest-neighbor scaling for crisp pixels.")
            } else {
                ("[Smooth]".into(), "Uses bilinear filtering when scaling the frame.")
            }
        }
        RowKind::Vsync => (
            if cfg.display.vsync { "[ON]".into() } else { "[OFF]".into() },
            "Syncs window frames with your monitor refresh.",
        ),
        RowKind::CustomTextures => (
            if cfg.display.custom_textures { "[ON]".into() } else { "[OFF]".into() },
            "Uses HD texture packs from the textures folder.",
        ),
        RowKind::FpsLimit => (
            format!("[{}]", cfg.display.fps_limit.label()),
            match cfg.display.fps_limit {
                FpsLimit::Fps60 => "Locks rendering to the native 60 Hz simulation.",
                FpsLimit::Uncapped => "Interpolates to your monitor refresh or uncapped FPS.",
                _ => "Interpolates rendering up to this frame rate cap.",
            },
        ),
        RowKind::ShowFps => (
            if cfg.display.show_fps { "[ON]".into() } else { "[OFF]".into() },
            "Shows the live frame rate in the top-right corner.",
        ),
        RowKind::ResetDisplay => ("[Reset Display]".into(), "Restores all display settings to defaults."),
        RowKind::ControlScheme => {
            if cfg.controls.modern {
                ("[Modern]".into(), "WASD, mouse look, LMB attack, RMB magic, dual-stick.")
            } else {
                ("[Classic]".into(), "Original PS2 tank and shoulder controls.")
            }
        }
        RowKind::ButtonPrompts => (
            format!("[{}]", cfg.controls.button_prompts.label()),
            match cfg.controls.button_prompts {
                PromptStyle::Auto => "Switches icons automatically on keyboard or pad use.",
                PromptStyle::KeyboardMouse => "Always displays Keyboard and Mouse button icons.",
                PromptStyle::Gamepad => "Always displays PlayStation controller button icons.",
            },
        ),
        RowKind::MouseSensitivity => {
            (format!("[{:.1}x]", cfg.controls.mouse_sensitivity), "Adjusts mouse camera speed in Modern Controls.")
        }
        RowKind::InvertMouseY => (
            if cfg.controls.invert_mouse_y { "[ON]".into() } else { "[OFF]".into() },
            "Inverts vertical mouse look in Modern Controls.",
        ),
        RowKind::StickSensitivity => {
            (format!("[{:.1}x]", cfg.controls.stick_sensitivity), "Adjusts right stick speed in Modern Controls.")
        }
        RowKind::InvertStickY => (
            if cfg.controls.invert_stick_y { "[ON]".into() } else { "[OFF]".into() },
            "Inverts vertical right-stick look.",
        ),
        RowKind::StickDeadzone => {
            (format!("[{:.0}%]", cfg.controls.stick_deadzone * 100.0), "Ignores small stick deflections near center.")
        }
        RowKind::Gamepad => (
            if cfg.controls.gamepad { "[ON]".into() } else { "[OFF]".into() },
            "Turn off if a controller moves you on its own.",
        ),
        RowKind::Rumble => {
            (if cfg.controls.rumble { "[ON]".into() } else { "[OFF]".into() }, "Lets the game vibrate your gamepad.")
        }
        RowKind::Bind(action) => (
            format!("[{}]", input_label(cfg.controls.bindings.get(action))),
            match action {
                Action::MoveForward | Action::MoveBack | Action::StrafeLeft | Action::StrafeRight => {
                    "Move/strafe in-game and navigate menus. Press Enter."
                }
                Action::Triangle => "Sword attack / menu detail (Triangle). Press Enter.",
                Action::Square => "Cast equipped Magic Ring (Square). Press Enter.",
                Action::Cross => "Interact, confirm, or hold to walk slowly (Cross).",
                Action::Circle => "Cycle Magic Ring (or Wheel) / Cancel menu (Circle).",
                Action::Select => "Use equipped Quick Item (Select). Press Enter.",
                Action::Start => "Open inventory, rings, and camp menu (Start).",
                Action::L1 => "Previous menu tab/page (L1). Press Enter to rebind.",
                Action::R1 => "Next menu tab/page (R1). Press Enter to rebind.",
                Action::L2 => "Look up / page up (L2). Press Enter to rebind.",
                Action::R2 => "Look down / page down (R2). Press Enter to rebind.",
            },
        ),
        RowKind::ResetControls => ("[Reset Controls]".into(), "Restores all control settings to defaults."),
        RowKind::Volume => (format!("[{}%]", cfg.audio.volume), "Sets the loudness of all game sound and movies."),
        RowKind::MuteInBackground => (
            if cfg.audio.mute_in_background { "[ON]".into() } else { "[OFF]".into() },
            "Silences the game while another window is active.",
        ),
        RowKind::Pad(_) => ("[Gamepad]".into(), "Choose the action sent by this physical button."),
        RowKind::Device => (
            format!(
                "[{}]",
                cfg.audio.device.as_deref().unwrap_or("System Default").chars().take(48).collect::<String>()
            ),
            "Select the audio playback device.",
        ),
        RowKind::Quit => ("[Quit]".into(), "Exit the game. Unsaved progress will be lost."),
        RowKind::ResetAudio => ("[Reset Audio]".into(), "Restores the audio settings to defaults."),
        RowKind::Section(_) => (String::new(), ""),
    }
}

pub(super) fn cycle<T: Copy + PartialEq>(value: &mut T, choices: &[T], dir: i32) {
    let current = choices.iter().position(|v| v == value).unwrap_or_default();
    *value = choices[cycle_index(current, choices.len(), dir)];
}

/// Pointer clicks choose a side, keyboard and controller input flip the same field.
pub(super) struct Toggle {
    pub field: fn(&mut Config) -> &mut bool,
    pub left_value: bool,
    pub fullscreen: bool,
}
pub(super) fn toggle(row: RowKind) -> Option<Toggle> {
    let field: fn(&mut Config) -> &mut bool = match row {
        RowKind::WindowMode => |c| &mut c.display.fullscreen,
        RowKind::SharpFilter => |c| &mut c.display.sharp_filter,
        RowKind::ControlScheme => |c| &mut c.controls.modern,
        RowKind::Vsync => |c| &mut c.display.vsync,
        RowKind::CustomTextures => |c| &mut c.display.custom_textures,
        RowKind::ShowFps => |c| &mut c.display.show_fps,
        RowKind::InvertMouseY => |c| &mut c.controls.invert_mouse_y,
        RowKind::InvertStickY => |c| &mut c.controls.invert_stick_y,
        RowKind::Gamepad => |c| &mut c.controls.gamepad,
        RowKind::Rumble => |c| &mut c.controls.rumble,
        RowKind::MuteInBackground => |c| &mut c.audio.mute_in_background,
        _ => return None,
    };
    Some(Toggle {
        field,
        left_value: !matches!(row, RowKind::WindowMode | RowKind::SharpFilter | RowKind::ControlScheme),
        fullscreen: row == RowKind::WindowMode,
    })
}
