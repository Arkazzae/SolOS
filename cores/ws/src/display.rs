//! LCD renderer. Screen data is sampled once per line. Sprite attributes
//! come from the copy captured at the beginning of the previous VBlank.

use super::{WIDTH, WonderSwan, word};

fn rgb565(c: u16) -> u16 {
    let (r, g, b) = ((c >> 8) & 15, (c >> 4) & 15, c & 15);
    ((r * 2 + r / 8) << 11) | ((g * 4 + g / 4) << 5) | (b * 2 + b / 8)
}

fn nibble(byte: u8, index: usize) -> u8 {
    (byte >> (4 * (index & 1))) & 15
}

impl WonderSwan {
    fn shade(&self, index: u8) -> u16 {
        let i = usize::from(index & 7);
        let shade = nibble(self.io[0x1c + i / 2], i);
        rgb565(u16::from(15 - shade) * 0x111)
    }

    fn ink(&self, palette: usize, pen: usize) -> u16 {
        if self.color() {
            rgb565(word(&self.ram, 0xfe00 + 32 * palette + 2 * pen))
        } else {
            self.shade(nibble(self.io[0x20 + palette * 2 + pen / 2], pen))
        }
    }

    fn window(&self, base: usize, x: u8, y: u8) -> bool {
        (self.io[base]..=self.io[base + 2]).contains(&x)
            && (self.io[base + 1]..=self.io[base + 3]).contains(&y)
    }

    fn tile(&self, attr: u16, x: u8, y: u8, sprite: bool) -> Option<u16> {
        let mut tile = usize::from(attr & 511);
        let mut palette = usize::from((attr >> 9) & 15);
        if sprite {
            palette |= 8;
        } else if self.color() && attr & 0x2000 != 0 {
            tile += 512;
        }
        let x = usize::from(x & 7) ^ if attr & 0x4000 != 0 { 7 } else { 0 };
        let y = usize::from(y & 7) ^ if attr & 0x8000 != 0 { 7 } else { 0 };
        let four = self.color() && self.io[0x60] & 0x40 != 0;
        let planes = if four { 4 } else { 2 };
        let row = planes * (0x1000 + tile * 8 + y);
        let pen = if four && self.io[0x60] & 0x20 != 0 {
            // Packed pixels are high nibble first, unlike the audio table.
            usize::from(nibble(self.ram[row + x / 2], x ^ 1))
        } else {
            let mut pen = 0;
            for plane in 0..planes {
                pen |= usize::from((self.ram[row + plane] >> (7 - x)) & 1) << plane;
            }
            pen
        };
        if pen == 0 && (four || palette & 4 != 0) {
            None
        } else {
            Some(self.ink(palette, pen))
        }
    }

    pub(super) fn render_line(&mut self, y: u8) {
        let start = usize::from(y) * WIDTH;
        if self.io[0x14] & 1 == 0 {
            self.pixels[start..start + WIDTH].fill(0xffff);
            return;
        }
        let control = self.io[0];
        let bg = self.io[1];
        let backdrop = if self.color() {
            self.ink(usize::from(bg >> 4), usize::from(bg & 15))
        } else {
            self.shade(bg)
        };
        let mut line = [backdrop; WIDTH];
        let mut foreground = [false; WIDTH];
        for layer in 0..2 {
            if control & (1 << layer) == 0 {
                continue;
            }
            let mask = if self.color() { 15 } else { 7 };
            let map = usize::from((self.io[7] >> (layer * 4)) & mask) << 11;
            let sy = y.wrapping_add(self.io[0x11 + layer * 2]);
            let row = map + usize::from(sy >> 3) * 64;
            for x in 0..WIDTH {
                if layer == 1
                    && control & 0x20 != 0
                    && self.window(8, x as u8, y) == (control & 0x10 != 0)
                {
                    continue;
                }
                let sx = (x as u8).wrapping_add(self.io[0x10 + layer * 2]);
                let attr = word(&self.ram, row + usize::from(sx >> 3) * 2);
                if let Some(color) = self.tile(attr, sx, sy, false) {
                    line[x] = color;
                    foreground[x] = layer == 1;
                }
            }
        }

        if control & 4 != 0 {
            let mut covered = [false; WIDTH];
            let mut remaining = 32;
            for i in 0..self.io[6].min(128) {
                let at = usize::from(self.io[5].wrapping_add(i) & 127) * 4;
                let sy = y.wrapping_sub(self.sprites[at + 2]);
                if sy >= 8 {
                    continue;
                }
                let attr = word(&self.sprites, at);
                for dx in 0..8 {
                    let x = usize::from(self.sprites[at + 3].wrapping_add(dx));
                    if x >= WIDTH || covered[x] {
                        continue;
                    }
                    if control & 8 != 0 && self.window(12, x as u8, y) == (attr & 0x1000 != 0) {
                        continue;
                    }
                    if let Some(color) = self.tile(attr, dx, sy, true) {
                        // Resolve sprite/sprite priority before screen priority.
                        covered[x] = true;
                        if attr & 0x2000 != 0 || !foreground[x] {
                            line[x] = color;
                        }
                    }
                }
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
        }
        self.pixels[start..start + WIDTH].copy_from_slice(&line);
    }
}
