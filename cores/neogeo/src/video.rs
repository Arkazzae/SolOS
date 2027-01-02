//! The LSPC draws a list of strips, then a column-major text map on top.
//! https://wiki.neogeodev.org/index.php/Sprites
use crate::cart::Cart;
use savestate::state;

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 224;

#[derive(Clone)]
pub struct Video {
    ram: Vec<u16>,
    addr: u16,
    modulo: u16,
    mode: u16,
    pub line: u16,
    pub palette: Vec<u16>,
    pub bank: bool,
    pub shadow: bool,
    animation: u8,
    delay: u8,
    reload: u32,
    timer: u64,
    pending: u8,
}

state!(Video {
    ram,
    addr,
    modulo,
    mode,
    line,
    palette,
    bank,
    shadow,
    animation,
    delay,
    reload,
    timer,
    pending
});

impl Video {
    pub fn new() -> Self {
        let mut video = Self {
            ram: vec![0; 0x8800],
            addr: 0,
            modulo: 1,
            mode: 0,
            line: 0,
            palette: vec![0; 0x2000],
            bank: false,
            shadow: false,
            animation: 0,
            delay: 0,
            reload: 0,
            timer: 0,
            pending: 0,
        };
        video.clear_fix();
        video.clear_sprites();
        video
    }

    pub fn clear_sprites(&mut self) {
        self.ram[0x8000..0x8200].fill(0xfff);
        self.ram[0x8200..0x8400].fill(0);
        self.ram[0x8400..0x8600].fill(0xbe00);
        for pair in self.ram[..64].chunks_exact_mut(2) {
            pair.copy_from_slice(&[0xff, 0]);
        }
    }

    pub fn clear_fix(&mut self) {
        self.ram[0x7000..0x7500].fill(0xff);
        self.ram[0x7000..0x7020].fill(0x20);
        self.ram[0x74e0..0x7500].fill(0x20);
    }

    pub fn add_address(&mut self, n: u16) {
        self.addr = self.addr.wrapping_add(n);
    }

    pub fn palette_index(&self, addr: u32) -> usize {
        usize::from(self.bank) * 4096 + ((addr as usize >> 1) & 4095)
    }

    fn index(&self) -> usize {
        // The small upper zone has fewer address lines.
        if self.addr < 0x8000 {
            self.addr as usize
        } else {
            (self.addr & 0x87ff) as usize
        }
    }

    pub fn read(&self, addr: u32) -> u16 {
        match addr & 6 {
            4 => self.modulo,
            6 => (self.line << 7) | u16::from(self.animation),
            _ => self.ram[self.index()],
        }
    }

    pub fn write(&mut self, addr: u32, data: u16) {
        match addr & 14 {
            0 => self.addr = data,
            2 => {
                let i = self.index();
                self.ram[i] = data;
                self.addr = (self.addr & 0x8000) | (self.addr.wrapping_add(self.modulo) & 0x7fff);
            }
            4 => self.modulo = data,
            6 => self.mode = data,
            8 => self.reload = (self.reload & 0xffff) | (u32::from(data) << 16),
            10 => {
                self.reload = (self.reload & !0xffff) | u32::from(data);
                if self.mode & 0x20 != 0 {
                    self.timer = u64::from(self.reload) + 1;
                }
            }
            12 => self.pending &= !data as u8,
            _ => {}
        }
    }

    pub fn irq(&self) -> u8 {
        if self.pending & 2 != 0 {
            2
        } else {
            (self.pending >> 2) & 1
        }
    }

    pub fn vblank(&mut self) {
        self.pending |= 4;
        if self.mode & 0x40 != 0 {
            self.timer = u64::from(self.reload) + 1;
        }
        if self.delay == 0 {
            self.delay = (self.mode >> 8) as u8;
            self.animation = (self.animation + 1) & 7;
        } else {
            self.delay -= 1;
        }
    }

    pub fn tick(&mut self, pixels: u64) {
        if self.timer == 0 {
            return;
        }
        if self.timer > pixels {
            self.timer -= pixels;
            return;
        }
        if self.mode & 0x10 != 0 {
            self.pending |= 2;
        }
        let period = u64::from(self.reload) + 1;
        self.timer = if self.mode & 0x80 != 0 {
            period - (pixels - self.timer) % period
        } else {
            0
        };
    }

    pub fn valid(&self) -> bool {
        self.animation < 8 && self.pending & !6 == 0 && self.timer <= 1 << 32
    }

    pub fn render(&mut self, y: usize, cart: &Cart, out: &mut [u16]) {
        let palette = &self.palette[usize::from(self.bank) * 4096..];
        out.fill(rgb565(palette[4095], self.shadow));
        let mut active = [0; 96];
        if !cart.sprites.is_empty() {
            self.strips(y, &cart.sprites, palette, out, &mut active);
        }
        let list = 0x8600 + (y & 1) * 128;
        self.ram[list..list + 96].copy_from_slice(&active);
        // Each S tile stores pairs of pixels, low nibble first. The right
        // four pixels of each row come before the left four in the ROM.
        for (x, cell) in out.chunks_exact_mut(8).enumerate() {
            let map = self.ram[0x7000 + x * 32 + 2 + y / 8] as usize;
            let base = (map & 4095) * 32;
            let Some(tile) = cart.fix.get(base..base + 32) else {
                continue;
            };
            for (i, dst) in cell.iter_mut().enumerate() {
                let pair = tile[((i / 2) ^ 2) * 8 + (y & 7)];
                let pen = (pair >> (4 * (i & 1))) & 15;
                if pen != 0 {
                    *dst = rgb565(palette[(map >> 12) * 16 + pen as usize], self.shadow);
                }
            }
        }
    }

    fn strips(&self, y: usize, c: &[u8], palette: &[u16], out: &mut [u16], active: &mut [u16]) {
        // Each horizontal reduction step enables one more source column.
        // https://wiki.neogeodev.org/index.php/Sprite_shrinking
        const THRESHOLD: [usize; 16] = [8, 14, 4, 10, 2, 16, 6, 12, 1, 9, 7, 15, 3, 13, 5, 11];
        let (mut x, mut width, mut row, mut height, mut scale) = (0, 0, 0, 0, 1);
        let mut visible = 0;
        for i in 1..=381 {
            let zoom = self.ram[0x8000 + i] as usize;
            let control = self.ram[0x8200 + i] as usize;
            if control & 64 == 0 {
                x = (self.ram[0x8400 + i] >> 7) as usize;
                row = (y + 16 + (control >> 7)) & 511;
                height = control & 63;
                scale = (zoom & 255) + 1;
            } else {
                x = (x + width) & 511;
            }
            width = ((zoom >> 8) & 15) + 1;
            if row >= height * 16 {
                continue;
            }
            if visible == active.len() {
                break;
            }
            active[visible] = i as u16;
            visible += 1;
            if x >= WIDTH && x + width <= 512 {
                continue;
            }

            // Approximate vertical line selection without the L0 ROM. The
            // bottom half mirrors the top half. Tall strips can wrap.
            let line = if height > 32 { row % (2 * scale) } else { row };
            let half = if height > 32 { scale } else { 256 };
            let source = if line < half {
                (line * 256 / scale).min(255)
            } else {
                511 - ((2 * half - 1 - line) * 256 / scale).min(255)
            };
            let map = 64 * i + (source / 16) * 2;
            let attr = self.ram[map + 1] as usize;
            let mut id = self.ram[map] as usize | ((attr & 0xf0) << 12);
            if self.mode & 8 == 0 {
                let mask = if attr & 8 != 0 {
                    7
                } else if attr & 4 != 0 {
                    3
                } else {
                    0
                };
                id = (id & !mask) | (self.animation as usize & mask);
            }
            let Some(tile) = c.get(id * 128..id * 128 + 128) else {
                continue;
            };
            let sy = (source & 15) ^ if attr & 2 != 0 { 15 } else { 0 };
            let mut dx = x;
            for (column, &threshold) in THRESHOLD.iter().enumerate() {
                if width < threshold {
                    continue;
                }
                if dx < WIDTH {
                    let sx = column ^ if attr & 1 != 0 { 15 } else { 0 };
                    // Byte interleaving C1/C2 puts bitplanes in 0,2,1,3 order.
                    let at = ((sx ^ 8) & 8) * 8 + sy * 4;
                    let bit = |p: usize| (tile[at + p] >> (sx & 7)) & 1;
                    let pen = bit(0) | bit(2) << 1 | bit(1) << 2 | bit(3) << 3;
                    if pen != 0 {
                        out[dx] = rgb565(palette[(attr >> 8) * 16 + pen as usize], self.shadow);
                    }
                }
                dx = (dx + 1) & 511;
            }
        }
    }
}

fn rgb565(c: u16, shadow: bool) -> u16 {
    let r = ((c >> 7) & 30) | ((c >> 14) & 1);
    let g = ((c >> 3) & 30) | ((c >> 13) & 1);
    let b = ((c << 1) & 30) | ((c >> 12) & 1);
    let green = (g << 1) | ((g >> 4) & !(c >> 15));
    let rgb = (r << 11) | (green << 5) | b;
    if shadow { (rgb >> 1) & 0x7bef } else { rgb }
}
