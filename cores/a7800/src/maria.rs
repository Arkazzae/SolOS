//! MARIA reads a three-byte zone descriptor, then walks its object list
//! once per raster. A line buffer holds five-bit palette indices for 160
//! pairs of dots. Write mode packs each pair, read mode unpacks it.

use crate::{DMA_START, FIRST_DMA, LINE, Memory, WIDTH};
use savestate::state;

const CTRL: usize = 0x1c;
const CHARBASE: usize = 0x14;
const DPPL: usize = 0x10;
const DPPH: usize = 0x0c;
const BUDGET: u16 = LINE - DMA_START;

#[derive(Clone)]
pub(super) struct Maria {
    regs: [u8; 32],
    dll: u16,
    list: u16,
    offset: u8,
    holes: u16,
    wide: bool,
    rows: [[u8; WIDTH / 2]; 2],
}

state!(Maria {
    regs,
    dll,
    list,
    offset,
    holes,
    wide,
    rows
});

impl Default for Maria {
    fn default() -> Self {
        Self {
            regs: [0; 32],
            dll: 0,
            list: 0,
            offset: 0,
            holes: 0,
            wide: false,
            rows: [[0; WIDTH / 2]; 2],
        }
    }
}

impl Maria {
    pub fn valid(&self) -> bool {
        self.offset < 16 && self.holes & !0x1800 == 0 && self.rows.iter().flatten().all(|&v| v < 32)
    }

    pub fn write(&mut self, reg: u8, data: u8) {
        self.regs[usize::from(reg & 31)] = data;
    }

    fn zone(&mut self, mem: &Memory) -> bool {
        let flags = mem.read(self.dll);
        self.list = u16::from_be_bytes([
            mem.read(self.dll.wrapping_add(1)),
            mem.read(self.dll.wrapping_add(2)),
        ]);
        self.dll = self.dll.wrapping_add(3);
        self.holes = u16::from(flags & 0x60) << 6;
        self.offset = flags & 15;
        flags & 0x80 != 0
    }

    /// Build the *following* raster. Fetching the next zone after its
    /// predecessor's last DMA gives the NMI handler time to set up colors.
    pub fn dma(&mut self, mem: &Memory, line: u16) -> (u16, bool) {
        let next = usize::from((line + 1) & 1);
        self.rows[next].fill(0);
        if self.regs[CTRL] & 0x60 != 0x40 {
            return (0, false);
        }

        let mut dli = false;
        let mut clocks = 16;
        if line == FIRST_DMA {
            self.dll = u16::from_be_bytes([self.regs[DPPH], self.regs[DPPL]]);
            dli = self.zone(mem);
            clocks += 8;
        }
        if self.offset == 0 {
            clocks += 8;
        }
        self.objects(mem, next, &mut clocks);
        if self.offset == 0 {
            dli |= self.zone(mem);
        } else {
            self.offset -= 1;
        }
        (clocks.min(BUDGET), dli)
    }

    fn objects(&mut self, mem: &Memory, buffer: usize, clocks: &mut u16) {
        let mut list = self.list;
        let ctrl = self.regs[CTRL];
        let row = &mut self.rows[buffer];
        // Every header and graphic consumes bus time. A missing terminator
        // cannot keep the host here past the current scanline.
        while *clocks < BUDGET {
            let lo = mem.read(list);
            let mode = mem.read(list.wrapping_add(1));
            if mode & 0x5f == 0 {
                break;
            }
            let hi = mem.read(list.wrapping_add(2));
            let (indirect, attributes) = if mode & 31 == 0 {
                self.wide = mode & 0x80 != 0;
                let attributes = mem.read(list.wrapping_add(3));
                list = list.wrapping_add(5);
                *clocks += 10;
                (mode & 0x20 != 0, attributes)
            } else {
                list = list.wrapping_add(4);
                *clocks += 8;
                (false, mode)
            };
            let mut x = mem.read(list.wrapping_sub(1));
            let palette = (attributes >> 5) << 2;
            let width = 32 - (attributes & 31);
            let mut ptr = u16::from_be_bytes([hi, lo]);
            if !indirect {
                ptr = ptr.wrapping_add(u16::from(self.offset) << 8);
            }
            let double = indirect && ctrl & 0x10 != 0;
            for _ in 0..width {
                let gfx = if indirect {
                    *clocks += 3;
                    u16::from_be_bytes([self.regs[CHARBASE].wrapping_add(self.offset), mem.read(ptr)])
                } else {
                    ptr
                };
                ptr = ptr.wrapping_add(1);
                // Holey DMA gives objects transparent padding in odd 2K
                // or 4K blocks, leaving those bytes free for CPU code.
                if gfx >= 0x8000 && gfx & self.holes != 0 {
                    *clocks += if double { 6 } else { 3 };
                    break;
                }
                for i in 0..=u16::from(double) {
                    *clocks += 3;
                    if *clocks > BUDGET {
                        return;
                    }
                    let data = mem.read(gfx.wrapping_add(i));
                    let mut put = |index: u8| {
                        if (index & 3 != 0 || ctrl & 4 != 0) && usize::from(x) < row.len() {
                            row[usize::from(x)] = index;
                        }
                        x = x.wrapping_add(1);
                    };
                    if self.wide {
                        // 160B: the low nibble supplies two extra palette
                        // bits for each pixel. 320B reads these as color.
                        put((palette & 16) | (data & 12) | (data >> 6));
                        put((palette & 16) | ((data & 3) << 2) | ((data >> 4) & 3));
                    } else {
                        for shift in [6, 4, 2, 0] {
                            put(palette | ((data >> shift) & 3));
                        }
                    }
                }
            }
        }
    }

    pub fn paint(&self, line: u16, start: usize, pixels: &mut [u16]) {
        let row = &self.rows[usize::from(line & 1)];
        let ctrl = self.regs[CTRL];
        for (x, pixel) in (start..).zip(pixels) {
            let pair = row[x / 2];
            let index = match ctrl & 3 {
                // 320B/D: two two-bit colors with the high palette bit.
                2 if x & 1 == 0 => (pair & 18) | ((pair >> 3) & 1),
                2 => (pair & 16) | ((pair & 1) << 1) | ((pair >> 2) & 1),
                // 320A/C: a set bit selects the palette's second color.
                3 if x & 1 == 0 => pair & 30,
                3 => (pair & 28) | ((pair & 1) << 1),
                // 160A/B: repeat each color for two dots.
                _ => pair,
            };
            let reg = if index & 3 == 0 { 0 } else { usize::from(index) };
            let mask = if ctrl & 0x80 != 0 { 15 } else { 255 };
            *pixel = NTSC[usize::from(self.regs[reg] & mask)];
        }
    }
}

// Approximate YIQ model. Fixed chroma, 25.7 degrees per hue, sixteen
// luminosity levels. Hue zero and color-kill output are achromatic.
const NTSC: [u16; 256] = {
    let chroma = [
        [0, 0, 0],
        [32, 11, -141],
        [63, -12, -103],
        [82, -33, -44],
        [84, -48, 24],
        [70, -53, 87],
        [42, -47, 133],
        [6, -32, 152],
        [-32, -11, 141],
        [-63, 12, 103],
        [-82, 33, 44],
        [-84, 48, -24],
        [-70, 53, -87],
        [-42, 47, -132],
        [-6, 32, -152],
        [32, 11, -141],
    ];
    const fn clamp(n: i32) -> u16 {
        if n < 0 {
            0
        } else if n > 255 {
            255
        } else {
            n as u16
        }
    }
    let mut colors = [0; 256];
    let mut i = 0;
    while i < colors.len() {
        let y = (i as i32 & 15) * 17;
        let [r, g, b] = chroma[i / 16];
        colors[i] = (clamp(y + r) >> 3) << 11 | (clamp(y + g) >> 2) << 5 | (clamp(y + b) >> 3);
        i += 1;
    }
    colors
};
