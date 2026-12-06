//! Native Eternal Ring-styled PC Options overlay menu.
//!
//! Styled directly after Eternal Ring's in-game Options screen: centered
//! midnight-teal header banner with tricolor diamond finials, stacked
//! pure-black panels framed in notched antique-bronze double borders, pale
//! ice-cyan labels, silver-gold arrowhead cursor, slanted ON/OFF toggles,
//! multi-color MIN..MAX segmented gauges, and a yellow-tagged description box.
//!
//! Once the game has loaded its menu art, the text, title plate, cursor,
//! ON/OFF, gauges and footer prompts are drawn with the game's own font and
//! sprites; until then, and in tests, the built-in drawing stands in.

use crate::config::{
    Action, Anisotropy, AntiAliasing, AspectPreset, Config, FpsLimit, HudAspectPreset, InputCode, MouseBtn,
    PromptStyle, SharedConfig, input_label,
};
use crate::game_art::{self, GameArt, Image, Sprite};
use crate::menu_font::{GLYPH_H, GLYPH_W, glyph};
use runtime::prompts::{
    self, ACCENT_CIRCLE, ACCENT_CROSS, ACCENT_NEUTRAL, ACCENT_SELECT, ACCENT_SQUARE, ACCENT_TRIANGLE, ActiveInput,
    ICON_SIZE, InputDevice, MouseIcon,
};
use std::sync::{Arc, OnceLock};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

pub const MENU_W: u32 = 960;
pub const MENU_H: u32 = 540;

const HDR_X: i32 = 276;
const HDR_Y: i32 = 16;
const HDR_W: i32 = 408;
const HDR_H: i32 = 38;

const BOX_X: i32 = 50;
const BOX_W: i32 = 860;
const TOP_Y: i32 = 66;
const TOP_H: i32 = 304;
const DESC_Y: i32 = 376;
const DESC_H: i32 = 106;

const TAB_Y: i32 = 74;
const TAB_H: i32 = 26;
const TAB_W: i32 = 172;
/// Left edges of the tabs, in [`Tab::ALL`] order.
const TAB_X: [i32; 3] = [190, 394, 598];

const LIST_X: i32 = 68;
const LIST_Y: i32 = 112;
const LIST_W: i32 = 816;
const ROW_H: i32 = 28;
const ROW_PITCH: i32 = 31;
const VISIBLE_ROWS: usize = 8;

/// X position where value controls begin on each row.
const VAL_X: i32 = 550;
const VAL_MID_X: i32 = 716;

/// The game draws its menus on a 640 × 448 frame; its art is scaled by this
/// much to sit on this canvas as it sits on a 16:9 screen.
const ART_SX: f32 = 1.25;
const ART_SY: f32 = 1.2;

/// Common windowed resolutions offered in the Display tab.
const WINDOW_RESOLUTIONS: [(u32, u32); 5] = [(960, 540), (1280, 720), (1600, 900), (1920, 1080), (2560, 1440)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Display,
    Controls,
    Audio,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Display, Tab::Controls, Tab::Audio];

    fn index(self) -> usize {
        Tab::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    fn title(self) -> &'static str {
        match self {
            Tab::Display => "Display",
            Tab::Controls => "Controls",
            Tab::Audio => "Audio",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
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
    Rumble,
    Bind(Action),
    ResetControls,
    Volume,
    MuteInBackground,
    ResetAudio,
    /// A divider with a heading; never selected.
    Section(&'static str),
}

const DISPLAY_ROWS: &[RowKind] = &[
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
];

const CONTROLS_ROWS: &[RowKind] = &[
    RowKind::ControlScheme,
    RowKind::ButtonPrompts,
    RowKind::MouseSensitivity,
    RowKind::InvertMouseY,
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
    RowKind::ResetControls,
];

const AUDIO_ROWS: &[RowKind] = &[RowKind::Volume, RowKind::MuteInBackground, RowKind::ResetAudio];

/// Side effects requested by the menu that the window layer applies live.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MenuEffect {
    pub resize_window: Option<(u32, u32)>,
    pub set_fullscreen: Option<bool>,
}

pub struct OptionsMenu {
    config: Arc<SharedConfig>,
    /// The game's font and sprites, once it has loaded them.
    art: Arc<OnceLock<GameArt>>,
    /// Tracks whether the player last used Keyboard/Mouse or a Gamepad.
    active_input: Arc<ActiveInput>,
    open: bool,
    from_pause_menu: bool,
    tab: Tab,
    selected: usize,
    scroll: usize,
    rebinding: Option<Action>,
    hovered_row: Option<usize>,
    pixels: Vec<u8>,
    frame: u32,
}

impl OptionsMenu {
    pub fn new(config: Arc<SharedConfig>, art: Arc<OnceLock<GameArt>>, active_input: Arc<ActiveInput>) -> Self {
        OptionsMenu {
            config,
            art,
            active_input,
            open: false,
            from_pause_menu: false,
            tab: Tab::Display,
            selected: 0,
            scroll: 0,
            rebinding: None,
            hovered_row: None,
            pixels: vec![0; (MENU_W * MENU_H * 4) as usize],
            frame: 0,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_rebinding(&self) -> bool {
        self.rebinding.is_some()
    }

    pub fn open(&mut self) {
        self.open = true;
        self.from_pause_menu = false;
        self.rebinding = None;
    }

    /// Opens over the game's own pause-menu frame, keeping the outer backdrop
    /// transparent so the native bronze pillars remain visible around the boxes.
    pub fn open_from_pause_menu(&mut self) {
        self.open = true;
        self.from_pause_menu = true;
        self.rebinding = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.from_pause_menu = false;
        self.rebinding = None;
        self.hovered_row = None;
    }

    pub fn set_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.selected = 0;
            self.scroll = 0;
            self.rebinding = None;
            self.hovered_row = None;
        }
    }

    /// The next tab, or the one before when `dir` is negative, wrapping around.
    pub fn switch_tab(&mut self, dir: i32) {
        self.set_tab(Tab::ALL[cycle_index(self.tab.index(), Tab::ALL.len(), dir)]);
    }

    fn rows(&self) -> &'static [RowKind] {
        match self.tab {
            Tab::Display => DISPLAY_ROWS,
            Tab::Controls => CONTROLS_ROWS,
            Tab::Audio => AUDIO_ROWS,
        }
    }

    /// One selectable row up or down, wrapping around and stepping over dividers.
    fn move_selection(&mut self, dir: i32) {
        let len = self.rows().len();
        let mut next = self.selected;
        for _ in 0..len {
            next = cycle_index(next, len, dir);
            if is_selectable(self.rows()[next]) {
                break;
            }
        }
        self.selected = next;
        self.clamp_scroll();
        if self.selected > 0 && self.selected == self.scroll && !is_selectable(self.rows()[self.selected - 1]) {
            self.scroll -= 1;
        }
    }

    fn clamp_scroll(&mut self) {
        let len = self.rows().len();
        if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + VISIBLE_ROWS {
            self.scroll = self.selected + 1 - VISIBLE_ROWS;
        }
        let max_scroll = len.saturating_sub(VISIBLE_ROWS);
        self.scroll = self.scroll.min(max_scroll);
    }

    /// Handles a key press while the menu is open. Returns any window side effect.
    pub fn handle_key(&mut self, code: KeyCode) -> MenuEffect {
        if let Some(action) = self.rebinding {
            if code == KeyCode::Escape {
                self.rebinding = None;
            } else {
                let mut bound = false;
                self.config.update(|cfg| bound = cfg.controls.bindings.set(action, code));
                if bound {
                    self.rebinding = None;
                }
            }
            return MenuEffect::default();
        }

        match code {
            KeyCode::Escape | KeyCode::F9 | KeyCode::F10 => {
                self.close();
                MenuEffect::default()
            }
            KeyCode::Tab => {
                self.switch_tab(1);
                MenuEffect::default()
            }
            KeyCode::ArrowUp | KeyCode::KeyW => {
                self.move_selection(-1);
                MenuEffect::default()
            }
            KeyCode::ArrowDown | KeyCode::KeyS => {
                self.move_selection(1);
                MenuEffect::default()
            }
            KeyCode::ArrowLeft | KeyCode::KeyA => self.step_selected(-1),
            KeyCode::ArrowRight | KeyCode::KeyD => self.step_selected(1),
            KeyCode::Enter | KeyCode::Space | KeyCode::KeyE | KeyCode::KeyZ => self.activate_selected(),
            KeyCode::Backspace | KeyCode::KeyX => {
                self.close();
                MenuEffect::default()
            }
            _ => MenuEffect::default(),
        }
    }

    /// Binds a mouse button while waiting for a new binding.
    pub fn handle_mouse_rebind(&mut self, button: MouseButton) {
        if let Some(action) = self.rebinding
            && let Some(btn) = MouseBtn::from_winit(button)
        {
            let mut bound = false;
            self.config.update(|cfg| bound = cfg.controls.bindings.set(action, btn));
            if bound {
                self.rebinding = None;
            }
        }
    }

    /// Handles newly-pressed gamepad buttons while the menu is open.
    pub fn handle_pad(&mut self, pressed: u16) -> MenuEffect {
        use runtime::sif::pad::button;
        if self.rebinding.is_some() {
            if pressed & button::CIRCLE != 0 {
                self.rebinding = None;
            }
            return MenuEffect::default();
        }
        if pressed & button::UP != 0 {
            self.handle_key(KeyCode::ArrowUp)
        } else if pressed & button::DOWN != 0 {
            self.handle_key(KeyCode::ArrowDown)
        } else if pressed & button::LEFT != 0 {
            self.handle_key(KeyCode::ArrowLeft)
        } else if pressed & button::RIGHT != 0 {
            self.handle_key(KeyCode::ArrowRight)
        } else if pressed & (button::L1 | button::R1) != 0 {
            self.switch_tab(if pressed & button::L1 != 0 { -1 } else { 1 });
            MenuEffect::default()
        } else if pressed & button::CROSS != 0 {
            self.activate_selected()
        } else if pressed & (button::CIRCLE | button::START) != 0 {
            self.close();
            MenuEffect::default()
        } else {
            MenuEffect::default()
        }
    }

    /// Handles mouse cursor motion in normalized menu coordinates (`0..MENU_W`, `0..MENU_H`).
    pub fn handle_mouse_move(&mut self, mx: f32, my: f32) {
        if self.rebinding.is_some() {
            return;
        }
        let row = self.hit_row(mx, my).filter(|&idx| is_selectable(self.rows()[idx]));
        self.hovered_row = row;
        if let Some(idx) = row {
            self.selected = idx;
        }
    }

    /// Handles a left mouse click in menu coordinates (`0..MENU_W`, `0..MENU_H`).
    pub fn handle_mouse_click(&mut self, mx: f32, my: f32) -> MenuEffect {
        if self.rebinding.is_some() {
            self.rebinding = None;
            return MenuEffect::default();
        }
        let (x, y) = (mx as i32, my as i32);
        if (TAB_Y..TAB_Y + TAB_H).contains(&y)
            && let Some(i) = TAB_X.iter().position(|&tx| (tx..tx + TAB_W).contains(&x))
        {
            self.set_tab(Tab::ALL[i]);
            return MenuEffect::default();
        }
        if let Some(idx) = self.hit_row(mx, my).filter(|&idx| is_selectable(self.rows()[idx])) {
            self.selected = idx;
            let row = self.rows()[idx];
            if is_steppable(row) && x >= VAL_X {
                return self.click_value(row, x);
            }
            return self.activate_selected();
        }
        MenuEffect::default()
    }

    fn click_value(&mut self, row: RowKind, x: i32) -> MenuEffect {
        let mut effect = MenuEffect::default();
        let left_side = x < VAL_MID_X;
        match row {
            RowKind::Vsync => self.config.update(|cfg| cfg.display.vsync = left_side),
            RowKind::CustomTextures => self.config.update(|cfg| cfg.display.custom_textures = left_side),
            RowKind::ShowFps => self.config.update(|cfg| cfg.display.show_fps = left_side),
            RowKind::InvertMouseY => self.config.update(|cfg| cfg.controls.invert_mouse_y = left_side),
            RowKind::InvertStickY => self.config.update(|cfg| cfg.controls.invert_stick_y = left_side),
            RowKind::Rumble => self.config.update(|cfg| cfg.controls.rumble = left_side),
            RowKind::MuteInBackground => self.config.update(|cfg| cfg.audio.mute_in_background = left_side),
            RowKind::WindowMode => self.config.update(|cfg| {
                cfg.display.fullscreen = !left_side;
                effect.set_fullscreen = Some(cfg.display.fullscreen);
            }),
            RowKind::SharpFilter => self.config.update(|cfg| cfg.display.sharp_filter = !left_side),
            RowKind::ControlScheme => self.config.update(|cfg| cfg.controls.modern = !left_side),
            _ => return self.step_selected(if left_side { -1 } else { 1 }),
        }
        effect
    }

    /// Handles mouse wheel scrolling in the Controls list.
    pub fn handle_scroll(&mut self, delta_lines: i32) {
        if self.rebinding.is_some() {
            return;
        }
        let max_scroll = self.rows().len().saturating_sub(VISIBLE_ROWS);
        if delta_lines > 0 {
            self.scroll = self.scroll.saturating_sub(delta_lines as usize);
        } else if delta_lines < 0 {
            self.scroll = (self.scroll + (-delta_lines) as usize).min(max_scroll);
        }
        let rows = self.rows();
        let visible = self.scroll..(self.scroll + VISIBLE_ROWS).min(rows.len());
        if !visible.contains(&self.selected) {
            let mut candidates = visible.clone();
            let pick = if self.selected < visible.start {
                candidates.find(|&i| is_selectable(rows[i]))
            } else {
                candidates.rev().find(|&i| is_selectable(rows[i]))
            };
            if let Some(idx) = pick {
                self.selected = idx;
            }
        }
    }

    fn hit_row(&self, mx: f32, my: f32) -> Option<usize> {
        let (x, y) = (mx as i32, my as i32);
        if !(LIST_X..LIST_X + LIST_W).contains(&x) || y < LIST_Y {
            return None;
        }
        let rel = y - LIST_Y;
        let vis_idx = (rel / ROW_PITCH) as usize;
        if vis_idx >= VISIBLE_ROWS || rel % ROW_PITCH >= ROW_H {
            return None;
        }
        let idx = self.scroll + vis_idx;
        (idx < self.rows().len()).then_some(idx)
    }

    fn activate_selected(&mut self) -> MenuEffect {
        match self.rows()[self.selected] {
            RowKind::Bind(action) => {
                self.rebinding = Some(action);
                MenuEffect::default()
            }
            RowKind::ResetDisplay => {
                let mut effect = MenuEffect::default();
                self.config.update(|cfg| {
                    cfg.display = Default::default();
                    effect.set_fullscreen = Some(cfg.display.fullscreen);
                    effect.resize_window = Some((cfg.display.window_width, cfg.display.window_height));
                });
                effect
            }
            RowKind::ResetControls => {
                self.config.update(|cfg| {
                    cfg.controls = Default::default();
                });
                MenuEffect::default()
            }
            RowKind::ResetAudio => {
                self.config.update(|cfg| cfg.audio = Default::default());
                MenuEffect::default()
            }
            _ => self.step_selected(1),
        }
    }

    fn step_selected(&mut self, dir: i32) -> MenuEffect {
        let mut effect = MenuEffect::default();
        let row = self.rows()[self.selected];
        match row {
            RowKind::WindowMode => {
                self.config.update(|cfg| {
                    cfg.display.fullscreen = !cfg.display.fullscreen;
                    effect.set_fullscreen = Some(cfg.display.fullscreen);
                });
            }
            RowKind::WindowResolution => {
                self.config.update(|cfg| {
                    let cur = WINDOW_RESOLUTIONS
                        .iter()
                        .position(|&(w, h)| w == cfg.display.window_width && h == cfg.display.window_height)
                        .unwrap_or(1);
                    let next = cycle_index(cur, WINDOW_RESOLUTIONS.len(), dir);
                    let (w, h) = WINDOW_RESOLUTIONS[next];
                    cfg.display.window_width = w;
                    cfg.display.window_height = h;
                    if !cfg.display.fullscreen {
                        effect.resize_window = Some((w, h));
                    }
                });
            }
            RowKind::AspectRatio => {
                self.config.update(|cfg| {
                    let cur = AspectPreset::ALL.iter().position(|&a| a == cfg.display.aspect).unwrap_or(0);
                    let next = cycle_index(cur, AspectPreset::ALL.len(), dir);
                    cfg.display.aspect = AspectPreset::ALL[next];
                });
            }
            RowKind::HudAspect => {
                self.config.update(|cfg| {
                    let cur = HudAspectPreset::ALL.iter().position(|&h| h == cfg.display.hud_aspect).unwrap_or(0);
                    let next = cycle_index(cur, HudAspectPreset::ALL.len(), dir);
                    cfg.display.hud_aspect = HudAspectPreset::ALL[next];
                });
            }
            RowKind::FieldOfView => {
                self.config.update(|cfg| {
                    let pct = ((cfg.display.fov_scale * 20.0).round() as i32 + dir).clamp(15, 27);
                    cfg.display.fov_scale = pct as f32 / 20.0;
                });
            }
            RowKind::InternalScale => {
                self.config.update(|cfg| {
                    let next = (cfg.display.res_scale as i32 + dir).clamp(1, 4) as u32;
                    cfg.display.res_scale = next;
                });
            }
            RowKind::AntiAliasing => {
                self.config.update(|cfg| {
                    let cur = AntiAliasing::ALL.iter().position(|&a| a == cfg.display.anti_aliasing).unwrap_or(0);
                    let next = cycle_index(cur, AntiAliasing::ALL.len(), dir);
                    cfg.display.anti_aliasing = AntiAliasing::ALL[next];
                });
            }
            RowKind::AnisotropicFiltering => {
                self.config.update(|cfg| {
                    let cur = Anisotropy::ALL.iter().position(|&a| a == cfg.display.anisotropy).unwrap_or(0);
                    let next = cycle_index(cur, Anisotropy::ALL.len(), dir);
                    cfg.display.anisotropy = Anisotropy::ALL[next];
                });
            }
            RowKind::SharpFilter => {
                self.config.update(|cfg| {
                    cfg.display.sharp_filter = !cfg.display.sharp_filter;
                });
            }
            RowKind::Vsync => {
                self.config.update(|cfg| {
                    cfg.display.vsync = !cfg.display.vsync;
                });
            }
            RowKind::CustomTextures => {
                self.config.update(|cfg| {
                    cfg.display.custom_textures = !cfg.display.custom_textures;
                });
            }
            RowKind::FpsLimit => {
                self.config.update(|cfg| {
                    let cur = FpsLimit::ALL.iter().position(|&f| f == cfg.display.fps_limit).unwrap_or(0);
                    let next = cycle_index(cur, FpsLimit::ALL.len(), dir);
                    cfg.display.fps_limit = FpsLimit::ALL[next];
                });
            }
            RowKind::ShowFps => {
                self.config.update(|cfg| {
                    cfg.display.show_fps = !cfg.display.show_fps;
                });
            }
            RowKind::ControlScheme => {
                self.config.update(|cfg| {
                    cfg.controls.modern = !cfg.controls.modern;
                });
            }
            RowKind::ButtonPrompts => {
                self.config.update(|cfg| {
                    let cur = PromptStyle::ALL.iter().position(|&p| p == cfg.controls.button_prompts).unwrap_or(0);
                    let next = cycle_index(cur, PromptStyle::ALL.len(), dir);
                    cfg.controls.button_prompts = PromptStyle::ALL[next];
                });
            }
            RowKind::MouseSensitivity => {
                self.config.update(|cfg| {
                    let next = ((cfg.controls.mouse_sensitivity * 10.0).round() as i32 + dir).clamp(2, 30);
                    cfg.controls.mouse_sensitivity = next as f32 / 10.0;
                });
            }
            RowKind::InvertMouseY => {
                self.config.update(|cfg| {
                    cfg.controls.invert_mouse_y = !cfg.controls.invert_mouse_y;
                });
            }
            RowKind::StickSensitivity => {
                self.config.update(|cfg| {
                    let next = ((cfg.controls.stick_sensitivity * 10.0).round() as i32 + dir).clamp(5, 25);
                    cfg.controls.stick_sensitivity = next as f32 / 10.0;
                });
            }
            RowKind::InvertStickY => {
                self.config.update(|cfg| {
                    cfg.controls.invert_stick_y = !cfg.controls.invert_stick_y;
                });
            }
            RowKind::StickDeadzone => {
                self.config.update(|cfg| {
                    let next = ((cfg.controls.stick_deadzone * 20.0).round() as i32 + dir).clamp(1, 8);
                    cfg.controls.stick_deadzone = next as f32 / 20.0;
                });
            }
            RowKind::Rumble => self.config.update(|cfg| cfg.controls.rumble = !cfg.controls.rumble),
            RowKind::Volume => {
                self.config.update(|cfg| {
                    cfg.audio.volume = (cfg.audio.volume as i32 + dir * 5).clamp(0, 100) as u32;
                });
            }
            RowKind::MuteInBackground => {
                self.config.update(|cfg| cfg.audio.mute_in_background = !cfg.audio.mute_in_background);
            }
            RowKind::Bind(_)
            | RowKind::ResetDisplay
            | RowKind::ResetControls
            | RowKind::ResetAudio
            | RowKind::Section(_) => {}
        }
        effect
    }

    /// Rasterises the current menu state into the `MENU_W × MENU_H` RGBA8 buffer.
    pub fn render(&mut self) -> &[u8] {
        self.frame = self.frame.wrapping_add(1);
        let cfg = self.config.snapshot();
        let pulse = ((self.frame as f32 * 0.09).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
        let tab = self.tab;
        let rows = self.rows();
        let scroll = self.scroll;
        let selected = self.selected;
        let rebinding = self.rebinding;
        let from_pause = self.from_pause_menu;
        let device = self.active_input.effective(cfg.controls.button_prompts.runtime_mode());

        let mut canvas = Canvas {
            width: MENU_W as i32,
            height: MENU_H as i32,
            pixels: &mut self.pixels,
            art: self.art.get(),
            tick: self.frame,
        };
        let widescreen_pillars_shifted =
            cfg.display.hud_aspect != HudAspectPreset::Stretched && cfg.display.aspect != AspectPreset::Ratio4x3;
        if from_pause && !widescreen_pillars_shifted {
            canvas.clear();
        } else {
            canvas.fill_backdrop();
        }

        // Compact centered midnight-teal header banner with tricolor diamond finials.
        canvas.draw_header_banner(HDR_X, HDR_Y, HDR_W, HDR_H, "PC Options");

        // Top pure-black box with notched antique-bronze double border.
        canvas.draw_notched_box(BOX_X, TOP_Y, BOX_W, TOP_H, 238);

        // Minimal inline section tabs at top of the options box.
        draw_tabs(&mut canvas, tab, device);

        // Option rows.
        let end = (scroll + VISIBLE_ROWS).min(rows.len());
        for (vis_idx, idx) in (scroll..end).enumerate() {
            let y = LIST_Y + (vis_idx as i32) * ROW_PITCH;
            let row = rows[idx];
            let is_sel = idx == selected;
            let listening = matches!(row, RowKind::Bind(a) if rebinding == Some(a));
            draw_row(&mut canvas, y, row, &cfg, is_sel, listening, pulse);
        }

        // Subtle antique-bronze scrollbar when the active tab overflows.
        if rows.len() > VISIBLE_ROWS {
            let sb_x = BOX_X + BOX_W - 18;
            let sb_y = LIST_Y + 2;
            let sb_h = (VISIBLE_ROWS as i32) * ROW_PITCH - 8;
            canvas.fill_rect(sb_x, sb_y, 5, sb_h, [20, 18, 14, 220]);
            canvas.draw_rect_outline(sb_x, sb_y, 5, sb_h, [92, 78, 50, 220]);
            let thumb_h = ((VISIBLE_ROWS as f32 / rows.len() as f32) * sb_h as f32).round().max(26.0) as i32;
            let max_scroll = (rows.len() - VISIBLE_ROWS) as f32;
            let thumb_y = sb_y + ((scroll as f32 / max_scroll) * (sb_h - thumb_h) as f32).round() as i32;
            canvas.fill_rect(sb_x + 1, thumb_y, 3, thumb_h, [186, 160, 108, 255]);
        }

        // Bottom pure-black description box with yellow active tag + crisp white explanation.
        canvas.draw_notched_box(BOX_X, DESC_Y, BOX_W, DESC_H, 238);
        let cur_row = rows[selected];
        let (tag, desc) = if rebinding.is_some() {
            ("[PRESS INPUT]".to_owned(), "Press a key or mouse button, or Esc to cancel.")
        } else {
            row_description(cur_row, &cfg)
        };
        canvas.draw_text_er(BOX_X + 28, DESC_Y + 18, &tag, 2, [242, 232, 74, 255]);
        canvas.draw_text_er_wrapped(BOX_X + 28, DESC_Y + 56, BOX_W - 56, desc, 1, [238, 238, 238, 255]);

        // Bottom footer prompt strip adapting to Keyboard/Mouse vs. Controller.
        draw_footer(&mut canvas, tab, rebinding.is_some(), device);

        &self.pixels
    }
}

fn is_steppable(row: RowKind) -> bool {
    !matches!(
        row,
        RowKind::Bind(_) | RowKind::ResetDisplay | RowKind::ResetControls | RowKind::ResetAudio | RowKind::Section(_)
    )
}

fn is_selectable(row: RowKind) -> bool {
    !matches!(row, RowKind::Section(_))
}

fn is_dimmed(row: RowKind, cfg: &Config) -> bool {
    match row {
        RowKind::WindowResolution => cfg.display.fullscreen,
        RowKind::HudAspect => cfg.display.aspect == AspectPreset::Ratio4x3,
        RowKind::MouseSensitivity
        | RowKind::InvertMouseY
        | RowKind::StickSensitivity
        | RowKind::InvertStickY
        | RowKind::StickDeadzone
        | RowKind::Bind(_) => !cfg.controls.modern,
        _ => false,
    }
}

fn cycle_index(cur: usize, len: usize, dir: i32) -> usize {
    if dir >= 0 { (cur + 1) % len } else { (cur + len - 1) % len }
}

fn row_label(row: RowKind) -> &'static str {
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
        RowKind::Rumble => "Rumble",
        RowKind::Bind(action) => action.label(),
        RowKind::ResetControls => "Reset Controls Defaults",
        RowKind::Volume => "Master Volume",
        RowKind::MuteInBackground => "Mute in Background",
        RowKind::ResetAudio => "Reset Audio Defaults",
        RowKind::Section(title) => title,
    }
}

enum ValueWidget {
    OnOff(bool),
    Pair(&'static str, &'static str, bool),
    Gauge(f32),
    Stepper(String),
    Input(InputCode, Action),
    Action(&'static str),
}

fn row_widget(row: RowKind, cfg: &Config) -> ValueWidget {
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
        RowKind::FieldOfView => ValueWidget::Gauge(((cfg.display.fov_scale - 0.75) / 0.60).clamp(0.0, 1.0)),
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
        RowKind::MouseSensitivity => ValueWidget::Gauge(((cfg.controls.mouse_sensitivity - 0.2) / 2.8).clamp(0.0, 1.0)),
        RowKind::InvertMouseY => ValueWidget::OnOff(cfg.controls.invert_mouse_y),
        RowKind::StickSensitivity => ValueWidget::Gauge(((cfg.controls.stick_sensitivity - 0.5) / 2.0).clamp(0.0, 1.0)),
        RowKind::InvertStickY => ValueWidget::OnOff(cfg.controls.invert_stick_y),
        RowKind::StickDeadzone => ValueWidget::Gauge(((cfg.controls.stick_deadzone - 0.05) / 0.35).clamp(0.0, 1.0)),
        RowKind::Rumble => ValueWidget::OnOff(cfg.controls.rumble),
        RowKind::Bind(action) => ValueWidget::Input(cfg.controls.bindings.get(action), action),
        RowKind::ResetControls => ValueWidget::Action("Confirm"),
        RowKind::Volume => ValueWidget::Gauge(cfg.audio.volume as f32 / 100.0),
        RowKind::MuteInBackground => ValueWidget::OnOff(cfg.audio.mute_in_background),
        RowKind::ResetAudio => ValueWidget::Action("Confirm"),
        RowKind::Section(_) => ValueWidget::Action(""),
    }
}

fn row_description(row: RowKind, cfg: &Config) -> (String, &'static str) {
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
        RowKind::ResetAudio => ("[Reset Audio]".into(), "Restores the audio settings to defaults."),
        RowKind::Section(_) => (String::new(), ""),
    }
}

fn draw_tabs(canvas: &mut Canvas<'_>, active: Tab, device: InputDevice) {
    let text_y = TAB_Y + 3;
    let last = TAB_X[TAB_X.len() - 1];
    match device {
        InputDevice::Gamepad => {
            canvas.draw_text(TAB_X[0] - 52, TAB_Y + 7, "[L1]", 1, [142, 128, 96, 255]);
            canvas.draw_text(last + TAB_W + 14, TAB_Y + 7, "[R1]", 1, [142, 128, 96, 255]);
        }
        InputDevice::KeyboardMouse => {
            let tab_icon = prompts::render_keycap("TAB", ACCENT_NEUTRAL);
            canvas.draw_rgba_icon(&tab_icon, last + TAB_W + 14, TAB_Y + 1, 24, 24, [255; 4]);
        }
    }
    for (i, (tab, x)) in Tab::ALL.into_iter().zip(TAB_X).enumerate() {
        let col = if tab == active { [252, 252, 252, 255] } else { [104, 104, 108, 255] };
        canvas.draw_text_er_centered(x + TAB_W / 2, text_y, tab.title(), 2, col);
        if i > 0 {
            canvas.draw_text_er_centered(x - (TAB_X[i] - TAB_X[i - 1] - TAB_W) / 2, text_y, "|", 0, [96, 84, 58, 255]);
        }
    }

    // Subtle antique-gold bar beneath the active tab.
    let uw = canvas.text_width_er(active.title(), 2) + 12;
    let ux = TAB_X[active.index()] + (TAB_W - uw) / 2;
    canvas.draw_hline(ux, TAB_Y + TAB_H + 1, uw, [212, 184, 118, 255]);
    canvas.draw_hline(ux + 4, TAB_Y + TAB_H + 2, uw - 8, [120, 98, 56, 220]);

    // Fine bronze separator between tabs and rows.
    canvas.draw_hline(BOX_X + 18, TAB_Y + TAB_H + 4, BOX_W - 36, [74, 62, 38, 210]);
}

fn draw_row(canvas: &mut Canvas<'_>, y: i32, row: RowKind, cfg: &Config, selected: bool, listening: bool, pulse: f32) {
    if let RowKind::Section(title) = row {
        draw_section(canvas, y, title);
        return;
    }

    let dimmed = is_dimmed(row, cfg);

    // Eternal Ring metallic silver-gold arrowhead cursor on the left margin.
    if selected {
        canvas.draw_arrowhead_cursor(BOX_X + 14, y + ROW_H / 2);
    }

    let text_y = y + 4;
    let label_col = if dimmed {
        if selected { [134, 134, 138, 255] } else { [92, 92, 96, 255] }
    } else if selected {
        [194, 236, 242, 255]
    } else {
        [152, 206, 216, 255]
    };
    canvas.draw_text_er(BOX_X + 52, text_y, row_label(row), 2, label_col);

    if listening {
        let boost = (pulse * 32.0) as u8;
        let col = [255, 222u8.saturating_add(boost), 96, 255];
        canvas.draw_text_er_centered(VAL_MID_X, text_y, "Press Key...", 2, col);
        return;
    }

    let active_white = if dimmed { [116, 116, 120, 255] } else { [252, 252, 252, 255] };
    let inactive_grey = [76, 76, 80, 255];

    match row_widget(row, cfg) {
        ValueWidget::OnOff(on) if canvas.art.is_some() => {
            let (on_col, off_col) = if on { (active_white, inactive_grey) } else { (inactive_grey, active_white) };
            canvas.draw_sprite(Sprite::OnOff, [0.0, 0.0, 64.0, 32.0], VAL_X + 34, y - 5, on_col);
            canvas.draw_sprite(Sprite::OnOff, [0.0, 32.0, 64.0, 32.0], VAL_X + 204, y - 5, off_col);
        }
        ValueWidget::OnOff(on) => {
            canvas.draw_text_slanted_bold(
                VAL_X + 46,
                text_y - 1,
                "ON",
                4,
                if on { active_white } else { inactive_grey },
            );
            canvas.draw_text_slanted_bold(
                VAL_X + 178,
                text_y - 1,
                "OFF",
                4,
                if !on { active_white } else { inactive_grey },
            );
        }
        ValueWidget::Pair(left, right, second) => {
            canvas.draw_text_er_centered(
                VAL_X + 74,
                text_y,
                left,
                1,
                if !second { active_white } else { inactive_grey },
            );
            canvas.draw_text_er_centered(
                VAL_X + 244,
                text_y,
                right,
                1,
                if second { active_white } else { inactive_grey },
            );
        }
        ValueWidget::Gauge(frac) => {
            canvas.draw_er_gauge(VAL_X + 14, y + 6, frac, dimmed);
        }
        ValueWidget::Stepper(text) => {
            let display = if selected && !dimmed { format!("< {text} >") } else { text };
            canvas.draw_text_er_centered(VAL_MID_X, text_y, &display, 1, active_white);
        }
        ValueWidget::Input(code, action) => {
            let text = input_label(code);
            let col = if dimmed {
                [108, 108, 112, 255]
            } else if selected {
                [248, 238, 118, 255]
            } else {
                [232, 232, 236, 255]
            };
            let accent = match action {
                Action::Cross => ACCENT_CROSS,
                Action::Circle => ACCENT_CIRCLE,
                Action::Triangle => ACCENT_TRIANGLE,
                Action::Square => ACCENT_SQUARE,
                Action::Select => ACCENT_SELECT,
                _ => ACCENT_NEUTRAL,
            };
            let icon = prompts::render_prompt_icon(&code.to_prompt_icon(), accent);
            let tint = if dimmed { [128, 128, 132, 180] } else { [255; 4] };
            let text_w = canvas.text_width_er(&text, 2);
            let icon_w = 24;
            let gap = 10;
            let start_x = VAL_MID_X - (icon_w + gap + text_w) / 2;
            canvas.draw_rgba_icon(&icon, start_x, y + 2, icon_w, 24, tint);
            canvas.draw_text_er(start_x + icon_w + gap, text_y, &text, 2, col);
        }
        ValueWidget::Action(text) => {
            let col = if selected { [244, 232, 108, 255] } else { [146, 134, 102, 255] };
            canvas.draw_text_er_centered(VAL_MID_X, text_y, text, 2, col);
        }
    }
}

fn draw_section(canvas: &mut Canvas<'_>, y: i32, title: &str) {
    let mid = y + ROW_H / 2;
    let text_w = canvas.text_width_er(title, 2);
    let cx = BOX_X + BOX_W / 2;
    let gap_l = cx - text_w / 2 - 18;
    let gap_r = cx + text_w / 2 + 18;
    for (x0, x1) in [(BOX_X + 40, gap_l), (gap_r, BOX_X + BOX_W - 40)] {
        canvas.draw_hline(x0, mid - 1, x1 - x0, [142, 122, 80, 220]);
        canvas.draw_hline(x0, mid, x1 - x0, [56, 46, 28, 220]);
    }
    canvas.draw_text_er_centered(cx, y + 4, title, 2, [202, 182, 128, 255]);
}

fn draw_footer(canvas: &mut Canvas<'_>, tab: Tab, rebinding: bool, device: InputDevice) {
    let fy = 492;
    let fh = 32;
    canvas.fill_vgrad(BOX_X + 40, fy, BOX_W - 80, fh, [24, 22, 18, 210], [10, 10, 10, 228]);
    canvas.draw_hline(BOX_X + 40, fy, BOX_W - 80, [94, 80, 52, 210]);
    canvas.draw_hline(BOX_X + 40, fy + fh - 1, BOX_W - 80, [58, 48, 30, 210]);

    let ty = fy + (fh - GLYPH_H as i32) / 2;
    let txt = [212, 210, 206, 255];
    if rebinding {
        let hint = match device {
            InputDevice::Gamepad => "PRESS KEY OR MOUSE BUTTON     O: CANCEL",
            InputDevice::KeyboardMouse => "PRESS KEY OR MOUSE BUTTON     ESC: CANCEL",
        };
        canvas.draw_text_centered(MENU_W as i32 / 2, ty, hint, 2, txt);
        return;
    }
    let next = Tab::ALL[cycle_index(tab.index(), Tab::ALL.len(), 1)].title().to_uppercase();
    let other = next.as_str();

    if device == InputDevice::KeyboardMouse {
        let icon_y = fy + 2;
        let icon_w = 28;
        let icon_h = 28;
        let white = [255; 4];
        let label_col = [192, 192, 192, 208];
        let nav = prompts::render_dpad_ud(Some(['W', 'S']));
        let confirm = prompts::render_mouse(MouseIcon::Left, ACCENT_CROSS);
        let back = prompts::render_keycap("ESC", ACCENT_CIRCLE);
        let tab_key = prompts::render_keycap("TAB", ACCENT_NEUTRAL);

        if let Some(art) = canvas.art {
            for (x, icon, word) in [(146, &nav, 32.0), (284, &confirm, 128.0), (434, &back, 144.0)] {
                canvas.draw_rgba_icon(icon, x, icon_y, icon_w, icon_h, white);
                canvas.draw_sprite(Sprite::Labels, [0.0, word, 128.0, 16.0], x + 34, fy + 7, label_col);
            }
            canvas.draw_rgba_icon(&tab_key, 594, icon_y, icon_w, icon_h, white);
            canvas.draw_game_text(art, 628, fy + 6, other, 0.8, label_col);
        } else {
            canvas.draw_rgba_icon(&nav, 140, icon_y, icon_w, icon_h, white);
            canvas.draw_text(174, ty, "SELECT", 2, txt);

            canvas.draw_rgba_icon(&confirm, 286, icon_y, icon_w, icon_h, white);
            canvas.draw_text(320, ty, "CHANGE", 2, txt);

            canvas.draw_rgba_icon(&back, 438, icon_y, icon_w, icon_h, white);
            canvas.draw_text(472, ty, "RETURN", 2, txt);

            canvas.draw_rgba_icon(&tab_key, 596, icon_y, icon_w, icon_h, white);
            canvas.draw_text(630, ty, other, 2, [186, 178, 154, 255]);
        }
        return;
    }

    if let Some(art) = canvas.art {
        // As the game lays out its own footer: an icon, then its word.
        let label = [192, 192, 192, 208];
        let white = [255; 4];
        for (x, icon, word) in [(150, [32.0, 32.0], 32.0), (280, [32.0, 0.0], 128.0), (425, [0.0, 0.0], 144.0)] {
            canvas.draw_sprite(Sprite::Buttons, [icon[0], icon[1], 24.0, 24.0], x, fy + 2, white);
            canvas.draw_sprite(Sprite::Labels, [0.0, word, 128.0, 16.0], x + 35, fy + 7, label);
        }
        let x = 596 + canvas.draw_game_text(art, 596, fy + 6, "L1 R1 ", 0.8, white);
        canvas.draw_game_text(art, x, fy + 6, other, 0.8, label);
        return;
    }

    let cy = fy + fh / 2;
    // D-pad SELECT
    canvas.draw_dpad_icon(148, cy);
    canvas.draw_text(168, ty, "SELECT", 2, txt);

    // Blue Cross CHANGE
    canvas.draw_ps_button(294, cy, [88, 148, 224, 255], 'X');
    canvas.draw_text(314, ty, "CHANGE", 2, txt);

    // Red Circle RETURN
    canvas.draw_ps_button(442, cy, [214, 92, 92, 255], 'O');
    canvas.draw_text(462, ty, "RETURN", 2, txt);

    // Tab toggle prompt
    canvas.draw_text(596, ty, &format!("[L1 R1]  {other}"), 1, [186, 178, 154, 255]);
}

/// The FPS badge, in the menu's pixels: room for `999 FPS` in the game's font.
pub const FPS_BADGE_W: u32 = 136;
pub const FPS_BADGE_H: u32 = 44;
/// The menu's colours for a value and its label.
const FPS_VALUE: [u8; 4] = [252, 252, 252, 255];
const FPS_LABEL: [u8; 4] = [152, 206, 216, 255];

/// The frame rate in a small box styled like the menu's, `FPS_BADGE_W × FPS_BADGE_H` RGBA8.
pub fn render_fps_badge(pixels: &mut [u8], fps: Option<f32>, art: Option<&GameArt>) {
    let (w, h) = (FPS_BADGE_W as i32, FPS_BADGE_H as i32);
    let mut canvas = Canvas { width: w, height: h, pixels, art, tick: 0 };
    canvas.clear();
    canvas.draw_notched_box(1, 1, w - 2, h - 2, 238);
    let value = fps.map_or_else(|| "--".to_owned(), |fps| format!("{fps:.0}"));
    let value_w = canvas.text_width_er(&value, 1) + 1;
    let x = (w - value_w - canvas.text_width_er(" FPS", 1)) / 2;
    canvas.draw_text_er(x, 11, &value, 1, FPS_VALUE);
    canvas.draw_text_er(x + value_w, 11, " FPS", 1, FPS_LABEL);
}

struct Canvas<'a> {
    width: i32,
    height: i32,
    pixels: &'a mut [u8],
    /// Draw with the game's font and sprites when it has them.
    art: Option<&'a GameArt>,
    /// Frames rendered, for animation.
    tick: u32,
}

impl Canvas<'_> {
    fn clear(&mut self) {
        self.pixels.fill(0);
    }

    #[inline]
    fn put(&mut self, x: i32, y: i32, c: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let o = ((y * self.width + x) * 4) as usize;
        self.pixels[o..o + 4].copy_from_slice(&c);
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, c: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let o = ((y * self.width + x) * 4) as usize;
        let sa = u32::from(c[3]);
        let da = 255 - sa;
        for ch in 0..3 {
            self.pixels[o + ch] = ((u32::from(c[ch]) * sa + u32::from(self.pixels[o + ch]) * da) / 255) as u8;
        }
        self.pixels[o + 3] = (sa + (u32::from(self.pixels[o + 3]) * da) / 255).min(255) as u8;
    }

    /// Blends a premultiplied colour, `a` in 0..=1.
    fn blend_premultiplied(&mut self, x: i32, y: i32, c: [f32; 3], a: f32) {
        let o = ((y * self.width + x) * 4) as usize;
        let keep = 1.0 - a;
        for ch in 0..3 {
            self.pixels[o + ch] = (c[ch] * 255.0 + f32::from(self.pixels[o + ch]) * keep).round().min(255.0) as u8;
        }
        self.pixels[o + 3] = (a * 255.0 + f32::from(self.pixels[o + 3]) * keep).round().min(255.0) as u8;
    }

    /// Draws `src` (x, y, w, h in texels) of `image` over `dst` (x, y, w, h),
    /// filtered, with each channel scaled by `tint` (255 keeps it).
    fn blit(&mut self, image: &Image, src: [f32; 4], dst: [f32; 4], tint: [u8; 4]) {
        let [sx, sy, sw, sh] = src;
        let [dx, dy, dw, dh] = dst;
        if dw <= 0.0 || dh <= 0.0 {
            return;
        }
        let tint = tint.map(|c| f32::from(c) / 255.0);
        let (x0, x1) = (((dx - 0.5).ceil() as i32).max(0), ((dx + dw - 0.5).ceil() as i32).min(self.width));
        let (y0, y1) = (((dy - 0.5).ceil() as i32).max(0), ((dy + dh - 0.5).ceil() as i32).min(self.height));
        let texel = |u: i32, v: i32| {
            let x = u.clamp(sx as i32, (sx + sw) as i32 - 1).clamp(0, image.width as i32 - 1) as u32;
            let y = v.clamp(sy as i32, (sy + sh) as i32 - 1).clamp(0, image.height as i32 - 1) as u32;
            let [r, g, b, a] = image.at(x, y).map(f32::from);
            let a = a / 255.0;
            [r * a, g * a, b * a, a]
        };
        for py in y0..y1 {
            let v = sy + (py as f32 + 0.5 - dy) / dh * sh - 0.5;
            let (v0, fv) = (v.floor() as i32, v - v.floor());
            for px in x0..x1 {
                let u = sx + (px as f32 + 0.5 - dx) / dw * sw - 0.5;
                let (u0, fu) = (u.floor() as i32, u - u.floor());
                let (t00, t10) = (texel(u0, v0), texel(u0 + 1, v0));
                let (t01, t11) = (texel(u0, v0 + 1), texel(u0 + 1, v0 + 1));
                let mix = |i: usize| {
                    let top = t00[i] + (t10[i] - t00[i]) * fu;
                    let bottom = t01[i] + (t11[i] - t01[i]) * fu;
                    top + (bottom - top) * fv
                };
                let a = mix(3) * tint[3];
                if a <= 0.0 {
                    continue;
                }
                let c = [0, 1, 2].map(|i| mix(i) / 255.0 * tint[i] * tint[3]);
                self.blend_premultiplied(px, py, c, a.min(1.0));
            }
        }
    }

    /// Draws part of one of the game's sprites at the game's scale.
    fn draw_sprite(&mut self, sprite: Sprite, src: [f32; 4], x: i32, y: i32, tint: [u8; 4]) {
        if let Some(art) = self.art {
            let dst = [x as f32, y as f32, src[2] * ART_SX, src[3] * ART_SY];
            self.blit(art.sprite(sprite), src, dst, tint);
        }
    }

    /// Draws a 24×24 procedural prompt icon scaled cleanly to `w × h`.
    fn draw_rgba_icon(&mut self, pixels: &[[u8; 4]], x: i32, y: i32, w: i32, h: i32, tint: [u8; 4]) {
        let image = Image { width: ICON_SIZE as u32, height: ICON_SIZE as u32, pixels: pixels.to_vec() };
        self.blit(
            &image,
            [0.0, 0.0, ICON_SIZE as f32, ICON_SIZE as f32],
            [x as f32, y as f32, w as f32, h as f32],
            tint,
        );
    }

    /// One line in the game's font, `scale` times its usual size; returns its
    /// width. Characters it lacks use the built-in glyphs, drawn to the same
    /// cap height.
    fn draw_game_text(&mut self, art: &GameArt, x: i32, y: i32, text: &str, scale: f32, c: [u8; 4]) -> i32 {
        let (w, h) = (game_art::GLYPH_W as f32, game_art::GLYPH_H as f32);
        let (cell_w, cell_h) = (w * ART_SX * scale, h * ART_SY * scale);
        let mut end = x as f32;
        for (i, ch) in text.chars().enumerate() {
            let at = [x as f32 + i as f32 * cell_w, y as f32, cell_w, cell_h];
            end = at[0] + cell_w;
            match art.glyph(ch) {
                Some(g) => self.blit(g, [0.0, 0.0, w, h], at, c),
                None if ch != ' ' => self.blit(&fallback_glyph(ch), [0.0, 0.0, w, h], at, c),
                None => {}
            }
        }
        (end - x as f32).round() as i32
    }

    fn fill_backdrop(&mut self) {
        if self.width == MENU_W as i32 && self.height == MENU_H as i32 {
            static BACKDROP: OnceLock<Vec<u8>> = OnceLock::new();
            let cached = BACKDROP.get_or_init(|| {
                let mut buf = vec![0u8; (MENU_W * MENU_H * 4) as usize];
                let (cx, cy) = (MENU_W as f32 * 0.5, MENU_H as f32 * 0.5);
                for y in 0..MENU_H {
                    let dy = (y as f32 - cy) / cy;
                    for x in 0..MENU_W {
                        let dx = (x as f32 - cx) / cx;
                        let vig = (dx * dx + dy * dy).min(1.0);
                        let alpha = (148.0 + vig * 68.0) as u8;
                        let o = ((y * MENU_W + x) * 4) as usize;
                        buf[o..o + 4].copy_from_slice(&[8, 9, 12, alpha]);
                    }
                }
                buf
            });
            self.pixels.copy_from_slice(cached);
            return;
        }
        let (cx, cy) = (self.width as f32 * 0.5, self.height as f32 * 0.5);
        for y in 0..self.height {
            let dy = (y as f32 - cy) / cy;
            for x in 0..self.width {
                let dx = (x as f32 - cx) / cx;
                let vig = (dx * dx + dy * dy).min(1.0);
                let alpha = (148.0 + vig * 68.0) as u8;
                self.put(x, y, [8, 9, 12, alpha]);
            }
        }
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        for y in y0.max(0)..(y0 + h).min(self.height) {
            for x in x0.max(0)..(x0 + w).min(self.width) {
                self.put(x, y, c);
            }
        }
    }

    fn fill_vgrad(&mut self, x0: i32, y0: i32, w: i32, h: i32, top: [u8; 4], bot: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let denom = (h - 1).max(1) as f32;
        for y in y0.max(0)..(y0 + h).min(self.height) {
            let t = (y - y0) as f32 / denom;
            let c = lerp_rgba(top, bot, t);
            for x in x0.max(0)..(x0 + w).min(self.width) {
                self.put(x, y, c);
            }
        }
    }

    fn draw_hline(&mut self, x0: i32, y: i32, w: i32, c: [u8; 4]) {
        self.fill_rect(x0, y, w, 1, c);
    }

    fn draw_vline(&mut self, x: i32, y0: i32, h: i32, c: [u8; 4]) {
        self.fill_rect(x, y0, 1, h, c);
    }

    fn draw_rect_outline(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: [u8; 4]) {
        self.fill_rect(x0, y0, w, 1, c);
        self.fill_rect(x0, y0 + h - 1, w, 1, c);
        self.fill_rect(x0, y0, 1, h, c);
        self.fill_rect(x0 + w - 1, y0, 1, h, c);
    }

    /// Eternal Ring's centered midnight-teal header banner with tricolor diamond finials.
    fn draw_header_banner(&mut self, x: i32, y: i32, w: i32, h: i32, title: &str) {
        if let Some(art) = self.art {
            let banner = art.sprite(Sprite::Banner);
            let (fx, fy, fw, fh) = (x as f32, y as f32, w as f32, h as f32);
            let cap = 48.0 * ART_SX;
            self.blit(banner, [0.0, 0.0, 48.0, 32.0], [fx, fy, cap, fh], [255; 4]);
            self.blit(banner, [48.0, 0.0, 32.0, 32.0], [fx + cap, fy, fw - 2.0 * cap, fh], [255; 4]);
            self.blit(banner, [80.0, 0.0, 48.0, 32.0], [fx + fw - cap, fy, cap, fh], [255; 4]);
            self.draw_text_er_centered(x + w / 2, y + 7, title, 4, [218, 226, 232, 255]);
            return;
        }
        let half_h = h / 2;
        self.fill_vgrad(x, y, w, half_h, [26, 66, 86, 252], [11, 30, 42, 252]);
        self.fill_vgrad(x, y + half_h, w, h - half_h, [11, 30, 42, 252], [22, 56, 74, 252]);
        // Top and bottom double antique-gold bevel rails.
        self.draw_hline(x, y - 1, w, [56, 44, 24, 255]);
        self.draw_hline(x, y, w, [224, 198, 134, 255]);
        self.draw_hline(x, y + 1, w, [132, 108, 64, 255]);
        self.draw_hline(x, y + 2, w, [46, 36, 22, 255]);
        self.draw_hline(x, y + h - 3, w, [46, 36, 22, 255]);
        self.draw_hline(x, y + h - 2, w, [132, 108, 64, 255]);
        self.draw_hline(x, y + h - 1, w, [212, 184, 120, 255]);
        self.draw_hline(x, y + h, w, [46, 36, 20, 255]);

        let mid_y = y + h / 2;
        self.draw_tricolor_diamond(x, mid_y, 17);
        self.draw_tricolor_diamond(x + w, mid_y, 17);

        self.draw_text_er_centered(x + w / 2, y + 9, title, 4, [218, 226, 232, 255]);
    }

    /// Diagonal gold/crimson/ivory/sapphire diamond emblem flanking Eternal Ring banners.
    fn draw_tricolor_diamond(&mut self, cx: i32, cy: i32, r: i32) {
        for dy in -r..=r {
            let span = r - dy.abs();
            for dx in -span..=span {
                let d = dx.abs() + dy.abs();
                let c = if d >= r {
                    [34, 26, 14, 255]
                } else if d >= r - 2 {
                    if dx + dy < 0 { [238, 214, 148, 255] } else { [152, 124, 72, 255] }
                } else if d >= r - 4 {
                    [78, 60, 32, 255]
                } else {
                    // Diagonal heraldic bands matching Eternal Ring's header medallions.
                    let band = dx - dy;
                    if band < -4 {
                        [196, 166, 98, 255] // warm gold
                    } else if band < -1 {
                        [162, 42, 46, 255] // deep crimson
                    } else if band <= 2 {
                        [232, 224, 202, 255] // ivory stripe
                    } else if band <= 6 {
                        [34, 54, 126, 255] // deep sapphire
                    } else {
                        [188, 158, 94, 255] // gold tip
                    }
                };
                self.put(cx + dx, cy + dy, c);
            }
        }
    }

    /// Pure-black Eternal Ring box with stepped/notched antique-bronze double corners.
    fn draw_notched_box(&mut self, x: i32, y: i32, w: i32, h: i32, alpha: u8) {
        let n = 10; // corner notch size
        let x1 = x + w - 1;
        let y1 = y + h - 1;

        // Fill black interior (leaving the 4 corner notches open outside the stepped edge).
        for py in y..=y1 {
            let in_top = py < y + n;
            let in_bot = py > y1 - n;
            let lx = if in_top || in_bot { x + n } else { x };
            let rx = if in_top || in_bot { x1 - n } else { x1 };
            for px in lx..=rx {
                self.put(px, py, [0, 0, 0, alpha]);
            }
        }

        let dark = [48, 38, 22, 255];
        let bright = [194, 168, 114, 255];
        let mid = [148, 126, 82, 255];
        let inner = [112, 94, 58, 255];

        // Outer stepped border (dark + bright antique bronze + mid bevel).
        for &(inset, col) in &[(-1, dark), (0, bright), (1, mid), (4, inner)] {
            let bx0 = x + inset;
            let by0 = y + inset;
            let bx1 = x1 - inset;
            let by1 = y1 - inset;
            let bn = (n - inset).max(3);

            // Top & bottom straight spans between corner notches.
            self.draw_hline(bx0 + bn, by0, bx1 - bx0 - bn * 2 + 1, col);
            self.draw_hline(bx0 + bn, by1, bx1 - bx0 - bn * 2 + 1, col);
            // Left & right straight spans between corner notches.
            self.draw_vline(bx0, by0 + bn, by1 - by0 - bn * 2 + 1, col);
            self.draw_vline(bx1, by0 + bn, by1 - by0 - bn * 2 + 1, col);

            // Stepped corner L-brackets (top-left, top-right, bottom-left, bottom-right).
            self.draw_vline(bx0 + bn, by0, bn + 1, col);
            self.draw_hline(bx0, by0 + bn, bn + 1, col);

            self.draw_vline(bx1 - bn, by0, bn + 1, col);
            self.draw_hline(bx1 - bn, by0 + bn, bn + 1, col);

            self.draw_vline(bx0 + bn, by1 - bn, bn + 1, col);
            self.draw_hline(bx0, by1 - bn, bn + 1, col);

            self.draw_vline(bx1 - bn, by1 - bn, bn + 1, col);
            self.draw_hline(bx1 - bn, by1 - bn, bn + 1, col);
        }

        // Tiny bronze rivets tucked into each corner notch.
        for &(rx, ry) in &[(x + 4, y + 4), (x1 - 4, y + 4), (x + 4, y1 - 4), (x1 - 4, y1 - 4)] {
            self.fill_rect(rx - 2, ry - 2, 5, 5, [36, 28, 16, 240]);
            self.fill_rect(rx - 1, ry - 1, 3, 3, [156, 134, 88, 255]);
            self.put(rx - 1, ry - 1, [218, 194, 136, 255]);
        }
    }

    /// Metallic silver-gold faceted arrowhead pointer (`▸`) from Eternal Ring's Options menu.
    fn draw_arrowhead_cursor(&mut self, x0: i32, cy: i32) {
        if self.art.is_some() {
            // 64 frames of the game's spinning arrowhead, eight to a row.
            let frame = (self.tick / 2) % 64;
            let src = [(frame % 8 * 32) as f32, (frame / 8 * 32) as f32, 32.0, 32.0];
            let y = cy - (16.0 * ART_SY) as i32;
            self.draw_sprite(Sprite::Cursor, src, x0 - 8, y, [255; 4]);
            return;
        }
        let len: i32 = 24;
        for dx in 0..=len {
            let half = ((len - dx) * 9 / len).max(0);
            let notch = if dx < 5 { (5 - dx) * 2 } else { 0 };
            for dy in -half..=half {
                if dy.abs() < notch {
                    continue;
                }
                let is_edge = dy.abs() == half || dx == 0 || dy.abs() == notch;
                let c = if is_edge {
                    [58, 50, 38, 255]
                } else if dy < 0 {
                    // Upper lit metallic facet
                    let t = (dx as f32 / len as f32).clamp(0.0, 1.0);
                    lerp_rgba([192, 186, 174, 255], [244, 236, 212, 255], t)
                } else {
                    // Lower shaded bronze-pewter facet
                    let t = (dx as f32 / len as f32).clamp(0.0, 1.0);
                    lerp_rgba([92, 84, 72, 255], [148, 136, 114, 255], t)
                };
                self.put(x0 + dx, cy + dy, c);
            }
        }
    }

    /// Eternal Ring's `MIN [16-segment rainbow bar] MAX` sensitivity gauge.
    fn draw_er_gauge(&mut self, x: i32, y: i32, frac: f32, dimmed: bool) {
        if self.art.is_some() {
            // The game's MIN..MAX plate, lit a segment at a time.
            let (gx, gy) = (x - 6, y - 11);
            let tint = if dimmed { [255, 255, 255, 96] } else { [255; 4] };
            self.draw_sprite(Sprite::Gauge, [0.0, 0.0, 256.0, 32.0], gx, gy, tint);
            let lit = (frac.clamp(0.0, 1.0) * 16.0).round() as i32;
            for i in 0..lit {
                let sx = gx + ((26 + i * 8) as f32 * ART_SX).round() as i32;
                let sy = gy + (8.0 * ART_SY).round() as i32;
                self.draw_sprite(Sprite::GaugeLit, [(i * 8) as f32, 0.0, 8.0, 16.0], sx, sy, tint);
            }
            return;
        }
        let lbl = if dimmed { [88, 88, 92, 255] } else { [152, 152, 158, 255] };
        self.draw_text(x, y + 4, "MIN", 1, lbl);

        let bar_x = x + 36;
        let segs = 16;
        let seg_w = 8;
        let seg_gap = 3;
        let seg_h = 14;
        let bar_w = segs * (seg_w + seg_gap) - seg_gap;

        // Subtle red-to-blue horizontal accent stripe above the ticks (matching the screenshot).
        for dx in 0..bar_w {
            let t = dx as f32 / (bar_w - 1).max(1) as f32;
            let top_c = if dimmed {
                lerp_rgba([44, 48, 64, 200], [64, 32, 28, 200], t)
            } else {
                lerp_rgba([56, 86, 146, 220], [164, 52, 42, 220], t)
            };
            self.put(bar_x + dx, y, top_c);
            self.put(bar_x + dx, y + 1, [top_c[0] / 2, top_c[1] / 2, top_c[2] / 2, 180]);
        }

        let lit = (frac.clamp(0.0, 1.0) * segs as f32).round() as i32;
        let palette: [[u8; 4]; 6] = [
            [114, 92, 152, 255], // indigo-violet
            [82, 126, 184, 255], // slate blue
            [82, 162, 160, 255], // teal
            [138, 174, 88, 255], // olive green
            [202, 154, 62, 255], // amber
            [196, 78, 64, 255],  // crimson
        ];

        for i in 0..segs {
            let sx = bar_x + i * (seg_w + seg_gap);
            let sy = y + 3;
            let pos = (i as f32 / (segs - 1) as f32) * (palette.len() - 1) as f32;
            let lo = (pos.floor() as usize).min(palette.len() - 2);
            let base = lerp_rgba(palette[lo], palette[lo + 1], pos - lo as f32);

            if i < lit {
                let c = if dimmed { [base[0] / 2, base[1] / 2, base[2] / 2, 220] } else { base };
                let hi = lerp_rgba(c, [245, 245, 240, 255], 0.25);
                let lo_c = [c[0] / 2, c[1] / 2, c[2] / 2, 255];
                self.fill_vgrad(sx, sy, seg_w, seg_h, hi, c);
                self.draw_vline(sx, sy, seg_h, lo_c);
                self.draw_vline(sx + seg_w - 1, sy, seg_h, lo_c);
                self.draw_hline(sx, sy + seg_h - 1, seg_w, lo_c);
            } else {
                self.fill_vgrad(sx, sy, seg_w, seg_h, [28, 28, 32, 220], [16, 16, 20, 220]);
                self.draw_rect_outline(sx, sy, seg_w, seg_h, [42, 42, 48, 200]);
            }
        }

        self.draw_text(bar_x + bar_w + 8, y + 4, "MAX", 1, lbl);
    }

    fn draw_dpad_icon(&mut self, cx: i32, cy: i32) {
        let rim = [122, 126, 134, 255];
        let body = [46, 50, 58, 255];
        // Up arrow
        self.fill_rect(cx - 4, cy - 8, 9, 6, body);
        self.draw_rect_outline(cx - 4, cy - 8, 9, 6, rim);
        // Down arrow
        self.fill_rect(cx - 4, cy + 3, 9, 6, body);
        self.draw_rect_outline(cx - 4, cy + 3, 9, 6, rim);
        // Center dot
        self.fill_rect(cx - 2, cy - 1, 5, 3, [84, 88, 96, 255]);
    }

    fn draw_ps_button(&mut self, cx: i32, cy: i32, accent: [u8; 4], sym: char) {
        let r = 9;
        for dy in -r..=r {
            for dx in -r..=r {
                let d2 = dx * dx + dy * dy;
                if d2 > r * r {
                    continue;
                }
                let c = if d2 >= (r - 1) * (r - 1) { [102, 102, 108, 255] } else { [26, 28, 34, 255] };
                self.put(cx + dx, cy + dy, c);
            }
        }
        match sym {
            'X' => {
                for i in -4..=4 {
                    self.put(cx + i, cy + i, accent);
                    self.put(cx + i + 1, cy + i, accent);
                    self.put(cx + i, cy - i, accent);
                    self.put(cx + i + 1, cy - i, accent);
                }
            }
            'O' => {
                for dy in -5..=5 {
                    for dx in -5..=5 {
                        let d2 = dx * dx + dy * dy;
                        if (14..=27).contains(&d2) {
                            self.put(cx + dx, cy + dy, accent);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The game's font keeps its own spacing.
    fn game_text_width(text: &str) -> i32 {
        (text.chars().count() as f32 * game_art::GLYPH_W as f32 * ART_SX).round() as i32
    }

    fn text_width(&self, text: &str, spacing: i32) -> i32 {
        if self.art.is_some() {
            return Self::game_text_width(text);
        }
        let count = text.chars().count() as i32;
        if count == 0 { 0 } else { count * (GLYPH_W as i32 + spacing) - spacing }
    }

    fn text_width_er(&self, text: &str, spacing: i32) -> i32 {
        if self.art.is_some() {
            return Self::game_text_width(text);
        }
        let count = text.chars().count() as i32;
        let advance = (GLYPH_W as i32) * 2 - 2;
        if count == 0 { 0 } else { count * (advance + spacing) - spacing }
    }

    fn draw_text_centered(&mut self, cx: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let w = self.text_width(text, spacing);
        self.draw_text(cx - w / 2, y, text, spacing, c);
    }

    fn draw_text_er_centered(&mut self, cx: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let w = self.text_width_er(text, spacing);
        self.draw_text_er(cx - w / 2, y, text, spacing, c);
    }

    /// Draws `text` inside `max_width`, wrapping at word boundaries onto a
    /// second line (nudged slightly up) if a single line would overflow.
    fn draw_text_er_wrapped(&mut self, x: i32, y: i32, max_width: i32, text: &str, spacing: i32, c: [u8; 4]) {
        if self.text_width_er(text, spacing) <= max_width {
            self.draw_text_er(x, y, text, spacing, c);
            return;
        }
        let mut lines: Vec<String> = Vec::new();
        let mut cur = String::new();
        for word in text.split_whitespace() {
            let candidate = if cur.is_empty() { word.to_owned() } else { format!("{cur} {word}") };
            if !cur.is_empty() && self.text_width_er(&candidate, spacing) > max_width {
                lines.push(std::mem::take(&mut cur));
                cur.push_str(word);
            } else {
                cur = candidate;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        let start_y = y - 10;
        let pitch = 24;
        for (i, line) in lines.iter().take(2).enumerate() {
            self.draw_text_er(x, start_y + (i as i32) * pitch, line, spacing, c);
        }
    }

    /// Standard 1x 8×12 text for compact labels (footer, MIN/MAX, FPS badge).
    fn draw_text(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        if let Some(art) = self.art {
            // Centred on the line the small text would take.
            self.draw_game_text(art, x, y - 8, text, 1.0, c);
            return;
        }
        let shadow = [6, 5, 4, 210];
        for ch in text.chars() {
            let bits = glyph(ch);
            for (row, &mask) in bits.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                for col in 0..8 {
                    if (mask & (0x80 >> col)) != 0 {
                        self.blend(x + col + 1, y + row as i32 + 1, shadow);
                        self.blend(x + col, y + row as i32, c);
                    }
                }
            }
            x += GLYPH_W as i32 + spacing;
        }
    }

    /// Tall, sleek 2x thin-stroked lettering matching Eternal Ring's crisp menu font.
    ///
    /// Horizontal 2-bit runs are trimmed to a centered 2-pixel stroke so stems stay
    /// slender at 2x height instead of looking blocky.
    fn draw_text_er(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        if let Some(art) = self.art {
            self.draw_game_text(art, x, y - 2, text, 1.0, c);
            return;
        }
        let shadow = [4, 4, 6, 200];
        let advance = (GLYPH_W as i32) * 2 - 2;
        for ch in text.chars() {
            let bits = glyph(ch);
            for (row, &mask) in bits.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                let py = y + (row as i32) * 2;
                for col in 0..8i32 {
                    if (mask & (0x80 >> col)) == 0 {
                        continue;
                    }
                    let prev = col > 0 && (mask & (0x80 >> (col - 1))) != 0;
                    let next = col < 7 && (mask & (0x80 >> (col + 1))) != 0;
                    let draw_left = prev || !next;
                    let draw_right = !prev || next;
                    for (sub_x, on) in [(0, draw_left), (1, draw_right)] {
                        if !on {
                            continue;
                        }
                        let px = x + col * 2 + sub_x;
                        self.blend(px + 1, py + 2, shadow);
                        self.blend(px, py, c);
                        self.blend(px, py + 1, c);
                    }
                }
            }
            x += advance + spacing;
        }
    }

    /// Bold slanted 2x text used for Eternal Ring's iconic `ON` / `OFF` toggles.
    fn draw_text_slanted_bold(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let advance = (GLYPH_W as i32) * 2;
        for ch in text.chars() {
            let bits = glyph(ch);
            for (row, &mask) in bits.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                let r = row as i32;
                for sub_y in 0..2 {
                    let py = y + r * 2 + sub_y;
                    let shear = (20 - (r * 2 + sub_y)).max(0) / 3;
                    for col in 0..8i32 {
                        if (mask & (0x80 >> col)) != 0 {
                            let px = x + col * 2 + shear;
                            self.blend(px, py, c);
                            self.blend(px + 1, py, c);
                            self.blend(px + 2, py, c);
                        }
                    }
                }
            }
            x += advance + spacing;
        }
    }
}

/// A built-in glyph laid out like the game's: 12 × 24, capitals on rows 3 to 19.
fn fallback_glyph(ch: char) -> Image {
    let (w, h) = (game_art::GLYPH_W, game_art::GLYPH_H);
    let bits = glyph(ch);
    let pixels = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as i32 - 2, (i / w) as i32 - 2);
            let row = (y * 2 / 3) as usize;
            let lit = (0..8).contains(&x) && y >= 0 && row < bits.len() && bits[row] & (0x80 >> x) != 0;
            if lit { [255; 4] } else { [0; 4] }
        })
        .collect();
    Image { width: w, height: h, pixels }
}

fn lerp_rgba(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> Arc<SharedConfig> {
        SharedConfig::new(Config::default())
    }

    fn test_menu(cfg: Arc<SharedConfig>) -> OptionsMenu {
        OptionsMenu::new(cfg, Arc::default(), Arc::default())
    }

    #[test]
    fn keyboard_navigation_steps_options_and_switches_tabs() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        assert!(menu.is_open());

        // Row 0 is WindowMode (Windowed -> Fullscreen).
        let eff = menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(eff.set_fullscreen, Some(true));
        assert!(cfg.snapshot().display.fullscreen);

        // Move down to InternalScale and step up from 2x to 3x.
        let scale_row = DISPLAY_ROWS.iter().position(|&r| r == RowKind::InternalScale).unwrap();
        for _ in 0..scale_row {
            menu.handle_key(KeyCode::ArrowDown);
        }
        menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(cfg.snapshot().display.res_scale, 3);

        // Switch to Controls tab, navigate down to MoveForward bind, start and commit rebind.
        menu.handle_key(KeyCode::Tab);
        assert_eq!(menu.tab, Tab::Controls);
        let bind_row = CONTROLS_ROWS.iter().position(|&r| r == RowKind::Bind(Action::MoveForward)).unwrap();
        for _ in CONTROLS_ROWS[..bind_row].iter().filter(|&&r| is_selectable(r)) {
            menu.handle_key(KeyCode::ArrowDown);
        }
        menu.handle_key(KeyCode::Enter);
        assert!(menu.is_rebinding());
        menu.handle_key(KeyCode::KeyI);
        assert!(!menu.is_rebinding());
        assert_eq!(cfg.snapshot().controls.bindings.get(Action::MoveForward), InputCode::Key(KeyCode::KeyI));

        // Mouse button rebinding works too.
        menu.handle_key(KeyCode::Enter);
        assert!(menu.is_rebinding());
        menu.handle_mouse_rebind(MouseButton::Middle);
        assert!(!menu.is_rebinding());
        assert_eq!(cfg.snapshot().controls.bindings.get(Action::MoveForward), InputCode::Mouse(MouseBtn::Middle));

        // Esc closes the menu when not rebinding.
        menu.handle_key(KeyCode::Escape);
        assert!(!menu.is_open());
    }

    #[test]
    fn navigation_steps_over_the_key_bindings_divider() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        menu.set_tab(Tab::Controls);
        let divider = CONTROLS_ROWS.iter().position(|&r| !is_selectable(r)).unwrap();
        menu.selected = divider - 1;
        menu.handle_key(KeyCode::ArrowDown);
        assert_eq!(menu.selected, divider + 1);
        assert!(menu.scroll < divider, "the divider stays in view above the first binding");
        menu.handle_key(KeyCode::ArrowUp);
        assert_eq!(menu.selected, divider - 1);

        // Hovering or clicking the divider selects and changes nothing.
        let y = LIST_Y as f32 + ((divider - menu.scroll) as i32 * ROW_PITCH + ROW_H / 2) as f32;
        let before = cfg.generation();
        menu.handle_mouse_move(LIST_X as f32 + 40.0, y);
        menu.handle_mouse_click(LIST_X as f32 + 40.0, y);
        assert_eq!(menu.selected, divider - 1);
        assert_eq!(cfg.generation(), before);
        assert!(!menu.is_rebinding());

        // Scrolling never leaves the divider selected.
        for lines in [-1, -1, -1, 1, 1, 1, -5, 5] {
            menu.handle_scroll(lines);
            assert!(is_selectable(CONTROLS_ROWS[menu.selected]), "scroll {lines}");
        }
    }

    #[test]
    fn fps_counter_toggles_from_the_display_tab() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        let row = DISPLAY_ROWS.iter().position(|&r| r == RowKind::ShowFps).unwrap();
        for _ in 0..row {
            menu.handle_key(KeyCode::ArrowDown);
        }
        menu.handle_key(KeyCode::Enter);
        assert!(cfg.snapshot().display.show_fps);
        menu.handle_key(KeyCode::ArrowLeft);
        assert!(!cfg.snapshot().display.show_fps);
    }

    #[test]
    fn fov_anisotropy_and_vsync_adjust_from_display_tab() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();

        let goto = |menu: &mut OptionsMenu, target: RowKind| {
            menu.selected = 0;
            menu.scroll = 0;
            let row = DISPLAY_ROWS.iter().position(|&r| r == target).unwrap();
            for _ in 0..row {
                menu.handle_key(KeyCode::ArrowDown);
            }
        };

        goto(&mut menu, RowKind::FieldOfView);
        menu.handle_key(KeyCode::ArrowRight);
        menu.handle_key(KeyCode::ArrowRight);
        assert!((cfg.snapshot().display.fov_scale - 1.10).abs() < 1e-5);

        goto(&mut menu, RowKind::AnisotropicFiltering);
        menu.handle_key(KeyCode::ArrowRight);
        menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(cfg.snapshot().display.anisotropy, Anisotropy::X4);

        goto(&mut menu, RowKind::Vsync);
        assert!(cfg.snapshot().display.vsync);
        menu.handle_key(KeyCode::Enter);
        assert!(!cfg.snapshot().display.vsync);

        goto(&mut menu, RowKind::CustomTextures);
        assert!(cfg.snapshot().display.custom_textures);
        menu.handle_key(KeyCode::Enter);
        assert!(!cfg.snapshot().display.custom_textures);

        goto(&mut menu, RowKind::FpsLimit);
        assert_eq!(cfg.snapshot().display.fps_limit, FpsLimit::Uncapped);
        menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(cfg.snapshot().display.fps_limit, FpsLimit::Fps60);
        menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(cfg.snapshot().display.fps_limit, FpsLimit::Fps120);
        menu.handle_key(KeyCode::ArrowLeft);
        assert_eq!(cfg.snapshot().display.fps_limit, FpsLimit::Fps60);
    }

    #[test]
    fn fps_badge_has_a_frame_and_text() {
        let art = GameArt::read(&game_art::fake::fake_game()).unwrap();
        for art in [None, Some(&art)] {
            let mut pixels = vec![0; (FPS_BADGE_W * FPS_BADGE_H * 4) as usize];
            render_fps_badge(&mut pixels, Some(59.6), art);
            let centre = ((FPS_BADGE_H / 2 * FPS_BADGE_W + 8) * 4) as usize;
            assert!(pixels[centre + 3] > 200, "opaque box");
            assert_eq!(pixels[3], 0, "notched corners stay open");
            let bronze = pixels.chunks(4).filter(|p| p[..3] == [194, 168, 114]).count();
            assert!(bronze > 100, "menu border: {bronze}");
            // The fake font has no digits to show.
            if art.is_none() {
                let near = |p: &[u8], c: [u8; 4]| p.iter().zip(c).take(3).all(|(&a, b)| a.abs_diff(b) < 24);
                let value = pixels.chunks(4).filter(|p| near(p, FPS_VALUE)).count();
                let label = pixels.chunks(4).filter(|p| near(p, FPS_LABEL)).count();
                assert!(value > 20 && label > 20, "value and label drawn: {value} {label}");
            }
        }
    }

    #[test]
    fn fps_badge_text_fits_inside_the_box() {
        let art = GameArt::read(&game_art::fake::fake_game()).unwrap();
        let mut pixels = vec![0; (FPS_BADGE_W * FPS_BADGE_H * 4) as usize];
        for art in [None, Some(&art)] {
            let canvas =
                Canvas { width: FPS_BADGE_W as i32, height: FPS_BADGE_H as i32, pixels: &mut pixels, art, tick: 0 };
            let w = canvas.text_width_er("999", 1) + 1 + canvas.text_width_er(" FPS", 1);
            assert!(w <= FPS_BADGE_W as i32 - 24, "{w} (art: {})", art.is_some());
        }
    }

    #[test]
    fn pause_menu_mode_keeps_outer_margin_transparent() {
        let mut init = Config::default();
        init.display.hud_aspect = HudAspectPreset::Stretched;
        let cfg = SharedConfig::new(init);
        let mut menu = test_menu(cfg);
        menu.open_from_pause_menu();
        assert!(menu.from_pause_menu);
        let buf = menu.render();
        assert_eq!(buf.len(), (MENU_W * MENU_H * 4) as usize);
        // Corner pixel outside the boxes stays transparent so the game's pillars show through.
        assert_eq!(buf[3], 0, "outer corner should be transparent in pause-menu mode");
        let center = ((MENU_H / 2 * MENU_W + MENU_W / 2) * 4) as usize;
        assert!(buf[center + 3] > 200, "center box pixel should be mostly opaque");
    }

    #[test]
    fn rendering_produces_opaque_panel_pixels() {
        let cfg = test_config();
        let mut menu = test_menu(cfg);
        menu.open();
        let buf = menu.render();
        assert_eq!(buf.len(), (MENU_W * MENU_H * 4) as usize);
        let center = ((MENU_H / 2 * MENU_W + MENU_W / 2) * 4) as usize;
        assert!(buf[center + 3] > 200, "center panel pixel should be mostly opaque");
    }

    #[test]
    fn menu_prompts_switch_between_kbm_and_gamepad_automatically() {
        let cfg = test_config();
        let active = Arc::new(ActiveInput::default());
        let mut menu = OptionsMenu::new(cfg.clone(), Arc::default(), active.clone());
        menu.open();
        let kbm_frame = menu.render().to_vec();

        active.report_gamepad();
        let pad_frame = menu.render().to_vec();
        assert_ne!(kbm_frame, pad_frame, "switching to gamepad changes tab/footer prompts");

        // Forcing KB & Mouse overrides auto gamepad detection.
        cfg.update(|c| c.controls.button_prompts = PromptStyle::KeyboardMouse);
        menu.frame = 0;
        let forced_kbm = menu.render().to_vec();
        assert_eq!(forced_kbm, kbm_frame);
    }

    #[test]
    fn draws_with_the_games_art_once_it_is_loaded() {
        let art = Arc::new(OnceLock::new());
        let mut menu = OptionsMenu::new(test_config(), art.clone(), Arc::default());
        menu.open();
        let plain = menu.render().to_vec();
        let _ = art.set(GameArt::read(&game_art::fake::fake_game()).unwrap());
        for tab in [Tab::Display, Tab::Controls] {
            menu.set_tab(tab);
            assert_ne!(menu.render(), plain.as_slice());
        }
    }

    #[test]
    fn rumble_toggles_from_the_controls_tab_and_resets_on() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        menu.set_tab(Tab::Controls);
        let row = CONTROLS_ROWS.iter().position(|&r| r == RowKind::Rumble).unwrap();
        for _ in 0..row {
            menu.handle_key(KeyCode::ArrowDown);
        }
        assert_eq!(menu.rows()[menu.selected], RowKind::Rumble);
        assert!(cfg.snapshot().controls.rumble);
        menu.handle_key(KeyCode::Enter);
        assert!(!cfg.snapshot().controls.rumble);
        menu.handle_key(KeyCode::ArrowLeft);
        assert!(cfg.snapshot().controls.rumble);
        menu.handle_key(KeyCode::ArrowRight);
        assert!(!cfg.snapshot().controls.rumble);
        assert!(!is_dimmed(RowKind::Rumble, &cfg.snapshot()), "rumble works with classic controls too");

        menu.selected = CONTROLS_ROWS.iter().position(|&r| r == RowKind::ResetControls).unwrap();
        menu.handle_key(KeyCode::Enter);
        assert!(cfg.snapshot().controls.rumble);
    }

    #[test]
    fn audio_tab_sets_volume_and_background_mute() {
        use runtime::sif::pad::button;
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        menu.handle_pad(button::L1);
        assert_eq!(menu.tab, Tab::Audio, "L1 wraps back to the last tab");

        menu.handle_key(KeyCode::ArrowLeft);
        menu.handle_key(KeyCode::ArrowLeft);
        assert_eq!(cfg.snapshot().audio.volume, 90);
        for _ in 0..30 {
            menu.handle_key(KeyCode::ArrowRight);
        }
        assert_eq!(cfg.snapshot().audio.volume, 100);

        menu.handle_key(KeyCode::ArrowDown);
        menu.handle_key(KeyCode::Enter);
        assert!(cfg.snapshot().audio.mute_in_background);

        menu.handle_key(KeyCode::ArrowDown);
        menu.handle_key(KeyCode::Enter);
        assert_eq!(cfg.snapshot().audio, Default::default());

        menu.handle_pad(button::R1);
        assert_eq!(menu.tab, Tab::Display);
    }

    #[test]
    fn all_row_descriptions_fit_inside_the_description_box() {
        let art = GameArt::read(&game_art::fake::fake_game()).unwrap();
        let mut pixels = vec![0; (MENU_W * MENU_H * 4) as usize];
        let max_w = BOX_W - 56;
        let mut configs = vec![Config::default()];
        for preset in HudAspectPreset::ALL {
            let mut c = Config::default();
            c.display.hud_aspect = preset;
            configs.push(c);
        }
        for aa in AntiAliasing::ALL {
            let mut c = Config::default();
            c.display.anti_aliasing = aa;
            configs.push(c);
        }
        for style in PromptStyle::ALL {
            let mut c = Config::default();
            c.controls.button_prompts = style;
            configs.push(c);
        }
        for limit in FpsLimit::ALL {
            let mut c = Config::default();
            c.display.fps_limit = limit;
            configs.push(c);
        }
        for fullscreen in [false, true] {
            let mut c = Config::default();
            c.display.fullscreen = fullscreen;
            c.display.sharp_filter = fullscreen;
            c.display.vsync = fullscreen;
            c.display.show_fps = fullscreen;
            c.controls.modern = fullscreen;
            c.controls.rumble = fullscreen;
            configs.push(c);
        }

        for art_opt in [None, Some(&art)] {
            let canvas =
                Canvas { width: MENU_W as i32, height: MENU_H as i32, pixels: &mut pixels, art: art_opt, tick: 0 };
            for rows in [DISPLAY_ROWS, CONTROLS_ROWS, AUDIO_ROWS] {
                for &row in rows {
                    for cfg in &configs {
                        let (_, desc) = row_description(row, cfg);
                        let w = canvas.text_width_er(desc, 1);
                        assert!(
                            w <= max_w,
                            "description {desc:?} width {w} exceeds {max_w} (art={})",
                            art_opt.is_some()
                        );
                    }
                }
            }
        }
    }
}
