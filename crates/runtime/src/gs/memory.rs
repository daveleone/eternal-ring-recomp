//! GS local memory: 4 MB of 8 KB pages, 32 blocks to a page and 4 columns to
//! a block, each level ordered per format. A buffer is a base block and a
//! width in 64-pixel units.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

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

    /// 0 for an unknown format.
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
pub const PAGES: u32 = (BYTES / 8192) as u32;
const WORDS: usize = BYTES / 4;
const BLOCKS: u32 = (BYTES / 256) as u32;
const Z_BLOCK_XOR: u32 = 0x18;

fn block32(bx: u32, by: u32) -> u32 {
    (bx & 1) | (by & 1) << 1 | (bx & 2) << 1 | (by & 2) << 2 | (bx & 4) << 2
}

fn block16(bx: u32, by: u32) -> u32 {
    (by & 1) | (bx & 1) << 1 | (by & 2) << 1 | (bx & 2) << 2 | (by & 4) << 2
}

fn block16s(bx: u32, by: u32) -> u32 {
    (by & 1) | (bx & 1) << 1 | (by & 4) | (by & 2) << 2 | (bx & 2) << 3
}

fn column32(x: u32, y: u32) -> u32 {
    (y >> 1) << 4 | (x >> 1) << 2 | (y & 1) << 1 | (x & 1)
}

/// A word holds pixels `x` and `x + 8`.
fn column16(x: u32, y: u32) -> u32 {
    (y >> 1) << 5 | ((x & 7) >> 1) << 3 | (y & 1) << 2 | (x & 1) << 1 | (x >> 3)
}

/// Rows 2-3 of even columns and 0-1 of odd ones swap the halves of their
/// 8-pixel groups.
fn column_low(x: u32, y: u32) -> (u32, u32) {
    let row = y & 3;
    let swap = ((y >> 2) ^ (row >> 1)) & 1;
    let xs = (x & 7) ^ (swap << 2);
    let word = (xs >> 1) << 2 | (row & 1) << 1 | (xs & 1);
    (word, (x >> 3) << 1 | (row >> 1))
}

fn column8(x: u32, y: u32) -> u32 {
    let (word, lane) = column_low(x, y);
    (y >> 2) << 6 | word << 2 | lane
}

fn column4(x: u32, y: u32) -> u32 {
    let (word, lane) = column_low(x, y);
    (y >> 2) << 7 | word << 3 | lane
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    word: usize,
    shift: u32,
}

/// A pixel's storage unit: a word, or a halfword, byte or nibble in the
/// layouts that pack pixels more tightly.
fn unit(psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> u32 {
    let z = if psm & 0x30 == 0x30 { Z_BLOCK_XOR } else { 0 };
    let block = |page: u32, in_page: u32| ((bp + page * 32 + in_page) ^ z) % BLOCKS;
    match psm {
        psm::CT16 | psm::Z16 | psm::CT16S | psm::Z16S => {
            let order = if matches!(psm, psm::CT16 | psm::Z16) { block16 } else { block16s };
            block((y >> 6) * bw + (x >> 6), order((x >> 4) & 3, (y >> 3) & 7)) * 128 + column16(x & 15, y & 7)
        }
        psm::T8 => {
            block((y >> 6) * (bw >> 1) + (x >> 7), block32((x >> 4) & 7, (y >> 4) & 3)) * 256 + column8(x & 15, y & 15)
        }
        psm::T4 => {
            block((y >> 7) * (bw >> 1) + (x >> 7), block16((x >> 5) & 3, (y >> 4) & 7)) * 512 + column4(x & 31, y & 15)
        }
        // Also T8H, T4HL and T4HH, which live in part of a 32-bit word.
        _ => block((y >> 5) * bw + (x >> 6), block32((x >> 3) & 7, (y >> 3) & 3)) * 64 + column32(x & 7, y & 7),
    }
}

/// log2 of the units in a word.
fn unit_bits(psm: u32) -> u32 {
    match psm {
        psm::CT16 | psm::Z16 | psm::CT16S | psm::Z16S => 1,
        psm::T8 => 2,
        psm::T4 => 3,
        _ => 0,
    }
}

fn fixed_shift(psm: u32) -> u32 {
    match psm {
        psm::T8H | psm::T4HL => 24,
        psm::T4HH => 28,
        _ => 0,
    }
}

fn place(psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> Place {
    let (u, bits) = (unit(psm, bp, bw, x, y), unit_bits(psm));
    Place { word: (u >> bits) as usize, shift: (u & ((1 << bits) - 1)) * (32 >> bits) + fixed_shift(psm) }
}

/// A page's width and height in pixels.
fn page_size(psm: u32) -> (u32, u32) {
    match unit_bits(psm) {
        1 => (64, 64),
        2 => (128, 64),
        3 => (128, 128),
        _ => (64, 32),
    }
}

/// Minimum and maximum in-page block indices (`0..32`) touched by the inclusive
/// pixel rectangle `(x0..=x1, y0..=y1)` within a single page of `psm`.
fn block_range_in_page(psm: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> (u32, u32) {
    match psm {
        psm::CT16 | psm::Z16 => (block16((x0 >> 4) & 3, (y0 >> 3) & 7), block16((x1 >> 4) & 3, (y1 >> 3) & 7)),
        psm::CT16S | psm::Z16S => {
            let (bx0, bx1) = ((x0 >> 4) & 3, (x1 >> 4) & 3);
            let (by0, by1) = ((y0 >> 3) & 7, (y1 >> 3) & 7);
            let (mut lo, mut hi) = (31, 0);
            for by in by0..=by1 {
                lo = lo.min(block16s(bx0, by));
                hi = hi.max(block16s(bx1, by));
            }
            (lo, hi)
        }
        psm::T8 => (block32((x0 >> 4) & 7, (y0 >> 4) & 3), block32((x1 >> 4) & 7, (y1 >> 4) & 3)),
        psm::T4 => (block16((x0 >> 5) & 3, (y0 >> 4) & 7), block16((x1 >> 5) & 3, (y1 >> 4) & 7)),
        _ => (block32((x0 >> 3) & 7, (y0 >> 3) & 3), block32((x1 >> 3) & 7, (y1 >> 3) & 3)),
    }
}

/// The pages a `width` by `height` buffer at block `bp` can touch: the first
/// and how many, rounded out.
pub fn pages(psm: u32, bp: u32, bw: u32, width: u32, height: u32) -> (u32, u32) {
    let (pw, ph) = page_size(psm);
    if width > 0 && height > 0 && width <= pw && height <= ph {
        let (_, max_b) = block_range_in_page(psm, 0, 0, width - 1, height - 1);
        let first_page = bp / 32;
        let last_page = (bp + max_b) / 32;
        return (first_page % PAGES, last_page - first_page + 1);
    }
    let stride = (bw.max(1) * 64).div_ceil(pw);
    // Columns past the buffer's width run on into the next row of pages.
    let past = if width > bw * 64 { width.div_ceil(pw) } else { 0 };
    let unaligned = u32::from(!bp.is_multiple_of(32));
    (bp / 32 % PAGES, height.div_ceil(ph) * stride + past + unaligned)
}

/// The pages a `width` by `height` area at (`x`, `y`) of a buffer can
/// touch, from the first page of its first row to the last of its last.
pub fn area_pages(psm: u32, bp: u32, bw: u32, (x, y): (u32, u32), (width, height): (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 || x + width > bw * 64 || y + height > 2048 {
        return pages(psm, bp, bw, x + width, y + height);
    }
    let (pw, ph) = page_size(psm);
    // As `unit` steps through rows of pages.
    let stride = if pw == 128 { bw >> 1 } else { bw };
    let (x1, y1) = (x + width - 1, y + height - 1);
    let page = |x: u32, y: u32| y / ph * stride + x / pw;
    let (first, last) = (page(x, y), page(x1, y1));
    let (first_min_b, last_max_b) = if x / pw == x1 / pw && y / ph == y1 / ph {
        block_range_in_page(psm, x % pw, y % ph, x1 % pw, y1 % ph)
    } else {
        let fx1 = if x / pw < x1 / pw { pw - 1 } else { x1 % pw };
        let fy1 = if y / ph < y1 / ph { ph - 1 } else { y1 % ph };
        let first_min =
            if stride == 0 && y / ph < y1 / ph { 0 } else { block_range_in_page(psm, x % pw, y % ph, fx1, fy1).0 };
        let lx0 = if x / pw < x1 / pw { 0 } else { x % pw };
        let ly0 = if y / ph < y1 / ph { 0 } else { y % ph };
        let ly1 = if stride == 0 && y / ph < y1 / ph { ph - 1 } else { y1 % ph };
        let last_max = block_range_in_page(psm, lx0, ly0, x1 % pw, ly1).1;
        (first_min, last_max)
    };
    let first_page = (bp + first * 32 + first_min_b) / 32;
    let last_page = (bp + last * 32 + last_max_b) / 32;
    (first_page % PAGES, (last_page - first_page + 1).min(PAGES))
}

fn stored_bits(psm: u32) -> u32 {
    match psm::bits(psm) {
        32 => u32::MAX,
        24 => 0x00FF_FFFF,
        16 => 0xFFFF,
        8 => 0xFF,
        _ => 0xF,
    }
}

/// Atomic words, so that drawing threads can share it: each thread keeps to
/// its own rows, and no two rows share a word, so plain loads and stores do.
pub struct LocalMemory {
    words: Box<[AtomicU32]>,
}

impl Default for LocalMemory {
    fn default() -> Self {
        LocalMemory { words: (0..WORDS).map(|_| AtomicU32::new(0)).collect() }
    }
}

const COORDS: usize = 2048;

/// The layouts split into a row part and a column part that add up to the
/// unit, so a buffer's addresses can come from two tables.
struct Tables {
    rows: Box<[u32]>,
    /// 8- and 4-bit layouts have a second set, for the rows whose columns
    /// swap halves.
    columns: Box<[u32]>,
}

static TABLES: [[OnceLock<Tables>; 64]; 5] = [const { [const { OnceLock::new() }; 64] }; 5];

/// Fast addressing for one buffer, for drawing.
#[derive(Clone, Copy)]
pub struct Swizzle {
    tables: &'static Tables,
    base: u32,
    xor: u32,
    swaps: bool,
    unit_bits: u32,
    shift: u32,
    mask: u32,
}

impl Swizzle {
    pub fn new(psm: u32, bp: u32, bw: u32) -> Self {
        let (index, plain) = match psm {
            psm::CT16 | psm::Z16 => (1, psm::CT16),
            psm::CT16S | psm::Z16S => (2, psm::CT16S),
            psm::T8 => (3, psm::T8),
            psm::T4 => (4, psm::T4),
            _ => (0, psm::CT32),
        };
        let tables = TABLES[index][bw as usize & 63].get_or_init(|| {
            let sets = if index >= 3 { 2 } else { 1 };
            Tables {
                rows: (0..COORDS as u32).map(|y| unit(plain, 0, bw, 0, y)).collect(),
                columns: (0..sets)
                    .flat_map(|set| {
                        (0..COORDS as u32)
                            .map(move |x| unit(plain, 0, bw, x, set * 2).wrapping_sub(unit(plain, 0, bw, 0, set * 2)))
                    })
                    .collect(),
            }
        });
        let bits = unit_bits(psm);
        let per_block = 64 << bits;
        Swizzle {
            tables,
            base: bp * per_block,
            xor: if psm & 0x30 == 0x30 { Z_BLOCK_XOR * per_block } else { 0 },
            swaps: index >= 3,
            unit_bits: bits,
            shift: fixed_shift(psm),
            mask: stored_bits(psm),
        }
    }

    #[inline(always)]
    fn place(&self, x: u32, y: u32) -> Place {
        let (x, y) = (x as usize & (COORDS - 1), y as usize & (COORDS - 1));
        let set = if self.swaps { ((y >> 2) ^ (y >> 1)) & 1 } else { 0 };
        let u = self.base.wrapping_add(self.tables.rows[y]).wrapping_add(self.tables.columns[set * COORDS + x]);
        let u = (u ^ self.xor) & (((WORDS as u32) << self.unit_bits) - 1);
        let bits = self.unit_bits;
        Place { word: (u >> bits) as usize, shift: (u & ((1 << bits) - 1)) * (32 >> bits) + self.shift }
    }

    #[inline(always)]
    pub fn read(&self, mem: &LocalMemory, x: u32, y: u32) -> u32 {
        let p = self.place(x, y);
        (mem.words[p.word].load(Relaxed) >> p.shift) & self.mask
    }

    /// Reads `width` pixels along scanline `y` starting at `x = 0`, passing
    /// each raw stored pixel value to `f`, with the row swizzle hoisted.
    #[inline(always)]
    pub fn read_row(&self, mem: &LocalMemory, y: u32, width: u32, f: impl FnMut(u32)) {
        self.read_row_range(mem, 0, y, width, f);
    }

    /// Reads `width` pixels along scanline `y` starting at `x = x0`, passing
    /// each raw stored pixel value to `f`, with the row swizzle hoisted.
    #[inline(always)]
    pub fn read_row_range(&self, mem: &LocalMemory, x0: u32, y: u32, width: u32, mut f: impl FnMut(u32)) {
        let y = y as usize & (COORDS - 1);
        let set = if self.swaps { ((y >> 2) ^ (y >> 1)) & 1 } else { 0 };
        let row_base = self.base.wrapping_add(self.tables.rows[y]);
        let cols = &self.tables.columns[set * COORDS..];
        let bits = self.unit_bits;
        let u_mask = ((WORDS as u32) << bits) - 1;
        let sub_mask = (1u32 << bits) - 1;
        let shift_mul = 32 >> bits;
        let fixed_shift = self.shift;
        let mask = self.mask;
        let xor = self.xor;
        let words = &mem.words;
        let start = x0 as usize;
        for x in start..start + width as usize {
            let u = (row_base.wrapping_add(cols[x & (COORDS - 1)]) ^ xor) & u_mask;
            let sh = (u & sub_mask) * shift_mul + fixed_shift;
            f((words[(u >> bits) as usize].load(Relaxed) >> sh) & mask);
        }
    }

    #[inline(always)]
    pub fn write(&self, mem: &LocalMemory, x: u32, y: u32, value: u32) {
        let p = self.place(x, y);
        let word = &mem.words[p.word];
        if self.mask == u32::MAX {
            word.store(value, Relaxed);
        } else {
            let mask = self.mask << p.shift;
            word.store((word.load(Relaxed) & !mask) | ((value << p.shift) & mask), Relaxed);
        }
    }

    /// Writes `pixels` starting at `(x0, y)` on a single scanline, hoisting the
    /// row swizzle lookup out of the inner loop.
    pub fn write_row_32(&self, mem: &LocalMemory, x0: u32, y: u32, pixels: &[[u8; 4]]) {
        let y = y as usize & (COORDS - 1);
        let row_base = self.base.wrapping_add(self.tables.rows[y]);
        let cols = &self.tables.columns;
        let u_mask = ((WORDS as u32) << self.unit_bits) - 1;
        let words = &mem.words;
        let x0 = x0 as usize;
        for (i, chunk) in pixels.iter().enumerate() {
            let u = (row_base.wrapping_add(cols[(x0 + i) & (COORDS - 1)]) ^ self.xor) & u_mask;
            words[u as usize].store(u32::from_le_bytes(*chunk), Relaxed);
        }
    }

    pub fn write_row_16(&self, mem: &LocalMemory, x0: u32, y: u32, pixels: &[[u8; 2]]) {
        if self.unit_bits != 1 || self.shift != 0 {
            for (i, chunk) in pixels.iter().enumerate() {
                self.write(mem, x0 + i as u32, y, u32::from(u16::from_le_bytes(*chunk)));
            }
            return;
        }
        let y = y as usize & (COORDS - 1);
        let row_base = self.base.wrapping_add(self.tables.rows[y]);
        let cols = &self.tables.columns;
        let u_mask = ((WORDS as u32) << 1) - 1;
        let words = &mem.words;
        let x0 = x0 as usize;
        for (i, chunk) in pixels.iter().enumerate() {
            let u = (row_base.wrapping_add(cols[(x0 + i) & (COORDS - 1)]) ^ self.xor) & u_mask;
            let word = &words[(u >> 1) as usize];
            let sh = (u & 1) << 4;
            let m = 0xFFFFu32 << sh;
            word.store((word.load(Relaxed) & !m) | (u32::from(u16::from_le_bytes(*chunk)) << sh), Relaxed);
        }
    }

    pub fn write_row_8(&self, mem: &LocalMemory, x0: u32, y: u32, pixels: &[u8]) {
        if self.unit_bits != 2 || self.shift != 0 {
            for (i, &val) in pixels.iter().enumerate() {
                self.write(mem, x0 + i as u32, y, u32::from(val));
            }
            return;
        }
        let y = y as usize & (COORDS - 1);
        let set = ((y >> 2) ^ (y >> 1)) & 1;
        let row_base = self.base.wrapping_add(self.tables.rows[y]);
        let cols = &self.tables.columns[set * COORDS..];
        let u_mask = ((WORDS as u32) << 2) - 1;
        let words = &mem.words;
        let x0 = x0 as usize;
        for (i, &val) in pixels.iter().enumerate() {
            let u = (row_base.wrapping_add(cols[(x0 + i) & (COORDS - 1)]) ^ self.xor) & u_mask;
            let word = &words[(u >> 2) as usize];
            let sh = (u & 3) << 3;
            let m = 0xFFu32 << sh;
            word.store((word.load(Relaxed) & !m) | (u32::from(val) << sh), Relaxed);
        }
    }

    pub fn write_row_4(&self, mem: &LocalMemory, x0: u32, y: u32, packed: &[u8]) {
        if self.unit_bits != 3 || self.shift != 0 {
            for (i, &b) in packed.iter().enumerate() {
                self.write(mem, x0 + (i as u32) * 2, y, u32::from(b & 0xF));
                self.write(mem, x0 + (i as u32) * 2 + 1, y, u32::from(b >> 4));
            }
            return;
        }
        let y = y as usize & (COORDS - 1);
        let set = ((y >> 2) ^ (y >> 1)) & 1;
        let row_base = self.base.wrapping_add(self.tables.rows[y]);
        let cols = &self.tables.columns[set * COORDS..];
        let u_mask = ((WORDS as u32) << 3) - 1;
        let words = &mem.words;
        let mut x = x0 as usize;
        for &b in packed {
            let u0 = (row_base.wrapping_add(cols[x & (COORDS - 1)]) ^ self.xor) & u_mask;
            let w0 = &words[(u0 >> 3) as usize];
            let sh0 = (u0 & 7) << 2;
            w0.store((w0.load(Relaxed) & !(0xFu32 << sh0)) | (u32::from(b & 0xF) << sh0), Relaxed);
            x += 1;
            let u1 = (row_base.wrapping_add(cols[x & (COORDS - 1)]) ^ self.xor) & u_mask;
            let w1 = &words[(u1 >> 3) as usize];
            let sh1 = (u1 & 7) << 2;
            w1.store((w1.load(Relaxed) & !(0xFu32 << sh1)) | (u32::from(b >> 4) << sh1), Relaxed);
            x += 1;
        }
    }
}

impl LocalMemory {
    pub fn read(&self, psm: u32, bp: u32, bw: u32, x: u32, y: u32) -> u32 {
        let p = place(psm, bp, bw, x, y);
        (self.words[p.word].load(Relaxed) >> p.shift) & stored_bits(psm)
    }

    pub fn write(&self, psm: u32, bp: u32, bw: u32, x: u32, y: u32, value: u32) {
        let p = place(psm, bp, bw, x, y);
        let mask = stored_bits(psm) << p.shift;
        let word = &self.words[p.word];
        word.store((word.load(Relaxed) & !mask) | ((value << p.shift) & mask), Relaxed);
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
        assert_eq!(place(psm::CT32, 0, 10, 64, 0).word, 2048);
        assert_eq!(place(psm::CT32, 0, 10, 0, 32).word, 10 * 2048);
        assert_eq!(place(psm::CT32, 32, 10, 0, 0).word, 2048, "bp counts blocks");
        assert_eq!(place(psm::T8, 0, 4, 0, 64).word, 2 * 2048);
    }

    #[test]
    fn buffers_cover_whole_pages() {
        assert_eq!(pages(psm::CT32, 0, 10, 640, 448), (0, 140));
        assert_eq!(pages(psm::T8, 64, 2, 128, 128), (2, 2), "PSMT8 pages are 128x64");
        assert_eq!(pages(psm::CT32, 33, 1, 64, 32), (1, 2), "starting part way into a page");
        assert_eq!(pages(psm::T8, 0, 2, 256, 64), (0, 3), "wider than the buffer");
        assert_eq!(area_pages(psm::CT32, 0, 10, (64, 64), (64, 32)), (21, 1), "one page of a 640-wide buffer");
        // Sub-page buffers near the end of 4 MB VRAM must not spuriously wrap into page 0.
        assert_eq!(pages(psm::CT32, 16380, 1, 16, 16), (511, 1), "16x16 CLUT in blocks 28..31 of page 511");
        assert_eq!(area_pages(psm::CT32, 16380, 1, (0, 0), (16, 16)), (511, 1));
        assert_eq!(pages(psm::CT32, 16383, 1, 8, 2), (511, 1), "single block 31 of page 511");
        assert_eq!(pages(psm::CT32, 16380, 1, 16, 32), (511, 2), "32-tall CT32 at block 28 genuinely wraps");
        assert_eq!(area_pages(psm::CT32, 16380, 1, (0, 0), (16, 32)), (511, 2));
    }

    #[test]
    fn areas_cover_the_pages_of_their_pixels() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % u64::from(n)) as u32
        };
        for psm in [psm::CT32, psm::CT16, psm::CT16S, psm::T8, psm::T4, psm::Z32, psm::Z16] {
            for _ in 0..200 {
                let (bp, bw) = (rand(BLOCKS), 1 + rand(12));
                let (x, y) = (rand(bw * 64), rand(1024));
                let (w, h) = (1 + rand((bw * 64 - x).min(96)), 1 + rand(96));
                let (first, count) = area_pages(psm, bp, bw, (x, y), (w, h));
                for (px, py) in (y..y + h).flat_map(|py| (x..x + w).map(move |px| (px, py))) {
                    let page = place(psm, bp, bw, px, py).word as u32 / 2048;
                    assert!(
                        (page + PAGES - first) % PAGES < count,
                        "PSM {psm:02X} at {bp}, width {bw}: ({px}, {py}) is on page {page}, past {first} + {count}"
                    );
                }
            }
        }
    }

    #[test]
    fn formats_share_words() {
        let m = LocalMemory::default();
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
        let m = LocalMemory::default();
        m.write(psm::CT16, 0, 1, 0, 0, 0x1234);
        m.write(psm::CT16, 0, 1, 8, 0, 0xABCD);
        assert_eq!(m.read(psm::CT32, 0, 1, 0, 0), 0xABCD_1234);
        m.write(psm::T4, 0, 2, 3, 5, 0x7);
        assert_eq!(m.read(psm::T4, 0, 2, 3, 5), 0x7);
        assert_eq!(m.read(psm::T4, 0, 2, 2, 5), 0);
    }

    #[test]
    fn swizzle_tables_match_the_formulas() {
        let formats = [
            psm::CT32,
            psm::CT24,
            psm::CT16,
            psm::CT16S,
            psm::T8,
            psm::T4,
            psm::T8H,
            psm::T4HL,
            psm::T4HH,
            psm::Z32,
            psm::Z16,
            psm::Z16S,
        ];
        let mut seed = 1u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for psm in formats {
            for (bp, bw) in [(0, 1), (0x8C0, 10), (0x1A40, 16), (0x3FA0, 2), (0x3FF5, 7), (37, 63)] {
                let s = Swizzle::new(psm, bp, bw);
                for _ in 0..2000 {
                    let (x, y) = (next() % 2048, next() % 2048);
                    assert_eq!(
                        s.place(x, y),
                        place(psm, bp, bw, x, y),
                        "{} bp {bp:#X} bw {bw} at ({x}, {y})",
                        psm::name(psm)
                    );
                }
            }
        }
    }

    #[test]
    fn depth_formats_swap_blocks() {
        assert_eq!(place(psm::Z32, 0, 1, 0, 0).word, 0x18 * 64);
        assert_eq!(place(psm::Z16, 0, 1, 0, 0).word, 0x18 * 64);
    }
}
