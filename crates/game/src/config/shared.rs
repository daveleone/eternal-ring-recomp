use super::*;

struct State {
    saved: Config,
    window_ratio: f32,
    config: Config,
    /// From `ER_ASPECT`, until an aspect is picked.
    aspect_override: Option<f32>,
}

impl State {
    fn effective_aspect(&self) -> f32 {
        self.aspect_override.unwrap_or_else(|| {
            if self.config.display.aspect == AspectPreset::Auto {
                self.window_ratio
            } else {
                self.config.display.aspect.ratio()
            }
        })
    }
}

/// The settings every thread sees. Readers poll [`SharedConfig::generation`]
/// and take a [`SharedConfig::snapshot`] only when it moves.
pub struct SharedConfig {
    state: RwLock<State>,
    gain: AtomicU32,
    background_gain: AtomicU32,
    path: Option<PathBuf>,
    generation: AtomicU64,
    aspect: Arc<AtomicU32>,
    fov: Arc<AtomicU32>,
    hud_aspect: Arc<AtomicU32>,
}

enum Reset {
    Display,
    Controls,
}
impl SharedConfig {
    /// From the file at `path`, saved back there on every change.
    pub fn load(path: PathBuf) -> Arc<Self> {
        Self::load_with(path, |name| std::env::var(name).ok())
    }
    pub(super) fn load_with(path: PathBuf, var: impl Fn(&str) -> Option<String>) -> Arc<Self> {
        let saved = Config::read(&path);
        let mut config = saved.clone();
        let aspect_override = config.apply_env(var);
        Self::build(saved, config, aspect_override, Some(path))
    }

    /// Never saved.
    #[cfg(test)]
    pub fn new(config: Config) -> Arc<Self> {
        Self::with(config, None, None)
    }

    #[cfg(test)]
    pub(super) fn with(config: Config, aspect_override: Option<f32>, path: Option<PathBuf>) -> Arc<Self> {
        Self::build(config.clone(), config, aspect_override, path)
    }
    fn build(saved: Config, mut config: Config, aspect_override: Option<f32>, path: Option<PathBuf>) -> Arc<Self> {
        config.clamp();
        let gain = config.audio.gain().to_bits();
        let background = if config.audio.mute_in_background { 0 } else { gain };
        let window_ratio = config.display.window_width as f32 / config.display.window_height as f32;
        let fov_bits = config.display.fov_scale.to_bits();
        let hud_mode = config.display.hud_aspect.runtime_mode() as u32;
        let state = State { saved, window_ratio, config, aspect_override };
        let aspect = Arc::new(AtomicU32::new(state.effective_aspect().to_bits()));
        let fov = Arc::new(AtomicU32::new(fov_bits));
        let hud_aspect = Arc::new(AtomicU32::new(hud_mode));
        Arc::new(SharedConfig {
            state: RwLock::new(state),
            gain: AtomicU32::new(gain),
            background_gain: AtomicU32::new(background),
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

    pub fn gain(&self, focused: bool) -> f32 {
        let value = if focused { &self.gain } else { &self.background_gain };
        f32::from_bits(value.load(Ordering::Relaxed))
    }
    pub fn window_size(&self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        state.window_ratio = w as f32 / h as f32;
        self.aspect.store(state.effective_aspect().to_bits(), Ordering::Relaxed);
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
        self.edit(None, f)
    }

    pub fn reset_display(&self) {
        self.edit(Some(Reset::Display), |cfg| cfg.display = Default::default())
    }
    pub fn reset_controls(&self) {
        self.edit(Some(Reset::Controls), |cfg| cfg.controls = Default::default())
    }

    fn edit(&self, reset: Option<Reset>, f: impl FnOnce(&mut Config)) {
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        let before = state.config.clone();
        f(&mut state.config);
        state.config.clamp();
        if state.config == before && reset.is_none() {
            return;
        }
        let gain = state.config.audio.gain().to_bits();
        self.gain.store(gain, Ordering::Relaxed);
        self.background_gain.store(if state.config.audio.mute_in_background { 0 } else { gain }, Ordering::Relaxed);
        // Keep the file values of fields still controlled by the environment.
        let mut saved = state.config.clone();
        macro_rules! preserve {
            ($group:ident, $($field:ident),+) => {
                $(if before.$group.$field == state.config.$group.$field {
                    saved.$group.$field = state.saved.$group.$field;
                })+
            };
        }
        if !matches!(reset, Some(Reset::Display)) {
            preserve!(display, aspect, res_scale, fov_scale, hud_aspect, anisotropy, vsync, custom_textures, fps_limit);
        }
        if !matches!(reset, Some(Reset::Controls)) {
            preserve!(controls, modern, mouse_sensitivity);
        }
        state.saved = saved;
        if matches!(reset, Some(Reset::Display)) || state.config.display.aspect != before.display.aspect {
            state.aspect_override = None;
        }
        self.aspect.store(state.effective_aspect().to_bits(), Ordering::Relaxed);
        self.fov.store(state.config.display.fov_scale.to_bits(), Ordering::Relaxed);
        self.hud_aspect.store(state.config.display.hud_aspect.runtime_mode() as u32, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(path) = &self.path
            && let Err(e) = state.saved.save(path)
        {
            eprintln!("[config] saving the settings: {e:#}");
        }
    }
}
