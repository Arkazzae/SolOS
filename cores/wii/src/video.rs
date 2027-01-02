//! Video interface and external framebuffer scanout. Guest rows are
//! Y0 Cb Y1 Cr, with one pair of chroma samples per two pixels.

use crate::memory::{Ram, main_range};
use savestate::state;

#[derive(Default)]
pub struct Video {
    regs: [u32; 32],
    beam: u32,
    odd: bool,
}
state!(Video { regs, beam, odd });

pub const LINES: u32 = 525;
pub const DEFAULT_SIZE: (usize, usize) = (320, 240);

impl Video {
    fn half_width(&self) -> u32 {
        match self.regs[1] & 0x3ff {
            0 => 429,
            width => width,
        }
    }

    pub fn read(&self, offset: usize, clocks: u64) -> u32 {
        if offset == 0x2c {
            // In interlaced mode each scheduled event is a half-line.
            // Recover elapsed steps since that event on demand for HCT.
            let step = (clocks / crate::CLOCKS_PER_STEP % u64::from(crate::STEPS)) as u32;
            let phase = ((step + 1) * LINES - 1) % crate::STEPS;
            let width = self.half_width() * if self.regs[0] & 4 == 0 { 1 } else { 2 };
            self.beam.wrapping_add(phase * width / crate::STEPS)
        } else {
            self.regs[offset / 4]
        }
    }

    pub fn write(&mut self, offset: usize, mut value: u32) {
        if offset == 0 && value & 2 != 0 {
            self.regs[12..16].fill(0);
            self.beam = 0;
            value &= !2;
        }
        self.regs[offset / 4] = value;
    }

    pub fn interrupt(&self) -> bool {
        self.regs[12..16].iter().any(|r| r & 0x9000_0000 == 0x9000_0000)
    }

    pub fn line(&mut self, line: u32) {
        let half = line + u32::from(self.odd) * LINES;
        let interlaced = self.regs[0] & 4 == 0;
        let second = half & 1 != 0;
        let v = if interlaced { half / 2 + 1 } else { line + 1 };
        let width = self.half_width();
        self.beam = (v << 16) | (1 + if interlaced && second { width } else { 0 });
        if self.regs[0] & 1 != 0 {
            for r in &mut self.regs[12..16] {
                let late = *r & 0x7ff > width;
                if (*r >> 16) & 0x7ff == v && (!interlaced || late == second) {
                    *r |= 1 << 31;
                }
            }
        }
        if line == LINES - 1 {
            self.odd = !self.odd;
        }
    }

    pub fn scanout(&self, ram: &Ram, pixels: &mut Vec<u16>) -> (usize, usize) {
        let control = self.regs[0];
        let top = self.regs[0x1c / 4];
        let bottom = self.regs[0x24 / 4];
        let addr = |reg| (reg & 0x00ff_ffffu32) << if top & (1 << 28) != 0 { 5 } else { 0 };
        let mut start = addr(top);
        let mut height = ((control >> 20) & 0x3ff) as usize;
        let width = ((self.regs[0x48 / 4] >> 24) & 127) as usize * 16;
        let mut stride = ((self.regs[0x48 / 4] >> 16) & 255) as usize * 32;
        // Interleaved top/bottom fields can be woven into a single picture.
        if control & 4 == 0 {
            if stride / 2 >= width * 2 && addr(bottom) == start + stride as u32 / 2 {
                height *= 2;
                stride /= 2;
            } else if bottom != 0 && !self.odd {
                start = addr(bottom);
            }
        }
        let bytes = height.saturating_sub(1) * stride + width * 2;
        let Some(range) = main_range(start, bytes).filter(|_| {
            control & 1 != 0
                && (1..=1024).contains(&width)
                && (1..=1024).contains(&height)
                && stride >= width * 2
        }) else {
            pixels.resize(DEFAULT_SIZE.0 * DEFAULT_SIZE.1, 0);
            pixels.fill(0);
            return DEFAULT_SIZE;
        };
        let mut offset = range.start;
        pixels.resize(width * height, 0);
        let mut row = [0; 2048];
        for out in pixels.chunks_exact_mut(width) {
            ram.read(offset, &mut row[..width * 2]);
            offset += stride;
            for (pair, dst) in row.chunks_exact(4).zip(out.chunks_exact_mut(2)) {
                let cb = i32::from(pair[1]) - 128;
                let cr = i32::from(pair[3]) - 128;
                let convert = |y| {
                    let luma = (i32::from(y) - 16) * 298 + 128;
                    let channel = |delta: i32| ((luma + delta) >> 8).clamp(0, 255) as u16;
                    (channel(409 * cr) >> 3) << 11
                        | (channel(-100 * cb - 208 * cr) >> 2) << 5
                        | (channel(516 * cb) >> 3)
                };
                dst[0] = convert(pair[0]);
                dst[1] = convert(pair[2]);
            }
        }
        (width, height)
    }
}
