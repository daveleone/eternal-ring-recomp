//! Reading the displayed picture out of local memory, as the CRT circuits do.

use super::memory::{self, Swizzle, psm};
use super::{Gs, PageSet};
use crate::mem::Memory;
use crate::{Ctx, Runtime};

const PMODE: u32 = 0x1200_0000;
const SMODE2: u32 = 0x1200_0020;
const DISPFB1: u32 = 0x1200_0070;
const DISPLAY1: u32 = 0x1200_0080;
const DISPFB2: u32 = 0x1200_0090;
const DISPLAY2: u32 = 0x1200_00A0;

/// A picture as RGBA8: one `u32` per pixel, red in the low byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl Frame {
    fn read(width: u32, height: u32, pixel: impl Fn(u32, u32) -> u32) -> Self {
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            pixels.extend((0..width).map(|x| pixel(x, y)));
        }
        Frame { width, height, pixels }
    }
}

/// The area of local memory the picture comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Shown {
    pub(super) format: u32,
    pub(super) bp: u32,
    pub(super) bw: u32,
    pub(super) at: (u32, u32),
    pub(super) size: (u32, u32),
}

impl Shown {
    fn pages(&self) -> (u32, u32) {
        memory::area_pages(self.format, self.bp, self.bw, self.at, self.size)
    }
}

impl Gs {
    /// When both circuits are on, circuit 1: merging is not done yet. Waits
    /// for whatever still draws into the displayed area.
    pub fn display(&mut self) -> Option<Frame> {
        let shown = self.shown()?;
        if self.gpu.is_some() {
            self.flush_gpu_upload();
            if let Some(gpu) = &mut self.gpu {
                gpu.sync_to_mem(&self.mem, shown.pages());
            }
        }
        Some(self.read_shown(shown))
    }

    /// The picture, unless it is the one the last read gave: the same area,
    /// with nothing written into its pages since.
    pub fn display_if_changed(&mut self) -> Option<Frame> {
        let shown = self.shown()?;
        if self.gpu.is_some() {
            self.flush_gpu_upload();
            if let Some(gpu) = &mut self.gpu {
                gpu.sync_to_mem(&self.mem, shown.pages());
            }
            return Some(self.read_shown(shown));
        }
        if self.shown == Some(shown) && !self.changed.any(shown.pages()) {
            return None;
        }
        Some(self.read_shown(shown))
    }

    /// Flushes GPU work and returns the displayed framebuffer texture directly,
    /// without reading pixels back to the CPU.
    pub fn display_texture(&mut self) -> Option<super::DisplayTexture> {
        self.flush_gpu_upload();
        let shown = self.shown()?;
        Some(self.gpu.as_mut()?.display(&self.mem, shown))
    }

    fn read_shown(&mut self, s: Shown) -> Frame {
        self.before_reading(s.pages());
        self.shown = Some(s);
        self.changed = PageSet::default();
        // An upload going on writes more.
        if self.transfer.active() {
            self.changed.add(self.transfer.pages);
        }
        let from = Swizzle::new(s.format, s.bp, s.bw);
        let ((x0, y0), (width, height)) = (s.at, s.size);
        Frame::read(width, height, |x, y| rgba(s.format, from.read(&self.mem, x0 + x, y0 + y)))
    }

    fn shown(&self) -> Option<Shown> {
        let pmode = self.privileged(PMODE);
        let (dispfb, display) = match pmode & 3 {
            0 => return None,
            2 => (self.privileged(DISPFB2), self.privileged(DISPLAY2)),
            _ => (self.privileged(DISPFB1), self.privileged(DISPLAY1)),
        };
        let bp = (dispfb as u32 & 0x1FF) * 32;
        let bw = (dispfb >> 9) as u32 & 0x3F;
        let format = (dispfb >> 15) as u32 & 0x1F;
        let (dbx, dby) = ((dispfb >> 32) as u32 & 0x7FF, (dispfb >> 43) as u32 & 0x7FF);
        let (magh, magv) = ((display >> 23) as u32 & 0xF, (display >> 27) as u32 & 3);
        let (dw, dh) = ((display >> 32) as u32 & 0xFFF, (display >> 44) as u32 & 0x7FF);
        // DW counts video clock cycles, MAGH + 1 of them to a pixel.
        let (width, mut height) = ((dw + 1) / (magh + 1), (dh + 1) / (magv + 1));
        // Interlaced frame mode: each field reads half the lines, one after another.
        if self.privileged(SMODE2) & 3 == 3 {
            height /= 2;
        }
        Some(Shown { format, bp, bw, at: (dbx, dby), size: (width, height) })
    }

    pub fn memory_view(&mut self) -> Frame {
        self.flush();
        if let Some(gpu) = &mut self.gpu {
            gpu.sync_all_to_mem(&self.mem);
        }
        Frame::read(1024, 1024, |x, y| rgba(psm::CT32, self.mem.read(psm::CT32, 0, 16, x, y)))
    }
}

fn rgba(format: u32, value: u32) -> u32 {
    match format {
        psm::CT16 | psm::CT16S => {
            let channel = |shift: u32| {
                let c = (value >> shift) & 0x1F;
                (c << 3) | (c >> 2)
            };
            channel(0) | channel(5) << 8 | channel(10) << 16 | 0xFF00_0000
        }
        _ => value | 0xFF00_0000,
    }
}

/// Replaces libgraph's `sceGsSetHalfOffset(draw, offset_x, offset_y, field)`.
///
/// On an interlaced CRT the original adds `+8` subpixels (half a row) to
/// `XYOFFSET.OFY` on odd fields to counter odd scanlines landing half a row
/// lower. On a progressive monitor that shift is uncompensated and shakes the
/// image vertically, so this always writes the unshifted integer offset.
pub fn set_half_offset(ctx: &mut Ctx, rt: &mut Runtime) {
    let draw = ctx.arg(0);
    let offset_x = ctx.arg(1) as i16 as i64;
    let offset_y = ctx.arg(2) as i16 as i64;
    let scissor = rt.mem.read64(draw.wrapping_add(48));
    let half_w = (((scissor >> 16) & 0x7FF) + 1) >> 1;
    let half_h = (((scissor >> 48) & 0x7FF) + 1) >> 1;
    let ofx = ((offset_x as u64).wrapping_sub(half_w) << 4) & 0xFFFF;
    let ofy = ((offset_y as u64).wrapping_sub(half_h) << 4) & 0xFFFF;
    rt.mem.write64(draw.wrapping_add(32), (ofy << 32) | ofx);
}

/// Allowed user FOV multiplier range (`1.0` = original game FOV; `> 1.0` = wider).
pub const FOV_SCALE_MIN: f32 = 0.75;
pub const FOV_SCALE_MAX: f32 = 1.35;

/// Horizontal projection scale factor relative to the original 4:3 display
/// (`0.75` at 16:9 for Hor+ widescreen, `1.0` at 4:3).
pub fn aspect_x_scale(aspect: f32) -> f32 {
    (4.0 / 3.0) / aspect.clamp(0.5, 4.0)
}

/// Replaces libvu0's `sceVu0ViewScreenMatrix(m, scrz, ax, ay, cx, cy, zmin, zmax, nearz, farz)`.
///
/// Scales horizontal `ax` by `(4/3) / aspect_ratio` for Hor+ widescreen and
/// divides both `ax` and `ay` by `fov_scale` so values above `1.0` widen the
/// camera field of view while preserving true aspect proportions.
pub fn view_screen_matrix(ctx: &mut Ctx, rt: &mut Runtime) {
    let dst = ctx.arg(0);
    let scrz = ctx.fpr[12];
    let inv_fov = 1.0 / rt.fov_scale();
    let ax = ctx.fpr[13] * aspect_x_scale(rt.aspect_ratio()) * inv_fov;
    let ay = ctx.fpr[14] * inv_fov;
    let cx = ctx.fpr[15];
    let cy = ctx.fpr[16];
    let zmin = ctx.fpr[17];
    let zmax = ctx.fpr[18];
    let nearz = ctx.fpr[19];
    let sp = ctx.gpr[crate::ctx::reg::SP].lo as u32;
    let farz = f32::from_bits(rt.mem.read32(sp));

    let denom = farz - nearz;
    let az = farz * nearz * (zmax - zmin) / denom;
    let cz = (-zmax * nearz + zmin * farz) / denom;
    let mat: [f32; 16] = [ax * scrz, 0.0, 0.0, 0.0, 0.0, ay * scrz, 0.0, 0.0, cx, cy, cz, 1.0, 0.0, 0.0, az, 0.0];
    for (i, v) in mat.iter().enumerate() {
        rt.mem.write32(dst.wrapping_add((i * 4) as u32), v.to_bits());
    }
}

/// The game's two `ViewScreen` matrices. Both hold `m[0][0] = x_scale * fov`
/// and `m[1][1] = 0.5 * fov`.
const VIEW_SCREEN: u32 = 0x001F_F100;
const VIEW_SCREEN_2: u32 = 0x001F_F140;

/// Rescales the projection the game has already set up to `aspect` and
/// `new_fov` (transitioning from `prev_fov`), so changes show on the next
/// frame instead of the next scene.
pub fn apply_live_projection(mem: &mut Memory, aspect: f32, prev_fov: f32, new_fov: f32) {
    let fov_changed = prev_fov != new_fov;
    let ratio = f64::from(prev_fov) / f64::from(new_fov);
    for matrix in [VIEW_SCREEN, VIEW_SCREEN_2] {
        let m11 = f32::from_bits(mem.read32(matrix + 20));
        if m11 != 0.0 && m11.is_finite() {
            let new_m11 = if fov_changed { (f64::from(m11) * ratio) as f32 } else { m11 };
            if fov_changed {
                mem.write32(matrix + 20, new_m11.to_bits());
            }
            mem.write32(matrix, (2.0 * new_m11 * aspect_x_scale(aspect)).to_bits());
        }
    }
}

/// Rescales the projection the game has already set up to `aspect`, keeping
/// the current vertical FOV unchanged.
pub fn apply_live_aspect(mem: &mut Memory, aspect: f32) {
    apply_live_projection(mem, aspect, 1.0, 1.0);
}

/// Replaces the game's dynamic FOV callback (`0x001BF260`), which writes the
/// primary `ViewScreen` matrix (`0x001FF100`) directly with `(fov, 0.5 * fov)`.
pub fn set_fov(ctx: &mut Ctx, rt: &mut Runtime) {
    let arg = ctx.arg(0);
    let fov = f32::from_bits(rt.mem.read32(arg.wrapping_add(8)));
    let inv_fov = 1.0 / rt.fov_scale();
    rt.mem.write32(VIEW_SCREEN, (fov * aspect_x_scale(rt.aspect_ratio()) * inv_fov).to_bits());
    rt.mem.write32(arg, 0);
    rt.mem.write32(VIEW_SCREEN + 20, (fov * 0.5 * inv_fov).to_bits());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::reg;

    /// What this game sets: circuit 2, 640x224 PSMCT32 fields at page 0.
    #[test]
    fn reads_the_buffer_circuit_2_shows() {
        let mut gs = Gs::default();
        gs.write_privileged(PMODE, 0x66);
        gs.write_privileged(DISPFB2, 0x1400);
        gs.write_privileged(DISPLAY2, 0x001B_F9FF_0183_227C);
        gs.mem.write(psm::CT32, 0, 10, 639, 447, 0x0012_3456);
        let frame = gs.display().unwrap();
        assert_eq!((frame.width, frame.height), (640, 448));
        assert_eq!(frame.pixels[640 * 448 - 1], 0xFF12_3456);
        gs.write_privileged(SMODE2, 3);
        assert_eq!(gs.display().unwrap().height, 224);
    }

    /// It waits for what draws into the picture, and only for that.
    #[test]
    fn display_waits_for_drawing_into_it() {
        let mut gs = Gs::default();
        gs.write_privileged(PMODE, 0x66);
        gs.write_privileged(DISPFB2, 0x1400);
        gs.write_privileged(DISPLAY2, 0x001B_F9FF_0183_227C);
        // A flat 16x16 sprite into a 640-wide frame at page `fbp`, handed to
        // the drawing threads.
        let sprite = |gs: &mut Gs, fbp: u64| {
            gs.write(reg::FRAME_1, fbp | 10 << 16);
            gs.write(reg::ZBUF_1, 1 << 32);
            gs.write(reg::SCISSOR_1, 639 << 16 | 447 << 48);
            gs.write(reg::RGBAQ, 0x8011_2233);
            gs.write(reg::PRIM, 6);
            gs.write(reg::XYZ2, 0);
            gs.write(reg::XYZ2, 256 | 256 << 16);
            gs.submit();
        };
        sprite(&mut gs, 0);
        assert_eq!(gs.display().unwrap().pixels[0], rgba(psm::CT32, 0x8011_2233));
        sprite(&mut gs, 200);
        gs.display();
        assert!(gs.drawing.is_some(), "drawing elsewhere goes on");
    }

    #[test]
    fn a_picture_is_read_again_only_once_it_changes() {
        let mut gs = Gs::default();
        gs.write_privileged(PMODE, 0x66);
        gs.write_privileged(DISPFB2, 0x1400);
        gs.write_privileged(DISPLAY2, 0x001B_F9FF_0183_227C);
        let sprite = |gs: &mut Gs, fbp: u64| {
            gs.write(reg::FRAME_1, fbp | 10 << 16);
            gs.write(reg::ZBUF_1, 1 << 32);
            gs.write(reg::SCISSOR_1, 639 << 16 | 447 << 48);
            gs.write(reg::PRIM, 6);
            gs.write(reg::XYZ2, 0);
            gs.write(reg::XYZ2, 256 | 256 << 16);
        };
        assert!(gs.display_if_changed().is_some());
        assert!(gs.display_if_changed().is_none());
        sprite(&mut gs, 200);
        assert!(gs.display_if_changed().is_none(), "drawn elsewhere");
        sprite(&mut gs, 0);
        assert!(gs.display_if_changed().is_some(), "drawn into it, still queued");
        // A 2x1 upload to (4, 0) of the picture.
        gs.write(reg::BITBLTBUF, 10 << 48);
        gs.write(reg::TRXPOS, 4 << 32);
        gs.write(reg::TRXREG, 2 | 1 << 32);
        gs.write(reg::TRXDIR, 0);
        gs.write(reg::HWREG, 0x2222_2222_1111_1111);
        assert_eq!(gs.display_if_changed().unwrap().pixels[4], 0xFF11_1111);
        assert!(gs.display_if_changed().is_none());
        gs.write_privileged(DISPFB2, 0x1400 | 200);
        assert!(gs.display_if_changed().is_some(), "another buffer");
        assert!(gs.display().is_some(), "read anyway");
    }

    #[test]
    fn nothing_when_both_circuits_are_off() {
        assert_eq!(Gs::default().display(), None);
    }

    #[test]
    fn sixteen_bit_pixels_widen_to_eight() {
        assert_eq!(rgba(psm::CT16, 0x7FFF), 0xFFFF_FFFF);
        assert_eq!(rgba(psm::CT16, 0x001F), 0xFF00_00FF);
    }

    #[test]
    fn half_offset_hook_keeps_integer_offset_on_both_fields() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        let draw = 0x0020_2B60u32;
        // SCISSOR for 640x224: SCAX1 = 639, SCAY1 = 223.
        rt.mem.write64(draw + 48, (639u64 << 16) | (223u64 << 48));
        for field in [0u64, 1u64] {
            let mut ctx = Ctx::new();
            ctx.gpr[4].lo = u64::from(draw);
            ctx.gpr[5].lo = 2048;
            ctx.gpr[6].lo = 2048;
            ctx.gpr[7].lo = field;
            set_half_offset(&mut ctx, &mut rt);
            let xyoffset = rt.mem.read64(draw + 32);
            let ofx = xyoffset & 0xFFFF;
            let ofy = (xyoffset >> 32) & 0xFFFF;
            assert_eq!((ofx, ofy), ((2048 - 320) << 4, (2048 - 112) << 4), "field {field}");
        }
    }

    #[test]
    fn view_screen_matrix_scales_x_for_widescreen() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        let dst = 0x001F_F100u32;
        let sp = 0x0020_0000u32;
        let run = |rt: &mut Runtime| -> [f32; 16] {
            rt.mem.write32(sp, 65536.0f32.to_bits());
            let mut ctx = Ctx::new();
            ctx.gpr[crate::ctx::reg::A0].lo = u64::from(dst);
            ctx.gpr[crate::ctx::reg::SP].lo = u64::from(sp);
            ctx.fpr[12] = 512.0;
            ctx.fpr[13] = 1.0;
            ctx.fpr[14] = 0.5;
            ctx.fpr[15] = 2048.0;
            ctx.fpr[16] = 2048.0;
            ctx.fpr[17] = 0.0;
            ctx.fpr[18] = 16_777_215.0;
            ctx.fpr[19] = 1.0;
            view_screen_matrix(&mut ctx, rt);
            std::array::from_fn(|i| f32::from_bits(rt.mem.read32(dst + (i * 4) as u32)))
        };

        let m43 = run(&mut rt);
        assert_eq!(m43[0], 512.0);
        assert_eq!(m43[5], 256.0);
        assert_eq!((m43[8], m43[9], m43[11]), (2048.0, 2048.0, 1.0));

        rt.set_aspect_ratio(16.0 / 9.0);
        let m169 = run(&mut rt);
        assert!((m169[0] - 384.0).abs() < 1e-4, "16:9 x scale should be 0.75 * 512, got {}", m169[0]);
        assert_eq!(m169[5], m43[5]);
        assert_eq!(m169[8..], m43[8..]);
    }

    #[test]
    fn set_fov_hook_preserves_widescreen_aspect() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.set_aspect_ratio(16.0 / 9.0);
        let arg = 0x0021_0000u32;
        rt.mem.write32(arg, 1);
        rt.mem.write32(arg + 8, 600.0f32.to_bits());
        let mut ctx = Ctx::new();
        ctx.gpr[crate::ctx::reg::A0].lo = u64::from(arg);
        set_fov(&mut ctx, &mut rt);
        assert_eq!(rt.mem.read32(arg), 0);
        let sx = f32::from_bits(rt.mem.read32(0x001F_F100));
        let sy = f32::from_bits(rt.mem.read32(0x001F_F114));
        assert!((sx - 450.0).abs() < 1e-4);
        assert!((sy - 300.0).abs() < 1e-4);
    }

    #[test]
    fn live_aspect_rescales_both_view_screens() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        // As `set_fov` leaves them at 4:3 for fov 600, and #2 likewise for fov 400.
        rt.mem.write32(VIEW_SCREEN, 600.0f32.to_bits());
        rt.mem.write32(VIEW_SCREEN + 20, 300.0f32.to_bits());
        rt.mem.write32(VIEW_SCREEN_2, 400.0f32.to_bits());
        rt.mem.write32(VIEW_SCREEN_2 + 20, 200.0f32.to_bits());
        let m00 = |rt: &Runtime, m: u32| f32::from_bits(rt.mem.read32(m));

        apply_live_aspect(&mut rt.mem, 16.0 / 9.0);
        assert!((m00(&rt, VIEW_SCREEN) - 450.0).abs() < 1e-4);
        assert!((m00(&rt, VIEW_SCREEN_2) - 300.0).abs() < 1e-4);
        assert_eq!(f32::from_bits(rt.mem.read32(VIEW_SCREEN + 20)), 300.0, "vertical is kept");

        // The same as the hook gives when the game next sets the fov.
        let arg = 0x0021_0000u32;
        rt.set_aspect_ratio(21.0 / 9.0);
        let live = m00(&rt, VIEW_SCREEN);
        rt.mem.write32(arg + 8, 600.0f32.to_bits());
        let mut ctx = Ctx::new();
        ctx.gpr[crate::ctx::reg::A0].lo = u64::from(arg);
        set_fov(&mut ctx, &mut rt);
        assert!((m00(&rt, VIEW_SCREEN) - live).abs() < 1e-3, "{live} vs {}", m00(&rt, VIEW_SCREEN));
        assert!((live - 600.0 * (4.0 / 3.0) / (21.0 / 9.0)).abs() < 1e-3);

        rt.set_aspect_ratio(4.0 / 3.0);
        assert!((m00(&rt, VIEW_SCREEN) - 600.0).abs() < 1e-4);
        assert!((m00(&rt, VIEW_SCREEN_2) - 400.0).abs() < 1e-4);
    }

    #[test]
    fn live_aspect_leaves_unset_matrices_alone() {
        let mut mem = Memory::new();
        apply_live_aspect(&mut mem, 16.0 / 9.0);
        assert_eq!(mem.read32(VIEW_SCREEN), 0);
        assert_eq!(mem.read32(VIEW_SCREEN_2), 0);
    }

    #[test]
    fn fov_scale_applies_to_hooks_and_live_updates() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        rt.set_aspect_ratio(16.0 / 9.0);
        rt.set_fov_scale(1.25);
        assert_eq!(rt.fov_scale(), 1.25);

        let arg = 0x0021_0000u32;
        rt.mem.write32(arg + 8, 600.0f32.to_bits());
        let mut ctx = Ctx::new();
        ctx.gpr[crate::ctx::reg::A0].lo = u64::from(arg);
        set_fov(&mut ctx, &mut rt);
        let sx = f32::from_bits(rt.mem.read32(VIEW_SCREEN));
        let sy = f32::from_bits(rt.mem.read32(VIEW_SCREEN + 20));
        assert!((sx - 360.0).abs() < 1e-4, "expected 450 / 1.25 = 360, got {sx}");
        assert!((sy - 240.0).abs() < 1e-4, "expected 300 / 1.25 = 240, got {sy}");

        // Live change back to 1.0 restores the exact 16:9 baseline.
        rt.set_fov_scale(1.0);
        let sx = f32::from_bits(rt.mem.read32(VIEW_SCREEN));
        let sy = f32::from_bits(rt.mem.read32(VIEW_SCREEN + 20));
        assert!((sx - 450.0).abs() < 1e-4, "got {sx}");
        assert!((sy - 300.0).abs() < 1e-4, "got {sy}");

        // Live widening followed by an aspect change preserves both.
        rt.set_fov_scale(1.2);
        rt.set_aspect_ratio(4.0 / 3.0);
        let sx = f32::from_bits(rt.mem.read32(VIEW_SCREEN));
        let sy = f32::from_bits(rt.mem.read32(VIEW_SCREEN + 20));
        assert!((sx - 500.0).abs() < 1e-4, "expected 600 / 1.2 = 500, got {sx}");
        assert!((sy - 250.0).abs() < 1e-4, "expected 300 / 1.2 = 250, got {sy}");
    }
}
