//! Transfers into and within local memory, as TRXDIR starts them.

use super::memory::{LocalMemory, psm};

/// Coordinates wrap at 2048 in both directions.
const COORD_MASK: u32 = 0x7FF;

/// An upload from the EE (host to local). Pixels arrive left to right, top to
/// bottom, packed at the format's size; 4-bit pixels low nibble first.
#[derive(Debug, Default)]
pub struct Transfer {
    active: bool,
    psm: u32,
    bp: u32,
    bw: u32,
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    /// The bytes of a pixel that has not fully arrived.
    partial: [u8; 4],
    partial_len: usize,
}

impl Transfer {
    /// From BITBLTBUF, TRXPOS and TRXREG.
    pub fn host_to_local(buf: u64, pos: u64, size: u64) -> Self {
        let (width, height) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
        Transfer {
            active: width > 0 && height > 0,
            psm: (buf >> 56) as u32 & 0x3F,
            bp: (buf >> 32) as u32 & 0x3FFF,
            bw: (buf >> 48) as u32 & 0x3F,
            x0: (pos >> 32) as u32 & COORD_MASK,
            y0: (pos >> 48) as u32 & COORD_MASK,
            width,
            height,
            ..Transfer::default()
        }
    }

    pub fn psm(&self) -> u32 {
        self.psm
    }

    /// Stores `data`; returns false if no upload is going on. Data past the
    /// end of the rectangle is dropped.
    pub fn push(&mut self, mem: &mut LocalMemory, data: &[u8]) -> bool {
        if !self.active {
            return false;
        }
        let bits = psm::bits(self.psm);
        let size = (bits as usize / 8).max(1);
        for &b in data {
            if bits == 4 {
                self.put(mem, u32::from(b & 0xF));
                self.put(mem, u32::from(b >> 4));
                continue;
            }
            self.partial[self.partial_len] = b;
            self.partial_len += 1;
            if self.partial_len == size {
                let value = u32::from_le_bytes(std::mem::take(&mut self.partial));
                self.partial_len = 0;
                self.put(mem, value);
            }
        }
        true
    }

    fn put(&mut self, mem: &mut LocalMemory, value: u32) {
        if !self.active {
            return;
        }
        let (x, y) = ((self.x0 + self.x) & COORD_MASK, (self.y0 + self.y) & COORD_MASK);
        mem.write(self.psm, self.bp, self.bw, x, y, value);
        self.x += 1;
        if self.x == self.width {
            self.x = 0;
            self.y += 1;
            self.active = self.y < self.height;
        }
    }
}

/// A copy of a rectangle within local memory (TRXDIR 2), done at once. It
/// reads the whole source first, so overlapping rectangles copy as intended
/// whatever TRXPOS's direction bits say.
pub fn local_to_local(mem: &mut LocalMemory, buf: u64, pos: u64, size: u64) {
    let (sbp, sbw, spsm) = (buf as u32 & 0x3FFF, (buf >> 16) as u32 & 0x3F, (buf >> 24) as u32 & 0x3F);
    let (dbp, dbw, dpsm) = ((buf >> 32) as u32 & 0x3FFF, (buf >> 48) as u32 & 0x3F, (buf >> 56) as u32 & 0x3F);
    let (sx, sy) = (pos as u32 & COORD_MASK, (pos >> 16) as u32 & COORD_MASK);
    let (dx, dy) = ((pos >> 32) as u32 & COORD_MASK, (pos >> 48) as u32 & COORD_MASK);
    let (width, height) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
    let rect = || (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)));
    let pixels: Vec<u32> =
        rect().map(|(x, y)| mem.read(spsm, sbp, sbw, (sx + x) & COORD_MASK, (sy + y) & COORD_MASK)).collect();
    for ((x, y), value) in rect().zip(pixels) {
        mem.write(dpsm, dbp, dbw, (dx + x) & COORD_MASK, (dy + y) & COORD_MASK, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload(psm: u32, bw: u32, x: u32, y: u32, width: u32, height: u32) -> Transfer {
        let buf = u64::from(psm) << 56 | u64::from(bw) << 48;
        let pos = u64::from(x) << 32 | u64::from(y) << 48;
        Transfer::host_to_local(buf, pos, u64::from(width) | u64::from(height) << 32)
    }

    #[test]
    fn pixels_fill_rows_from_the_start_position() {
        let mut mem = LocalMemory::default();
        let mut t = upload(psm::CT16, 1, 10, 20, 2, 2);
        assert!(t.push(&mut mem, &[0x01, 0x00, 0x02, 0x00, 0x03]));
        assert!(t.push(&mut mem, &[0x00, 0x04, 0x00, 0xFF, 0xFF]));
        let at = |x, y| mem.read(psm::CT16, 0, 1, x, y);
        assert_eq!([at(10, 20), at(11, 20), at(10, 21), at(11, 21)], [1, 2, 3, 4]);
        assert!(!t.push(&mut mem, &[0]), "done");
    }

    #[test]
    fn packed_24_bit_pixels_cross_pushes() {
        let mut mem = LocalMemory::default();
        let mut t = upload(psm::CT24, 1, 0, 0, 3, 1);
        t.push(&mut mem, &[1, 2, 3, 4, 5, 6, 7, 8]);
        t.push(&mut mem, &[9]);
        assert_eq!(mem.read(psm::CT24, 0, 1, 1, 0), 0x06_0504);
        assert_eq!(mem.read(psm::CT24, 0, 1, 2, 0), 0x09_0807);
    }

    #[test]
    fn four_bit_pixels_low_nibble_first() {
        let mut mem = LocalMemory::default();
        let mut t = upload(psm::T4, 2, 0, 0, 4, 1);
        t.push(&mut mem, &[0x21, 0x43]);
        let row: Vec<u32> = (0..4).map(|x| mem.read(psm::T4, 0, 2, x, 0)).collect();
        assert_eq!(row, [1, 2, 3, 4]);
    }

    #[test]
    fn copies_overlapping_rectangles() {
        let mut mem = LocalMemory::default();
        for x in 0..4 {
            mem.write(psm::CT32, 0, 1, x, 0, x + 1);
        }
        // 3x1 from (0, 0) to (1, 0), both in the same buffer.
        let buf = 1 << 16 | 1 << 48;
        local_to_local(&mut mem, buf, 1 << 32, 3 | 1 << 32);
        let row: Vec<u32> = (0..4).map(|x| mem.read(psm::CT32, 0, 1, x, 0)).collect();
        assert_eq!(row, [1, 1, 2, 3]);
    }
}
