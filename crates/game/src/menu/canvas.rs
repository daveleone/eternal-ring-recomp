use super::*;

/// The FPS badge, in the menu's pixels: room for `999 FPS` in the game's font.
pub const FPS_BADGE_W: u32 = 136;
pub const FPS_BADGE_H: u32 = 44;
/// The menu's colours for a value and its label.
pub(super) const FPS_VALUE: [u8; 4] = [252, 252, 252, 255];
pub(super) const FPS_LABEL: [u8; 4] = [152, 206, 216, 255];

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

pub(super) struct Canvas<'a> {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) pixels: &'a mut [u8],
    /// Draw with the game's font and sprites when it has them.
    pub(super) art: Option<&'a GameArt>,
    /// Frames rendered, for animation.
    pub(super) tick: u32,
}

impl Canvas<'_> {
    pub(super) fn clear(&mut self) {
        self.pixels.fill(0);
    }

    #[inline]
    pub(super) fn put(&mut self, x: i32, y: i32, c: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let o = ((y * self.width + x) * 4) as usize;
        self.pixels[o..o + 4].copy_from_slice(&c);
    }

    #[inline]
    pub(super) fn blend(&mut self, x: i32, y: i32, c: [u8; 4]) {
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
    pub(super) fn blend_premultiplied(&mut self, x: i32, y: i32, c: [f32; 3], a: f32) {
        let o = ((y * self.width + x) * 4) as usize;
        let keep = 1.0 - a;
        for ch in 0..3 {
            self.pixels[o + ch] = (c[ch] * 255.0 + f32::from(self.pixels[o + ch]) * keep).round().min(255.0) as u8;
        }
        self.pixels[o + 3] = (a * 255.0 + f32::from(self.pixels[o + 3]) * keep).round().min(255.0) as u8;
    }

    /// Draws `src` (x, y, w, h in texels) of `image` over `dst` (x, y, w, h),
    /// filtered, with each channel scaled by `tint` (255 keeps it).
    pub(super) fn blit(&mut self, image: &Image, src: [f32; 4], dst: [f32; 4], tint: [u8; 4]) {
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
    pub(super) fn draw_sprite(&mut self, sprite: Sprite, src: [f32; 4], x: i32, y: i32, tint: [u8; 4]) {
        if let Some(art) = self.art {
            let dst = [x as f32, y as f32, src[2] * ART_SX, src[3] * ART_SY];
            self.blit(art.sprite(sprite), src, dst, tint);
        }
    }

    /// Draws a 24×24 procedural prompt icon scaled cleanly to `w × h`.
    pub(super) fn draw_rgba_icon(&mut self, pixels: &[[u8; 4]], x: i32, y: i32, w: i32, h: i32, tint: [u8; 4]) {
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
    pub(super) fn draw_game_text(&mut self, art: &GameArt, x: i32, y: i32, text: &str, scale: f32, c: [u8; 4]) -> i32 {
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

    pub(super) fn fill_backdrop(&mut self) {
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

    pub(super) fn fill_rect(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        for y in y0.max(0)..(y0 + h).min(self.height) {
            for x in x0.max(0)..(x0 + w).min(self.width) {
                self.put(x, y, c);
            }
        }
    }

    pub(super) fn fill_vgrad(&mut self, x0: i32, y0: i32, w: i32, h: i32, top: [u8; 4], bot: [u8; 4]) {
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

    pub(super) fn draw_hline(&mut self, x0: i32, y: i32, w: i32, c: [u8; 4]) {
        self.fill_rect(x0, y, w, 1, c);
    }

    pub(super) fn draw_vline(&mut self, x: i32, y0: i32, h: i32, c: [u8; 4]) {
        self.fill_rect(x, y0, 1, h, c);
    }

    pub(super) fn draw_rect_outline(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: [u8; 4]) {
        self.fill_rect(x0, y0, w, 1, c);
        self.fill_rect(x0, y0 + h - 1, w, 1, c);
        self.fill_rect(x0, y0, 1, h, c);
        self.fill_rect(x0 + w - 1, y0, 1, h, c);
    }

    /// Eternal Ring's centered midnight-teal header banner with tricolor diamond finials.
    pub(super) fn draw_header_banner(&mut self, x: i32, y: i32, w: i32, h: i32, title: &str) {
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
    pub(super) fn draw_tricolor_diamond(&mut self, cx: i32, cy: i32, r: i32) {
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
    pub(super) fn draw_notched_box(&mut self, x: i32, y: i32, w: i32, h: i32, alpha: u8) {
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
    pub(super) fn draw_arrowhead_cursor(&mut self, x0: i32, cy: i32) {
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
    pub(super) fn draw_er_gauge(&mut self, x: i32, y: i32, frac: f32, dimmed: bool) {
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

    pub(super) fn draw_dpad_icon(&mut self, cx: i32, cy: i32) {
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

    pub(super) fn draw_ps_button(&mut self, cx: i32, cy: i32, accent: [u8; 4], sym: char) {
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
    pub(super) fn game_text_width(text: &str) -> i32 {
        (text.chars().count() as f32 * game_art::GLYPH_W as f32 * ART_SX).round() as i32
    }

    pub(super) fn text_width(&self, text: &str, spacing: i32) -> i32 {
        if self.art.is_some() {
            return Self::game_text_width(text);
        }
        let count = text.chars().count() as i32;
        if count == 0 { 0 } else { count * (GLYPH_W as i32 + spacing) - spacing }
    }

    pub(super) fn text_width_er(&self, text: &str, spacing: i32) -> i32 {
        if self.art.is_some() {
            return Self::game_text_width(text);
        }
        let count = text.chars().count() as i32;
        let advance = (GLYPH_W as i32) * 2 - 2;
        if count == 0 { 0 } else { count * (advance + spacing) - spacing }
    }

    pub(super) fn draw_text_centered(&mut self, cx: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let w = self.text_width(text, spacing);
        self.draw_text(cx - w / 2, y, text, spacing, c);
    }

    pub(super) fn draw_text_er_centered(&mut self, cx: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
        let w = self.text_width_er(text, spacing);
        self.draw_text_er(cx - w / 2, y, text, spacing, c);
    }

    /// Draws `text` inside `max_width`, wrapping at word boundaries onto a
    /// second line (nudged slightly up) if a single line would overflow.
    pub(super) fn draw_text_er_wrapped(
        &mut self,
        x: i32,
        y: i32,
        max_width: i32,
        text: &str,
        spacing: i32,
        c: [u8; 4],
    ) {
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
    pub(super) fn draw_text(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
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
    pub(super) fn draw_text_er(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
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
    pub(super) fn draw_text_slanted_bold(&mut self, mut x: i32, y: i32, text: &str, spacing: i32, c: [u8; 4]) {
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
