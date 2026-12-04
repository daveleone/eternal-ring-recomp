//! Reading the displayed picture out of local memory, as the CRT circuits do.

use super::Gs;
use super::memory::{self, psm};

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
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| pixel(x, y)).collect();
        Frame { width, height, pixels }
    }
}

impl Gs {
    /// When both circuits are on, circuit 1: merging is not done yet. Waits
    /// for whatever still draws into the displayed area.
    pub fn display(&mut self) -> Option<Frame> {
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
        self.before_reading(memory::area_pages(format, bp, bw, (dbx, dby), (width, height)));
        Some(Frame::read(width, height, |x, y| {
            rgba(format, self.mem.read(format, bp, bw, (dbx + x) & 0x7FF, (dby + y) & 0x7FF))
        }))
    }

    pub fn memory_view(&mut self) -> Frame {
        self.flush();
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
    fn nothing_when_both_circuits_are_off() {
        assert_eq!(Gs::default().display(), None);
    }

    #[test]
    fn sixteen_bit_pixels_widen_to_eight() {
        assert_eq!(rgba(psm::CT16, 0x7FFF), 0xFFFF_FFFF);
        assert_eq!(rgba(psm::CT16, 0x001F), 0xFF00_00FF);
    }
}
