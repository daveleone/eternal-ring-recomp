//! Player settings, kept in a TOML file and shared between the window, the
//! gamepad thread and the game thread. Environment variables still override
//! the file for one run.

mod bindings;
mod display;
mod shared;
use anyhow::{Context, Result};
pub use bindings::*;
pub use display::*;
use runtime::prompts::{MouseIcon, PromptBindingSet, PromptIcon, PromptMode};
use serde::de::Deserializer;
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
pub use shared::SharedConfig;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Percent.
    pub volume: u32,
    /// Silence while another window has the focus.
    pub mute_in_background: bool,
    pub device: Option<String>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig { device: None, volume: 100, mute_in_background: false }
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

fn parse_on_off(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" => Some(false),
        "1" | "true" | "on" | "yes" => Some(true),
        _ => None,
    }
}

pub const FOV_STEP: f32 = 0.05;
pub const SENSITIVITY_STEP: f32 = 0.1;
pub const DEADZONE_STEP: f32 = 0.05;
pub const VOLUME_STEP: f32 = 5.;
pub const VOLUME: std::ops::RangeInclusive<f32> = 0.0..=100.0;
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
    /// Values that cannot be read become the defaults. The next save would
    /// lose them, so the file is then copied first (see [`keep_copy`]).
    fn read(path: &Path) -> Self {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
            Err(e) => {
                eprintln!("[config] {}: {e}; using the defaults", path.display());
                keep_copy(path);
                return Config::default();
            }
        };
        let mut config = match toml::from_str::<Config>(&text) {
            Ok(config) => config,
            Err(e) => {
                eprintln!("[config] {}: {e}", path.display());
                keep_copy(path);
                Config::salvage(&text)
            }
        };
        if config.controls.bindings == KeyBindings::legacy_default() {
            config.controls.bindings = KeyBindings::default();
        }
        config.clamp();
        config
    }

    /// The settings in `text` that are valid by themselves.
    fn salvage(text: &str) -> Self {
        let Ok(mut table) = text.parse::<toml::Table>() else {
            eprintln!("[config] not valid TOML; using the defaults");
            return Config::default();
        };
        drop_invalid(&mut table, &mut Vec::new());
        table.try_into().unwrap_or_default()
    }

    /// Returns an `ER_ASPECT` that no preset matches.
    fn apply_env(&mut self, var: impl Fn(&str) -> Option<String>) -> Option<f32> {
        let mut custom_aspect = None;
        if let Some(ratio) = var("ER_ASPECT").as_deref().and_then(parse_aspect) {
            match AspectPreset::from_ratio(ratio) {
                Some(preset) => self.display.aspect = preset,
                None => custom_aspect = Some(ratio),
            }
        } else if var("ER_WIDESCREEN").as_deref().and_then(parse_on_off) == Some(false) {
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
        if let Some(classic) = var("ER_CLASSIC_CONTROLS").as_deref().and_then(parse_on_off) {
            self.controls.modern = !classic;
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
        if c.pad_buttons.iter().any(|b| !b.is_power_of_two())
            || c.pad_buttons.iter().fold(0, |mask, b| mask | b) != u16::MAX
        {
            c.pad_buttons = defaults.pad_buttons;
        }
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

/// Removes the values, at any depth, that a [`Config`] holding nothing else
/// would not load with. `path` leads to `table`.
fn drop_invalid(table: &mut toml::Table, path: &mut Vec<String>) {
    table.retain(|key, value| {
        path.push(key.to_owned());
        let alone = path.iter().rev().fold(value.clone(), |v, k| toml::Table::from_iter([(k.clone(), v)]).into());
        let keep = alone.try_into::<Config>().is_ok()
            || match value {
                toml::Value::Table(inner) => {
                    drop_invalid(inner, path);
                    !inner.is_empty()
                }
                _ => {
                    eprintln!("[config] ignoring {} = {value}", path.join("."));
                    false
                }
            };
        path.pop();
        keep
    });
}

/// Copies the settings to `settings.toml.bak`.
fn keep_copy(path: &Path) {
    let mut copy = path.as_os_str().to_owned();
    copy.push(".bak");
    let copy = PathBuf::from(copy);
    match std::fs::copy(path, &copy) {
        Ok(_) => eprintln!("[config] the file as it was is kept in {}", copy.display()),
        Err(e) => eprintln!("[config] copying it to {}: {e}", copy.display()),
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
        config.audio = AudioConfig { device: None, volume: 35, mute_in_background: true };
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
    fn one_bad_value_does_not_reset_the_others() {
        let dir = temp_dir("salvage");
        std::fs::create_dir_all(&dir).unwrap();
        let (path, backup) = (dir.join("settings.toml"), dir.join("settings.toml.bak"));
        let text = r#"
audio = 5
[display]
aspect = "foo"
res_scale = -1
fullscreen = true
fps_limit = "144"
[controls]
rumble = false
stick_deadzone = "wide"
[controls.bindings]
cross = "KeyJ"
circle = 7
"#;
        std::fs::write(&path, text).unwrap();
        let mut expected = Config::default();
        expected.display.fullscreen = true;
        expected.display.fps_limit = FpsLimit::Fps144;
        expected.controls.rumble = false;
        expected.controls.bindings.set(Action::Cross, KeyCode::KeyJ);
        let shared = SharedConfig::load_with(path.clone(), |_| None);
        assert_eq!(shared.snapshot(), expected);

        // Saving keeps what was salvaged, and the copy what was not.
        shared.update(|c| c.audio.volume = 40);
        expected.audio.volume = 40;
        assert_eq!(Config::read(&path), expected);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), text);

        std::fs::remove_file(&backup).unwrap();
        Config::read(&path);
        assert!(!backup.exists(), "nothing to keep from a valid file");
        for bad in [&b"display = ["[..], b"\xFF"] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(Config::read(&path), Config::default());
            assert_eq!(std::fs::read(&backup).unwrap(), bad);
        }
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
        let gain = |volume| AudioConfig { device: None, volume, mute_in_background: false }.gain();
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
        for preset in AspectPreset::ALL.into_iter().filter(|p| *p != AspectPreset::Auto) {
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

    #[test]
    fn overrides_stay_out_of_saved_settings() {
        let path = temp_dir("temporary").join("settings.toml");
        let mut saved = Config::default();
        saved.display.res_scale = 2;
        saved.save(&path).unwrap();
        let shared = SharedConfig::load_with(path.clone(), |key| match key {
            "ER_RES_SCALE" => Some("4".into()),
            "ER_CLASSIC_CONTROLS" => Some("yes".into()),
            "ER_ASPECT" => Some("4:3".into()),
            _ => None,
        });
        assert_eq!(shared.snapshot().display.res_scale, 4);
        assert!(!shared.snapshot().controls.modern);
        shared.update(|c| c.audio.volume = 45);
        saved.audio.volume = 45;
        assert_eq!(Config::read(&path), saved);
        shared.update(|c| c.display.res_scale = 3);
        saved.display.res_scale = 3;
        assert_eq!(Config::read(&path), saved);
    }

    #[test]
    fn automatic_aspect_tracks_client_size() {
        let cfg = SharedConfig::new(Config::default());
        cfg.update(|c| c.display.aspect = AspectPreset::Auto);
        cfg.window_size(1600, 1000);
        assert_eq!(cfg.effective_aspect(), 1.6);
        cfg.window_size(0, 0);
        assert_eq!(cfg.effective_aspect(), 1.6);
        cfg.update(|c| c.display.aspect = AspectPreset::Ratio4x3);
        cfg.window_size(1920, 1080);
        assert_eq!(cfg.effective_aspect(), 4. / 3.);
    }
}
