//! Native Eternal Ring-styled PC Options overlay menu.
//!
//! Styled after the game's dark-fantasy bronze/gold/midnight-teal/amber UI
//! (header banner with diamond finials, sapphire orb cursor, warm copper
//! selection highlight) and rendered into an RGBA8 texture composited over
//! the live game frame.

use crate::config::{Action, AntiAliasing, AspectPreset, Config, SharedConfig, key_label};
use crate::menu_font::{GLYPH_H, GLYPH_W, glyph};
use std::sync::Arc;
use winit::keyboard::KeyCode;

pub const MENU_W: u32 = 960;
pub const MENU_H: u32 = 540;

const PANEL_X: i32 = 96;
const PANEL_Y: i32 = 28;
const PANEL_W: i32 = 768;
const PANEL_H: i32 = 484;

const TAB_Y: i32 = 94;
const TAB_H: i32 = 30;
const TAB_W: i32 = 176;
const TAB_GAP: i32 = 14;
const TAB0_X: i32 = PANEL_X + (PANEL_W - (TAB_W * 2 + TAB_GAP)) / 2;
const TAB1_X: i32 = TAB0_X + TAB_W + TAB_GAP;

const LIST_X: i32 = 132;
const LIST_Y: i32 = 136;
const LIST_W: i32 = 696;
const ROW_H: i32 = 30;
const ROW_PITCH: i32 = 34;
const VISIBLE_ROWS: usize = 9;

/// Common windowed resolutions offered in the Display tab.
const WINDOW_RESOLUTIONS: [(u32, u32); 5] = [(960, 540), (1280, 720), (1600, 900), (1920, 1080), (2560, 1440)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Display,
    Controls,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    WindowMode,
    WindowResolution,
    AspectRatio,
    InternalScale,
    AntiAliasing,
    SharpFilter,
    ShowFps,
    ResetDisplay,
    ControlScheme,
    MouseSensitivity,
    InvertMouseY,
    StickSensitivity,
    InvertStickY,
    StickDeadzone,
    Bind(Action),
    ResetControls,
    /// A divider with a heading; never selected.
    Section(&'static str),
}

const DISPLAY_ROWS: &[RowKind] = &[
    RowKind::WindowMode,
    RowKind::WindowResolution,
    RowKind::AspectRatio,
    RowKind::InternalScale,
    RowKind::AntiAliasing,
    RowKind::SharpFilter,
    RowKind::ShowFps,
    RowKind::ResetDisplay,
];

const CONTROLS_ROWS: &[RowKind] = &[
    RowKind::ControlScheme,
    RowKind::MouseSensitivity,
    RowKind::InvertMouseY,
    RowKind::StickSensitivity,
    RowKind::InvertStickY,
    RowKind::StickDeadzone,
    RowKind::Section("Key Bindings (Modern Controls)"),
    RowKind::Bind(Action::MoveForward),
    RowKind::Bind(Action::MoveBack),
    RowKind::Bind(Action::StrafeLeft),
    RowKind::Bind(Action::StrafeRight),
    RowKind::Bind(Action::Cross),
    RowKind::Bind(Action::Square),
    RowKind::Bind(Action::Circle),
    RowKind::Bind(Action::Triangle),
    RowKind::Bind(Action::L1),
    RowKind::Bind(Action::R1),
    RowKind::Bind(Action::L2),
    RowKind::Bind(Action::R2),
    RowKind::Bind(Action::Start),
    RowKind::Bind(Action::Select),
    RowKind::ResetControls,
];

/// Side effects requested by the menu that the window layer applies live.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MenuEffect {
    pub resize_window: Option<(u32, u32)>,
    pub set_fullscreen: Option<bool>,
}

pub struct OptionsMenu {
    config: Arc<SharedConfig>,
    open: bool,
    tab: Tab,
    selected: usize,
    scroll: usize,
    rebinding: Option<Action>,
    hovered_row: Option<usize>,
    pixels: Vec<u8>,
    frame: u32,
}

impl OptionsMenu {
    pub fn new(config: Arc<SharedConfig>) -> Self {
        OptionsMenu {
            config,
            open: false,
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
        self.rebinding = None;
    }

    pub fn close(&mut self) {
        self.open = false;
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

    pub fn switch_tab(&mut self) {
        self.set_tab(match self.tab {
            Tab::Display => Tab::Controls,
            Tab::Controls => Tab::Display,
        });
    }

    fn rows(&self) -> &'static [RowKind] {
        match self.tab {
            Tab::Display => DISPLAY_ROWS,
            Tab::Controls => CONTROLS_ROWS,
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
        // Keep a divider just above the first row below it in view.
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
                self.switch_tab();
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
            KeyCode::Enter | KeyCode::Space | KeyCode::KeyZ => self.activate_selected(),
            KeyCode::KeyX => {
                self.close();
                MenuEffect::default()
            }
            _ => MenuEffect::default(),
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
            self.switch_tab();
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
        if (TAB_Y..TAB_Y + TAB_H).contains(&y) {
            if (TAB0_X..TAB0_X + TAB_W).contains(&x) {
                self.set_tab(Tab::Display);
                return MenuEffect::default();
            }
            if (TAB1_X..TAB1_X + TAB_W).contains(&x) {
                self.set_tab(Tab::Controls);
                return MenuEffect::default();
            }
        }
        if let Some(idx) = self.hit_row(mx, my).filter(|&idx| is_selectable(self.rows()[idx])) {
            self.selected = idx;
            let row = self.rows()[idx];
            // Clicking the left/right arrows of a value stepper steps backward/forward.
            let val_mid = LIST_X + LIST_W - 140;
            if is_steppable(row) && x >= LIST_X + LIST_W - 280 {
                return self.step_selected(if x < val_mid { -1 } else { 1 });
            }
            return self.activate_selected();
        }
        MenuEffect::default()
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
            RowKind::SharpFilter => {
                self.config.update(|cfg| {
                    cfg.display.sharp_filter = !cfg.display.sharp_filter;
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
            RowKind::Bind(_) | RowKind::ResetDisplay | RowKind::ResetControls | RowKind::Section(_) => {}
        }
        effect
    }

    /// Rasterises the current menu state into the `MENU_W × MENU_H` RGBA8 buffer.
    pub fn render(&mut self) -> &[u8] {
        self.frame = self.frame.wrapping_add(1);
        let cfg = self.config.snapshot();
        let pulse = ((self.frame as f32 * 0.08).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
        let tab = self.tab;
        let rows = self.rows();
        let scroll = self.scroll;
        let selected = self.selected;
        let rebinding = self.rebinding;

        let mut canvas = Canvas { width: MENU_W as i32, height: MENU_H as i32, pixels: &mut self.pixels };
        // Dark smoky backdrop dimming the live game behind the menu.
        canvas.fill_backdrop();

        // Ornate main frame with antique gold double border and subtle columns.
        canvas.fill_vgrad(PANEL_X, PANEL_Y, PANEL_W, PANEL_H, [16, 13, 10, 240], [10, 8, 7, 244]);
        canvas.draw_side_columns();
        canvas.draw_gold_frame(PANEL_X, PANEL_Y, PANEL_W, PANEL_H);

        // Header banner (midnight-teal gradient + diamond finials, matching Eternal Ring's UI).
        let hdr_x = PANEL_X + 34;
        let hdr_y = PANEL_Y + 16;
        let hdr_w = PANEL_W - 68;
        let hdr_h = 36;
        canvas.fill_hgrad_sym(hdr_x, hdr_y, hdr_w, hdr_h, [11, 30, 44, 255], [24, 62, 82, 255]);
        canvas.draw_hline(hdr_x, hdr_y, hdr_w, [212, 182, 122, 255]);
        canvas.draw_hline(hdr_x, hdr_y + 1, hdr_w, [118, 94, 54, 255]);
        canvas.draw_hline(hdr_x, hdr_y + hdr_h - 2, hdr_w, [118, 94, 54, 255]);
        canvas.draw_hline(hdr_x, hdr_y + hdr_h - 1, hdr_w, [212, 182, 122, 255]);
        canvas.draw_diamond_finial(hdr_x, hdr_y + hdr_h / 2, [216, 182, 114, 255], [186, 54, 48, 255]);
        canvas.draw_diamond_finial(hdr_x + hdr_w, hdr_y + hdr_h / 2, [216, 182, 114, 255], [186, 54, 48, 255]);

        let title = match tab {
            Tab::Display => "PC Options — Display",
            Tab::Controls => "PC Options — Controls",
        };
        canvas.draw_text_centered(
            PANEL_X + PANEL_W / 2,
            hdr_y + (hdr_h - GLYPH_H as i32) / 2,
            title,
            2,
            [236, 232, 224, 255],
        );

        // Tab plaques.
        canvas.draw_tab([TAB0_X, TAB_Y, TAB_W, TAB_H], "Display", tab == Tab::Display, pulse);
        canvas.draw_tab([TAB1_X, TAB_Y, TAB_W, TAB_H], "Controls", tab == Tab::Controls, pulse);

        // Option rows.
        let end = (scroll + VISIBLE_ROWS).min(rows.len());
        for (vis_idx, idx) in (scroll..end).enumerate() {
            let y = LIST_Y + (vis_idx as i32) * ROW_PITCH;
            let row = rows[idx];
            let is_sel = idx == selected;
            let listening = matches!(row, RowKind::Bind(a) if rebinding == Some(a));
            draw_row(&mut canvas, y, row, &cfg, is_sel, listening, pulse);
        }

        // Scrollbar when the active tab has more rows than visible slots.
        if rows.len() > VISIBLE_ROWS {
            let sb_x = LIST_X + LIST_W + 10;
            let sb_y = LIST_Y;
            let sb_h = (VISIBLE_ROWS as i32) * ROW_PITCH - 4;
            canvas.fill_rect(sb_x, sb_y, 6, sb_h, [24, 20, 16, 220]);
            canvas.draw_rect_outline(sb_x, sb_y, 6, sb_h, [92, 74, 46, 255]);
            let thumb_h = ((VISIBLE_ROWS as f32 / rows.len() as f32) * sb_h as f32).round().max(24.0) as i32;
            let max_scroll = (rows.len() - VISIBLE_ROWS) as f32;
            let thumb_y = sb_y + ((scroll as f32 / max_scroll) * (sb_h - thumb_h) as f32).round() as i32;
            canvas.fill_rect(sb_x + 1, thumb_y, 4, thumb_h, [202, 168, 104, 255]);
        }

        // Bottom legend bar.
        let foot_x = PANEL_X + 34;
        let foot_y = PANEL_Y + PANEL_H - 42;
        let foot_w = PANEL_W - 68;
        let foot_h = 26;
        canvas.fill_rect(foot_x, foot_y, foot_w, foot_h, [14, 17, 21, 240]);
        canvas.draw_rect_outline(foot_x, foot_y, foot_w, foot_h, [106, 86, 54, 255]);
        let hint = if rebinding.is_some() {
            "PRESS ANY KEY TO BIND    [ESC] CANCEL"
        } else {
            "[UP/DN] SELECT  [LT/RT] CHANGE  [ENTER] SET  [TAB] TAB  [F11] FULL  [ESC/F9] CLOSE"
        };
        canvas.draw_text_centered(
            PANEL_X + PANEL_W / 2,
            foot_y + (foot_h - GLYPH_H as i32) / 2,
            hint,
            0,
            [188, 182, 168, 255],
        );

        &self.pixels
    }
}

fn is_steppable(row: RowKind) -> bool {
    !matches!(row, RowKind::Bind(_) | RowKind::ResetDisplay | RowKind::ResetControls | RowKind::Section(_))
}

fn is_selectable(row: RowKind) -> bool {
    !matches!(row, RowKind::Section(_))
}

fn cycle_index(cur: usize, len: usize, dir: i32) -> usize {
    if dir >= 0 { (cur + 1) % len } else { (cur + len - 1) % len }
}

fn row_label(row: RowKind) -> &'static str {
    match row {
        RowKind::WindowMode => "Window Mode",
        RowKind::WindowResolution => "Window Resolution",
        RowKind::AspectRatio => "Aspect Ratio",
        RowKind::InternalScale => "Internal Scaling",
        RowKind::AntiAliasing => "Anti-Aliasing",
        RowKind::SharpFilter => "Scaling Filter",
        RowKind::ShowFps => "FPS Counter",
        RowKind::ResetDisplay => "Reset Display Defaults",
        RowKind::ControlScheme => "Control Scheme",
        RowKind::MouseSensitivity => "Mouse Sensitivity",
        RowKind::InvertMouseY => "Invert Mouse Y",
        RowKind::StickSensitivity => "Right Stick Sensitivity",
        RowKind::InvertStickY => "Invert Right Stick Y",
        RowKind::StickDeadzone => "Stick Deadzone",
        RowKind::Bind(action) => action.label(),
        RowKind::ResetControls => "Reset Controls Defaults",
        RowKind::Section(title) => title,
    }
}

fn row_value(row: RowKind, cfg: &Config) -> (String, Option<f32>) {
    match row {
        RowKind::WindowMode => (if cfg.display.fullscreen { "Borderless Fullscreen" } else { "Windowed" }.into(), None),
        RowKind::WindowResolution => {
            if cfg.display.fullscreen {
                ("Native".into(), None)
            } else {
                (format!("{}x{}", cfg.display.window_width, cfg.display.window_height), None)
            }
        }
        RowKind::AspectRatio => (cfg.display.aspect.label().into(), None),
        RowKind::InternalScale => {
            let s = cfg.display.res_scale;
            (format!("{}x ({}x{})", s, 640 * s, 224 * s), Some((s - 1) as f32 / 3.0))
        }
        RowKind::AntiAliasing => (cfg.display.anti_aliasing.label().into(), None),
        RowKind::SharpFilter => {
            (if cfg.display.sharp_filter { "Sharp (Nearest)" } else { "Smooth (Linear)" }.into(), None)
        }
        RowKind::ShowFps => (if cfg.display.show_fps { "On" } else { "Off" }.into(), None),
        RowKind::ResetDisplay => ("[Enter]".into(), None),
        RowKind::ControlScheme => {
            (if cfg.controls.modern { "Modern (WASD + Mouse)" } else { "Classic (PS2 Pad)" }.into(), None)
        }
        RowKind::MouseSensitivity => (
            format!("{:.1}x", cfg.controls.mouse_sensitivity),
            Some(((cfg.controls.mouse_sensitivity - 0.2) / 2.8).clamp(0.0, 1.0)),
        ),
        RowKind::InvertMouseY => (if cfg.controls.invert_mouse_y { "On" } else { "Off" }.into(), None),
        RowKind::StickSensitivity => (
            format!("{:.1}x", cfg.controls.stick_sensitivity),
            Some(((cfg.controls.stick_sensitivity - 0.5) / 2.0).clamp(0.0, 1.0)),
        ),
        RowKind::InvertStickY => (if cfg.controls.invert_stick_y { "On" } else { "Off" }.into(), None),
        RowKind::StickDeadzone => (
            format!("{:.0}%", cfg.controls.stick_deadzone * 100.0),
            Some(((cfg.controls.stick_deadzone - 0.05) / 0.35).clamp(0.0, 1.0)),
        ),
        RowKind::Bind(action) => (format!("[ {} ]", key_label(cfg.controls.bindings.get(action))), None),
        RowKind::ResetControls => ("[Enter]".into(), None),
        RowKind::Section(_) => (String::new(), None),
    }
}

fn draw_row(canvas: &mut Canvas<'_>, y: i32, row: RowKind, cfg: &Config, selected: bool, listening: bool, pulse: f32) {
    if let RowKind::Section(title) = row {
        draw_section(canvas, y, title);
        return;
    }
    if listening {
        let boost = (pulse * 24.0) as u8;
        canvas.fill_hgrad_sym(
            LIST_X,
            y,
            LIST_W,
            ROW_H,
            [92u8.saturating_add(boost), 24, 20, 245],
            [148u8.saturating_add(boost), 44, 30, 250],
        );
        canvas.draw_rect_outline(LIST_X, y, LIST_W, ROW_H, [238, 190, 118, 255]);
    } else if selected {
        let boost = (pulse * 18.0) as u8;
        canvas.fill_hgrad_sym(
            LIST_X,
            y,
            LIST_W,
            ROW_H,
            [74u8.saturating_add(boost), 38u8.saturating_add(boost / 2), 16, 242],
            [126u8.saturating_add(boost), 68u8.saturating_add(boost / 2), 26, 248],
        );
        canvas.draw_rect_outline(LIST_X, y, LIST_W, ROW_H, [226, 192, 126, 255]);
    } else {
        canvas.fill_vgrad(LIST_X, y, LIST_W, ROW_H, [26, 21, 16, 224], [18, 14, 11, 224]);
        canvas.draw_rect_outline(LIST_X, y, LIST_W, ROW_H, [74, 58, 36, 220]);
    }

    // Sapphire gem indicator on the left (bright glowing blue when selected, dim socket otherwise).
    canvas.draw_sapphire_gem(LIST_X + 16, y + ROW_H / 2, selected);

    let text_y = y + (ROW_H - GLYPH_H as i32) / 2;
    let label_color = if selected { [248, 244, 234, 255] } else { [204, 196, 180, 255] };
    canvas.draw_text(LIST_X + 34, text_y, row_label(row), 1, label_color);

    if listening {
        canvas.draw_text_right(LIST_X + LIST_W - 18, text_y, "Press a key... (Esc to cancel)", 1, [255, 232, 178, 255]);
        return;
    }

    let (val_text, slider) = row_value(row, cfg);
    let val_color = if selected { [252, 226, 164, 255] } else { [196, 172, 126, 255] };
    let display = if selected && is_steppable(row) { format!("< {val_text} >") } else { val_text };
    canvas.draw_text_right(LIST_X + LIST_W - 18, text_y, &display, 1, val_color);

    if let Some(frac) = slider {
        let bar_w = 100;
        let bar_h = 8;
        let bar_x = LIST_X + LIST_W - 304;
        let bar_y = y + (ROW_H - bar_h) / 2;
        canvas.fill_rect(bar_x, bar_y, bar_w, bar_h, [18, 15, 12, 230]);
        canvas.draw_rect_outline(bar_x, bar_y, bar_w, bar_h, [120, 96, 58, 255]);
        let fill_w = ((bar_w - 2) as f32 * frac).round() as i32;
        let fill_col = if selected { [230, 188, 108, 255] } else { [164, 130, 74, 255] };
        canvas.fill_rect(bar_x + 1, bar_y + 1, fill_w, bar_h - 2, fill_col);
    }
}

/// A gold rule with the heading set into it, finials at both ends.
fn draw_section(canvas: &mut Canvas<'_>, y: i32, title: &str) {
    let mid = y + ROW_H / 2;
    let text_w = Canvas::text_width(title, 1);
    let gap_l = LIST_X + (LIST_W - text_w) / 2 - 14;
    let gap_r = LIST_X + (LIST_W + text_w) / 2 + 14;
    for (x0, x1) in [(LIST_X + 10, gap_l), (gap_r, LIST_X + LIST_W - 10)] {
        canvas.draw_hline(x0, mid - 1, x1 - x0, [212, 180, 118, 255]);
        canvas.draw_hline(x0, mid, x1 - x0, [92, 72, 42, 255]);
    }
    canvas.draw_diamond_finial(LIST_X + 10, mid, [216, 182, 114, 255], [46, 118, 212, 255]);
    canvas.draw_diamond_finial(LIST_X + LIST_W - 10, mid, [216, 182, 114, 255], [46, 118, 212, 255]);
    canvas.draw_text_centered(LIST_X + LIST_W / 2, mid - GLYPH_H as i32 / 2, title, 1, [232, 196, 128, 255]);
}

pub const FPS_BADGE_W: u32 = 88;
pub const FPS_BADGE_H: u32 = 22;

/// The frame rate plate drawn in the corner of the game, `FPS_BADGE_W × FPS_BADGE_H` RGBA8.
pub fn render_fps_badge(pixels: &mut [u8], fps: Option<f32>) {
    let (w, h) = (FPS_BADGE_W as i32, FPS_BADGE_H as i32);
    let mut canvas = Canvas { width: w, height: h, pixels };
    canvas.fill_vgrad(0, 0, w, h, [22, 18, 14, 228], [12, 10, 8, 228]);
    canvas.draw_rect_outline(0, 0, w, h, [212, 180, 118, 255]);
    canvas.draw_rect_outline(1, 1, w - 2, h - 2, [78, 60, 34, 255]);
    let text = fps.map_or_else(|| "-- FPS".to_owned(), |fps| format!("{:.0} FPS", fps));
    canvas.draw_text_centered(w / 2, (h - GLYPH_H as i32) / 2, &text, 1, [252, 226, 164, 255]);
}

struct Canvas<'a> {
    width: i32,
    height: i32,
    pixels: &'a mut [u8],
}

impl Canvas<'_> {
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

    fn fill_backdrop(&mut self) {
        let (cx, cy) = (self.width as f32 * 0.5, self.height as f32 * 0.5);
        for y in 0..self.height {
            let dy = (y as f32 - cy) / cy;
            for x in 0..self.width {
                let dx = (x as f32 - cx) / cx;
                let vig = (dx * dx + dy * dy).min(1.0);
                let alpha = (182.0 + vig * 48.0) as u8;
                self.put(x, y, [6, 7, 10, alpha]);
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

    fn fill_hgrad_sym(&mut self, x0: i32, y0: i32, w: i32, h: i32, edge: [u8; 4], mid: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let half = (w as f32 * 0.5).max(1.0);
        for x in x0.max(0)..(x0 + w).min(self.width) {
            let dist = ((x - x0) as f32 - half).abs() / half;
            let c = lerp_rgba(mid, edge, dist.min(1.0));
            for y in y0.max(0)..(y0 + h).min(self.height) {
                self.put(x, y, c);
            }
        }
    }

    fn draw_hline(&mut self, x0: i32, y: i32, w: i32, c: [u8; 4]) {
        self.fill_rect(x0, y, w, 1, c);
    }

    fn draw_rect_outline(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: [u8; 4]) {
        self.fill_rect(x0, y0, w, 1, c);
        self.fill_rect(x0, y0 + h - 1, w, 1, c);
        self.fill_rect(x0, y0, 1, h, c);
        self.fill_rect(x0 + w - 1, y0, 1, h, c);
    }

    fn draw_gold_frame(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.draw_rect_outline(x - 2, y - 2, w + 4, h + 4, [36, 26, 15, 255]);
        self.draw_rect_outline(x - 1, y - 1, w + 2, h + 2, [156, 126, 76, 255]);
        self.draw_rect_outline(x, y, w, h, [212, 180, 118, 255]);
        self.draw_rect_outline(x + 1, y + 1, w - 2, h - 2, [78, 60, 34, 255]);
        self.draw_rect_outline(x + 4, y + 4, w - 8, h - 8, [120, 96, 56, 230]);
        for (cx, cy) in [(x + 4, y + 4), (x + w - 5, y + 4), (x + 4, y + h - 5), (x + w - 5, y + h - 5)] {
            self.draw_diamond_finial(cx, cy, [216, 184, 120, 255], [46, 118, 212, 255]);
        }
    }

    fn draw_side_columns(&mut self) {
        for &col_x in &[PANEL_X + 10, PANEL_X + PANEL_W - 22] {
            let y0 = PANEL_Y + 62;
            let h = PANEL_H - 114;
            self.fill_rect(col_x, y0, 12, h, [22, 18, 14, 220]);
            self.draw_rect_outline(col_x, y0, 12, h, [84, 66, 40, 220]);
            self.fill_rect(col_x + 3, y0 + 4, 2, h - 8, [56, 44, 28, 200]);
            self.fill_rect(col_x + 7, y0 + 4, 2, h - 8, [44, 34, 22, 200]);
        }
    }

    fn draw_diamond_finial(&mut self, cx: i32, cy: i32, gold: [u8; 4], gem: [u8; 4]) {
        for dy in -8i32..=8 {
            let span = 8 - dy.abs();
            for dx in -span..=span {
                let d = dx.abs() + dy.abs();
                let c = if d >= 7 {
                    [42, 32, 18, 255]
                } else if d >= 5 {
                    gold
                } else if d >= 3 {
                    [126, 98, 54, 255]
                } else if dx <= 0 && dy <= 0 {
                    lerp_rgba(gem, [255, 240, 220, 255], 0.45)
                } else {
                    gem
                };
                self.put(cx + dx, cy + dy, c);
            }
        }
    }

    fn draw_sapphire_gem(&mut self, cx: i32, cy: i32, active: bool) {
        let r = 6;
        for dy in -r..=r {
            for dx in -r..=r {
                let d2 = dx * dx + dy * dy;
                if d2 > r * r {
                    continue;
                }
                let c = if d2 >= (r - 1) * (r - 1) {
                    if active { [214, 178, 108, 255] } else { [82, 66, 42, 220] }
                } else if active {
                    if dx <= -1 && dy <= -1 { [150, 214, 255, 255] } else { [38, 108, 232, 255] }
                } else {
                    [22, 34, 62, 210]
                };
                self.put(cx + dx, cy + dy, c);
            }
        }
    }

    fn draw_tab(&mut self, [x, y, w, h]: [i32; 4], label: &str, active: bool, pulse: f32) {
        if active {
            let boost = (pulse * 16.0) as u8;
            self.fill_hgrad_sym(
                x,
                y,
                w,
                h,
                [76u8.saturating_add(boost), 40u8.saturating_add(boost / 2), 16, 246],
                [128u8.saturating_add(boost), 72u8.saturating_add(boost / 2), 28, 252],
            );
            self.draw_rect_outline(x, y, w, h, [230, 196, 128, 255]);
        } else {
            self.fill_vgrad(x, y, w, h, [30, 24, 18, 230], [18, 14, 11, 230]);
            self.draw_rect_outline(x, y, w, h, [94, 74, 46, 230]);
        }
        let col = if active { [250, 242, 224, 255] } else { [176, 166, 148, 255] };
        self.draw_text_centered(x + w / 2, y + (h - GLYPH_H as i32) / 2, label, 1, col);
    }

    fn text_width(text: &str, spacing: i32) -> i32 {
        let count = text.chars().count() as i32;
        if count == 0 { 0 } else { count * (GLYPH_W as i32 + spacing) - spacing }
    }

    fn draw_text_centered(&mut self, cx: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let w = Self::text_width(text, spacing);
        self.draw_text(cx - w / 2, y, text, spacing, c);
    }

    fn draw_text_right(&mut self, rx: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let w = Self::text_width(text, spacing);
        self.draw_text(rx - w, y, text, spacing, c);
    }

    fn draw_text(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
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

    #[test]
    fn keyboard_navigation_steps_options_and_switches_tabs() {
        let cfg = test_config();
        let mut menu = OptionsMenu::new(cfg.clone());
        menu.open();
        assert!(menu.is_open());

        // Row 0 is WindowMode (Windowed -> Borderless Fullscreen).
        let eff = menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(eff.set_fullscreen, Some(true));
        assert!(cfg.snapshot().display.fullscreen);

        // Move down to InternalScale (row 3) and step up from 2x to 3x.
        menu.handle_key(KeyCode::ArrowDown);
        menu.handle_key(KeyCode::ArrowDown);
        menu.handle_key(KeyCode::ArrowDown);
        menu.handle_key(KeyCode::ArrowRight);
        assert_eq!(cfg.snapshot().display.res_scale, 3);

        // Switch to Controls tab, navigate down to MoveForward bind, start and commit rebind.
        menu.handle_key(KeyCode::Tab);
        assert_eq!(menu.tab, Tab::Controls);
        for _ in 0..6 {
            menu.handle_key(KeyCode::ArrowDown);
        }
        menu.handle_key(KeyCode::Enter);
        assert!(menu.is_rebinding());
        menu.handle_key(KeyCode::KeyI);
        assert!(!menu.is_rebinding());
        assert_eq!(cfg.snapshot().controls.bindings.get(Action::MoveForward), KeyCode::KeyI);

        // Esc closes the menu when not rebinding.
        menu.handle_key(KeyCode::Escape);
        assert!(!menu.is_open());
    }

    #[test]
    fn navigation_steps_over_the_key_bindings_divider() {
        let cfg = test_config();
        let mut menu = OptionsMenu::new(cfg.clone());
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
        let mut menu = OptionsMenu::new(cfg.clone());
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
    fn fps_badge_has_a_frame_and_text() {
        let mut pixels = vec![0; (FPS_BADGE_W * FPS_BADGE_H * 4) as usize];
        render_fps_badge(&mut pixels, Some(59.6));
        assert!(pixels.chunks(4).all(|p| p[3] > 200), "opaque plate");
        let amber = pixels.chunks(4).filter(|p| p[..3] == [252, 226, 164]).count();
        assert!(amber > 40, "text drawn: {amber}");
    }

    #[test]
    fn rendering_produces_opaque_panel_pixels() {
        let cfg = test_config();
        let mut menu = OptionsMenu::new(cfg);
        menu.open();
        let buf = menu.render();
        assert_eq!(buf.len(), (MENU_W * MENU_H * 4) as usize);
        let center = ((MENU_H / 2 * MENU_W + MENU_W / 2) * 4) as usize;
        assert!(buf[center + 3] > 200, "center panel pixel should be mostly opaque");
    }
}
