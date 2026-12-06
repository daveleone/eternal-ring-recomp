//! Texture sampling and the CLUT buffer.

use super::memory::{self, LocalMemory, Swizzle, psm};

/// The GS's CLUT buffer: 512 halfwords. A 32-bit entry keeps its low half in
/// the first 256 and its high half in the second.
#[derive(Clone)]
pub struct Clut {
    halves: [u16; 512],
    cbp: [u32; 2],
    /// The halves put together as 32-bit entries.
    colours: [u32; 256],
    /// Per-16-entry content hashes for 32-bit `colours` and 16-bit `halves`.
    colour_hashes: [u64; 16],
    half_hashes: [u64; 32],
}

fn hash_u32_block(slice: &[u32]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &v in slice {
        h ^= u64::from(v);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^ (h >> 33)
}

fn hash_u16_block(slice: &[u16]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for &v in slice {
        h ^= u64::from(v);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^ (h >> 33)
}

impl Default for Clut {
    fn default() -> Self {
        let zero32 = hash_u32_block(&[0u32; 16]);
        let zero16 = hash_u16_block(&[0u16; 16]);
        Clut {
            halves: [0; 512],
            cbp: [u32::MAX; 2],
            colours: [0; 256],
            colour_hashes: [zero32; 16],
            half_hashes: [zero16; 32],
        }
    }
}

fn indexed(psm: u32) -> bool {
    psm & 7 >= 3
}

impl Clut {
    /// Whether a TEX0 or TEX2 write with this value loads entries.
    pub fn loads(&self, tex0: u64) -> bool {
        let cbp = (tex0 >> 37) as u32 & 0x3FFF;
        indexed((tex0 >> 20) as u32 & 0x3F)
            && match tex0 >> 61 {
                1..=3 => true,
                n @ (4 | 5) => self.cbp[n as usize - 4] != cbp,
                _ => false,
            }
    }

    /// The pages a load for this TEX0 reads.
    pub fn pages(tex0: u64, texclut: u64) -> (u32, u32) {
        let cbp = (tex0 >> 37) as u32 & 0x3FFF;
        if tex0 & (1 << 55) != 0 {
            let (cbw, cou, cov) = (texclut as u32 & 0x3F, (texclut >> 6) as u32 & 0x3F, (texclut >> 12) as u32 & 0x3FF);
            memory::pages(psm::CT16, cbp, cbw, cou * 16 + 256, cov + 1)
        } else {
            let format = (tex0 >> 20) as u32 & 0x3F;
            let (w, h) = if format & 7 == 3 { (16, 16) } else { (8, 2) };
            memory::pages((tex0 >> 51) as u32 & 0xF, cbp, 1, w, h)
        }
    }

    /// Updates CBP0/CBP1 tracking for CLD modes 2..=5 without reloading entries.
    #[inline]
    pub fn update_cbp(&mut self, tex0: u64) {
        if let n @ 2..=5 = tex0 >> 61 {
            let cbp = (tex0 >> 37) as u32 & 0x3FFF;
            self.cbp[(n as usize - 2) % 2] = cbp;
        }
    }

    /// Loads what a TEX0 or TEX2 write asks for. A non-indexed format loads
    /// nothing and leaves CBP0/CBP1 alone.
    pub fn load(&mut self, mem: &LocalMemory, tex0: u64, texclut: u64) {
        let format = (tex0 >> 20) as u32 & 0x3F;
        if !indexed(format) {
            return;
        }
        let load = self.loads(tex0);
        self.update_cbp(tex0);
        if !load {
            return;
        }
        let cbp = (tex0 >> 37) as u32 & 0x3FFF;
        let cpsm = (tex0 >> 51) as u32 & 0xF;
        let csa = (tex0 >> 56) as u32 & 0x1F;
        let csm2 = tex0 & (1 << 55) != 0;
        let entries = if format & 7 == 3 { 256 } else { 16 };
        if csm2 {
            let (cbw, cou, cov) = (texclut as u32 & 0x3F, (texclut >> 6) as u32 & 0x3F, (texclut >> 12) as u32 & 0x3FF);
            let sw = Swizzle::new(psm::CT16, cbp, cbw);
            for i in 0..entries {
                let value = sw.read(mem, cou * 16 + i, cov);
                self.halves[(csa * 16 + i) as usize & 0x1FF] = value as u16;
            }
        } else {
            let sw = Swizzle::new(cpsm, cbp, 1);
            if cpsm == psm::CT32 {
                if entries == 256 {
                    for i in 0..256u32 {
                        // Entries 8-15 and 16-23 of each 32 trade places in memory.
                        let p = i & !0x18 | (i & 8) << 1 | (i & 0x10) >> 1;
                        let value = sw.read(mem, p & 15, p >> 4);
                        let k = (csa * 16 + i) as usize & 0xFF;
                        self.halves[k] = value as u16;
                        self.halves[k + 256] = (value >> 16) as u16;
                    }
                } else {
                    for i in 0..16u32 {
                        let value = sw.read(mem, i & 7, i >> 3);
                        let k = (csa * 16 + i) as usize & 0xFF;
                        self.halves[k] = value as u16;
                        self.halves[k + 256] = (value >> 16) as u16;
                    }
                }
            } else if entries == 256 {
                for i in 0..256u32 {
                    let p = i & !0x18 | (i & 8) << 1 | (i & 0x10) >> 1;
                    let value = sw.read(mem, p & 15, p >> 4);
                    self.halves[(csa * 16 + i) as usize & 0x1FF] = value as u16;
                }
            } else {
                for i in 0..16u32 {
                    let value = sw.read(mem, i & 7, i >> 3);
                    self.halves[(csa * 16 + i) as usize & 0x1FF] = value as u16;
                }
            }
        }
        let blocks = entries / 16;
        for blk in 0..blocks {
            if cpsm == psm::CT32 && !csm2 {
                let b = ((csa + blk) & 15) as usize;
                self.rehash_half_block(b);
                self.rehash_half_block(b + 16);
                self.rehash_colour_block(b);
            } else {
                let b = ((csa + blk) & 31) as usize;
                self.rehash_half_block(b);
                self.rehash_colour_block(b & 15);
            }
        }
    }

    fn rehash_half_block(&mut self, block: usize) {
        let start = block * 16;
        self.half_hashes[block] = hash_u16_block(&self.halves[start..start + 16]);
    }

    fn rehash_colour_block(&mut self, block: usize) {
        let start = block * 16;
        for i in 0..16 {
            let k = start + i;
            self.colours[k] = u32::from(self.halves[k]) | u32::from(self.halves[k + 256]) << 16;
        }
        self.colour_hashes[block] = hash_u32_block(&self.colours[start..start + 16]);
    }

    /// Content hash of the 16 (`!is_8bit`) or 256 (`is_8bit`) CLUT entries at
    /// `csa_blocks * 16`, so reloading identical palette bytes keeps texture
    /// cache keys stable.
    pub fn content_hash(&self, cpsm: u32, csa_blocks: u32, is_8bit: bool) -> u64 {
        if cpsm == psm::CT32 {
            if !is_8bit {
                return self.colour_hashes[(csa_blocks & 15) as usize];
            }
            let mut h = 0x517C_C1B7_2722_0A95u64;
            for i in 0..16 {
                h = (h ^ self.colour_hashes[((csa_blocks + i) & 15) as usize])
                    .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    .rotate_left(17);
            }
            h
        } else {
            if !is_8bit {
                return self.half_hashes[(csa_blocks & 31) as usize];
            }
            let mut h = 0x9E37_79B9_7F4A_7C15u64;
            for i in 0..16 {
                h = (h ^ self.half_hashes[((csa_blocks + i) & 31) as usize])
                    .wrapping_mul(0x517C_C1B7_2722_0A95)
                    .rotate_left(17);
            }
            h
        }
    }

    pub fn colour32(&self, index: usize) -> u32 {
        self.colours[index & 0xFF]
    }

    pub fn half16(&self, index: usize) -> u16 {
        self.halves[index & 0x1FF]
    }

    #[cfg(test)]
    fn entry(&self, cpsm: u32, csa: u32, index: u32, texa: Texa) -> u32 {
        let k = (csa * 16 + index) as usize;
        if cpsm == psm::CT32 { self.colours[k & 0xFF] } else { texa.rgb16(u32::from(self.halves[k & 0x1FF])) }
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

    pub fn rgb24(self, value: u32) -> u32 {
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
    #[inline(always)]
    fn apply(self, i: i32) -> u32 {
        (match self.mode {
            0 => i & (self.size - 1),
            1 => i.clamp(0, self.size - 1),
            2 => i.clamp(self.min, self.max),
            _ => (i & self.min) | self.max,
        }) as u32
    }
}

/// How a texel's stored value becomes RGBA8.
#[derive(Clone, Copy)]
enum Format {
    Clut32,
    Clut16,
    Rgba32,
    Rgb24,
    Rgb16,
}

#[derive(Clone)]
pub struct Texture {
    at: Swizzle,
    format: Format,
    pub width: f32,
    pub height: f32,
    wrap: [Wrap; 2],
    bilinear: bool,
    function: u32,
    rgb_only: bool,
    texa: Texa,
    /// The CLUT offset, in entries.
    csa: u32,
}

impl Texture {
    /// `q` picks the filter: magnification or minification.
    pub fn new(tex0: u64, tex1: u64, clamp: u64, texa: u64, q: f32) -> Self {
        let (tw, th) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
        let (width, height) = (1i32 << tw.min(10), 1i32 << th.min(10));
        let wrap = |mode: u64, min: u64, max: u64, size: i32| Wrap {
            mode: mode as u32 & 3,
            size,
            min: min as i32 & 0x3FF,
            max: max as i32 & 0x3FF,
        };
        let mag = tex1 & (1 << 5) != 0;
        let min = matches!((tex1 >> 6) & 7, 1 | 3 | 5);
        let bilinear = if mag == min {
            mag
        } else {
            let k = f32::from(((tex1 >> 32) as i16) << 4 >> 4) / 16.0;
            let lod = if tex1 & 1 != 0 { k } else { (1.0 / q.abs()).log2() * (1 << ((tex1 >> 19) & 3)) as f32 + k };
            if lod > 0.0 { min } else { mag }
        };
        let psm = (tex0 >> 20) as u32 & 0x3F;
        let format = match psm::bits(psm) {
            _ if indexed(psm) && (tex0 >> 51) as u32 & 0xF == psm::CT32 => Format::Clut32,
            _ if indexed(psm) => Format::Clut16,
            24 => Format::Rgb24,
            16 => Format::Rgb16,
            _ => Format::Rgba32,
        };
        Texture {
            at: Swizzle::new((tex0 >> 20) as u32 & 0x3F, tex0 as u32 & 0x3FFF, (tex0 >> 14) as u32 & 0x3F),
            format,
            width: width as f32,
            height: height as f32,
            wrap: [wrap(clamp, clamp >> 4, clamp >> 14, width), wrap(clamp >> 2, clamp >> 24, clamp >> 34, height)],
            bilinear,
            function: (tex0 >> 35) as u32 & 3,
            rgb_only: tex0 & (1 << 34) == 0,
            texa: Texa::new(texa),
            csa: ((tex0 >> 56) as u32 & 0x1F) * 16,
        }
    }

    /// The colour at `(u, v)` in texels, through the texture function.
    #[inline(always)]
    pub fn shade(&self, mem: &LocalMemory, clut: &Clut, u: f32, v: f32, colour: u32) -> u32 {
        let texel = if self.bilinear {
            self.bilinear(mem, clut, u - 0.5, v - 0.5)
        } else {
            self.texel(mem, clut, floor(u) as i32, floor(v) as i32)
        };
        self.function(texel, colour)
    }

    #[inline(always)]
    fn bilinear(&self, mem: &LocalMemory, clut: &Clut, u: f32, v: f32) -> u32 {
        let (u0, v0) = (floor(u), floor(v));
        let (fu, fv) = (((u - u0) * 16.0) as u32, ((v - v0) * 16.0) as u32);
        let (x, y) = (u0 as i32, v0 as i32);
        let (x0, x1) = (self.wrap[0].apply(x), self.wrap[0].apply(x + 1));
        let (y0, y1) = (self.wrap[1].apply(y), self.wrap[1].apply(y + 1));
        let [a, b, c, d] =
            [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| lanes(self.colour(clut, self.at.read(mem, x, y))));
        let (fu, fv) = (u64::from(fu), u64::from(fv));
        let top = a * (16 - fu) + b * fu;
        let bottom = c * (16 - fu) + d * fu;
        let m = ((top * (16 - fv) + bottom * fv) >> 8) & 0x00FF_00FF_00FF_00FF;
        (m & 0xFF | (m >> 8) & 0xFF00 | (m >> 16) & 0xFF_0000 | (m >> 24) & 0xFF00_0000) as u32
    }

    fn texel(&self, mem: &LocalMemory, clut: &Clut, u: i32, v: i32) -> u32 {
        self.colour(clut, self.at.read(mem, self.wrap[0].apply(u), self.wrap[1].apply(v)))
    }

    #[inline(always)]
    fn colour(&self, clut: &Clut, value: u32) -> u32 {
        let k = (self.csa + value) as usize;
        match self.format {
            Format::Clut32 => clut.colours[k & 0xFF],
            Format::Clut16 => self.texa.rgb16(u32::from(clut.halves[k & 0x1FF])),
            Format::Rgba32 => value,
            Format::Rgb24 => self.texa.rgb24(value),
            Format::Rgb16 => self.texa.rgb16(value),
        }
    }

    #[inline(always)]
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

/// `f32::floor`, which is a library call without SSE4.1.
#[inline(always)]
fn floor(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        let t = x as i32 as f32;
        if t > x { t - 1.0 } else { t }
    } else {
        x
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
        let mem = LocalMemory::default();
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
        let mem = LocalMemory::default();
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
        let mem = LocalMemory::default();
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
        let mem = LocalMemory::default();
        mem.write(psm::CT32, 0, 1, 0, 0, 0xFF00_00FF);
        mem.write(psm::CT32, 0, 1, 3, 0, 0xFF00_FF00);
        let clut = Clut::default();
        let repeat = Texture::new(tex0(psm::CT32, 2, 2) | 1 << 35, 0, 0, 0, 1.0);
        assert_eq!(repeat.shade(&mem, &clut, 4.5, 0.5, 0), 0xFF00_00FF);
        let clamp = Texture::new(tex0(psm::CT32, 2, 2) | 1 << 35, 0, 1, 0, 1.0);
        assert_eq!(clamp.shade(&mem, &clut, 9.0, 0.5, 0), 0xFF00_FF00);
    }

    #[test]
    fn modulate_scales_by_the_vertex_colour() {
        let mem = LocalMemory::default();
        mem.write(psm::CT32, 0, 1, 0, 0, 0x80FF_8040);
        let clut = Clut::default();
        let t = Texture::new(tex0(psm::CT32, 0, 0), 0, 0, 0, 1.0);
        assert_eq!(t.shade(&mem, &clut, 0.0, 0.0, 0x8040_2080), 0x807F_2040);
    }

    #[test]
    fn clut_pages_stay_within_last_vram_page() {
        let t8_clut = u64::from(psm::T8) << 20 | 16380 << 37 | u64::from(psm::CT32) << 51 | 1 << 61;
        assert_eq!(Clut::pages(t8_clut, 0), (511, 1));
        let t4_clut = u64::from(psm::T4) << 20 | 16383 << 37 | u64::from(psm::CT32) << 51 | 1 << 61;
        assert_eq!(Clut::pages(t4_clut, 0), (511, 1));
    }

    #[test]
    fn bilinear_blends_neighbours() {
        let mem = LocalMemory::default();
        mem.write(psm::CT32, 0, 1, 0, 0, 0);
        mem.write(psm::CT32, 0, 1, 1, 0, 0xFF);
        let clut = Clut::default();
        let t = Texture::new(tex0(psm::CT32, 1, 0) | 1 << 35, 1 << 5, 1, 0, 1.0);
        assert_eq!(t.shade(&mem, &clut, 1.0, 0.5, 0) & 0xFF, 0x7F);
    }
}
