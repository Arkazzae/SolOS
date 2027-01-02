//! SG-1000 video. See Sean Young's TMS9918A notes and the TMS9918A data manual for
//! the table layouts. A name selects a pattern, while the display mode selects
//! the source of the inks and the number of patterns sharing one ink pair.

use super::{COLLISION_DELAY, HEIGHT, Vdp, WIDTH, rgb565};

pub(super) const MASKS: [u8; 8] = [0x03, 0xfb, 0x0f, 0xff, 0x07, 0x7f, 0x07, 0xff];

/// Approximation of the TMS9918A's NTSC palette. Ink zero shows the
/// backdrop, which is black when register 7 also selects zero.
const COLORS: [u32; 16] = [
    0x000000, 0x000000, 0x21c842, 0x5edc78, 0x5455ed, 0x7d76fc, 0xd4524d, 0x42ebf5, 0xfc5554,
    0xff7978, 0xd4c154, 0xe6ce80, 0x21b03b, 0xc95bba, 0xcccccc, 0xffffff,
];

fn color(ink: u8) -> u16 {
    let c = COLORS[usize::from(ink)];
    let byte = |shift: u32| ((c >> shift) & 255) as u16;
    rgb565(byte(16), byte(8), byte(0), 255)
}

impl Vdp {
    pub(super) fn tms_render(&mut self, y: usize) {
        let text = self.regs[1] & 0x10 != 0;
        let multicolor = self.regs[1] & 8 != 0;
        let graphics_ii = self.regs[0] & 2 != 0;
        let mut pixels = [0; WIDTH];
        if self.regs[1] & 0x40 != 0 {
            let columns = if text { 40 } else { 32 };
            let name = usize::from(self.regs[2]) * 1024 + y / 8 * columns;
            let pattern = usize::from(self.regs[4]) * 2048;
            let colors = usize::from(self.regs[3]) * 64;
            let cells = if text {
                pixels[8..248].chunks_exact_mut(6)
            } else {
                pixels.chunks_exact_mut(8)
            };
            for (i, cell) in cells.enumerate() {
                let tile = usize::from(self.vram[name + i]);
                let glyph = 8 * tile + (y & 7);
                // In graphics II each third of the picture can address its
                // own set of patterns. Low table address bits become masks.
                let offset = (y / 64) * 2048 + glyph;
                let pg = if graphics_ii {
                    (pattern & 0x2000) | (offset & (pattern | 0x7ff))
                } else {
                    pattern + glyph
                };
                if multicolor && !text {
                    let pair = self.vram[(pg & !7) | ((y >> 2) & 7)];
                    cell[..4].fill(pair >> 4);
                    cell[4..].fill(pair & 15);
                    continue;
                }
                let pair = if text {
                    self.regs[7]
                } else if graphics_ii {
                    self.vram[(colors & 0x2000) | (offset & (colors | 63))]
                } else {
                    self.vram[colors + tile / 8]
                };
                let bits = if text && multicolor {
                    0xf0
                } else {
                    self.vram[pg]
                };
                for (bit, pixel) in cell.iter_mut().enumerate() {
                    *pixel = if bits & (0x80 >> bit) != 0 {
                        pair >> 4
                    } else {
                        pair & 15
                    };
                }
            }
        }
        let backdrop = self.regs[7] & 15;
        let sprites = self.tms.as_ref().unwrap();
        let show_sprites = !text && self.regs[1] & 0x40 != 0;
        let output = &mut self.frame[y * WIDTH..][..WIDTH];
        for (x, pixel) in output.iter_mut().enumerate() {
            let sprite = if show_sprites { sprites[x] & 15 } else { 0 };
            let ink = if sprite != 0 { sprite } else { pixels[x] };
            *pixel = color(if ink == 0 { backdrop } else { ink });
        }
    }

    pub(super) fn tms_sprites(&mut self, y: usize) {
        let line = self.tms.as_mut().unwrap();
        line.fill(0);
        // Text mode disables sprites. A blanked display also stops evaluation.
        if y >= HEIGHT || self.regs[1] & 0x50 != 0x40 {
            return;
        }
        let size = if self.regs[1] & 2 == 0 { 8 } else { 16 };
        let scale = 1 + usize::from(self.regs[1] & 1);
        let table = usize::from(self.regs[5]) * 128;
        let patterns = usize::from(self.regs[6]) * 2048;
        let mut count = 0;
        for index in 0..32 {
            let slot = table + 4 * index;
            let top = self.vram[slot];
            if self.status & 0x40 == 0 {
                self.status = (self.status & 0xe0) | index as u8;
            }
            if top == 208 {
                break;
            }
            // Y is the scanline before the first row. Values near 255 place
            // the sprite partially above the picture.
            let row = usize::from((y as u8).wrapping_sub(top).wrapping_sub(1)) / scale;
            if row >= size {
                continue;
            }
            if count == 4 {
                self.status |= 0x40;
                break;
            }
            count += 1;
            let flags = self.vram[slot + 3];
            let shift = if flags & 0x80 != 0 { 32 } else { 0 };
            let start = usize::from(self.vram[slot + 1]);
            let id = self.vram[slot + 2] & if size == 16 { 0xfc } else { 0xff };
            let tile = patterns + 8 * usize::from(id) + row;
            for dx in 0..size * scale {
                let col = dx / scale;
                let bits = self.vram[tile + (col / 8) * 16];
                if bits & (0x80 >> (col & 7)) == 0 {
                    continue;
                }
                let x = (start + dx).wrapping_sub(shift);
                if x >= WIDTH {
                    continue;
                }
                // Even a transparent sprite can collide. Occupancy is
                // independent of the first opaque ink, which has priority.
                if line[x] != 0 {
                    let at = (x as u32 * 2 / 3 + COLLISION_DELAY) as u16;
                    self.collision_at = self.collision_at.min(at);
                }
                if line[x] & 15 == 0 {
                    line[x] = 0x80 | (flags & 15);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
