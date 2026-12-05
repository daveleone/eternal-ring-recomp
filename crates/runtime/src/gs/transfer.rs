//! Transfers into, within and out of local memory, as TRXDIR starts them.

use super::memory::{self, LocalMemory, Swizzle, psm};

const COORD_MASK: u32 = 0x7FF;

/// An upload from the EE. 4-bit pixels arrive low nibble first.
#[derive(Default, Clone)]
pub struct Transfer {
    active: bool,
    psm: u32,
    dbp: u32,
    dbw: u32,
    at: Option<Swizzle>,
    x0: u32,
    y0: u32,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    partial: [u8; 4],
    partial_len: usize,
    /// The pages an upload writes, as `memory::pages` gives them.
    pub pages: (u32, u32),
}

impl Transfer {
    pub fn host_to_local(buf: u64, pos: u64, size: u64) -> Self {
        let (width, height) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
        let psm = (buf >> 56) as u32 & 0x3F;
        let (dbp, dbw) = ((buf >> 32) as u32 & 0x3FFF, (buf >> 48) as u32 & 0x3F);
        let (x0, y0) = ((pos >> 32) as u32 & COORD_MASK, (pos >> 48) as u32 & COORD_MASK);
        Transfer {
            active: width > 0 && height > 0,
            psm,
            dbp,
            dbw,
            at: Some(Swizzle::new(psm, dbp, dbw)),
            x0,
            y0,
            width,
            height,
            pages: memory::area_pages(psm, dbp, dbw, (x0, y0), (width, height)),
            ..Transfer::default()
        }
    }

    pub fn psm(&self) -> u32 {
        self.psm
    }

    /// `(psm, dbp, dbw, x0, y0, width, height)` of the upload rectangle.
    pub fn rect(&self) -> (u32, u32, u32, u32, u32, u32, u32) {
        (self.psm, self.dbp, self.dbw, self.x0, self.y0, self.width, self.height)
    }

    /// Whether pixels are still to come.
    pub fn active(&self) -> bool {
        self.active
    }

    /// Writes the pixels in `data` into local memory.
    pub fn push(&mut self, mem: &LocalMemory, data: &[u8]) {
        self.take(Some(mem), data);
    }

    /// Goes past the pixels in `data` without writing them: a copy of the
    /// transfer from before writes them later.
    pub fn skip(&mut self, data: &[u8]) {
        self.take(None, data);
    }

    fn take(&mut self, mem: Option<&LocalMemory>, data: &[u8]) {
        if !self.active {
            return;
        }
        let bits = psm::bits(self.psm);
        if bits == 4 {
            if let (Some(mem), Some(at)) = (mem, self.at) {
                let mut rest = data;
                while self.active && !rest.is_empty() {
                    let row_rem = (self.width - self.x) as usize;
                    let pairs = (row_rem / 2).min(rest.len());
                    if pairs > 0 {
                        let (chunk, tail) = rest.split_at(pairs);
                        at.write_row_4(mem, (self.x0 + self.x) & COORD_MASK, (self.y0 + self.y) & COORD_MASK, chunk);
                        self.x += (pairs * 2) as u32;
                        if self.x == self.width {
                            self.x = 0;
                            self.y += 1;
                            self.active = self.y < self.height;
                        }
                        rest = tail;
                    } else {
                        let (&b, tail) = rest.split_first().unwrap();
                        self.put(Some(mem), u32::from(b & 0xF));
                        self.put(Some(mem), u32::from(b >> 4));
                        rest = tail;
                    }
                }
                return;
            }
            for &b in data {
                self.put(mem, u32::from(b & 0xF));
                self.put(mem, u32::from(b >> 4));
            }
            return;
        }
        let size = bits as usize / 8;
        let mut data = data;
        // The rest of a pixel the last push split.
        while self.partial_len > 0 {
            let Some((&b, rest)) = data.split_first() else { return };
            self.partial[self.partial_len] = b;
            self.partial_len += 1;
            data = rest;
            if self.partial_len == size {
                self.partial_len = 0;
                let value = u32::from_le_bytes(std::mem::take(&mut self.partial));
                self.put(mem, value);
            }
        }
        if let (Some(mem), Some(at)) = (mem, self.at)
            && matches!(bits, 8 | 16 | 32)
        {
            while self.active && data.len() >= size {
                let run = ((self.width - self.x) as usize).min(data.len() / size);
                let byte_len = run * size;
                let (chunk, tail) = data.split_at(byte_len);
                let (dx, dy) = ((self.x0 + self.x) & COORD_MASK, (self.y0 + self.y) & COORD_MASK);
                match bits {
                    32 => at.write_row_32(mem, dx, dy, chunk.as_chunks::<4>().0),
                    16 => at.write_row_16(mem, dx, dy, chunk.as_chunks::<2>().0),
                    _ => at.write_row_8(mem, dx, dy, chunk),
                }
                self.x += run as u32;
                if self.x == self.width {
                    self.x = 0;
                    self.y += 1;
                    self.active = self.y < self.height;
                }
                data = tail;
            }
            if !data.is_empty() && self.active {
                self.partial[..data.len()].copy_from_slice(data);
                self.partial_len = data.len();
            }
            return;
        }
        let mut pixels = data.chunks_exact(size);
        for p in &mut pixels {
            let mut b = [0; 4];
            b[..size].copy_from_slice(p);
            self.put(mem, u32::from_le_bytes(b));
        }
        let rest = pixels.remainder();
        self.partial[..rest.len()].copy_from_slice(rest);
        self.partial_len = rest.len();
    }

    #[inline(always)]
    fn put(&mut self, mem: Option<&LocalMemory>, value: u32) {
        let (true, Some(at)) = (self.active, &self.at) else { return };
        if let Some(mem) = mem {
            at.write(mem, (self.x0 + self.x) & COORD_MASK, (self.y0 + self.y) & COORD_MASK, value);
        }
        self.x += 1;
        if self.x == self.width {
            self.x = 0;
            self.y += 1;
            self.active = self.y < self.height;
        }
    }
}

/// Reads the whole source first, so overlapping rectangles copy as intended
/// whatever TRXPOS's direction bits say.
pub fn local_to_local(mem: &LocalMemory, buf: u64, pos: u64, size: u64) {
    let from = Swizzle::new((buf >> 24) as u32 & 0x3F, buf as u32 & 0x3FFF, (buf >> 16) as u32 & 0x3F);
    let to = Swizzle::new((buf >> 56) as u32 & 0x3F, (buf >> 32) as u32 & 0x3FFF, (buf >> 48) as u32 & 0x3F);
    let (sx, sy) = (pos as u32 & COORD_MASK, (pos >> 16) as u32 & COORD_MASK);
    let (dx, dy) = ((pos >> 32) as u32 & COORD_MASK, (pos >> 48) as u32 & COORD_MASK);
    let (width, height) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
    let rect = || (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)));
    let pixels: Vec<u32> = rect().map(|(x, y)| from.read(mem, (sx + x) & COORD_MASK, (sy + y) & COORD_MASK)).collect();
    for ((x, y), value) in rect().zip(pixels) {
        to.write(mem, (dx + x) & COORD_MASK, (dy + y) & COORD_MASK, value);
    }
}

/// Packs the rectangle as uploads arrive, then pads it to whole quadwords.
pub fn local_to_host(mem: &LocalMemory, buf: u64, pos: u64, size: u64) -> Vec<u128> {
    let (bp, bw, psm) = (buf as u32 & 0x3FFF, (buf >> 16) as u32 & 0x3F, (buf >> 24) as u32 & 0x3F);
    let (sx, sy) = (pos as u32 & COORD_MASK, (pos >> 16) as u32 & COORD_MASK);
    let (width, height) = (size as u32 & 0xFFF, (size >> 32) as u32 & 0xFFF);
    let bits = psm::bits(psm) as usize;
    let at = Swizzle::new(psm, bp, bw);
    let mut bytes = Vec::with_capacity((width * height) as usize * bits / 8 + 16);
    let mut low_nibble = None;
    for y in 0..height {
        for x in 0..width {
            let value = at.read(mem, sx + x, sy + y);
            if bits == 4 {
                match low_nibble.take() {
                    None => low_nibble = Some(value as u8),
                    Some(low) => bytes.push(low | (value as u8) << 4),
                }
            } else {
                bytes.extend_from_slice(&value.to_le_bytes()[..bits / 8]);
            }
        }
    }
    bytes.extend(low_nibble);
    bytes
        .chunks(16)
        .map(|chunk| {
            let mut q = [0; 16];
            q[..chunk.len()].copy_from_slice(chunk);
            u128::from_le_bytes(q)
        })
        .collect()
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
        let mem = LocalMemory::default();
        let mut t = upload(psm::CT16, 1, 10, 20, 2, 2);
        t.push(&mem, &[0x01, 0x00, 0x02, 0x00, 0x03]);
        assert!(t.active());
        t.push(&mem, &[0x00, 0x04, 0x00, 0xFF, 0xFF]);
        let at = |x, y| mem.read(psm::CT16, 0, 1, x, y);
        assert_eq!([at(10, 20), at(11, 20), at(10, 21), at(11, 21)], [1, 2, 3, 4]);
        assert!(!t.active(), "done");
    }

    #[test]
    fn a_copy_writes_later_what_the_transfer_skips() {
        let mem = LocalMemory::default();
        let mut t = upload(psm::CT24, 1, 0, 0, 3, 1);
        t.push(&mem, &[1, 2, 3, 4]);
        let mut later = t.clone();
        t.skip(&[5, 6, 7, 8, 9]);
        assert!(!t.active());
        assert_eq!(mem.read(psm::CT24, 0, 1, 2, 0), 0, "not written yet");
        later.push(&mem, &[5, 6, 7, 8, 9]);
        assert_eq!(mem.read(psm::CT24, 0, 1, 1, 0), 0x06_0504);
        assert_eq!(mem.read(psm::CT24, 0, 1, 2, 0), 0x09_0807);
    }

    #[test]
    fn packed_24_bit_pixels_cross_pushes() {
        let mem = LocalMemory::default();
        let mut t = upload(psm::CT24, 1, 0, 0, 3, 1);
        t.push(&mem, &[1, 2, 3, 4, 5, 6, 7, 8]);
        t.push(&mem, &[9]);
        assert_eq!(mem.read(psm::CT24, 0, 1, 1, 0), 0x06_0504);
        assert_eq!(mem.read(psm::CT24, 0, 1, 2, 0), 0x09_0807);
    }

    #[test]
    fn four_bit_pixels_low_nibble_first() {
        let mem = LocalMemory::default();
        let mut t = upload(psm::T4, 2, 0, 0, 4, 1);
        t.push(&mem, &[0x21, 0x43]);
        let row: Vec<u32> = (0..4).map(|x| mem.read(psm::T4, 0, 2, x, 0)).collect();
        assert_eq!(row, [1, 2, 3, 4]);
    }

    #[test]
    fn downloads_pack_like_uploads() {
        let mem = LocalMemory::default();
        let pixels: Vec<u8> = (1..=24).collect();
        upload(psm::CT24, 1, 5, 7, 4, 2).push(&mem, &pixels);
        let buf = 1 << 16 | u64::from(psm::CT24) << 24;
        let q = local_to_host(&mem, buf, 5 | 7 << 16, 4 | 2 << 32);
        let mut bytes: Vec<u8> = q.iter().flat_map(|q| q.to_le_bytes()).collect();
        assert_eq!(bytes.len(), 32, "padded to whole quadwords");
        bytes.truncate(24);
        assert_eq!(bytes, pixels);

        upload(psm::T4, 2, 0, 0, 3, 1).push(&mem, &[0x21, 0x03]);
        let buf = 2 << 16 | u64::from(psm::T4) << 24;
        assert_eq!(local_to_host(&mem, buf, 0, 3 | 1 << 32), [0x0321]);
    }

    #[test]
    fn copies_overlapping_rectangles() {
        let mem = LocalMemory::default();
        for x in 0..4 {
            mem.write(psm::CT32, 0, 1, x, 0, x + 1);
        }
        // 3x1 from (0, 0) to (1, 0), both in the same buffer.
        let buf = 1 << 16 | 1 << 48;
        local_to_local(&mem, buf, 1 << 32, 3 | 1 << 32);
        let row: Vec<u32> = (0..4).map(|x| mem.read(psm::CT32, 0, 1, x, 0)).collect();
        assert_eq!(row, [1, 1, 2, 3]);
    }
}
