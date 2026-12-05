//! Aspect-ratio correction for Eternal Ring's 2D UI, menus, text, and HUD.
//!
//! Hor+ widescreen scales 3D geometry horizontally by `(4/3) / aspect` so the
//! 640×224 framebuffer expands cleanly when stretched to 16:9 or 21:9. Without
//! correction, 2D UI drawn in 0..640 screen coordinates stretches horizontally.
//!
//! All 2D UI flows through a small set of scratchpad GIF Path 3 packet builders
//! ending in `f_00104478(spr_addr, qwc)`. Because Path 3 also carries 3D
//! effects and screen-space post-processing, we hook those UI emitters (and the
//! two text helpers) with `before = true` to record their call site, then
//! rewrite only classified UI packets in scratchpad right before `f_00104478`
//! kicks DMA channel 2.

use crate::gs::aspect_x_scale;
use crate::{Ctx, Runtime};

/// GS 12.4 fixed-point X coordinates for the 640-wide screen (`(x + 1728) << 4`).
const GS_LEFT: f32 = 0x6C00 as f32;
const GS_CENTER: f32 = 0x8000 as f32;
const GS_RIGHT: f32 = 0x9400 as f32;

const GS_LEFT_I: i32 = 0x6C00;
const GS_RIGHT_I: i32 = 0x9400;

/// Text-rendering helpers (`f_00177858`, `f_00178028`) that invoke `f_00178700`
/// per glyph. Their callers (including tail-call wrappers `f_001776D8`–`001777F0`)
/// determine whether the text belongs to the HUD or to a centered menu/dialogue.
const TEXT_HELPER_RANGE: (u32, u32) = (0x0017_7858, 0x0017_8700);

/// Known 2D UI / sprite packet builders that terminate by calling `f_00104478`.
const EMITTER_RANGES: &[(u32, u32)] = &[
    (0x0010_8518, 0x0010_8798), // general textured sprite (title menu items)
    (0x0010_8A18, 0x0010_8B40), // general untextured 2-vertex primitive
    (0x0010_9398, 0x0010_9610), // title background strips (skipped by full-width rule)
    (0x0017_7098, 0x0017_72D0), // UI emitter
    (0x0017_8700, 0x0017_89C8), // primary UI textured sprite emitter
    (0x0017_AA60, 0x0017_AB90), // UI emitter
    (0x0017_AB90, 0x0017_ADC0), // UI emitter
    (0x0017_ADC0, 0x0017_B000), // UI filled rectangle
    (0x0017_B000, 0x0017_B380), // UI textured triangle strip (e.g. compass)
    (0x0017_B380, 0x0017_B708), // UI textured triangle strip
];

/// How 2D UI and HUD elements adapt to widescreen aspect ratios.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum HudAspect {
    /// Original behavior: 2D stretches horizontally with the display aspect.
    Stretched = 0,
    /// Menus, dialogue, text, and HUD all sit aspect-correct inside the centered 4:3 safe area.
    Centered = 1,
    /// Menus/dialogue/text stay centered at 4:3 aspect while top-left and top-right HUD clusters
    /// anchor aspect-correctly to the widescreen edges.
    #[default]
    Anchored = 2,
}

impl HudAspect {
    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Stretched,
            1 => Self::Centered,
            _ => Self::Anchored,
        }
    }

    pub fn is_active(self) -> bool {
        !matches!(self, Self::Stretched)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Policy {
    None,
    Center,
    HudLeft,
    HudRight,
}

#[derive(Debug, Default)]
pub struct WidescreenUi {
    mode: HudAspect,
    text_caller: u32,
    emitter_caller: u32,
}

impl WidescreenUi {
    pub fn mode(&self) -> HudAspect {
        self.mode
    }

    pub fn set_mode(&mut self, mode: HudAspect) {
        self.mode = mode;
    }

    pub fn on_text_enter(&mut self, ra: u32) {
        self.text_caller = ra;
    }

    pub fn on_emitter_enter(&mut self, ra: u32) {
        self.emitter_caller = if in_range(ra, TEXT_HELPER_RANGE) { self.text_caller } else { ra };
    }

    fn policy_for_send(&self, send_ra: u32) -> Policy {
        if !EMITTER_RANGES.iter().any(|&r| in_range(send_ra, r)) {
            return Policy::None;
        }
        classify_caller(self.emitter_caller)
    }
}

fn in_range(addr: u32, (start, end): (u32, u32)) -> bool {
    addr >= start && addr < end
}

fn classify_caller(caller_ra: u32) -> Policy {
    // Top-left HUD (HP/MP panel, compass, status text).
    if in_range(caller_ra, (0x0017_8C60, 0x0017_9A78)) {
        return Policy::HudLeft;
    }
    // Top-right HUD (equipped ring/magic panel and label).
    if in_range(caller_ra, (0x0017_A300, 0x0017_A898)) {
        return Policy::HudRight;
    }
    // All remaining UI/menu/dialogue/text/toast functions (`0x0017B810` draws centered bottom toasts).
    if in_range(caller_ra, (0x0016_4000, 0x0017_C000)) {
        return Policy::Center;
    }
    // Title screen loop and menu items.
    if in_range(caller_ra, (0x0010_1C00, 0x0010_1CC0)) || in_range(caller_ra, (0x0010_1F20, 0x0010_3160)) {
        return Policy::Center;
    }
    // Memory card load/save screens.
    if in_range(caller_ra, (0x001C_2BB8, 0x001C_2FC8)) || in_range(caller_ra, (0x001C_3CF0, 0x001C_40F0)) {
        return Policy::Center;
    }
    Policy::None
}

/// `before = true` hook on text helpers (`0x00177858`, `0x00178028`).
pub fn text_enter(ctx: &mut Ctx, rt: &mut Runtime) {
    let ra = ctx.gpr[crate::ctx::reg::RA].lo as u32;
    rt.widescreen_ui.on_text_enter(ra);
}

/// `before = true` hook on the 2D UI packet emitters.
pub fn emitter_enter(ctx: &mut Ctx, rt: &mut Runtime) {
    let ra = ctx.gpr[crate::ctx::reg::RA].lo as u32;
    rt.widescreen_ui.on_emitter_enter(ra);
}

/// `before = true` hook on `f_00104478(spr_addr, qwc)` (scratchpad GIF Path 3 send).
pub fn send_packet(ctx: &mut Ctx, rt: &mut Runtime) {
    let mode = rt.widescreen_ui.mode();
    if !mode.is_active() {
        return;
    }
    let scale = aspect_x_scale(rt.aspect_ratio());
    if scale >= 0.999 {
        return;
    }
    let send_ra = ctx.gpr[crate::ctx::reg::RA].lo as u32;
    let policy = rt.widescreen_ui.policy_for_send(send_ra);
    let anchor = match (policy, mode) {
        (Policy::None, _) | (_, HudAspect::Stretched) => return,
        (Policy::Center, _) | (Policy::HudLeft | Policy::HudRight, HudAspect::Centered) => GS_CENTER,
        (Policy::HudLeft, HudAspect::Anchored) => GS_LEFT,
        (Policy::HudRight, HudAspect::Anchored) => GS_RIGHT,
    };

    let spr_off = (ctx.arg(0) & 0x3FF0) as usize;
    let qwc = ctx.arg(1) as usize;
    let spr = rt.mem.scratchpad_mut();
    let max_bytes = spr.len().saturating_sub(spr_off);
    let len = qwc.saturating_mul(16).min(max_bytes);
    if len < 16 {
        return;
    }
    rewrite_gif_packet(&mut spr[spr_off..spr_off + len], anchor, scale);
}

/// Rewrites GS 12.4 X coordinates in a scratchpad GIF packet in place.
///
/// Full-width primitives (`min_x <= 0x6C00 && max_x >= 0x9400`) are skipped so
/// screen fades, clears, letterbox bars, and title background strips still fill
/// the display. Primitives completely outside `0..640` before scaling are
/// parked at `X = 0` so off-screen cursors and slide-in panels never appear in
/// the widescreen side margins.
pub fn rewrite_gif_packet(buf: &mut [u8], anchor: f32, scale: f32) {
    let mut pos = 0usize;
    let mut prim_type: u8 = 0;
    let mut verts: Vec<usize> = Vec::with_capacity(8);

    while pos + 16 <= buf.len() {
        let lo = u64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
        let hi = u64::from_le_bytes(buf[pos + 8..pos + 16].try_into().unwrap());
        pos += 16;

        let nloop = (lo & 0x7FFF) as usize;
        let eop = ((lo >> 15) & 1) != 0;
        let pre = ((lo >> 46) & 1) != 0;
        if pre {
            prim_type = ((lo >> 47) & 7) as u8;
        }
        let flg = ((lo >> 58) & 3) as u8;
        let nreg = match ((lo >> 60) & 0xF) as usize {
            0 => 16,
            n => n,
        };

        verts.clear();
        match flg {
            0 => {
                // PACKED: `nloop * nreg` quadwords.
                let total = nloop.saturating_mul(nreg);
                for i in 0..total {
                    if pos + 16 > buf.len() {
                        break;
                    }
                    let desc = ((hi >> ((i % nreg) * 4)) & 0xF) as u8;
                    match desc {
                        0x00 => {
                            flush_vertices(buf, &mut verts, prim_type, anchor, scale);
                            prim_type = buf[pos] & 7;
                        }
                        0x04 | 0x05 => verts.push(pos),
                        0x0E => {
                            // A+D: register address in byte 8.
                            match buf[pos + 8] {
                                0x00 => {
                                    flush_vertices(buf, &mut verts, prim_type, anchor, scale);
                                    prim_type = buf[pos] & 7;
                                }
                                0x04 | 0x05 | 0x0C | 0x0D => verts.push(pos),
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                    pos += 16;
                }
            }
            1 => {
                // REGLIST: `nloop * nreg` 64-bit registers, padded to a 16-byte boundary.
                let total = nloop.saturating_mul(nreg);
                for i in 0..total {
                    if pos + 8 > buf.len() {
                        break;
                    }
                    let desc = ((hi >> ((i % nreg) * 4)) & 0xF) as u8;
                    match desc {
                        0x00 => {
                            flush_vertices(buf, &mut verts, prim_type, anchor, scale);
                            prim_type = buf[pos] & 7;
                        }
                        0x04 | 0x05 => verts.push(pos),
                        _ => {}
                    }
                    pos += 8;
                }
                if total % 2 == 1 {
                    pos = pos.saturating_add(8);
                }
            }
            _ => {
                // IMAGE: `nloop` quadwords of raw pixel data.
                pos = pos.saturating_add(nloop.saturating_mul(16));
            }
        }

        flush_vertices(buf, &mut verts, prim_type, anchor, scale);
        if eop {
            break;
        }
    }
}

fn flush_vertices(buf: &mut [u8], verts: &mut Vec<usize>, prim_type: u8, anchor: f32, scale: f32) {
    if verts.is_empty() {
        return;
    }
    let chunk_size = match prim_type {
        0 => 1,           // POINT
        1 => 2,           // LINE
        3 => 3,           // TRIANGLE
        6 => 2,           // SPRITE
        _ => verts.len(), // LINE_STRIP (2), TRIANGLE_STRIP (4), TRIANGLE_FAN (5)
    };
    for group in verts.chunks(chunk_size) {
        transform_group(buf, group, anchor, scale);
    }
    verts.clear();
}

fn transform_group(buf: &mut [u8], offsets: &[usize], anchor: f32, scale: f32) {
    let mut min_x = i32::MAX;
    let mut max_x = i32::MIN;
    for &off in offsets {
        let x = i32::from(u16::from_le_bytes([buf[off], buf[off + 1]]));
        min_x = min_x.min(x);
        max_x = max_x.max(x);
    }
    // Keep full-width primitives (fades, clears, letterbox bars, title strips) stretched.
    if min_x <= GS_LEFT_I && max_x >= GS_RIGHT_I {
        return;
    }
    // Cull primitives completely off-screen in 4:3 space so they cannot slide into view.
    if max_x <= GS_LEFT_I || min_x >= GS_RIGHT_I {
        for &off in offsets {
            buf[off] = 0;
            buf[off + 1] = 0;
        }
        return;
    }
    for &off in offsets {
        let x = f32::from(u16::from_le_bytes([buf[off], buf[off + 1]]));
        let scaled = (anchor + (x - anchor) * scale).round().clamp(0.0, 65535.0) as u16;
        let bytes = scaled.to_le_bytes();
        buf[off] = bytes[0];
        buf[off + 1] = bytes[1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gs_x(screen_x: i32) -> u16 {
        ((screen_x + 1728) << 4) as u16
    }

    fn screen_x(gs: u16) -> f32 {
        (f32::from(gs) / 16.0) - 1728.0
    }

    /// Builds a PACKED GIF packet matching `f_00178700`: SPRITE with PRE + [ST, RGBAQ, XYZF2] × 2.
    fn sprite_packet(x0: i32, x1: i32) -> Vec<u8> {
        let mut buf = Vec::new();
        // NLOOP=2, EOP=1, PRE=1, PRIM=SPRITE(6)|TME|ABE, FLG=PACKED(0), NREG=3 (ST=2, RGBAQ=1, XYZF2=4).
        let lo: u64 = 2 | (1 << 15) | (1 << 46) | ((6 | (1 << 4) | (1 << 6)) << 47) | (3 << 60);
        let hi: u64 = 0x412;
        buf.extend_from_slice(&lo.to_le_bytes());
        buf.extend_from_slice(&hi.to_le_bytes());
        for x in [x0, x1] {
            buf.extend_from_slice(&[0u8; 16]); // ST
            buf.extend_from_slice(&[0u8; 16]); // RGBAQ
            let mut xyz = [0u8; 16];
            xyz[0..2].copy_from_slice(&gs_x(x).to_le_bytes());
            xyz[4..6].copy_from_slice(&gs_x(100).to_le_bytes());
            buf.extend_from_slice(&xyz);
        }
        buf
    }

    fn read_sprite_xs(buf: &[u8]) -> (u16, u16) {
        let x0 = u16::from_le_bytes([buf[16 + 32], buf[16 + 33]]);
        let x1 = u16::from_le_bytes([buf[16 + 80], buf[16 + 81]]);
        (x0, x1)
    }

    #[test]
    fn centers_menu_sprite_at_16_9() {
        let mut pkt = sprite_packet(128, 512);
        rewrite_gif_packet(&mut pkt, GS_CENTER, 0.75);
        let (x0, x1) = read_sprite_xs(&pkt);
        assert!((screen_x(x0) - 176.0).abs() < 0.1, "got {}", screen_x(x0));
        assert!((screen_x(x1) - 464.0).abs() < 0.1, "got {}", screen_x(x1));
    }

    #[test]
    fn anchors_hud_left_and_right_clusters() {
        let mut left = sprite_packet(0, 200);
        rewrite_gif_packet(&mut left, GS_LEFT, 0.75);
        let (lx0, lx1) = read_sprite_xs(&left);
        assert!((screen_x(lx0) - 0.0).abs() < 0.1);
        assert!((screen_x(lx1) - 150.0).abs() < 0.1);

        let mut right = sprite_packet(440, 620);
        rewrite_gif_packet(&mut right, GS_RIGHT, 0.75);
        let (rx0, rx1) = read_sprite_xs(&right);
        assert!((screen_x(rx0) - 490.0).abs() < 0.1);
        assert!((screen_x(rx1) - 625.0).abs() < 0.1);
    }

    #[test]
    fn skips_full_width_and_culls_offscreen_sprites() {
        let mut full = sprite_packet(0, 640);
        rewrite_gif_packet(&mut full, GS_CENTER, 0.75);
        let (fx0, fx1) = read_sprite_xs(&full);
        assert_eq!((fx0, fx1), (gs_x(0), gs_x(640)));

        let mut hidden = sprite_packet(-64, -16);
        rewrite_gif_packet(&mut hidden, GS_CENTER, 0.75);
        assert_eq!(read_sprite_xs(&hidden), (0, 0));
    }

    #[test]
    fn rewrites_ad_and_reglist_packets() {
        // A+D packet: PRIM=SPRITE(6), XYZ2(100), XYZ2(300).
        let mut ad = Vec::new();
        let lo: u64 = 3 | (1 << 15) | (1 << 60);
        let hi: u64 = 0x0E;
        ad.extend_from_slice(&lo.to_le_bytes());
        ad.extend_from_slice(&hi.to_le_bytes());
        let mut prim = [0u8; 16];
        prim[0] = 6;
        prim[8] = 0x00;
        ad.extend_from_slice(&prim);
        for x in [100, 300] {
            let mut v = [0u8; 16];
            v[0..2].copy_from_slice(&gs_x(x).to_le_bytes());
            v[8] = 0x05;
            ad.extend_from_slice(&v);
        }
        rewrite_gif_packet(&mut ad, GS_LEFT, 0.75);
        let x0 = u16::from_le_bytes([ad[32], ad[33]]);
        let x1 = u16::from_le_bytes([ad[48], ad[49]]);
        assert!((screen_x(x0) - 75.0).abs() < 0.1);
        assert!((screen_x(x1) - 225.0).abs() < 0.1);

        // REGLIST packet: NLOOP=2, FLG=1, NREG=1 (XYZ2=5), PRE=SPRITE(6).
        let mut rl = Vec::new();
        let lo: u64 = 2 | (1 << 15) | (1 << 46) | (6 << 47) | (1 << 58) | (1 << 60);
        let hi: u64 = 0x5;
        rl.extend_from_slice(&lo.to_le_bytes());
        rl.extend_from_slice(&hi.to_le_bytes());
        for x in [100, 300] {
            let mut v = [0u8; 8];
            v[0..2].copy_from_slice(&gs_x(x).to_le_bytes());
            rl.extend_from_slice(&v);
        }
        rewrite_gif_packet(&mut rl, GS_LEFT, 0.75);
        let rx0 = u16::from_le_bytes([rl[16], rl[17]]);
        let rx1 = u16::from_le_bytes([rl[24], rl[25]]);
        assert!((screen_x(rx0) - 75.0).abs() < 0.1);
        assert!((screen_x(rx1) - 225.0).abs() < 0.1);
    }

    #[test]
    fn hooks_classify_text_hud_menu_and_ignore_3d_effects() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.set_aspect_ratio(16.0 / 9.0);
        rt.set_hud_aspect(HudAspect::Anchored);

        let run_send = |rt: &mut Runtime, send_ra: u32, x0: i32, x1: i32| -> (u16, u16) {
            let pkt = sprite_packet(x0, x1);
            rt.mem.scratchpad_mut()[0x100..0x100 + pkt.len()].copy_from_slice(&pkt);
            let mut ctx = Ctx::new();
            ctx.gpr[crate::ctx::reg::A0].lo = 0x7000_0100;
            ctx.gpr[crate::ctx::reg::A1].lo = (pkt.len() / 16) as u64;
            ctx.gpr[crate::ctx::reg::RA].lo = u64::from(send_ra);
            send_packet(&mut ctx, rt);
            read_sprite_xs(&rt.mem.scratchpad_mut()[0x100..0x100 + pkt.len()])
        };

        // Top-left HUD calls text helper -> sprite emitter -> send_packet: anchored left.
        let mut ctx = Ctx::new();
        ctx.gpr[crate::ctx::reg::RA].lo = 0x0017_99A4; // inside f_00178C60 (HudLeft)
        text_enter(&mut ctx, &mut rt);
        ctx.gpr[crate::ctx::reg::RA].lo = 0x0017_7B00; // inside f_00177858 (text helper)
        emitter_enter(&mut ctx, &mut rt);
        let (x0, x1) = run_send(&mut rt, 0x0017_8820, 144, 240);
        assert!((screen_x(x0) - 108.0).abs() < 0.1);
        assert!((screen_x(x1) - 180.0).abs() < 0.1);

        // Centered bottom toast f_0017B810 -> f_00178028 -> sprite emitter: centered.
        ctx.gpr[crate::ctx::reg::RA].lo = 0x0017_B8A4;
        text_enter(&mut ctx, &mut rt);
        ctx.gpr[crate::ctx::reg::RA].lo = 0x0017_8200;
        emitter_enter(&mut ctx, &mut rt);
        let (x0, x1) = run_send(&mut rt, 0x0017_8820, 220, 420);
        assert!((screen_x(x0) - 245.0).abs() < 0.1);
        assert!((screen_x(x1) - 395.0).abs() < 0.1);

        // Non-emitter 3D effect (e.g. f_00104D48) calling send_packet directly: untouched.
        let (x0, x1) = run_send(&mut rt, 0x0010_4F00, 100, 200);
        assert_eq!((x0, x1), (gs_x(100), gs_x(200)));
    }
}
