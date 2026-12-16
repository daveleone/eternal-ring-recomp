//! Dynamic Keyboard/Mouse vs. Gamepad button prompt tracking, procedural
//! 24×24 Keyboard/Mouse icon rendering, and live EE RAM sprite swapping for
//! Eternal Ring's in-game button prompt sheet (`Sprite::Buttons`, index 41).

use crate::symbols::prompts::*;

use crate::mem::Memory;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

/// Index of the button-icon sheet (`○ × △ □`, D-pad, `SELECT`) in `SPRITE_TABLE`.
const BUTTONS_SPRITE_INDEX: u32 = 41;
const SHEET_W: usize = 128;
const SHEET_H: usize = 128;
const SHEET_PIXELS: usize = SHEET_W * SHEET_H;
const CLUT_BYTES: usize = 256 * 4;
const CELL_STRIDE: usize = 32;
pub const ICON_SIZE: usize = 24;

/// Which input family the player last used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum InputDevice {
    #[default]
    KeyboardMouse = 0,
    Gamepad = 1,
}

impl InputDevice {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Gamepad,
            _ => Self::KeyboardMouse,
        }
    }
}

/// User preference for displayed button prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PromptMode {
    #[default]
    Auto = 0,
    KeyboardMouse = 1,
    Gamepad = 2,
}

/// Thread-safe tracker of the most recently used input device.
#[derive(Debug, Default)]
pub struct ActiveInput(AtomicU8);

impl ActiveInput {
    pub fn report_keyboard_mouse(&self) {
        self.0.store(InputDevice::KeyboardMouse as u8, Ordering::Relaxed);
    }

    pub fn report_gamepad(&self) {
        self.0.store(InputDevice::Gamepad as u8, Ordering::Relaxed);
    }

    pub fn device(&self) -> InputDevice {
        InputDevice::from_u8(self.0.load(Ordering::Relaxed))
    }

    pub fn effective(&self, mode: PromptMode) -> InputDevice {
        match mode {
            PromptMode::Auto => self.device(),
            PromptMode::KeyboardMouse => InputDevice::KeyboardMouse,
            PromptMode::Gamepad => InputDevice::Gamepad,
        }
    }
}

/// Highlighted mouse button for mouse prompt icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseIcon {
    Left,
    Right,
    Middle,
    Scroll,
    Back,
    Forward,
}

/// Visual glyph rendered inside a 24×24 prompt icon cell.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PromptIcon {
    Key(String),
    Mouse(MouseIcon),
}

/// Current keyboard/mouse prompt labels mapped to Eternal Ring's 8 button-sheet
/// cells (`○`, `×`, `△`, `□`, D-pad L/R, D-pad U/D, D-pad 4-way, `SELECT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptBindingSet {
    pub circle: PromptIcon,
    pub cross: PromptIcon,
    pub triangle: PromptIcon,
    pub square: PromptIcon,
    pub select: PromptIcon,
    /// `(up, left, down, right)` movement labels, or `None` for arrow glyphs (classic mode).
    pub move_keys: Option<[char; 4]>,
}

impl Default for PromptBindingSet {
    fn default() -> Self {
        PromptBindingSet {
            circle: PromptIcon::Key("Q".into()),
            cross: PromptIcon::Key("E".into()),
            triangle: PromptIcon::Mouse(MouseIcon::Left),
            square: PromptIcon::Mouse(MouseIcon::Right),
            select: PromptIcon::Key("F".into()),
            move_keys: Some(['W', 'A', 'S', 'D']),
        }
    }
}

/// Role accent colours (subtle bottom edge tint on keycaps and mouse highlight).
pub const ACCENT_CIRCLE: [u8; 4] = [226, 98, 92, 255];
pub const ACCENT_CROSS: [u8; 4] = [108, 198, 242, 255];
pub const ACCENT_TRIANGLE: [u8; 4] = [96, 212, 168, 255];
pub const ACCENT_SQUARE: [u8; 4] = [232, 168, 92, 255];
pub const ACCENT_SELECT: [u8; 4] = [214, 188, 114, 255];
pub const ACCENT_NEUTRAL: [u8; 4] = [166, 186, 196, 255];

/// Renders a single 24×24 RGBA8 icon (`[u8; 4]` pixels, row-major).
pub fn render_prompt_icon(icon: &PromptIcon, accent: [u8; 4]) -> Vec<[u8; 4]> {
    match icon {
        PromptIcon::Key(label) => render_keycap(label, accent),
        PromptIcon::Mouse(btn) => render_mouse(*btn, accent),
    }
}

/// Renders a 24×24 metallic beveled keycap with crisp centered text.
pub fn render_keycap(label: &str, accent: [u8; 4]) -> Vec<[u8; 4]> {
    let mut img = vec![[0u8; 4]; ICON_SIZE * ICON_SIZE];
    draw_keycap_box(&mut img, ICON_SIZE, 1, 2, 22, 20, accent);

    let short = shorten_key_label(label);
    let chars: Vec<char> = short.chars().collect();
    let fg = [244, 246, 248, 255];
    let shadow = [12, 14, 18, 220];

    if chars.len() == 1 {
        let ch = chars[0];
        // Bold 6×8 glyph centered in the 22×20 keycap face.
        draw_glyph_6x8(&mut img, ICON_SIZE, 9, 8, ch, shadow);
        draw_glyph_6x8(&mut img, ICON_SIZE, 9, 7, ch, fg);
    } else {
        let count = chars.len().min(3);
        let glyph_w = 4i32;
        let gap = 1i32;
        let total_w = count as i32 * glyph_w + (count as i32 - 1).max(0) * gap;
        let x0 = (ICON_SIZE as i32 - total_w) / 2;
        let y0 = 9;
        for (i, &ch) in chars.iter().take(count).enumerate() {
            let x = x0 + i as i32 * (glyph_w + gap);
            draw_glyph_4x5(&mut img, ICON_SIZE, x, y0 + 1, ch, shadow);
            draw_glyph_4x5(&mut img, ICON_SIZE, x, y0, ch, fg);
        }
    }
    img
}

/// Renders a 24×24 ergonomic mouse icon with the specified button highlighted.
pub fn render_mouse(button: MouseIcon, accent: [u8; 4]) -> Vec<[u8; 4]> {
    let mut img = vec![[0u8; 4]; ICON_SIZE * ICON_SIZE];
    let rim_hi = [212, 192, 142, 255];
    let rim_lo = [126, 108, 72, 255];
    let outline = [22, 18, 12, 255];
    let body_top = [44, 48, 58, 255];
    let body_bot = [22, 24, 30, 255];
    let seam = [18, 20, 24, 255];

    let hi_main = lerp_rgba(accent, [240, 248, 255, 255], 0.2);
    let hi_top = lerp_rgba(accent, [255, 255, 255, 255], 0.45);

    // Mouse silhouette: centered at x=11.5, y=11.5, rx=7.2, ry=10.2.
    for y in 1..23i32 {
        for x in 4..20i32 {
            let dx = (x as f32 - 11.5) / 7.2;
            let dy = (y as f32 - 11.5) / 10.2;
            // Slightly narrower towards the bottom like a real mouse.
            let taper = if dy > 0.0 { 1.0 + dy * 0.08 } else { 1.0 };
            let r2 = (dx * taper) * (dx * taper) + dy * dy;
            if r2 > 1.06 {
                continue;
            }
            let c = if r2 > 0.88 {
                outline
            } else if r2 > 0.72 {
                if y < 12 { rim_hi } else { rim_lo }
            } else if y == 11 {
                seam
            } else if y < 11 && (x == 11 || x == 12) {
                // Scroll wheel well
                if (4..=8).contains(&y) {
                    if matches!(button, MouseIcon::Middle | MouseIcon::Scroll) { hi_top } else { [152, 144, 124, 255] }
                } else {
                    seam
                }
            } else if y < 11 && ((x < 11 && button == MouseIcon::Left) || (x > 12 && button == MouseIcon::Right)) {
                lerp_rgba(hi_top, hi_main, (y - 2) as f32 / 9.0)
            } else {
                let t = (y - 2) as f32 / 19.0;
                lerp_rgba(body_top, body_bot, t)
            };
            put_px(&mut img, ICON_SIZE, x, y, c);
        }
    }

    // Side thumb buttons for Mouse4 (Back) and Mouse5 (Forward).
    if matches!(button, MouseIcon::Back | MouseIcon::Forward) {
        let (sy, label) = if button == MouseIcon::Back { (12, '4') } else { (8, '5') };
        for y in sy..sy + 4 {
            put_px(&mut img, ICON_SIZE, 3, y, hi_top);
            put_px(&mut img, ICON_SIZE, 4, y, hi_main);
        }
        draw_glyph_4x5(&mut img, ICON_SIZE, 10, 14, label, [244, 246, 248, 255]);
    }

    // Subtle scroll arrows when showing scroll wheel.
    if button == MouseIcon::Scroll {
        for (ax, ay) in [(11, 2), (12, 2), (11, 10), (12, 10)] {
            put_px(&mut img, ICON_SIZE, ax, ay, [255, 244, 186, 255]);
        }
    }

    img
}

/// Renders a 24×24 paired Left/Right mini keycap icon (`A D` or `< >`).
pub fn render_dpad_lr(keys: Option<[char; 2]>) -> Vec<[u8; 4]> {
    let mut img = vec![[0u8; 4]; ICON_SIZE * ICON_SIZE];
    let (l, r) = keys.map_or(('<', '>'), |[a, d]| (a, d));
    draw_keycap_box(&mut img, ICON_SIZE, 0, 5, 11, 14, ACCENT_NEUTRAL);
    draw_keycap_box(&mut img, ICON_SIZE, 13, 5, 11, 14, ACCENT_NEUTRAL);
    let fg = [244, 246, 248, 255];
    draw_glyph_4x5(&mut img, ICON_SIZE, 4, 9, l, fg);
    draw_glyph_4x5(&mut img, ICON_SIZE, 17, 9, r, fg);
    img
}

/// Renders a 24×24 stacked Up/Down mini keycap icon (`W / S` or `^ / v`).
pub fn render_dpad_ud(keys: Option<[char; 2]>) -> Vec<[u8; 4]> {
    let mut img = vec![[0u8; 4]; ICON_SIZE * ICON_SIZE];
    let (u, d) = keys.map_or(('^', 'v'), |[w, s]| (w, s));
    draw_keycap_box(&mut img, ICON_SIZE, 5, 0, 14, 11, ACCENT_NEUTRAL);
    draw_keycap_box(&mut img, ICON_SIZE, 5, 13, 14, 11, ACCENT_NEUTRAL);
    let fg = [244, 246, 248, 255];
    draw_glyph_4x5(&mut img, ICON_SIZE, 10, 3, u, fg);
    draw_glyph_4x5(&mut img, ICON_SIZE, 10, 16, d, fg);
    img
}

/// Renders a 24×24 inverted-T 4-way mini keycap cluster (`WASD` or arrows).
pub fn render_dpad_all(keys: Option<[char; 4]>) -> Vec<[u8; 4]> {
    let mut img = vec![[0u8; 4]; ICON_SIZE * ICON_SIZE];
    let [u, l, d, r] = keys.unwrap_or(['^', '<', 'v', '>']);
    // Top keycap centered; three bottom keycaps side-by-side.
    draw_keycap_box(&mut img, ICON_SIZE, 8, 2, 8, 9, ACCENT_NEUTRAL);
    draw_keycap_box(&mut img, ICON_SIZE, 0, 12, 8, 9, ACCENT_NEUTRAL);
    draw_keycap_box(&mut img, ICON_SIZE, 8, 12, 8, 9, ACCENT_NEUTRAL);
    draw_keycap_box(&mut img, ICON_SIZE, 16, 12, 8, 9, ACCENT_NEUTRAL);
    let fg = [244, 246, 248, 255];
    draw_glyph_4x5(&mut img, ICON_SIZE, 10, 4, u, fg);
    draw_glyph_4x5(&mut img, ICON_SIZE, 2, 14, l, fg);
    draw_glyph_4x5(&mut img, ICON_SIZE, 10, 14, d, fg);
    draw_glyph_4x5(&mut img, ICON_SIZE, 18, 14, r, fg);
    img
}

/// Builds the 128×128 8-bit indexed pixel buffer and 1024-byte CSM1 CLUT for
/// Eternal Ring's `Sprite::Buttons` (cells 0..=7).
pub fn build_kbm_button_sheet(bindings: &PromptBindingSet) -> (Vec<u8>, Vec<u8>) {
    let mut rgba = vec![[0u8; 4]; SHEET_PIXELS];
    let lr = bindings.move_keys.map(|[_, l, _, r]| [l, r]);
    let ud = bindings.move_keys.map(|[u, _, d, _]| [u, d]);

    let cells: [Vec<[u8; 4]>; 8] = [
        render_prompt_icon(&bindings.circle, ACCENT_CIRCLE), // Cell 0: Circle (Cancel/Return)
        render_prompt_icon(&bindings.cross, ACCENT_CROSS),   // Cell 1: Cross (OK/Confirm)
        render_prompt_icon(&bindings.triangle, ACCENT_TRIANGLE), // Cell 2: Triangle (Attack/Detail)
        render_prompt_icon(&bindings.square, ACCENT_SQUARE), // Cell 3: Square (Cast Magic/Special)
        render_dpad_lr(lr),                                  // Cell 4: D-pad Left/Right
        render_dpad_ud(ud),                                  // Cell 5: D-pad Up/Down
        render_dpad_all(bindings.move_keys),                 // Cell 6: D-pad 4-way
        render_prompt_icon(&bindings.select, ACCENT_SELECT), // Cell 7: Select (Quick Item)
    ];

    for (cell_idx, icon) in cells.iter().enumerate() {
        let cx = (cell_idx % 4) * CELL_STRIDE;
        let cy = (cell_idx / 4) * CELL_STRIDE;
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                rgba[(cy + y) * SHEET_W + (cx + x)] = icon[y * ICON_SIZE + x];
            }
        }
    }

    quantize_to_psmt8(&rgba)
}

/// Swaps Eternal Ring's in-game `Sprite::Buttons` (index 41) in EE RAM between
/// the original PlayStation icons and procedurally generated Keyboard/Mouse
/// icons matching the player's current bindings.
#[derive(Default)]
pub struct PromptSpriteSwapper {
    /// Address & pristine original PS2 data once captured from EE RAM.
    original: Option<SpriteBackup>,
    /// Currently applied state so unchanged frames do zero writes.
    applied: Option<AppliedState>,
    /// Cached KB/M sprite sheet for the current bindings.
    kbm_cache: Option<(PromptBindingSet, Vec<u8>, Vec<u8>)>,
}

struct SpriteBackup {
    pix_addr: u32,
    clut_addr: u32,
    pixels: Vec<u8>,
    clut: Vec<u8>,
}

#[derive(PartialEq, Eq)]
enum AppliedState {
    Gamepad,
    KeyboardMouse(PromptBindingSet),
}

impl PromptSpriteSwapper {
    /// Synchronizes EE RAM's `Sprite::Buttons` with `device` and `bindings`.
    /// Call only after the game's original menu art has settled (e.g. `GameArt`
    /// is loaded) so the original PlayStation icons are backed up cleanly.
    pub fn sync(&mut self, mem: &mut Memory, device: InputDevice, bindings: &PromptBindingSet) {
        let Some((pix_addr, clut_addr)) = locate_buttons_sprite(mem) else {
            return;
        };

        // If the sprite moved in memory (or wasn't backed up yet), snapshot the
        // original PS2 pixels & CLUT before modifying anything.
        let needs_backup =
            self.original.as_ref().is_none_or(|orig| orig.pix_addr != pix_addr || orig.clut_addr != clut_addr);
        if needs_backup {
            let Some(pixels) = mem.slice(pix_addr, SHEET_PIXELS) else {
                return;
            };
            let Some(clut) = mem.slice(clut_addr, CLUT_BYTES) else {
                return;
            };
            if pixels.iter().all(|&b| b == 0) {
                return;
            }
            self.original = Some(SpriteBackup { pix_addr, clut_addr, pixels: pixels.to_vec(), clut: clut.to_vec() });
            self.applied = Some(AppliedState::Gamepad);
        }

        // Detect if the game reloaded the menu sprite archive into the same RAM
        // addresses (overwriting our KB/M bytes with fresh PS2 bytes).
        if matches!(self.applied, Some(AppliedState::KeyboardMouse(_)))
            && let Some((_, kbm_pix, _)) = &self.kbm_cache
            && let Some(cur) = mem.slice(pix_addr, 64)
            && cur != &kbm_pix[..64]
            && let (Some(pixels), Some(clut)) = (mem.slice(pix_addr, SHEET_PIXELS), mem.slice(clut_addr, CLUT_BYTES))
        {
            self.original = Some(SpriteBackup { pix_addr, clut_addr, pixels: pixels.to_vec(), clut: clut.to_vec() });
            self.applied = Some(AppliedState::Gamepad);
        }

        match device {
            InputDevice::Gamepad => {
                if self.applied != Some(AppliedState::Gamepad)
                    && let Some(orig) = &self.original
                {
                    mem.write_bytes(orig.pix_addr, &orig.pixels);
                    mem.write_bytes(orig.clut_addr, &orig.clut);
                    self.applied = Some(AppliedState::Gamepad);
                }
            }
            InputDevice::KeyboardMouse => {
                if !matches!(&self.applied,Some(AppliedState::KeyboardMouse(b)) if b==bindings) {
                    let rebuild = self.kbm_cache.as_ref().is_none_or(|(b, _, _)| b != bindings);
                    if rebuild {
                        let (pixels, clut) = build_kbm_button_sheet(bindings);
                        self.kbm_cache = Some((bindings.clone(), pixels, clut));
                    }
                    if let Some((_, pixels, clut)) = &self.kbm_cache {
                        mem.write_bytes(pix_addr, pixels);
                        mem.write_bytes(clut_addr, clut);
                        self.applied = Some(AppliedState::KeyboardMouse(bindings.clone()));
                    }
                }
            }
        }
    }
}

fn locate_buttons_sprite(mem: &Memory) -> Option<(u32, u32)> {
    let base = mem.read32(SPRITE_BASE_PTR);
    if base == 0 {
        return None;
    }
    let header = mem.read32(SPRITE_TABLE + BUTTONS_SPRITE_INDEX * 4);
    if header == 0 {
        return None;
    }
    let w = mem.read16(header) as i16;
    let h = mem.read16(header + 2) as i16;
    if w as usize != SHEET_W || h as usize != SHEET_H {
        return None;
    }
    let pix_addr = base.wrapping_add(mem.read32(header + 4));
    let clut_addr = base.wrapping_add(mem.read32(header + 8));
    Some((pix_addr, clut_addr))
}

/// Converts straight-alpha RGBA8 pixels to an 8-bit indexed image + 256-entry
/// PS2 CSM1 CLUT (alpha 0x00..=0x80). Quantizes gently to 6-bit RGB if a sheet
/// ever exceeds 255 unique colours.
fn quantize_to_psmt8(rgba: &[[u8; 4]]) -> (Vec<u8>, Vec<u8>) {
    let mut palette: Vec<[u8; 4]> = vec![[0, 0, 0, 0]]; // index 0 = transparent
    let mut lookup: HashMap<[u8; 4], u8> = HashMap::new();
    let mut indices = Vec::with_capacity(rgba.len());

    // Pass 1: exact colours if <= 255, else quantize to 5-bit/channel.
    let mut quant_shift = 0u8;
    loop {
        palette.truncate(1);
        lookup.clear();
        indices.clear();
        let mask = !((1u8 << quant_shift) - 1);
        let mut overflow = false;
        for &[r, g, b, a] in rgba {
            if a == 0 {
                indices.push(0);
                continue;
            }
            let key = [r & mask, g & mask, b & mask, a & mask];
            if let Some(&idx) = lookup.get(&key) {
                indices.push(idx);
            } else if palette.len() < 256 {
                let idx = palette.len() as u8;
                palette.push(key);
                lookup.insert(key, idx);
                indices.push(idx);
            } else {
                overflow = true;
                break;
            }
        }
        if !overflow || quant_shift >= 4 {
            break;
        }
        quant_shift += 1;
    }

    // Encode CLUT in GS CSM1 swizzle order with PS2 0x00..=0x80 alpha.
    let mut clut = vec![0u8; CLUT_BYTES];
    for (i, &[r, g, b, a]) in palette.iter().enumerate() {
        let j = (i & !0x18) | ((i & 8) << 1) | ((i & 0x10) >> 1);
        let ps2_a = u16::from(a).div_ceil(2).min(0x80) as u8;
        clut[j * 4..j * 4 + 4].copy_from_slice(&[r, g, b, ps2_a]);
    }
    (indices, clut)
}

fn shorten_key_label(label: &str) -> String {
    match label.trim().to_ascii_uppercase().as_str() {
        "SPACE" => "SPC".into(),
        "ENTER" | "NUM ENTER" => "ENT".into(),
        "BACKSPACE" => "BS".into(),
        "ESCAPE" => "ESC".into(),
        "LSHIFT" | "RSHIFT" => "SHF".into(),
        "LCTRL" | "RCTRL" => "CTL".into(),
        "LALT" | "RALT" => "ALT".into(),
        "CAPS" => "CAP".into(),
        "LEFT" => "<".into(),
        "RIGHT" => ">".into(),
        "UP" => "^".into(),
        "DOWN" => "v".into(),
        "PGUP" => "PU".into(),
        "PGDN" => "PD".into(),
        "MOUSE4" => "M4".into(),
        "MOUSE5" => "M5".into(),
        other => other.chars().take(3).collect(),
    }
}

fn draw_keycap_box(img: &mut [[u8; 4]], stride: usize, x0: i32, y0: i32, w: i32, h: i32, accent: [u8; 4]) {
    let dark = [20, 16, 10, 255];
    let hi = [210, 186, 130, 255];
    let mid = [134, 114, 74, 255];
    let face_top = [44, 48, 58, 255];
    let face_bot = [22, 24, 30, 255];

    for dy in 0..h {
        for dx in 0..w {
            let corner = (dx == 0 || dx == w - 1) && (dy == 0 || dy == h - 1);
            if corner {
                continue;
            }
            let edge = dx == 0 || dx == w - 1 || dy == 0 || dy == h - 1;
            let bevel = dx == 1 || dx == w - 2 || dy == 1 || dy == h - 2;
            let c = if edge {
                dark
            } else if bevel {
                if dy == 1 || dx == 1 { hi } else { mid }
            } else if dy == h - 3 && h >= 14 {
                lerp_rgba(accent, [32, 36, 44, 255], 0.35)
            } else {
                let t = (dy - 2) as f32 / (h - 4).max(1) as f32;
                lerp_rgba(face_top, face_bot, t)
            };
            put_px(img, stride, x0 + dx, y0 + dy, c);
        }
    }
}

#[inline]
fn put_px(img: &mut [[u8; 4]], stride: usize, x: i32, y: i32, c: [u8; 4]) {
    if x >= 0 && y >= 0 && (x as usize) < stride && (y as usize) < img.len() / stride {
        img[y as usize * stride + x as usize] = c;
    }
}

fn lerp_rgba(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    [0, 1, 2, 3].map(|i| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8)
}

/// Crisp bold 6×8 bitmap font for single-character keycaps.
fn draw_glyph_6x8(img: &mut [[u8; 4]], stride: usize, x: i32, y: i32, ch: char, c: [u8; 4]) {
    let rows = glyph_6x8(ch.to_ascii_uppercase());
    for (ry, &bits) in rows.iter().enumerate() {
        for rx in 0..6 {
            if (bits >> (5 - rx)) & 1 != 0 {
                put_px(img, stride, x + rx, y + ry as i32, c);
            }
        }
    }
}

/// Compact crisp 4×5 bitmap font for multi-char keycap labels (`TAB`, `ESC`, `ENT`) and mini keys.
fn draw_glyph_4x5(img: &mut [[u8; 4]], stride: usize, x: i32, y: i32, ch: char, c: [u8; 4]) {
    let rows = glyph_4x5(ch);
    for (ry, &bits) in rows.iter().enumerate() {
        for rx in 0..4 {
            if (bits >> (3 - rx)) & 1 != 0 {
                put_px(img, stride, x + rx, y + ry as i32, c);
            }
        }
    }
}

fn glyph_6x8(ch: char) -> [u8; 8] {
    match ch {
        'A' => [0x1E, 0x33, 0x33, 0x3F, 0x33, 0x33, 0x33, 0x00],
        'B' => [0x3E, 0x33, 0x33, 0x3E, 0x33, 0x33, 0x3E, 0x00],
        'C' => [0x1E, 0x33, 0x30, 0x30, 0x30, 0x33, 0x1E, 0x00],
        'D' => [0x3C, 0x36, 0x33, 0x33, 0x33, 0x36, 0x3C, 0x00],
        'E' => [0x3F, 0x30, 0x30, 0x3E, 0x30, 0x30, 0x3F, 0x00],
        'F' => [0x3F, 0x30, 0x30, 0x3E, 0x30, 0x30, 0x30, 0x00],
        'G' => [0x1E, 0x33, 0x30, 0x37, 0x33, 0x33, 0x1E, 0x00],
        'H' => [0x33, 0x33, 0x33, 0x3F, 0x33, 0x33, 0x33, 0x00],
        'I' => [0x1E, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x1E, 0x00],
        'J' => [0x0F, 0x06, 0x06, 0x06, 0x36, 0x36, 0x1C, 0x00],
        'K' => [0x33, 0x36, 0x3C, 0x38, 0x3C, 0x36, 0x33, 0x00],
        'L' => [0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3F, 0x00],
        'M' => [0x33, 0x3F, 0x3F, 0x33, 0x33, 0x33, 0x33, 0x00],
        'N' => [0x33, 0x3B, 0x3F, 0x3F, 0x37, 0x33, 0x33, 0x00],
        'O' => [0x1E, 0x33, 0x33, 0x33, 0x33, 0x33, 0x1E, 0x00],
        'P' => [0x3E, 0x33, 0x33, 0x3E, 0x30, 0x30, 0x30, 0x00],
        'Q' => [0x1E, 0x33, 0x33, 0x33, 0x37, 0x36, 0x1D, 0x00],
        'R' => [0x3E, 0x33, 0x33, 0x3E, 0x36, 0x33, 0x33, 0x00],
        'S' => [0x1E, 0x33, 0x30, 0x1E, 0x03, 0x33, 0x1E, 0x00],
        'T' => [0x3F, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x00],
        'U' => [0x33, 0x33, 0x33, 0x33, 0x33, 0x33, 0x1E, 0x00],
        'V' => [0x33, 0x33, 0x33, 0x33, 0x1E, 0x1E, 0x0C, 0x00],
        'W' => [0x33, 0x33, 0x33, 0x33, 0x3F, 0x3F, 0x33, 0x00],
        'X' => [0x33, 0x33, 0x1E, 0x0C, 0x1E, 0x33, 0x33, 0x00],
        'Y' => [0x33, 0x33, 0x1E, 0x0C, 0x0C, 0x0C, 0x0C, 0x00],
        'Z' => [0x3F, 0x03, 0x06, 0x0C, 0x18, 0x30, 0x3F, 0x00],
        '0' => [0x1E, 0x33, 0x37, 0x3F, 0x3B, 0x33, 0x1E, 0x00],
        '1' => [0x0C, 0x1C, 0x0C, 0x0C, 0x0C, 0x0C, 0x1E, 0x00],
        '2' => [0x1E, 0x33, 0x03, 0x0E, 0x18, 0x30, 0x3F, 0x00],
        '3' => [0x1E, 0x33, 0x03, 0x0E, 0x03, 0x33, 0x1E, 0x00],
        '4' => [0x06, 0x0E, 0x1E, 0x36, 0x3F, 0x06, 0x06, 0x00],
        '5' => [0x3F, 0x30, 0x3E, 0x03, 0x03, 0x33, 0x1E, 0x00],
        '6' => [0x1E, 0x30, 0x3E, 0x33, 0x33, 0x33, 0x1E, 0x00],
        '7' => [0x3F, 0x03, 0x06, 0x0C, 0x18, 0x18, 0x18, 0x00],
        '8' => [0x1E, 0x33, 0x33, 0x1E, 0x33, 0x33, 0x1E, 0x00],
        '9' => [0x1E, 0x33, 0x33, 0x1F, 0x03, 0x06, 0x1C, 0x00],
        '<' => [0x06, 0x0C, 0x18, 0x30, 0x18, 0x0C, 0x06, 0x00],
        '>' => [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00],
        '^' => [0x0C, 0x1E, 0x33, 0x21, 0x00, 0x00, 0x00, 0x00],
        'v' => [0x00, 0x00, 0x21, 0x33, 0x1E, 0x0C, 0x00, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x3F, 0x00, 0x00, 0x00, 0x00],
        '*' => [0, 33, 18, 63, 18, 33, 0, 0],
        '=' => [0x00, 0x00, 0x3F, 0x00, 0x3F, 0x00, 0x00, 0x00],
        '[' => [0x1E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x1E, 0x00],
        ']' => [0x1E, 0x06, 0x06, 0x06, 0x06, 0x06, 0x1E, 0x00],
        '/' => [0x03, 0x06, 0x06, 0x0C, 0x18, 0x18, 0x30, 0x00],
        '\\' => [0x30, 0x18, 0x18, 0x0C, 0x06, 0x06, 0x03, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x18, 0x00],
        '\'' => [0x0C, 0x0C, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C, 0x18, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C, 0x00],
        '`' => [0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x1E, 0x33, 0x06, 0x0C, 0x0C, 0x00, 0x0C, 0x00],
    }
}

fn glyph_4x5(ch: char) -> [u8; 5] {
    match ch {
        'v' => [0x00, 0x09, 0x0F, 0x06, 0x00],
        _ => match ch.to_ascii_uppercase() {
            'A' => [0x06, 0x09, 0x0F, 0x09, 0x09],
            'B' => [0x0E, 0x09, 0x0E, 0x09, 0x0E],
            'C' => [0x07, 0x08, 0x08, 0x08, 0x07],
            'D' => [0x0E, 0x09, 0x09, 0x09, 0x0E],
            'E' => [0x0F, 0x08, 0x0E, 0x08, 0x0F],
            'F' => [0x0F, 0x08, 0x0E, 0x08, 0x08],
            'G' => [0x07, 0x08, 0x0B, 0x09, 0x07],
            'H' => [0x09, 0x09, 0x0F, 0x09, 0x09],
            'I' => [0x0E, 0x04, 0x04, 0x04, 0x0E],
            'J' => [0x03, 0x01, 0x01, 0x09, 0x06],
            'K' => [0x09, 0x0A, 0x0C, 0x0A, 0x09],
            'L' => [0x08, 0x08, 0x08, 0x08, 0x0F],
            'M' => [0x09, 0x0F, 0x0F, 0x09, 0x09],
            'N' => [0x09, 0x0D, 0x0F, 0x0B, 0x09],
            'O' => [0x06, 0x09, 0x09, 0x09, 0x06],
            'P' => [0x0E, 0x09, 0x0E, 0x08, 0x08],
            'Q' => [0x06, 0x09, 0x09, 0x0B, 0x07],
            'R' => [0x0E, 0x09, 0x0E, 0x0A, 0x09],
            'S' => [0x07, 0x08, 0x06, 0x01, 0x0E],
            'T' => [0x0F, 0x06, 0x06, 0x06, 0x06],
            'U' => [0x09, 0x09, 0x09, 0x09, 0x06],
            'V' => [0x09, 0x09, 0x09, 0x06, 0x06],
            'W' => [0x09, 0x09, 0x0F, 0x0F, 0x09],
            'X' => [0x09, 0x06, 0x06, 0x06, 0x09],
            'Y' => [0x09, 0x09, 0x06, 0x04, 0x04],
            'Z' => [0x0F, 0x02, 0x04, 0x08, 0x0F],
            '0' => [0x06, 0x09, 0x09, 0x09, 0x06],
            '1' => [0x04, 0x0C, 0x04, 0x04, 0x0E],
            '2' => [0x0E, 0x01, 0x06, 0x08, 0x0F],
            '3' => [0x0E, 0x01, 0x06, 0x01, 0x0E],
            '4' => [0x09, 0x09, 0x0F, 0x01, 0x01],
            '5' => [0x0F, 0x08, 0x0E, 0x01, 0x0E],
            '6' => [0x07, 0x08, 0x0E, 0x09, 0x06],
            '7' => [0x0F, 0x01, 0x02, 0x04, 0x04],
            '8' => [0x06, 0x09, 0x06, 0x09, 0x06],
            '9' => [0x06, 0x09, 0x07, 0x01, 0x0E],
            '<' => [0x02, 0x04, 0x08, 0x04, 0x02],
            '>' => [0x08, 0x04, 0x02, 0x04, 0x08],
            '^' => [0x00, 0x06, 0x0F, 0x09, 0x00],
            '=' => [0, 15, 0, 15, 0],
            '\\' => [8, 4, 2, 1, 0],
            ';' => [0, 4, 0, 4, 8],
            '`' => [8, 4, 0, 0, 0],
            '*' => [0, 9, 6, 9, 0],
            '+' => [0x00, 0x04, 0x0E, 0x04, 0x00],
            '-' => [0x00, 0x00, 0x0E, 0x00, 0x00],
            '.' => [0x00, 0x00, 0x00, 0x00, 0x04],
            '/' => [0x01, 0x02, 0x04, 0x08, 0x00],
            _ => [0x06, 0x09, 0x02, 0x00, 0x04],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_buttons_memory() -> (Memory, u32, u32) {
        let mut mem = Memory::new();
        let base = 0x0120_0000u32;
        let header = 0x0110_0000u32;
        let pix_off = 0x0001_0000u32;
        let clut_off = 0x0001_4000u32;
        mem.write_bytes(SPRITE_BASE_PTR, &base.to_le_bytes());
        mem.write_bytes(SPRITE_TABLE + BUTTONS_SPRITE_INDEX * 4, &header.to_le_bytes());
        mem.write_bytes(header, &(SHEET_W as u16).to_le_bytes());
        mem.write_bytes(header + 2, &(SHEET_H as u16).to_le_bytes());
        mem.write_bytes(header + 4, &pix_off.to_le_bytes());
        mem.write_bytes(header + 8, &clut_off.to_le_bytes());
        // Original PS2 pattern: pixel byte 0x5A, CLUT byte 0x33.
        mem.write_bytes(base + pix_off, &vec![0x5Au8; SHEET_PIXELS]);
        mem.write_bytes(base + clut_off, &vec![0x33u8; CLUT_BYTES]);
        (mem, base + pix_off, base + clut_off)
    }

    #[test]
    fn active_input_follows_mode_and_reports() {
        let active = ActiveInput::default();
        assert_eq!(active.device(), InputDevice::KeyboardMouse);
        assert_eq!(active.effective(PromptMode::Auto), InputDevice::KeyboardMouse);
        assert_eq!(active.effective(PromptMode::Gamepad), InputDevice::Gamepad);

        active.report_gamepad();
        assert_eq!(active.effective(PromptMode::Auto), InputDevice::Gamepad);
        assert_eq!(active.effective(PromptMode::KeyboardMouse), InputDevice::KeyboardMouse);

        active.report_keyboard_mouse();
        assert_eq!(active.effective(PromptMode::Auto), InputDevice::KeyboardMouse);
    }

    #[test]
    fn kbm_sheet_draws_all_eight_cells_and_fits_psmt8_palette() {
        let bindings = PromptBindingSet::default();
        let (pixels, clut) = build_kbm_button_sheet(&bindings);
        assert_eq!(pixels.len(), SHEET_PIXELS);
        assert_eq!(clut.len(), CLUT_BYTES);
        // Index 0 is transparent.
        assert_eq!(&clut[0..4], &[0, 0, 0, 0]);
        // Every cell 0..8 has non-zero drawn pixels inside its 24×24 area.
        for cell in 0..8 {
            let cx = (cell % 4) * CELL_STRIDE;
            let cy = (cell / 4) * CELL_STRIDE;
            let row_pixels = &pixels;
            let lit = (0..ICON_SIZE)
                .flat_map(|y| (0..ICON_SIZE).map(move |x| row_pixels[(cy + y) * SHEET_W + (cx + x)]))
                .filter(|&p| p != 0)
                .count();
            assert!(lit > 100, "cell {cell} only has {lit} lit pixels");
        }
        // PS2 alpha stays within 0..=0x80.
        for entry in clut.as_chunks::<4>().0 {
            assert!(entry[3] <= 0x80, "alpha {} exceeds PS2 0x80 max", entry[3]);
        }
    }

    #[test]
    fn swapper_switches_between_kbm_and_original_ps2_and_handles_reloads() {
        let (mut mem, pix_addr, clut_addr) = fake_buttons_memory();
        let mut swapper = PromptSpriteSwapper::default();
        let bindings = PromptBindingSet::default();

        // Swap to KB/M: replaces EE RAM pixels and CLUT.
        swapper.sync(&mut mem, InputDevice::KeyboardMouse, &bindings);
        assert_ne!(mem.read_bytes(pix_addr, 64), [0x5Au8; 64]);
        assert_ne!(mem.read_bytes(clut_addr, 64), [0x33u8; 64]);

        // Swap back to Gamepad: restores exact original PS2 bytes.
        swapper.sync(&mut mem, InputDevice::Gamepad, &bindings);
        assert_eq!(mem.read_bytes(pix_addr, SHEET_PIXELS), vec![0x5Au8; SHEET_PIXELS]);
        assert_eq!(mem.read_bytes(clut_addr, CLUT_BYTES), vec![0x33u8; CLUT_BYTES]);

        // Re-apply KB/M, then simulate the game reloading the archive over RAM.
        swapper.sync(&mut mem, InputDevice::KeyboardMouse, &bindings);
        let kbm_sample = mem.read_bytes(pix_addr, 64).to_vec();
        mem.write_bytes(pix_addr, &vec![0x77u8; SHEET_PIXELS]);
        swapper.sync(&mut mem, InputDevice::KeyboardMouse, &bindings);
        assert_eq!(mem.read_bytes(pix_addr, 64), kbm_sample, "re-applied KB/M after game reload");
        // Restoring gamepad now yields the reloaded 0x77 bytes.
        swapper.sync(&mut mem, InputDevice::Gamepad, &bindings);
        assert_eq!(mem.read_bytes(pix_addr, 16), [0x77u8; 16]);
    }
}
