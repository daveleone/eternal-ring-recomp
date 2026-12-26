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

mod canvas;
mod layout;
mod schema;
use crate::config::{
    Action, Anisotropy, AntiAliasing, AspectPreset, Config, FpsLimit, HudAspectPreset, InputCode, MouseBtn,
    PromptStyle, SharedConfig, input_label,
};
use crate::game_art::{self, GameArt, Image, Sprite};
use crate::menu_font::{GLYPH_H, GLYPH_W, glyph};
use canvas::Canvas;
pub use canvas::{FPS_BADGE_H, FPS_BADGE_W, render_fps_badge};
use layout::*;
use runtime::prompts::{
    self, ACCENT_CIRCLE, ACCENT_CROSS, ACCENT_NEUTRAL, ACCENT_SELECT, ACCENT_SQUARE, ACCENT_TRIANGLE, ActiveInput,
    ICON_SIZE, InputDevice,
};
use schema::*;
use std::sync::{Arc, OnceLock};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

pub const MENU_W: u32 = 960;
pub const MENU_H: u32 = 540;

/// Side effects requested by the menu that the window layer applies live.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MenuEffect {
    pub quit: bool,
    pub resize_window: Option<(u32, u32)>,
    pub set_fullscreen: Option<bool>,
}

#[derive(PartialEq)]
struct RenderKey {
    tab: Tab,
    selected: usize,
    scroll: usize,
    hover: Option<usize>,
    binding: Option<Action>,
    pause: bool,
    art: bool,
    device: InputDevice,
    generation: u64,
    tick: u32,
    confirm: Option<RowKind>,
}
#[derive(Clone, Copy)]
enum Drag {
    Gauge(RowKind),
    Scrollbar,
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
    epoch: std::time::Instant,
    last: Option<RenderKey>,
    confirm: Option<RowKind>,
    drag: Option<Drag>,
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
            epoch: std::time::Instant::now(),
            last: None,
            confirm: None,
            drag: None,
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
        self.confirm = None;
        self.drag = None;
        self.open = false;
        self.from_pause_menu = false;
        self.rebinding = None;
        self.hovered_row = None;
    }

    pub fn set_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.confirm = None;
            self.drag = None;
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
        self.confirm = None;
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
    pub fn end_drag(&mut self) {
        self.drag = None;
    }
    pub fn handle_mouse_move(&mut self, mx: f32, my: f32) {
        if let Some(drag) = self.drag {
            match drag {
                Drag::Gauge(row) => {
                    let (left, width) = if self.art.get().is_some() { (590., 160.) } else { (600., 173.) };
                    self.config.update(|cfg| {
                        adjust_gauge(row, cfg, Adjustment::Fraction(((mx - left) / width).clamp(0., 1.)))
                    });
                }
                Drag::Scrollbar => {
                    let max = self.rows().len() - VISIBLE_ROWS;
                    let h = (VISIBLE_ROWS as i32 * ROW_PITCH - 8) as f32;
                    let thumb = (h * VISIBLE_ROWS as f32 / self.rows().len() as f32).round().max(26.);
                    self.scroll = (((my - (LIST_Y + 2) as f32 - thumb / 2.) / (h - thumb)).clamp(0., 1.) * max as f32)
                        .round() as usize;
                    self.selected = self.selected.clamp(self.scroll, self.scroll + VISIBLE_ROWS - 1);
                    if !is_selectable(self.rows()[self.selected]) {
                        if self.selected == self.scroll { self.selected += 1 } else { self.selected -= 1 }
                    }
                }
            }
            return;
        }
        if self.rebinding.is_some() {
            return;
        }
        let row = self.hit_row(mx, my).filter(|&idx| is_selectable(self.rows()[idx]));
        if row != Some(self.selected) {
            self.confirm = None;
        }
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
        if self.rows().len() > VISIBLE_ROWS
            && (BOX_X + BOX_W - 24..BOX_X + BOX_W - 6).contains(&x)
            && (LIST_Y..LIST_Y + VISIBLE_ROWS as i32 * ROW_PITCH).contains(&y)
        {
            self.confirm = None;
            self.drag = Some(Drag::Scrollbar);
            self.handle_mouse_move(mx, my);
            return MenuEffect::default();
        }
        if (TAB_Y..TAB_Y + TAB_H).contains(&y)
            && let Some(i) = TAB_X.iter().position(|&tx| (tx..tx + TAB_W).contains(&x))
        {
            self.set_tab(Tab::ALL[i]);
            return MenuEffect::default();
        }
        if let Some(idx) = self.hit_row(mx, my).filter(|&idx| is_selectable(self.rows()[idx])) {
            self.selected = idx;
            let row = self.rows()[idx];
            if x >= VAL_X && matches!(row_widget(row, &self.config.snapshot()), ValueWidget::Gauge(_)) {
                self.drag = Some(Drag::Gauge(row));
                self.handle_mouse_move(mx, my);
                return MenuEffect::default();
            }
            if is_steppable(row) && x >= VAL_X {
                return self.click_value(row, x);
            }
            return self.activate_selected();
        }
        MenuEffect::default()
    }

    fn click_value(&mut self, row: RowKind, x: i32) -> MenuEffect {
        let left = x < VAL_MID_X;
        if let Some(toggle) = toggle(row) {
            return self.set_toggle(toggle, Some(left));
        }
        self.step_selected(if left { -1 } else { 1 })
    }

    fn set_toggle(&self, toggle: Toggle, left: Option<bool>) -> MenuEffect {
        let mut effect = MenuEffect::default();
        self.config.update(|cfg| {
            let field = (toggle.field)(cfg);
            *field = left.map_or(!*field, |left| left == toggle.left_value);
            if toggle.fullscreen {
                effect.set_fullscreen = Some(*field);
            }
        });
        effect
    }

    /// Handles mouse wheel scrolling in the Controls list.
    pub fn handle_scroll(&mut self, delta_lines: i32) {
        self.confirm = None;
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
        let row = self.rows()[self.selected];
        if matches!(row, RowKind::ResetControls | RowKind::ResetDisplay | RowKind::ResetAudio)
            && self.confirm.take() != Some(row)
        {
            self.confirm = Some(row);
            return MenuEffect::default();
        }
        self.confirm = None;
        match self.rows()[self.selected] {
            RowKind::Quit => MenuEffect { quit: true, ..Default::default() },
            RowKind::Bind(action) => {
                self.rebinding = Some(action);
                MenuEffect::default()
            }
            RowKind::ResetDisplay => {
                self.config.reset_display();
                let display = self.config.snapshot().display;
                MenuEffect {
                    set_fullscreen: Some(display.fullscreen),
                    resize_window: Some((display.window_width, display.window_height)),
                    ..Default::default()
                }
            }
            RowKind::ResetControls => {
                self.config.reset_controls();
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
        self.confirm = None;
        match row {
            RowKind::Quit => {}
            RowKind::Pad(index) => self.config.update(|cfg| {
                let map = &mut cfg.controls.pad_buttons;
                let next = cycle_index(map[index].trailing_zeros() as usize, 16, dir);
                if let Some(other) = map.iter().position(|&b| b == 1 << next) {
                    map.swap(index, other);
                }
            }),
            RowKind::Device => {
                let choices: Vec<_> =
                    std::iter::once(None).chain(crate::audio::devices().into_iter().map(Some)).collect();
                self.config.update(|cfg| {
                    let cur = choices.iter().position(|v| *v == cfg.audio.device).unwrap_or(0);
                    cfg.audio.device = choices[cycle_index(cur, choices.len(), dir)].clone();
                });
            }
            RowKind::FieldOfView
            | RowKind::MouseSensitivity
            | RowKind::StickSensitivity
            | RowKind::StickDeadzone
            | RowKind::Volume => self.config.update(|cfg| adjust_gauge(row, cfg, Adjustment::Steps(dir))),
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
            RowKind::AspectRatio => self.config.update(|c| cycle(&mut c.display.aspect, &AspectPreset::ALL, dir)),
            RowKind::HudAspect => self.config.update(|c| cycle(&mut c.display.hud_aspect, &HudAspectPreset::ALL, dir)),
            RowKind::InternalScale => {
                self.config.update(|c| c.display.res_scale = c.display.res_scale.saturating_add_signed(dir))
            }
            RowKind::AntiAliasing => {
                self.config.update(|c| cycle(&mut c.display.anti_aliasing, &AntiAliasing::ALL, dir))
            }
            RowKind::AnisotropicFiltering => {
                self.config.update(|c| cycle(&mut c.display.anisotropy, &Anisotropy::ALL, dir))
            }
            RowKind::FpsLimit => self.config.update(|c| cycle(&mut c.display.fps_limit, &FpsLimit::ALL, dir)),
            RowKind::ButtonPrompts => {
                self.config.update(|c| cycle(&mut c.controls.button_prompts, &PromptStyle::ALL, dir))
            }
            RowKind::Bind(_)
            | RowKind::ResetDisplay
            | RowKind::ResetControls
            | RowKind::ResetAudio
            | RowKind::Section(_) => {}
            _ => {
                if let Some(toggle) = toggle(row) {
                    return self.set_toggle(toggle, None);
                }
            }
        }
        effect
    }

    pub fn changed_pixels(&mut self) -> Option<&[u8]> {
        let generation = self.config.generation();
        let cfg = self.config.snapshot();
        let device = self.active_input.effective(cfg.controls.button_prompts.runtime_mode());
        let art = self.art.get().is_some();
        let tick =
            if art || self.rebinding.is_some() { (self.epoch.elapsed().as_millis() * 30 / 1000) as u32 } else { 0 };
        let key = RenderKey {
            tab: self.tab,
            selected: self.selected,
            scroll: self.scroll,
            hover: self.hovered_row,
            binding: self.rebinding,
            pause: self.from_pause_menu,
            art,
            device,
            generation,
            tick,
            confirm: self.confirm,
        };
        if self.last.as_ref() == Some(&key) {
            return None;
        }
        self.last = Some(key);
        Some(self.render_at(tick))
    }
    #[cfg(test)]
    fn render(&mut self) -> &[u8] {
        self.render_at(0)
    }
    /// Rasterises the current menu state into the `MENU_W × MENU_H` RGBA8 buffer.
    fn render_at(&mut self, tick: u32) -> &[u8] {
        let cfg = self.config.snapshot();
        let pulse = ((tick as f32 * 0.18).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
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
            tick: tick.wrapping_mul(2),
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
        let (tag, desc) = if self.confirm == Some(cur_row) {
            ("[Confirm Reset]".into(), "Select again to restore defaults. Move to cancel.")
        } else if rebinding.is_some() {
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

#[cfg(test)]
mod tests {
    use super::canvas::{FPS_LABEL, FPS_VALUE};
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
    fn turning_the_gamepad_off_dims_its_settings() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        menu.set_tab(Tab::Controls);
        assert!(!is_dimmed(RowKind::StickDeadzone, &cfg.snapshot()));
        menu.selected = CONTROLS_ROWS.iter().position(|&r| r == RowKind::Gamepad).unwrap();
        menu.handle_key(KeyCode::Enter);
        assert!(!cfg.snapshot().controls.gamepad);
        for row in [RowKind::StickSensitivity, RowKind::StickDeadzone, RowKind::Rumble, RowKind::Pad(0)] {
            assert!(is_dimmed(row, &cfg.snapshot()));
        }
        assert!(!is_dimmed(RowKind::Gamepad, &cfg.snapshot()));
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
        assert!(!cfg.snapshot().controls.rumble);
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
        menu.handle_key(KeyCode::ArrowDown);
        menu.handle_key(KeyCode::Enter);
        assert!(cfg.snapshot().audio.mute_in_background);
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

    #[test]
    fn stable_overlay_skips_upload() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        assert!(menu.changed_pixels().is_some());
        assert!(menu.changed_pixels().is_none());
        menu.move_selection(1);
        assert!(menu.changed_pixels().is_some());
        cfg.update(|c| c.audio.volume = 30);
        assert!(menu.changed_pixels().is_some());
    }
    #[test]
    fn drag_volume_and_scroll() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        menu.set_tab(Tab::Audio);
        menu.handle_mouse_click(600., 120.);
        assert_eq!(cfg.snapshot().audio.volume, 0);
        menu.handle_mouse_move(780., 160.);
        assert_eq!(cfg.snapshot().audio.volume, 100);
        menu.end_drag();
        menu.set_tab(Tab::Controls);
        menu.handle_mouse_click(893., 120.);
        menu.handle_mouse_move(893., 355.);
        assert_eq!(menu.scroll, CONTROLS_ROWS.len() - VISIBLE_ROWS);
    }
    #[test]
    fn pad_binding_swaps_and_round_trips() {
        let cfg = test_config();
        let mut menu = test_menu(cfg.clone());
        menu.open();
        menu.set_tab(Tab::Controls);
        menu.selected = CONTROLS_ROWS.iter().position(|&r| r == RowKind::Pad(14)).unwrap();
        menu.step_selected(1);
        let saved: Config = toml::from_str(&toml::to_string(&cfg.snapshot()).unwrap()).unwrap();
        assert_eq!(saved.controls.pad_buttons[14], 1 << 15);
        assert_eq!(saved.controls.pad_buttons[15], 1 << 14);
    }
}
