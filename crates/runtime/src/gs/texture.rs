//! Texture sampling and the CLUT buffer.

use super::memory::{LocalMemory, Swizzle, psm};

/// The GS's CLUT buffer: 512 halfwords. A 32-bit entry keeps its low half in
/// the first 256 and its high half in the second.
pub struct Clut {
    halves: [u16; 512],
    cbp: [u32; 2],
}

impl Default for Clut {
    fn default() -> Self {
        Clut { halves: [0; 512], cbp: [u32::MAX; 2] }
    }
}

fn indexed(psm: u32) -> bool {
    psm & 7 >= 3
}

impl Clut {
    /// Loads what a TEX0 or TEX2 write asks for. A non-indexed format loads
    /// nothing and leaves CBP0/CBP1 alone.
    pub fn load(&mut self, mem: &LocalMemory, tex0: u64, texclut: u64) {
        let format = (tex0 >> 20) as u32 & 0x3F;
        if !indexed(format) {
            return;
        }
        let cbp = (tex0 >> 37) as u32 & 0x3FFF;
        let load = match tex0 >> 61 {
            1 => true,
            n @ (2 | 3) => {
                self.cbp[n as usize - 2] = cbp;
                true
            }
            n @ (4 | 5) => {
                let changed = self.cbp[n as usize - 4] != cbp;
                self.cbp[n as usize - 4] = cbp;
                changed
            }
            _ => false,
        };
        if !load {
            return;
        }
        let cpsm = (tex0 >> 51) as u32 & 0xF;
        let csa = (tex0 >> 56) as u32 & 0x1F;
        let csm2 = tex0 & (1 << 55) != 0;
        let entries = if format & 7 == 3 { 256 } else { 16 };
        for i in 0..entries {
            let value = if csm2 {
                let (cbw, cou, cov) =
                    (texclut as u32 & 0x3F, (texclut >> 6) as u32 & 0x3F, (texclut >> 12) as u32 & 0x3FF);
                mem.read(psm::CT16, cbp, cbw, cou * 16 + i, cov)
            } else if entries == 256 {
                // Entries 8-15 and 16-23 of each 32 trade places in memory.
                let p = i & !0x18 | (i & 8) << 1 | (i & 0x10) >> 1;
                mem.read(cpsm, cbp, 1, p & 15, p >> 4)
            } else {
                mem.read(cpsm, cbp, 1, i & 7, i >> 3)
            };
            if cpsm == psm::CT32 && !csm2 {
                let k = (csa * 16 + i) as usize & 0xFF;
                self.halves[k] = value as u16;
                self.halves[k + 256] = (value >> 16) as u16;
            } else {
                self.halves[(csa * 16 + i) as usize & 0x1FF] = value as u16;
            }
        }
    }

    fn entry(&self, cpsm: u32, csa: u32, index: u32, texa: Texa) -> u32 {
        let k = (csa * 16 + index) as usize;
        if cpsm == psm::CT32 {
            u32::from(self.halves[k & 0xFF]) | u32::from(self.halves[(k & 0xFF) + 256]) << 16
        } else {
            texa.rgb16(u32::from(self.halves[k & 0x1FF]))
        }
    }
}

/// How 24- and 16-bit colours get their alpha.
#[derive(Debug, Clone, Copy)]
pub struct Texa {
    ta0: u32,
    ta1: u32,
    aem: bool,
}

impl Texa {
    pub fn new(texa: u64) -> Self {
        Texa { ta0: texa as u32 & 0xFF, ta1: (texa >> 32) as u32 & 0xFF, aem: texa & (1 << 15) != 0 }
    }

    fn rgb24(self, value: u32) -> u32 {
        let rgb = value & 0xFF_FFFF;
        let alpha = if self.aem && rgb == 0 { 0 } else { self.ta0 };
        rgb | alpha << 24
    }

    pub fn rgb16(self, value: u32) -> u32 {
        let channel = |shift: u32| ((value >> shift) & 0x1F) << 3;
        let alpha = if value & 0x8000 != 0 {
            self.ta1
        } else if self.aem && value & 0x7FFF == 0 {
            0
        } else {
            self.ta0
        };
        channel(0) | channel(5) << 8 | channel(10) << 16 | alpha << 24
    }
}

#[derive(Debug, Clone, Copy)]
struct Wrap {
    mode: u32,
    size: i32,
    min: i32,
    max: i32,
}

impl Wrap {
    fn apply(self, i: i32) -> u32 {
        (match self.mode {
            0 => i & (self.size - 1),
            1 => i.clamp(0, self.size - 1),
            2 => i.clamp(self.min, self.max),
            _ => (i & self.min) | self.max,
        }) as u32
    }
}

pub struct Texture<'a> {
    at: Swizzle,
    psm: u32,
    pub width: f32,
    pub height: f32,
    wrap: [Wrap; 2],
    bilinear: bool,
    function: u32,
    rgb_only: bool,
    texa: Texa,
    clut: &'a Clut,
    cpsm: u32,
    csa: u32,
}

impl<'a> Texture<'a> {
    /// `q` picks the filter: magnification or minification.
    pub fn new(tex0: u64, tex1: u64, clamp: u64, texa: u64, clut: &'a Clut, q: f32) -> Self {
        let (tw, th) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
        let (width, height) = (1i32 << tw.min(10), 1i32 << th.min(10));
        let wrap = |mode: u64, min: u64, max: u64, size: i32| Wrap {
            mode: mode as u32 & 3,
            size,
            min: min as i32 & 0x3FF,
            max: max as i32 & 0x3FF,
        };
        let k = f32::from(((tex1 >> 32) as i16) << 4 >> 4) / 16.0;
        let lod = if tex1 & 1 != 0 { k } else { (1.0 / q.abs()).log2() * (1 << ((tex1 >> 19) & 3)) as f32 + k };
        let bilinear = if lod > 0.0 { matches!((tex1 >> 6) & 7, 1 | 3 | 5) } else { tex1 & (1 << 5) != 0 };
        Texture {
            at: Swizzle::new((tex0 >> 20) as u32 & 0x3F, tex0 as u32 & 0x3FFF, (tex0 >> 14) as u32 & 0x3F),
            psm: (tex0 >> 20) as u32 & 0x3F,
            width: width as f32,
            height: height as f32,
            wrap: [wrap(clamp, clamp >> 4, clamp >> 14, width), wrap(clamp >> 2, clamp >> 24, clamp >> 34, height)],
            bilinear,
            function: (tex0 >> 35) as u32 & 3,
            rgb_only: tex0 & (1 << 34) == 0,
            texa: Texa::new(texa),
            clut,
            cpsm: (tex0 >> 51) as u32 & 0xF,
            csa: (tex0 >> 56) as u32 & 0x1F,
        }
    }

    /// The colour at `(u, v)` in texels, through the texture function.
    pub fn shade(&self, mem: &LocalMemory, u: f32, v: f32, colour: u32) -> u32 {
        let texel = if self.bilinear {
            self.bilinear(mem, u - 0.5, v - 0.5)
        } else {
            self.texel(mem, u.floor() as i32, v.floor() as i32)
        };
        self.function(texel, colour)
    }

    fn bilinear(&self, mem: &LocalMemory, u: f32, v: f32) -> u32 {
        let (u0, v0) = (u.floor(), v.floor());
        let (fu, fv) = (((u - u0) * 16.0) as u32, ((v - v0) * 16.0) as u32);
        let (x, y) = (u0 as i32, v0 as i32);
        let [a, b, c, d] = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)].map(|(x, y)| lanes(self.texel(mem, x, y)));
        let (fu, fv) = (u64::from(fu), u64::from(fv));
        let top = a * (16 - fu) + b * fu;
        let bottom = c * (16 - fu) + d * fu;
        let m = ((top * (16 - fv) + bottom * fv) >> 8) & 0x00FF_00FF_00FF_00FF;
        (m & 0xFF | (m >> 8) & 0xFF00 | (m >> 16) & 0xFF_0000 | (m >> 24) & 0xFF00_0000) as u32
    }

    #[inline(always)]
    fn texel(&self, mem: &LocalMemory, u: i32, v: i32) -> u32 {
        let value = self.at.read(mem, self.wrap[0].apply(u), self.wrap[1].apply(v));
        if indexed(self.psm) {
            return self.clut.entry(self.cpsm, self.csa, value, self.texa);
        }
        match psm::bits(self.psm) {
            24 => self.texa.rgb24(value),
            16 => self.texa.rgb16(value),
            _ => value,
        }
    }

    fn function(&self, texel: u32, colour: u32) -> u32 {
        let ch = |c: u32, i: u32| (c >> (8 * i)) & 0xFF;
        let af = ch(colour, 3);
        let add = if self.function >= 2 { af } else { 0 };
        let rgb = if self.function == 1 {
            texel & 0xFF_FFFF
        } else {
            let modulate = |i: u32| (((ch(texel, i) * ch(colour, i)) >> 7) + add).min(255) << (8 * i);
            modulate(0) | modulate(1) | modulate(2)
        };
        let alpha = match self.function {
            _ if self.rgb_only => af,
            0 => ((ch(texel, 3) * af) >> 7).min(255),
            2 => (ch(texel, 3) + af).min(255),
            _ => ch(texel, 3),
        };
        rgb | alpha << 24
    }
}

/// RGBA8 spread into 16-bit lanes, to filter all four channels at once.
fn lanes(c: u32) -> u64 {
    let c = u64::from(c);
    (c & 0xFF) | (c & 0xFF00) << 8 | (c & 0xFF_0000) << 16 | (c & 0xFF00_0000) << 24
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tex0(psm: u32, tw: u64, th: u64) -> u64 {
        u64::from(psm) << 20 | 1 << 14 | tw << 26 | th << 30 | 1 << 34
    }

    #[test]
    fn eight_bit_clut_swaps_entries_8_to_23() {
        let mut mem = LocalMemory::default();
        for i in 0..256 {
            mem.write(psm::CT32, 0x100, 1, i % 16, i / 16, i);
        }
        let mut clut = Clut::default();
        clut.load(&mem, u64::from(psm::T8) << 20 | 0x100 << 37 | 1 << 61, 0);
        let texa = Texa::new(0);
        assert_eq!(clut.entry(psm::CT32, 0, 7, texa), 7);
        assert_eq!(clut.entry(psm::CT32, 0, 8, texa), 16);
        assert_eq!(clut.entry(psm::CT32, 0, 16, texa), 8);
        assert_eq!(clut.entry(psm::CT32, 0, 0x28, texa), 0x30);
    }

    #[test]
    fn cld_4_loads_only_for_a_new_cbp() {
        let mut mem = LocalMemory::default();
        mem.write(psm::CT32, 0x100, 1, 0, 0, 0x11);
        let mut clut = Clut::default();
        let tex0 = u64::from(psm::T4) << 20 | 0x100 << 37 | 4 << 61;
        clut.load(&mem, tex0, 0);
        mem.write(psm::CT32, 0x100, 1, 0, 0, 0x22);
        clut.load(&mem, tex0, 0);
        assert_eq!(clut.entry(psm::CT32, 0, 0, Texa::new(0)), 0x11);
        clut.load(&mem, tex0 & !(7 << 61) | 1 << 61, 0);
        assert_eq!(clut.entry(psm::CT32, 0, 0, Texa::new(0)), 0x22);
    }

    #[test]
    fn four_bit_clut_with_offset() {
        let mut mem = LocalMemory::default();
        mem.write(psm::CT16, 0x100, 1, 1, 1, 0x801F);
        let mut clut = Clut::default();
        clut.load(&mem, u64::from(psm::T4) << 20 | 0x100 << 37 | u64::from(psm::CT16) << 51 | 3 << 56 | 1 << 61, 0);
        assert_eq!(clut.entry(psm::CT16, 3, 9, Texa::new(0x80 << 32)), 0x8000_00F8);
    }

    #[test]
    fn sixteen_bit_alpha_comes_from_texa() {
        let texa = Texa::new(0x40 | 1 << 15 | 0x80 << 32);
        assert_eq!(texa.rgb16(0x8000), 0x8000_0000);
        assert_eq!(texa.rgb16(0x0000), 0);
        assert_eq!(texa.rgb16(0x0001), 0x4000_0008);
        assert_eq!(texa.rgb24(0x12_3456), 0x4012_3456);
    }

    #[test]
    fn repeat_wraps_and_clamp_stops_at_the_edge() {
        let mut mem = LocalMemory::default();
        mem.write(psm::CT32, 0, 1, 0, 0, 0xFF00_00FF);
        mem.write(psm::CT32, 0, 1, 3, 0, 0xFF00_FF00);
        let clut = Clut::default();
        let repeat = Texture::new(tex0(psm::CT32, 2, 2) | 1 << 35, 0, 0, 0, &clut, 1.0);
        assert_eq!(repeat.shade(&mem, 4.5, 0.5, 0), 0xFF00_00FF);
        let clamp = Texture::new(tex0(psm::CT32, 2, 2) | 1 << 35, 0, 1, 0, &clut, 1.0);
        assert_eq!(clamp.shade(&mem, 9.0, 0.5, 0), 0xFF00_FF00);
    }

    #[test]
    fn modulate_scales_by_the_vertex_colour() {
        let mut mem = LocalMemory::default();
        mem.write(psm::CT32, 0, 1, 0, 0, 0x80FF_8040);
        let clut = Clut::default();
        let t = Texture::new(tex0(psm::CT32, 0, 0), 0, 0, 0, &clut, 1.0);
        assert_eq!(t.shade(&mem, 0.0, 0.0, 0x8040_2080), 0x807F_2040);
    }

    #[test]
    fn bilinear_blends_neighbours() {
        let mut mem = LocalMemory::default();
        mem.write(psm::CT32, 0, 1, 0, 0, 0);
        mem.write(psm::CT32, 0, 1, 1, 0, 0xFF);
        let clut = Clut::default();
        let t = Texture::new(tex0(psm::CT32, 1, 0) | 1 << 35, 1 << 5, 1, 0, &clut, 1.0);
        assert_eq!(t.shade(&mem, 1.0, 0.5, 0) & 0xFF, 0x7F);
    }
}
