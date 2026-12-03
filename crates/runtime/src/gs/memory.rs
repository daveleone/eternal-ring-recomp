//! GS local memory: 4 MB, addressed as pixels of a storage format (PSM).
//!
//! Pixels are not stored row by row. Memory is cut into 8 KB pages, a page
//! into 32 blocks of 256 bytes, a block into 4 columns of 64 bytes, and each
//! level orders its parts in a way that depends on the format. A buffer is a
//! base block (`bp`) and a width (`bw`) in units of 64 pixels; its pages
//! follow each other left to right, `bw` to a row (half as many for 8- and
//! 4-bit formats, whose pages are 128 pixels wide).

pub mod psm {
    pub const CT32: u32 = 0x00;
    pub const CT24: u32 = 0x01;
    pub const CT16: u32 = 0x02;
    pub const CT16S: u32 = 0x0A;
    pub const T8: u32 = 0x13;
    pub const T4: u32 = 0x14;
    pub const T8H: u32 = 0x1B;
    pub const T4HL: u32 = 0x24;
    pub const T4HH: u32 = 0x2C;
    pub const Z32: u32 = 0x30;
    pub const Z24: u32 = 0x31;
    pub const Z16: u32 = 0x32;
    pub const Z16S: u32 = 0x3A;

    pub fn name(psm: u32) -> &'static str {
        match psm {
            CT32 => "PSMCT32",
            CT24 => "PSMCT24",
            CT16 => "PSMCT16",
            CT16S => "PSMCT16S",
            T8 => "PSMT8",
            T4 => "PSMT4",
            T8H => "PSMT8H",
            T4HL => "PSMT4HL",
            T4HH => "PSMT4HH",
            Z32 => "PSMZ32",
            Z24 => "PSMZ24",
            Z16 => "PSMZ16",
            Z16S => "PSMZ16S",
            _ => "unknown PSM",
        }
    }

    /// Bits per pixel as stored, and as sent in a transfer; 0 for no such format.
    pub fn bits(psm: u32) -> u32 {
        match psm {
            CT32 | Z32 => 32,
            CT24 | Z24 => 24,
            CT16 | CT16S | Z16 | Z16S => 16,
            T8 | T8H => 8,
            T4 | T4HL | T4HH => 4,
            _ => 0,
        }
    }
}

pub const BYTES: usize = 4 << 20;
const WORDS: usize = BYTES / 4;
const BLOCKS: u32 = (BYTES / 256) as u32;
/// Depth formats swap the page's halves and quarters of blocks.
const Z_BLOCK_XOR: u32 = 0x18;

/// Block order in a page of a 32-bit or 8-bit format: 8 blocks across, 4 down.
fn block32(bx: u32, by: u32) -> u32 {
    (bx & 1) | (by & 1) << 1 | (bx & 2) << 1 | (by & 2) << 2 | (bx & 4) << 2
}

/// Block order in a page of PSMCT16 or a 4-bit format: 4 blocks across, 8 down.
fn block16(bx: u32, by: u32) -> u32 {
    (by & 1) | (bx & 1) << 1 | (by & 2) << 1 | (bx & 2) << 2 | (by & 4) << 2
}

fn block16s(bx: u32, by: u32) -> u32 {
    (by & 1) | (bx & 1) << 1 | (by & 4) | (by & 2) << 2 | (bx & 2) << 3
}

/// Word of a pixel in an 8x8 block: two rows to a column.
fn column32(x: u32, y: u32) -> u32 {
    (y >> 1) << 4 | (x >> 1) << 2 | (y & 1) << 1 | (x & 1)
}

/// Halfword of a pixel in a 16x8 block: a word holds pixels `x` and `x + 8`.
fn column16(x: u32, y: u32) -> u32 {
    (y >> 1) << 5 | ((x & 7) >> 1) << 3 | (y & 1) << 2 | (x & 1) << 1 | (x >> 3)
}

/// Word in a column and lane in the word of a pixel of an 8- or 4-bit block,
/// whose columns are 4 rows high. Rows 2-3 of even columns and 0-1 of odd
/// ones swap the halves of their 8-pixel groups.
fn column_low(x: u32, y: u32) -> (u32, u32) {
    let row = y & 3;
    let swap = ((y >> 2) ^ (row >> 1)) & 1;
    let xs = (x & 7) ^ (swap << 2);
    let word = (xs >> 1) << 2 | (row & 1) << 1 | (xs & 1);
    (word, (x >> 3) << 1 | (row >> 1))
}

/// Byte of a pixel in a 16x16 block.
fn column8(x: u32, y: u32) -> u32 {
    let (word, lane) = column_low(x, y);
    (y >> 2) << 6 | word << 2 | lane
}

/// Nibble of a pixel in a 32x16 block.
fn column4(x: u32, y: u32) -> u32 {
    let (word, lane) = column_low(x, y);
    (y >> 2) << 7 | word << 3 | lane
}

/// Where a pixel is: the word, and the bit its value starts at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    word: usize,
    shift: u32,
}

fn place(psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> Place {
    let z = if psm & 0x30 == 0x30 { Z_BLOCK_XOR } else { 0 };
    let block = |page: u32, in_page: u32| ((bp + page * 32 + in_page) ^ z) % BLOCKS;
    match psm {
        psm::CT16 | psm::Z16 | psm::CT16S | psm::Z16S => {
            let order = if matches!(psm, psm::CT16 | psm::Z16) { block16 } else { block16s };
            let b = block((y >> 6) * bw + (x >> 6), order((x >> 4) & 3, (y >> 3) & 7));
            let half = b * 128 + column16(x & 15, y & 7);
            Place { word: (half >> 1) as usize, shift: (half & 1) * 16 }
        }
        psm::T8 => {
            let b = block((y >> 6) * (bw >> 1) + (x >> 7), block32((x >> 4) & 7, (y >> 4) & 3));
            let byte = b * 256 + column8(x & 15, y & 15);
            Place { word: (byte >> 2) as usize, shift: (byte & 3) * 8 }
        }
        psm::T4 => {
            let b = block((y >> 7) * (bw >> 1) + (x >> 7), block16((x >> 5) & 3, (y >> 4) & 7));
            let nibble = b * 512 + column4(x & 31, y & 15);
            Place { word: (nibble >> 3) as usize, shift: (nibble & 7) * 4 }
        }
        // The 32-bit layout, also for the formats that live in part of its words.
        _ => {
            let b = block((y >> 5) * bw + (x >> 6), block32((x >> 3) & 7, (y >> 3) & 3));
            let shift = match psm {
                psm::T8H => 24,
                psm::T4HL => 24,
                psm::T4HH => 28,
                _ => 0,
            };
            Place { word: (b * 64 + column32(x & 7, y & 7)) as usize, shift }
        }
    }
}

/// Mask of the bits a format stores, before shifting into place.
fn stored_bits(psm: u32) -> u32 {
    match psm::bits(psm) {
        32 => u32::MAX,
        24 => 0x00FF_FFFF,
        16 => 0xFFFF,
        8 => 0xFF,
        _ => 0xF,
    }
}

pub struct LocalMemory {
    words: Box<[u32]>,
}

impl Default for LocalMemory {
    fn default() -> Self {
        LocalMemory { words: vec![0; WORDS].into_boxed_slice() }
    }
}

impl LocalMemory {
    pub fn read(&self, psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> u32 {
        let p = place(psm, bp, bw, x, y);
        (self.words[p.word] >> p.shift) & stored_bits(psm)
    }

    pub fn write(&mut self, psm: u32, bp: u32, bw: u32, x: u32, y: u32, value: u32) {
        let p = place(psm, bp, bw, x, y);
        let mask = stored_bits(psm) << p.shift;
        let word = &mut self.words[p.word];
        *word = (*word & !mask) | ((value << p.shift) & mask);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_are_permutations() {
        let check = |name: &str, w: u32, h: u32, f: &dyn Fn(u32, u32) -> u32| {
            let mut seen: Vec<u32> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| f(x, y)).collect();
            seen.sort_unstable();
            assert_eq!(seen, (0..w * h).collect::<Vec<_>>(), "{name}");
        };
        check("block32", 8, 4, &block32);
        check("block16", 4, 8, &block16);
        check("block16s", 4, 8, &block16s);
        check("column32", 8, 8, &column32);
        check("column16", 16, 8, &column16);
        check("column8", 16, 16, &column8);
        check("column4", 32, 16, &column4);
    }

    /// Rows of the GS manual's tables.
    #[test]
    fn known_positions() {
        let row = |f: fn(u32, u32) -> u32, y: u32, n: u32| (0..n).map(|x| f(x, y)).collect::<Vec<_>>();
        assert_eq!(row(block16s, 2, 4), [8, 10, 24, 26]);
        assert_eq!(row(column32, 1, 8), [2, 3, 6, 7, 10, 11, 14, 15]);
        assert_eq!(row(column16, 0, 16), [0, 2, 8, 10, 16, 18, 24, 26, 1, 3, 9, 11, 17, 19, 25, 27]);
        assert_eq!(row(column8, 2, 8), [33, 37, 49, 53, 1, 5, 17, 21]);
        assert_eq!(row(column8, 4, 8), [96, 100, 112, 116, 64, 68, 80, 84]);
        assert_eq!(row(column4, 2, 8), [65, 73, 97, 105, 1, 9, 33, 41]);
    }

    #[test]
    fn buffers_lay_pages_left_to_right() {
        // 640-pixel PSMCT32 buffer: 10 pages to a row of 32 lines.
        assert_eq!(place(psm::CT32, 0, 10, 64, 0).word, 2048);
        assert_eq!(place(psm::CT32, 0, 10, 0, 32).word, 10 * 2048);
        assert_eq!(place(psm::CT32, 32, 10, 0, 0).word, 2048, "bp counts blocks");
        // PSMT8 pages are 128 pixels wide: bw 4 is two pages.
        assert_eq!(place(psm::T8, 0, 4, 0, 64).word, 2 * 2048);
    }

    #[test]
    fn formats_share_words() {
        let mut m = LocalMemory::default();
        m.write(psm::CT32, 0, 1, 0, 0, 0x1122_3344);
        m.write(psm::T8H, 0, 1, 0, 0, 0xAB);
        assert_eq!(m.read(psm::CT32, 0, 1, 0, 0), 0xAB22_3344);
        m.write(psm::T4HL, 0, 1, 0, 0, 0x5);
        m.write(psm::T4HH, 0, 1, 0, 0, 0xC);
        assert_eq!(m.read(psm::CT32, 0, 1, 0, 0), 0xC522_3344);
        m.write(psm::CT24, 0, 1, 0, 0, 0xFF66_7788);
        assert_eq!(m.read(psm::CT32, 0, 1, 0, 0), 0xC566_7788);
        assert_eq!(m.read(psm::CT24, 0, 1, 0, 0), 0x66_7788);
    }

    #[test]
    fn small_formats_pack_into_words() {
        let mut m = LocalMemory::default();
        m.write(psm::CT16, 0, 1, 0, 0, 0x1234);
        m.write(psm::CT16, 0, 1, 8, 0, 0xABCD);
        assert_eq!(m.read(psm::CT32, 0, 1, 0, 0), 0xABCD_1234);
        m.write(psm::T4, 0, 2, 3, 5, 0x7);
        assert_eq!(m.read(psm::T4, 0, 2, 3, 5), 0x7);
        assert_eq!(m.read(psm::T4, 0, 2, 2, 5), 0);
    }

    #[test]
    fn depth_formats_swap_blocks() {
        assert_eq!(place(psm::Z32, 0, 1, 0, 0).word, 0x18 * 64);
        assert_eq!(place(psm::Z16, 0, 1, 0, 0).word, 0x18 * 64);
    }
}
