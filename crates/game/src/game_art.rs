//! The game's own menu font and sprites, read from its memory once it has
//! loaded them, so the PC Options menu can draw with the game's art.

use runtime::mem::Memory;
use std::sync::{Arc, OnceLock};

/// Where the game keeps a pointer to its font file.
const FONT_PTR: u32 = 0x0035_C540;
/// The base its menu sprites' data offsets count from.
const SPRITE_BASE_PTR: u32 = 0x0035_C500;
/// Pointers to the menu sprites' headers: `i16` width and height, then the
/// pixel and CLUT offsets.
const SPRITE_TABLE: u32 = 0x01AD_E610;

const CLUT_OFFSET: u32 = 0x400;
/// Narrow glyphs: 16 × 24 cells, of which the game shows the left 12 columns.
const NARROW_OFFSET: u32 = 0xB_1B00;
const NARROW_STRIDE: u32 = 16;
pub const GLYPH_W: u32 = 12;
pub const GLYPH_H: u32 = 24;
const NARROW_COUNT: u32 = 77;

/// How often the loader looks, in vblanks.
const POLL_INTERVAL: u32 = 30;

/// Straight-alpha RGBA pixels.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[u8; 4]>,
}

impl Image {
    pub fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.pixels[(y * self.width + x) as usize]
    }
}

/// The menu sprites the PC Options menu uses, by index in the game's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sprite {
    /// Title plate: 48-pixel end caps around a stretchable middle.
    Banner = 4,
    /// Eight 32 × 32 frames of the spinning cursor, on the row at y = 32.
    Cursor = 7,
    /// ○ × △ □ along the top and the d-pad prompts below, 24 × 24 each.
    Buttons = 41,
    /// `ON` over `OFF`, 64 × 32 each.
    OnOff = 52,
    /// Footer words in 16-pixel rows: OK, CANCEL, SELECT, …
    Labels = 53,
    /// The gauge's sixteen 8-pixel lit segments.
    GaugeLit = 58,
    /// `MIN`, the unlit gauge, `MAX`.
    Gauge = 59,
}

const SPRITES: [Sprite; 7] =
    [Sprite::Banner, Sprite::Cursor, Sprite::Buttons, Sprite::OnOff, Sprite::Labels, Sprite::GaugeLit, Sprite::Gauge];

pub struct GameArt {
    glyphs: Vec<Image>,
    sprites: Vec<Image>,
}

impl GameArt {
    /// The glyph for `ch`, if the game's narrow font has one.
    pub fn glyph(&self, ch: char) -> Option<&Image> {
        glyph_index(ch).map(|i| &self.glyphs[i])
    }

    pub fn sprite(&self, sprite: Sprite) -> &Image {
        &self.sprites[SPRITES.iter().position(|&s| s == sprite).expect("every sprite is decoded")]
    }

    /// Reads the font and sprites, or `None` while they are not in memory.
    pub fn read(mem: &Memory) -> Option<GameArt> {
        let font = mem.read32(FONT_PTR);
        if font == 0 {
            return None;
        }
        let font_clut = clut(mem, font.checked_add(CLUT_OFFSET)?)?;
        if font_clut[1][3] != 0xFF {
            return None;
        }
        let glyphs = (0..NARROW_COUNT)
            .map(|i| {
                let at = font + NARROW_OFFSET + i * NARROW_STRIDE * GLYPH_H;
                let data = mem.slice(at, (NARROW_STRIDE * GLYPH_H) as usize)?;
                let pixels = (0..GLYPH_H)
                    .flat_map(|y| (0..GLYPH_W).map(move |x| (x, y)))
                    .map(|(x, y)| font_clut[usize::from(data[(y * NARROW_STRIDE + x) as usize])])
                    .collect();
                Some(Image { width: GLYPH_W, height: GLYPH_H, pixels })
            })
            .collect::<Option<Vec<_>>>()?;

        let base = mem.read32(SPRITE_BASE_PTR);
        let sprites = SPRITES
            .iter()
            .map(|&s| sprite(mem, base, mem.read32(SPRITE_TABLE + s as u32 * 4)))
            .collect::<Option<Vec<_>>>()?;
        Some(GameArt { glyphs, sprites })
    }

    fn same_as(&self, other: &GameArt) -> bool {
        let (mine, theirs) = (self.glyphs.iter().chain(&self.sprites), other.glyphs.iter().chain(&other.sprites));
        mine.zip(theirs).all(|(a, b)| a.pixels == b.pixels)
    }
}

/// An 8-bit image's 256-colour CLUT, stored in the GS's CSM1 order, as RGBA
/// with the PS2's 0x80 = opaque alpha widened.
fn csm1_index(i: usize) -> usize {
    (i & !0x18) | ((i & 8) << 1) | ((i & 0x10) >> 1)
}
fn clut(mem: &Memory, at: u32) -> Option<Vec<[u8; 4]>> {
    let data = mem.slice(at, 1024)?;
    Some(
        (0..256)
            .map(|i| {
                let j = csm1_index(i);
                let [r, g, b, a] = data[j * 4..j * 4 + 4].try_into().unwrap();
                [r, g, b, (u16::from(a) * 2).min(255) as u8]
            })
            .collect(),
    )
}

fn sprite(mem: &Memory, base: u32, header: u32) -> Option<Image> {
    let (width, height) = (mem.read16(header) as i16, mem.read16(header + 2) as i16);
    if !(1..=512).contains(&width) || !(1..=512).contains(&height) {
        return None;
    }
    let (width, height) = (width as u32, height as u32);
    let palette = clut(mem, base.wrapping_add(mem.read32(header + 8)))?;
    let data = mem.slice(base.wrapping_add(mem.read32(header + 4)), (width * height) as usize)?;
    if data.iter().all(|&i| i == 0) {
        return None;
    }
    Some(Image { width, height, pixels: data.iter().map(|&i| palette[usize::from(i)]).collect() })
}

/// The game's text routine's order for its narrow glyphs.
fn glyph_index(ch: char) -> Option<usize> {
    const PUNCTUATION: &str = ".,()!?'\"-:&%[]/";
    match ch {
        '0'..='9' => Some(ch as usize - '0' as usize),
        'A'..='Z' => Some(ch as usize - 'A' as usize + 10),
        'a'..='z' => Some(ch as usize - 'a' as usize + 36),
        _ => PUNCTUATION.find(ch).map(|i| 62 + i),
    }
}

/// Fills a shared slot with the game's art once it has loaded and settled.
pub struct ArtLoader {
    slot: Arc<OnceLock<GameArt>>,
    wait: u32,
    candidate: Option<GameArt>,
}

impl ArtLoader {
    pub fn new(slot: Arc<OnceLock<GameArt>>) -> Self {
        ArtLoader { slot, wait: 0, candidate: None }
    }

    /// Called every vblank. Takes the art once two reads a poll apart agree,
    /// so a file still being unpacked is not taken half done.
    pub fn poll(&mut self, mem: &Memory) {
        if self.slot.get().is_some() {
            return;
        }
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        self.wait = POLL_INTERVAL;
        let art = GameArt::read(mem);
        match (art, self.candidate.take()) {
            (Some(art), Some(before)) if art.same_as(&before) => {
                let _ = self.slot.set(art);
            }
            (art, _) => self.candidate = art,
        }
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;

    pub const FONT: u32 = 0x0100_0000;
    const BASE: u32 = 0x0120_0000;
    const HEADERS: u32 = 0x0110_0000;

    /// Memory holding a small font and sprites laid out as the game keeps them.
    pub fn fake_game() -> Memory {
        let mut mem = Memory::new();
        mem.write_bytes(FONT_PTR, &FONT.to_le_bytes());
        let grey: Vec<u8> = (0..=255u8).flat_map(|i| [i, i, i, if i == 0 { 0 } else { 0x80 }]).collect();
        mem.write_bytes(FONT + CLUT_OFFSET, &grey);
        // 'A' gets a lit pixel at (2, 3), and the unseen right columns ink.
        let a = FONT + NARROW_OFFSET + 10 * NARROW_STRIDE * GLYPH_H;
        mem.write_bytes(a + 3 * NARROW_STRIDE + 2, &[200]);
        mem.write_bytes(a + 3 * NARROW_STRIDE + 13, &[255]);

        mem.write_bytes(SPRITE_BASE_PTR, &BASE.to_le_bytes());
        for (n, s) in SPRITES.iter().enumerate() {
            let header = HEADERS + n as u32 * 16;
            let (pixels, palette) = (n as u32 * 0x1000, n as u32 * 0x1000 + 0x800);
            mem.write_bytes(SPRITE_TABLE + *s as u32 * 4, &header.to_le_bytes());
            mem.write_bytes(header, &[4, 0, 2, 0]);
            mem.write_bytes(header + 4, &pixels.to_le_bytes());
            mem.write_bytes(header + 8, &palette.to_le_bytes());
            mem.write_bytes(BASE + pixels, &[0, 8, 16, 1, 1, 1, 1, 1]);
            mem.write_bytes(BASE + palette + 8 * 4, &[10, 20, 30, 0x40]);
            mem.write_bytes(BASE + palette + 16 * 4, &[1, 2, 3, 0x80]);
        }
        mem
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;

    #[test]
    fn decodes_glyphs_and_sprites() {
        let art = GameArt::read(&fake_game()).expect("art");
        let a = art.glyph('A').unwrap();
        assert_eq!((a.width, a.height), (12, 24));
        // Through the CSM1 order index 200 shows entry 208.
        assert_eq!(a.at(2, 3), [208, 208, 208, 255]);
        assert_eq!(a.pixels.iter().filter(|p| p[3] != 0).count(), 1, "only the shown columns are kept");
        assert!(art.glyph('+').is_none());
        assert!(art.glyph('/').is_some());

        let banner = art.sprite(Sprite::Banner);
        assert_eq!((banner.width, banner.height), (4, 2));
        // Index 8 reads CLUT entry 16 and index 16 entry 8: the CSM1 order.
        assert_eq!(banner.at(1, 0), [1, 2, 3, 255]);
        assert_eq!(banner.at(2, 0), [10, 20, 30, 0x80]);
    }

    #[test]
    fn nothing_before_the_game_loads_it() {
        assert!(GameArt::read(&Memory::new()).is_none());
    }

    #[test]
    fn loader_waits_for_two_matching_reads() {
        let slot = Arc::new(OnceLock::new());
        let mut loader = ArtLoader::new(slot.clone());
        let mut mem = fake_game();
        loader.poll(&mem);
        assert!(slot.get().is_none());
        mem.write_bytes(FONT + NARROW_OFFSET, &[9]);
        (0..=POLL_INTERVAL).for_each(|_| loader.poll(&mem));
        assert!(slot.get().is_none(), "the font changed between the reads");
        (0..=POLL_INTERVAL).for_each(|_| loader.poll(&mem));
        assert!(slot.get().is_some());
    }

    #[test]
    fn glyph_order_matches_the_game() {
        assert_eq!(glyph_index('0'), Some(0));
        assert_eq!(glyph_index('Z'), Some(35));
        assert_eq!(glyph_index('z'), Some(61));
        assert_eq!(glyph_index('.'), Some(62));
        assert_eq!(glyph_index('/'), Some(76));
        assert_eq!(glyph_index(' '), None);
    }
}
