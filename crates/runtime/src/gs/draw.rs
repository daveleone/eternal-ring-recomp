//! Drawing primitives into local memory, one pixel at a time.

use super::memory::{LocalMemory, Swizzle, psm};
use super::reg;
use super::texture::{Clut, Texture};

#[derive(Debug, Default, Clone, Copy)]
pub struct Vertex {
    /// 12.4 fixed point, before XYOFFSET.
    pub x: i32,
    pub y: i32,
    pub z: u32,
    pub rgba: u32,
    pub q: f32,
    pub s: f32,
    pub t: f32,
    /// Texels.
    pub u: f32,
    pub v: f32,
    pub fog: u8,
}

struct Buffer {
    at: Swizzle,
    bits: u32,
}

impl Buffer {
    fn new(psm: u32, page: u64, bw: u32) -> Self {
        Buffer { at: Swizzle::new(psm, (page as u32 & 0x1FF) * 32, bw), bits: psm::bits(psm) }
    }
}

#[derive(Clone, Copy)]
struct Attributes {
    rgba: [f32; 4],
    z: f64,
    /// Texture coordinates to divide by the third.
    tex: [f32; 3],
    fog: f32,
}

pub struct Draw<'a> {
    frame: Buffer,
    fbmsk: u32,
    depth: Option<Buffer>,
    ztest: u32,
    zwrite: bool,
    offset: (i32, i32),
    scissor: [i32; 4],
    alpha_test: Option<(u32, u32, u32)>,
    date: Option<bool>,
    blend: Option<[u32; 4]>,
    fix: u32,
    pabe: bool,
    colclamp: bool,
    fba: bool,
    gouraud: bool,
    fog: Option<u32>,
    texture: Option<Texture<'a>>,
    uv: bool,
}

impl<'a> Draw<'a> {
    pub fn new(regs: &[u64], clut: &'a Clut, attributes: u64, q: f32) -> Self {
        let context = ((attributes >> 9) & 1) as u8;
        let r = |base: u8| regs[usize::from(base + context)];
        let (frame, zbuf, test, alpha) = (r(reg::FRAME_1), r(reg::ZBUF_1), r(reg::TEST_1), r(reg::ALPHA_1));
        let fbw = (frame >> 16) as u32 & 0x3F;
        // ZTE off is not allowed; it is taken as ALWAYS.
        let ztest = if test & (1 << 16) != 0 { (test >> 17) as u32 & 3 } else { 1 };
        let zwrite = zbuf & (1 << 32) == 0;
        let (offset, scissor) = (r(reg::XYOFFSET_1), r(reg::SCISSOR_1));
        let field = |v: u64, shift: u32| (v >> shift) as i32 & 0x7FF;
        Draw {
            frame: Buffer::new((frame >> 24) as u32 & 0x3F, frame, fbw),
            fbmsk: (frame >> 32) as u32,
            depth: (ztest != 1 || zwrite).then(|| Buffer::new(0x30 | (zbuf >> 24) as u32 & 0xF, zbuf, fbw)),
            ztest,
            zwrite,
            offset: (offset as i32 & 0xFFFF, (offset >> 32) as i32 & 0xFFFF),
            scissor: [field(scissor, 0), field(scissor, 16), field(scissor, 32), field(scissor, 48)],
            alpha_test: (test & 1 != 0).then_some((
                (test >> 1) as u32 & 7,
                (test >> 4) as u32 & 0xFF,
                (test >> 12) as u32 & 3,
            )),
            date: (test & (1 << 14) != 0).then_some(test & (1 << 15) != 0),
            blend: (attributes & (1 << 6) != 0).then(|| [0, 2, 4, 6].map(|s| (alpha >> s) as u32 & 3)),
            fix: (alpha >> 32) as u32 & 0xFF,
            pabe: regs[usize::from(reg::PABE)] & 1 != 0,
            colclamp: regs[usize::from(reg::COLCLAMP)] & 1 != 0,
            fba: r(reg::FBA_1) & 1 != 0,
            gouraud: attributes & (1 << 3) != 0,
            fog: (attributes & (1 << 5) != 0).then(|| regs[usize::from(reg::FOGCOL)] as u32 & 0xFF_FFFF),
            texture: (attributes & (1 << 4) != 0).then(|| {
                let texa = regs[usize::from(reg::TEXA)];
                Texture::new(r(reg::TEX0_1), r(reg::TEX1_1), r(reg::CLAMP_1), texa, clut, q)
            }),
            uv: attributes & (1 << 8) != 0,
        }
    }

    pub fn primitive(&self, mem: &mut LocalMemory, kind: u64, v: &[Vertex]) {
        match kind {
            0 => self.point(mem, &v[0]),
            1 | 2 => self.line(mem, &v[0], &v[1]),
            3..=5 => self.triangle(mem, [&v[0], &v[1], &v[2]]),
            6 => self.sprite(mem, &v[0], &v[1]),
            _ => {}
        }
    }

    fn attributes(&self, v: &Vertex) -> Attributes {
        let tex = match &self.texture {
            None => [0.0, 0.0, 1.0],
            Some(_) if self.uv => [v.u, v.v, 1.0],
            Some(t) => [v.s * t.width, v.t * t.height, v.q],
        };
        Attributes {
            rgba: [0, 8, 16, 24].map(|s| ((v.rgba >> s) & 0xFF) as f32),
            z: f64::from(v.z),
            tex,
            fog: f32::from(v.fog),
        }
    }

    fn point(&self, mem: &mut LocalMemory, v: &Vertex) {
        let (x, y) = ((v.x - self.offset.0 + 8) >> 4, (v.y - self.offset.1 + 8) >> 4);
        if self.inside(x, y) {
            self.fill(mem, x, y, &[self.attributes(v)], &[1.0], v.rgba);
        }
    }

    fn line(&self, mem: &mut LocalMemory, a: &Vertex, b: &Vertex) {
        let (x0, y0) = ((a.x - self.offset.0) as f32 / 16.0, (a.y - self.offset.1) as f32 / 16.0);
        let (x1, y1) = ((b.x - self.offset.0) as f32 / 16.0, (b.y - self.offset.1) as f32 / 16.0);
        let attributes = [self.attributes(a), self.attributes(b)];
        // The last pixel is left for the next line of a strip.
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).round() as i32;
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            let (x, y) = ((x0 + (x1 - x0) * t + 0.5).floor() as i32, (y0 + (y1 - y0) * t + 0.5).floor() as i32);
            if self.inside(x, y) {
                self.fill(mem, x, y, &attributes, &[f64::from(1.0 - t), f64::from(t)], b.rgba);
            }
        }
    }

    fn triangle(&self, mem: &mut LocalMemory, v: [&Vertex; 3]) {
        let p = v.map(|v| (i64::from(v.x - self.offset.0), i64::from(v.y - self.offset.1)));
        let edge = |a: (i64, i64), b: (i64, i64), x: i64, y: i64| (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0);
        let area = edge(p[0], p[1], p[2].0, p[2].1);
        if area == 0 {
            return;
        }
        // Wound so that the inside is where every edge function is positive.
        let order = if area > 0 { [0, 1, 2] } else { [0, 2, 1] };
        let p = order.map(|i| p[i]);
        let attributes = order.map(|i| self.attributes(v[i]));
        let edges = [(p[1], p[2]), (p[2], p[0]), (p[0], p[1])];
        // Pixels on a top or left edge are in, on the others out.
        let bias = edges.map(|(a, b)| if b.1 < a.1 || (b.1 == a.1 && b.0 > a.0) { 0 } else { 1 });
        let xs = p.map(|p| p.0);
        let ys = p.map(|p| p.1);
        let x0 = ((xs.iter().min().unwrap() + 15) >> 4).max(i64::from(self.scissor[0]));
        let x1 = (xs.iter().max().unwrap() >> 4).min(i64::from(self.scissor[1]));
        let y0 = ((ys.iter().min().unwrap() + 15) >> 4).max(i64::from(self.scissor[2]));
        let y1 = (ys.iter().max().unwrap() >> 4).min(i64::from(self.scissor[3]));
        let inverse = 1.0 / area.abs() as f64;
        for py in y0..=y1 {
            for px in x0..=x1 {
                let e = edges.map(|(a, b)| edge(a, b, px * 16, py * 16));
                if (0..3).any(|i| e[i] < bias[i]) {
                    continue;
                }
                self.fill(mem, px as i32, py as i32, &attributes, &e.map(|e| e as f64 * inverse), v[2].rgba);
            }
        }
    }

    fn sprite(&self, mem: &mut LocalMemory, a: &Vertex, b: &Vertex) {
        let (ta, tb) = (self.attributes(a).tex, self.attributes(b).tex);
        // A sprite takes Q from its second vertex.
        let q = tb[2];
        let (mut u0, mut u1, mut v0, mut v1) = (ta[0] / q, tb[0] / q, ta[1] / q, tb[1] / q);
        let (mut x0, mut x1) = (a.x - self.offset.0, b.x - self.offset.0);
        let (mut y0, mut y1) = (a.y - self.offset.1, b.y - self.offset.1);
        if x0 > x1 {
            (x0, x1, u0, u1) = (x1, x0, u1, u0);
        }
        if y0 > y1 {
            (y0, y1, v0, v1) = (y1, y0, v1, v0);
        }
        let (du, dv) = ((u1 - u0) / (x1 - x0) as f32, (v1 - v0) / (y1 - y0) as f32);
        let fog = u32::from(b.fog);
        for py in ((y0 + 15) >> 4).max(self.scissor[2])..=((y1 + 15) >> 4).min(self.scissor[3] + 1) - 1 {
            let v = v0 + (py * 16 - y0) as f32 * dv;
            for px in ((x0 + 15) >> 4).max(self.scissor[0])..=((x1 + 15) >> 4).min(self.scissor[1] + 1) - 1 {
                let u = u0 + (px * 16 - x0) as f32 * du;
                let colour = self.shade(mem, b.rgba, u, v, fog);
                self.pixel(mem, px, py, b.z, colour);
            }
        }
    }

    fn inside(&self, x: i32, y: i32) -> bool {
        (self.scissor[0]..=self.scissor[1]).contains(&x) && (self.scissor[2]..=self.scissor[3]).contains(&y)
    }

    fn fill(&self, mem: &mut LocalMemory, x: i32, y: i32, a: &[Attributes], weights: &[f64], flat: u32) {
        let mix = |f: &dyn Fn(&Attributes) -> f64| a.iter().zip(weights).map(|(a, w)| f(a) * w).sum::<f64>();
        let rgba = if self.gouraud {
            (0..4).fold(0, |acc, i| acc | (mix(&|a| f64::from(a.rgba[i])) as u32).min(255) << (8 * i))
        } else {
            flat
        };
        let (mut u, mut v) = (0.0, 0.0);
        if self.texture.is_some() {
            let w = mix(&|a| f64::from(a.tex[2]));
            (u, v) = ((mix(&|a| f64::from(a.tex[0])) / w) as f32, (mix(&|a| f64::from(a.tex[1])) / w) as f32);
        }
        let colour = self.shade(mem, rgba, u, v, mix(&|a| f64::from(a.fog)) as u32);
        self.pixel(mem, x, y, mix(&|a| a.z) as u32, colour);
    }

    #[inline(always)]
    fn shade(&self, mem: &LocalMemory, rgba: u32, u: f32, v: f32, fog: u32) -> u32 {
        let colour = match &self.texture {
            Some(t) => t.shade(mem, u, v, rgba),
            None => rgba,
        };
        let Some(fogcol) = self.fog else { return colour };
        (0..3).fold(colour & 0xFF00_0000, |acc, i| {
            let ch = |c: u32| (c >> (8 * i)) & 0xFF;
            acc | ((ch(colour) * fog + ch(fogcol) * (255 - fog)) >> 8) << (8 * i)
        })
    }

    #[inline(always)]
    fn pixel(&self, mem: &mut LocalMemory, x: i32, y: i32, z: u32, colour: u32) {
        let (x, y) = (x as u32, y as u32);
        let (mut keep, mut zwrite, mut fbwrite) = (self.fbmsk, self.zwrite, true);
        if let Some((test, reference, fail)) = self.alpha_test {
            let a = colour >> 24;
            let pass = match test {
                0 => false,
                1 => true,
                2 => a < reference,
                3 => a <= reference,
                4 => a == reference,
                5 => a >= reference,
                6 => a > reference,
                _ => a != reference,
            };
            if !pass {
                match fail {
                    0 => return,
                    1 => zwrite = false,
                    2 => fbwrite = false,
                    _ => (zwrite, keep) = (false, keep | 0xFF00_0000),
                }
            }
        }
        let f = &self.frame;
        let sixteen = f.bits == 16;
        let old = if self.blend.is_some() || self.date.is_some() || keep != 0 { f.at.read(mem, x, y) } else { 0 };
        let alpha_bit = if sixteen { 0x8000 } else { 0x8000_0000 };
        if self.date.is_some_and(|datm| (old & alpha_bit != 0) != datm) {
            return;
        }
        if let Some(d) = &self.depth {
            let z = z.min(match d.bits {
                32 => u32::MAX,
                24 => 0xFF_FFFF,
                _ => 0xFFFF,
            });
            let pass = match self.ztest {
                0 => false,
                1 => true,
                2 => z >= d.at.read(mem, x, y),
                _ => z > d.at.read(mem, x, y),
            };
            if !pass {
                return;
            }
            if zwrite {
                d.at.write(mem, x, y, z);
            }
        }
        if !fbwrite {
            return;
        }
        let mut c = self.blend(colour, rgba(f.bits, old));
        if self.fba {
            c |= 0x8000_0000;
        }
        let (c, keep) = if sixteen { (rgb16(c), rgb16(keep)) } else { (c, keep) };
        f.at.write(mem, x, y, c & !keep | old & keep);
    }

    /// `(A - B) * C / 128 + D` on each colour channel; alpha is the source's.
    fn blend(&self, src: u32, dest: u32) -> u32 {
        let Some([a, b, c, d]) = self.blend else { return src };
        if self.pabe && src >> 31 == 0 {
            return src;
        }
        let factor = match c {
            0 => src >> 24,
            1 => dest >> 24,
            _ => self.fix,
        };
        (0..3).fold(src & 0xFF00_0000, |acc, i| {
            let pick = |sel: u32| match sel {
                0 => (src >> (8 * i)) & 0xFF,
                1 => (dest >> (8 * i)) & 0xFF,
                _ => 0,
            };
            let v = (((pick(a) as i32 - pick(b) as i32) * factor as i32) >> 7) + pick(d) as i32;
            let v = if self.colclamp { v.clamp(0, 255) } else { v & 0xFF };
            acc | (v as u32) << (8 * i)
        })
    }
}

/// A frame buffer value as RGBA8. A 24-bit buffer's alpha reads as 0x80.
fn rgba(bits: u32, value: u32) -> u32 {
    match bits {
        24 => value & 0xFF_FFFF | 0x8000_0000,
        16 => {
            let channel = |shift: u32| ((value >> shift) & 0x1F) << 3;
            channel(0) | channel(5) << 8 | channel(10) << 16 | ((value >> 15) & 1) << 31
        }
        _ => value,
    }
}

fn rgb16(c: u32) -> u32 {
    (c >> 3) & 0x1F | ((c >> 11) & 0x1F) << 5 | ((c >> 19) & 0x1F) << 10 | ((c >> 31) & 1) << 15
}

#[cfg(test)]
mod tests {
    use crate::gs::memory::psm;
    use crate::gs::{Gs, reg};

    const SPRITE: u64 = 6;
    const TME: u64 = 1 << 4;
    const ABE: u64 = 1 << 6;
    const FST: u64 = 1 << 8;
    /// ZTE with ZTST ALWAYS.
    const NO_DEPTH_TEST: u64 = 3 << 16;

    /// A 64x64 PSMCT32 frame at block 0, a masked Z32 buffer at page 16.
    fn gs() -> Gs {
        let mut gs = Gs::default();
        gs.write(reg::FRAME_1, 1 << 16);
        gs.write(reg::ZBUF_1, 0x10 | 1 << 32);
        gs.write(reg::SCISSOR_1, 63 << 16 | 63 << 48);
        gs.write(reg::TEST_1, NO_DEPTH_TEST);
        gs.write(reg::PRMODECONT, 1);
        gs
    }

    fn xyz(x: u64, y: u64, z: u64) -> u64 {
        (x * 16) | ((y * 16) << 16) | (z << 32)
    }

    fn pixel(gs: &Gs, x: u32, y: u32) -> u32 {
        gs.mem.read(psm::CT32, 0, 1, x, y)
    }

    fn sprite(gs: &mut Gs, prim: u64, rgba: u64, from: (u64, u64), to: (u64, u64), z: u64) {
        gs.write(reg::PRIM, SPRITE | prim);
        gs.write(reg::RGBAQ, rgba);
        gs.write(reg::XYZ2, xyz(from.0, from.1, z));
        gs.write(reg::XYZ2, xyz(to.0, to.1, z));
    }

    #[test]
    fn sprite_covers_up_to_its_far_corner() {
        let mut gs = gs();
        sprite(&mut gs, 0, 0x8000_00FF, (1, 1), (4, 3), 0);
        let drawn: Vec<_> =
            (0..6).flat_map(|y| (0..6).map(move |x| (x, y))).filter(|&(x, y)| pixel(&gs, x, y) != 0).collect();
        assert_eq!(drawn, [(1, 1), (2, 1), (3, 1), (1, 2), (2, 2), (3, 2)]);
        assert_eq!(pixel(&gs, 1, 1), 0x8000_00FF);
    }

    #[test]
    fn scissor_clips() {
        let mut gs = gs();
        gs.write(reg::SCISSOR_1, 2 | 2 << 16 | 1 << 32 | 1 << 48);
        sprite(&mut gs, 0, 0xFF, (0, 0), (8, 8), 0);
        assert_eq!(pixel(&gs, 2, 1), 0xFF);
        assert_eq!([pixel(&gs, 1, 1), pixel(&gs, 3, 1), pixel(&gs, 2, 0), pixel(&gs, 2, 2)], [0; 4]);
    }

    #[test]
    fn strips_and_fans_cover_a_square_once() {
        // Adds 1 to red each time a pixel is drawn: (Cs - 0) * FIX + Cd.
        let additive = 2 << 2 | 2 << 4 | 1 << 6 | 0x80 << 32;
        let square = [(0, 0), (8, 0), (0, 8), (8, 8)];
        let fan = [(0, 0), (8, 0), (8, 8), (0, 8)];
        for (kind, corners) in [(4, square), (5, fan)] {
            let mut gs = gs();
            gs.write(reg::ALPHA_1, additive);
            gs.write(reg::PRIM, kind | ABE);
            gs.write(reg::RGBAQ, 1);
            for (x, y) in corners {
                gs.write(reg::XYZ2, xyz(x, y, 0));
            }
            for y in 0..10 {
                for x in 0..10 {
                    let inside = x < 8 && y < 8;
                    assert_eq!(pixel(&gs, x, y), u32::from(inside), "kind {kind} at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn gouraud_interpolates_and_flat_takes_the_last_colour() {
        for (prim, expected) in [(3 | 1 << 3, 0x78), (3, 0x5500)] {
            let mut gs = gs();
            gs.write(reg::PRIM, prim);
            for (rgba, x, y) in [(0, 0, 0), (0xF0, 16, 0), (0x5500, 0, 16)] {
                gs.write(reg::RGBAQ, rgba);
                gs.write(reg::XYZ2, xyz(x, y, 0));
            }
            assert_eq!(pixel(&gs, 8, 0), expected, "PRIM 0x{prim:X}");
        }
    }

    #[test]
    fn textured_sprite_looks_up_the_clut() {
        let mut gs = gs();
        // A 2x2 PSMT8 texture at block 0x200 and four CLUT entries at 0x300.
        let colours = [0x8000_0011, 0x0000_0022, 0x8000_0033, 0x0000_0044];
        for (i, (x, y)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            gs.mem.write(psm::T8, 0x200, 2, x, y, i as u32);
            gs.mem.write(psm::CT32, 0x300, 1, i as u32, 0, colours[i]);
        }
        let decal = 1 << 35;
        let tex0 =
            0x200 | 2 << 14 | u64::from(psm::T8) << 20 | 1 << 26 | 1 << 30 | 1 << 34 | decal | 0x300 << 37 | 1 << 61;
        gs.write(reg::TEX0_1, tex0);
        gs.write(reg::PRIM, SPRITE | TME | FST);
        gs.write(reg::UV, 0);
        gs.write(reg::XYZ2, xyz(0, 0, 0));
        gs.write(reg::UV, 32 | 32 << 16);
        gs.write(reg::XYZ2, xyz(2, 2, 0));
        // The same with STQ, Q = 2, two rows down.
        gs.write(reg::PRIM, SPRITE | TME);
        gs.write(reg::RGBAQ, u64::from(2.0f32.to_bits()) << 32);
        gs.write(reg::ST, 0);
        gs.write(reg::XYZ2, xyz(0, 2, 0));
        gs.write(reg::ST, u64::from(2.0f32.to_bits()) | u64::from(2.0f32.to_bits()) << 32);
        gs.write(reg::XYZ2, xyz(2, 4, 0));
        for row in [0, 2] {
            let texels = [pixel(&gs, 0, row), pixel(&gs, 1, row), pixel(&gs, 0, row + 1), pixel(&gs, 1, row + 1)];
            assert_eq!(texels, colours, "row {row}");
        }
    }

    #[test]
    fn blending_mixes_with_the_frame() {
        let mut gs = gs();
        gs.mem.write(psm::CT32, 0, 1, 0, 0, 0xFF);
        // (Cs - Cd) * As + Cd, with As = 0x40: half way.
        gs.write(reg::ALPHA_1, 1 << 2 | 1 << 6);
        sprite(&mut gs, ABE, 0x4000_FF00, (0, 0), (1, 1), 0);
        assert_eq!(pixel(&gs, 0, 0), 0x4000_7F7F);
    }

    #[test]
    fn alpha_test_drops_pixels_below_the_reference() {
        let mut gs = gs();
        // GEQUAL 0x80, failing pixels kept out of both buffers.
        gs.write(reg::TEST_1, 1 | 5 << 1 | 0x80 << 4 | NO_DEPTH_TEST);
        sprite(&mut gs, 0, 0x7F00_00FF, (0, 0), (1, 1), 0);
        sprite(&mut gs, 0, 0x8000_00FF, (1, 0), (2, 1), 0);
        assert_eq!([pixel(&gs, 0, 0), pixel(&gs, 1, 0)], [0, 0x8000_00FF]);
    }

    #[test]
    fn depth_test_keeps_the_nearer_pixel() {
        let mut gs = gs();
        gs.write(reg::ZBUF_1, 0x10);
        // ZTST GREATER.
        gs.write(reg::TEST_1, 1 << 16 | 3 << 17);
        sprite(&mut gs, 0, 0x11, (0, 0), (1, 1), 10);
        sprite(&mut gs, 0, 0x22, (0, 0), (1, 1), 5);
        assert_eq!(pixel(&gs, 0, 0), 0x11);
        sprite(&mut gs, 0, 0x33, (0, 0), (1, 1), 20);
        assert_eq!(pixel(&gs, 0, 0), 0x33);
        assert_eq!(gs.mem.read(psm::Z32, 0x10 * 32, 1, 0, 0), 20);
    }

    #[test]
    fn xyz3_queues_without_drawing() {
        let mut gs = gs();
        gs.write(reg::PRIM, SPRITE);
        gs.write(reg::RGBAQ, 0xFF);
        gs.write(reg::XYZ2, xyz(0, 0, 0));
        gs.write(reg::XYZ3, xyz(1, 1, 0));
        assert_eq!(pixel(&gs, 0, 0), 0);
        gs.write(reg::XYZ2, xyz(0, 0, 0));
        gs.write(reg::XYZ2, xyz(1, 1, 0));
        assert_eq!(pixel(&gs, 0, 0), 0xFF);
    }
}
