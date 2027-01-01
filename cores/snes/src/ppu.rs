//! Scanline renderer for tiled backgrounds, offset-per-tile and Mode 7.
//! Brightness and forced blank can change within a scanline.
use savestate::{BadState, State, state, take};

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 224;
pub const MAX_WIDTH: usize = 512;
pub const MAX_HEIGHT: usize = 478;

// Expand a planar byte into eight byte-wide pixel lanes. Decode each row
// once per sliver, rather than loading every bitplane again for each dot.
pub(crate) const SPREAD: [u64; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut dot = 0;
        while dot < 8 {
            table[byte] |= ((byte as u64 >> (7 - dot)) & 1) << (dot * 8);
            dot += 1;
        }
        byte += 1;
    }
    table
};

#[derive(Clone, Copy)]
struct Pixel {
    color: u16,
    rank: u8,
    layer: u8,  // BG1..BG4, OBJ, backdrop
    math: bool, // OBJ palettes 0..3 never participate on the main screen
}

/// A line's layers before priority: each layer's colors (OBJ is layer 4),
/// and for each rank the pixels of that rank. One layer owns each rank in
/// every mode, so the highest rank shown at a pixel is the one drawn there.
struct Planes {
    colors: [[u16; WIDTH]; 5],
    masks: [[u64; 4]; 16],
    layers: [u8; 16],
    ranks: u16,
    object_math: [u64; 4],
}

impl Planes {
    fn add(&mut self, rank: u8, layer: usize, mask: [u64; 4]) {
        if mask.iter().all(|&word| word == 0) {
            return;
        }
        let rank = usize::from(rank);
        debug_assert!(self.ranks & (1 << rank) == 0 || usize::from(self.layers[rank]) == layer);
        for (word, bits) in self.masks[rank].iter_mut().zip(mask) {
            *word |= bits;
        }
        self.layers[rank] = layer as u8;
        self.ranks |= 1 << rank;
    }
}

#[derive(Clone, Copy)]
struct MathLatch {
    color: u16,
    clip: bool,
    enabled: bool,
    blend: bool,
    half: bool,
}

/// Additional scanline latches. Kept in a separate record to preserve the
/// positional layout of earlier snapshots.
#[derive(Clone, Default)]
pub(crate) struct Raster {
    mosaic_left: u8,
    // INIDISP at each dot already displayed before a write to $2100.
    // Most lines have no such writes. Reuse the allocation between lines.
    display: Vec<u8>,
}

impl Raster {
    pub fn active(&self) -> bool {
        self.mosaic_left != 0 || !self.display.is_empty()
    }
}

impl State for Raster {
    fn save(&self, out: &mut Vec<u8>) {
        self.mosaic_left.save(out);
        out.extend_from_slice(&self.display);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        self.mosaic_left.load(input)?;
        if self.mosaic_left > 17 || input.len() > WIDTH {
            return Err(BadState);
        }
        self.display = take(input, input.len())?.to_vec();
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Ppu {
    pub regs: [u8; 64],
    pub raster: Raster,
    pub vram: Vec<u8>,
    cgram: [u8; 512],
    oam: [u8; 544],
    vaddr: u16,
    vbuffer: u16,
    caddr: u16,
    clatch: u8,
    oaddr: u16,
    olatch: u8,
    scroll: [u16; 8],
    scroll_latch: u8,
    // A,B,C,D,X,Y,HOFS,VOFS; the last two have their own values despite
    // sharing write ports with the tiled BG1 scroll registers.
    m7: [u16; 8],
    m7_latch: u8,
    fixed_color: u16,
    latch_h: u16,
    latch_v: u16,
    counter_high: [bool; 2],
    open: [u8; 2],
    pub vblank: bool,
    // Native-pitch canvas retains the other field when weaving interlace.
    // Low-res pixels are doubled here, so mid-frame hires changes cannot
    // reinterpret rows already rendered with a different stride.
    canvas: Vec<u16>,
    frame_interlace: bool,
    hires_seen: bool,
    height_seen: usize,
    pub output_width: usize,
    pub output_height: usize,
    pub picture: Vec<u16>,
}

state!(Ppu {
    regs,
    vram,
    cgram,
    oam,
    vaddr,
    vbuffer,
    caddr,
    clatch,
    oaddr,
    olatch,
    scroll,
    scroll_latch,
    m7,
    m7_latch,
    fixed_color,
    latch_h,
    latch_v,
    counter_high,
    open,
    vblank,
    canvas,
    frame_interlace,
    hires_seen,
    height_seen,
    output_width,
    output_height
});

impl Ppu {
    pub fn new() -> Self {
        let mut regs = [0; 64];
        regs[0] = 0x80;
        Self {
            regs,
            raster: Raster::default(),
            vram: vec![0; 65536],
            cgram: [0; 512],
            oam: [0; 544],
            vaddr: 0,
            vbuffer: 0,
            caddr: 0,
            clatch: 0,
            oaddr: 0,
            olatch: 0,
            scroll: [0; 8],
            scroll_latch: 0,
            m7: [0; 8],
            m7_latch: 0,
            fixed_color: 0,
            latch_h: 0,
            latch_v: 0,
            counter_high: [false; 2],
            open: [0; 2],
            vblank: false,
            canvas: vec![0; MAX_WIDTH * MAX_HEIGHT],
            frame_interlace: false,
            hires_seen: false,
            height_seen: HEIGHT,
            output_width: WIDTH,
            output_height: HEIGHT,
            picture: vec![0; WIDTH * HEIGHT],
        }
    }

    pub fn valid_state(&self) -> bool {
        self.caddr < 512
            && self.oaddr < 1024
            && self.fixed_color < 0x8000
            && matches!(self.output_width, WIDTH | MAX_WIDTH)
            && matches!(self.output_height, 224 | 239 | 448 | 478)
            && (HEIGHT..=239).contains(&self.height_seen)
    }

    fn vindex(&self) -> usize {
        let a = self.vaddr;
        let a = match self.regs[0x15] >> 2 & 3 {
            0 => a,
            1 => (a & 0xff00) | ((a & 0x1f) << 3) | ((a >> 5) & 7),
            2 => (a & 0xfe00) | ((a & 0x3f) << 3) | ((a >> 6) & 7),
            _ => (a & 0xfc00) | ((a & 0x7f) << 3) | ((a >> 7) & 7),
        };
        (usize::from(a) * 2) & 0xffff
    }

    fn vadvance(&mut self, high: bool) -> bool {
        if high == (self.regs[0x15] & 0x80 != 0) {
            self.vaddr = self.vaddr.wrapping_add(match self.regs[0x15] & 3 {
                0 => 1,
                1 => 32,
                _ => 128,
            });
            true
        } else {
            false
        }
    }

    fn prefetch(&mut self) {
        let i = self.vindex();
        self.vbuffer = u16::from_le_bytes([self.vram[i], self.vram[i + 1]]);
    }
    fn oindex(&self) -> usize {
        let a = usize::from(self.oaddr) & 0x3ff;
        if a < 512 { a } else { 512 + (a & 31) }
    }

    /// The DAC produces the first pixel at master clock 58, then a pair
    /// of half-pixels every four clocks. Delay shading those pixels until
    /// composition so a late change cannot recolour the whole line.
    pub fn display_change(&mut self, h: u16) {
        let dots = usize::from(h.saturating_sub(58).div_ceil(4)).min(WIDTH);
        if dots > self.raster.display.len() {
            self.raster.display.resize(dots, self.regs[0]);
        }
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        let index = usize::from(reg & 0x3f);
        if index == 6 {
            // All four BGs share one vertical counter. Only enabling the
            // first BG restarts the block. The next line consumes one tick.
            if value & 15 == 0 {
                self.raster.mosaic_left = 0;
            } else if self.regs[6] & 15 == 0 {
                self.raster.mosaic_left = (value >> 4) + 2;
            }
        }
        self.regs[index] = value;
        match index {
            2 | 3 => {
                self.oaddr = ((u16::from(self.regs[3] & 1) << 8) | u16::from(self.regs[2])) * 2;
            }
            4 => {
                let i = self.oindex();
                if i >= 512 {
                    self.oam[i] = value;
                } else if i & 1 == 0 {
                    self.olatch = value;
                } else {
                    self.oam[i - 1] = self.olatch;
                    self.oam[i] = value;
                }
                self.oaddr = self.oaddr.wrapping_add(1) & 0x3ff;
            }
            0x0d..=0x14 => {
                let n = index - 0x0d;
                if n < 2 {
                    self.m7[6 + n] = u16::from(value) << 8 | u16::from(self.m7_latch);
                    self.m7_latch = value;
                }
                self.scroll[n] = u16::from(value) << 8
                    | if n & 1 == 0 {
                        u16::from(self.scroll_latch & !7) | ((self.scroll[n] >> 8) & 7)
                    } else {
                        u16::from(self.scroll_latch)
                    };
                self.scroll_latch = value;
            }
            0x16 | 0x17 => {
                self.vaddr = if index == 0x16 {
                    self.vaddr & 0xff00 | u16::from(value)
                } else {
                    self.vaddr & 0xff | u16::from(value) << 8
                };
                self.prefetch();
            }
            0x18 | 0x19 => {
                if self.vblank || self.regs[0] & 0x80 != 0 {
                    let i = self.vindex() + (index & 1);
                    self.vram[i] = value;
                }
                self.vadvance(index == 0x19);
            }
            0x1b..=0x20 => {
                self.m7[index - 0x1b] = u16::from(value) << 8 | u16::from(self.m7_latch);
                self.m7_latch = value;
            }
            0x21 => self.caddr = u16::from(value) * 2,
            0x22 => {
                let i = usize::from(self.caddr);
                if i & 1 == 0 {
                    self.clatch = value;
                } else {
                    self.cgram[i - 1] = self.clatch;
                    self.cgram[i] = value & 0x7f;
                }
                self.caddr = (self.caddr + 1) & 511;
            }
            0x32 => {
                for ch in 0..3 {
                    if value & (0x20 << ch) != 0 {
                        self.fixed_color = (self.fixed_color & !(31 << (ch * 5)))
                            | (u16::from(value & 31) << (ch * 5));
                    }
                }
            }
            _ => {}
        }
    }

    pub fn latch_counters(&mut self, h: u16, v: u16) {
        self.latch_h = h;
        self.latch_v = v;
        self.regs[0x3f] |= 0x40;
    }

    pub fn read(&mut self, reg: u8, h: u16, v: u16, pal: bool) -> u8 {
        let reg = reg & 0x3f;
        let value = match reg {
            0x34..=0x36 => {
                let product = i32::from(self.m7[0] as i16) * i32::from((self.m7[1] >> 8) as i8);
                (product >> (8 * (reg - 0x34))) as u8
            }
            0x37 => {
                self.latch_counters(h, v);
                self.open[0]
            }
            0x38 => {
                let v = self.oam[self.oindex()];
                self.oaddr = (self.oaddr + 1) & 0x3ff;
                v
            }
            0x39 | 0x3a => {
                let high = reg == 0x3a;
                let value = (self.vbuffer >> if high { 8 } else { 0 }) as u8;
                if high == (self.regs[0x15] & 0x80 != 0) {
                    self.prefetch();
                    self.vadvance(high);
                }
                value
            }
            0x3b => {
                let mut v = self.cgram[usize::from(self.caddr)];
                if self.caddr & 1 != 0 {
                    v |= self.open[1] & 0x80;
                }
                self.caddr = (self.caddr + 1) & 511;
                v
            }
            0x3c | 0x3d => {
                let i = usize::from(reg - 0x3c);
                let count = if i == 0 { self.latch_h } else { self.latch_v };
                let v = if self.counter_high[i] {
                    (self.open[1] & 0xfe) | (count >> 8) as u8
                } else {
                    count as u8
                };
                self.counter_high[i] = !self.counter_high[i];
                v
            }
            0x3e => {
                self.catch_up_objects(h, v);
                self.regs[0x3e] & 0xc0 | 1 | (self.open[0] & 0x10)
            }
            0x3f => {
                let v =
                    self.regs[0x3f] & 0xc0 | 3 | if pal { 0x10 } else { 0 } | self.open[1] & 0x20;
                self.regs[0x3f] &= !0x40;
                self.counter_high = [false; 2];
                v
            }
            _ => self.open[if reg >= 0x3b { 1 } else { 0 }],
        };
        self.open[if reg >= 0x3b { 1 } else { 0 }] = value;
        value
    }

    pub fn begin_frame(&mut self) {
        self.raster.mosaic_left = 0;
        self.raster.display.clear();
        self.regs[0x3e] &= 0x3f;
        self.regs[0x3f] ^= 0x80;
        self.frame_interlace = self.regs[0x33] & 1 != 0;
        self.hires_seen = false;
        self.height_seen = HEIGHT;
    }
    pub fn interlace(&self) -> bool {
        self.frame_interlace
    }
    pub fn field(&self) -> bool {
        self.regs[0x3f] & 0x80 != 0
    }
    pub fn finish_frame(&mut self) {
        self.output_width = if self.hires_seen { MAX_WIDTH } else { WIDTH };
        self.output_height = self.height_seen * if self.frame_interlace { 2 } else { 1 };
        self.rebuild_picture();
    }
    pub fn rebuild_picture(&mut self) {
        self.picture
            .resize(self.output_width * self.output_height, 0);
        for y in 0..self.output_height {
            let source = &self.canvas[y * MAX_WIDTH..(y + 1) * MAX_WIDTH];
            let dest = &mut self.picture[y * self.output_width..(y + 1) * self.output_width];
            if self.output_width == MAX_WIDTH {
                dest.copy_from_slice(source);
            } else {
                for (pixel, pair) in dest.iter_mut().zip(source.chunks_exact(2)) {
                    *pixel = pair[0];
                }
            }
        }
    }
    pub fn begin_vblank(&mut self) {
        self.vblank = true;
        self.raster.mosaic_left = 0;
        self.raster.display.clear();
        if self.regs[0] & 0x80 == 0 {
            self.oaddr = ((u16::from(self.regs[3] & 1) << 8) | u16::from(self.regs[2])) * 2;
        }
    }

    fn color(&self, index: usize) -> u16 {
        u16::from_le_bytes([
            self.cgram[(index * 2) & 511],
            self.cgram[(index * 2 + 1) & 511],
        ])
    }

    fn tile_pixel(&self, base: usize, tile: usize, x: usize, y: usize, depth: usize) -> usize {
        let addr = base + tile * depth * 8 + y * 2;
        let mut color = 0;
        for plane in 0..depth {
            let byte = self.vram[(addr + (plane / 2) * 16 + (plane & 1)) & 0xffff];
            color |= usize::from(byte >> (7 - x) & 1) << plane;
        }
        color
    }

    fn tick_mosaic(&mut self, row: usize) {
        if self.regs[6] & 15 == 0 {
            return;
        }
        let size = (self.regs[6] >> 4) + 1;
        let left = self.raster.mosaic_left;
        self.raster.mosaic_left = if row == 0 || left == 1 {
            size
        } else if left == 0 {
            // An older mid-frame snapshot with no raster record.
            size - row as u8 % size
        } else {
            left - 1
        };
    }

    /// A size change affects the offset immediately, even when the old
    /// counter still has more rows left than the new block is tall.
    fn mosaic_y(&self, y: usize) -> i32 {
        let size = i32::from(self.regs[6] >> 4) + 1;
        y as i32 + i32::from(self.raster.mosaic_left) - size
    }

    fn background(&self, bg: usize, x: usize, y: usize, depth: usize) -> Option<(u16, u8)> {
        let mode = self.regs[5] & 7;
        if mode == 7 {
            return self.mode7(bg, x, y);
        }
        let size = if self.regs[5] & (0x10 << bg) != 0 {
            16
        } else {
            8
        };
        let hires = matches!(mode, 5 | 6);
        let tile_width = if hires { 16 } else { size };
        let mosaic = usize::from((self.regs[6] >> 4) + 1);
        let enabled = self.regs[6] & (1 << bg) != 0;
        let (x, y) = if enabled {
            (
                x - x % (mosaic << usize::from(hires)),
                (self.mosaic_y(y) & 1023) as usize,
            )
        } else {
            (x, y)
        };
        // SETINI selects the BG fetch row immediately. The output canvas
        // and field length still use the interlace bit latched at V=0.
        let y = if hires && self.regs[0x33] & 1 != 0 {
            y * 2 + usize::from(self.field() && !enabled)
        } else {
            y
        };
        let (x, y) = self.offset_coordinates(bg, x, y);
        let entry = self.map_entry(bg, x, y, tile_width, size);
        let mut px = x % tile_width;
        let mut py = y % size;
        if entry & 0x4000 != 0 {
            px = tile_width - 1 - px;
        }
        if entry & 0x8000 != 0 {
            py = size - 1 - py;
        }
        let tile = (usize::from(entry & 0x3ff) + px / 8 + py / 8 * 16) & 0x3ff;
        let base = usize::from(self.regs[0x0b + bg / 2] >> ((bg & 1) * 4) & 15) * 8192;
        let pixel = self.tile_pixel(base, tile, px % 8, py % 8, depth);
        if pixel == 0 {
            return None;
        }
        let palette = if depth == 8 {
            0
        } else {
            usize::from(entry >> 10 & 7) * (1 << depth) + if mode == 0 { bg * 32 } else { 0 }
        };
        let priority = self.background_priority(bg, entry);
        let color = if depth == 8 && self.regs[0x30] & 1 != 0 {
            Self::direct_color(pixel, usize::from(entry >> 10 & 7))
        } else {
            self.color(palette + pixel)
        };
        Some((color, priority))
    }

    fn background_priority(&self, bg: usize, entry: u16) -> u8 {
        let mode = self.regs[5] & 7;
        let high = entry & 0x2000 != 0;
        match mode {
            0 => match (bg, high) {
                (0, true) => 10,
                (1, true) => 9,
                (0, false) => 7,
                (1, false) => 6,
                (2, true) => 4,
                (3, true) => 3,
                (2, false) => 1,
                _ => 0,
            },
            1 => match (bg, high) {
                (2, true) if self.regs[5] & 8 != 0 => 12,
                (0, true) => 10,
                (1, true) => 9,
                (0, false) => 7,
                (1, false) => 6,
                (2, true) => 4,
                _ => 1,
            },
            _ => match (bg, high) {
                (0, true) => 10,
                (1, true) => 7,
                (0, false) => 4,
                _ => 1,
            },
        }
    }

    fn tile_row(&self, addr: usize, depth: usize) -> u64 {
        let plane_pair = |offset, shift| {
            (SPREAD[usize::from(self.vram[(addr + offset) & 0xffff])]
                | (SPREAD[usize::from(self.vram[(addr + offset + 1) & 0xffff])] << 1))
                << shift
        };
        let mut pixels = plane_pair(0, 0);
        if depth >= 4 {
            pixels |= plane_pair(16, 2);
        }
        if depth == 8 {
            pixels |= plane_pair(32, 4) | plane_pair(48, 6);
        }
        pixels
    }

    fn draw_tiled_background(
        &self,
        bg: usize,
        row: usize,
        depth: usize,
        screens: &mut [[Pixel; WIDTH]],
    ) {
        let select = self.regs[0x23 + bg / 2] >> ((bg & 1) * 4);
        let windowed = select & 0x0a != 0 && (self.regs[0x2e] | self.regs[0x2f]) & (1 << bg) != 0;
        if windowed {
            self.draw_tiled_background_inner::<true>(bg, row, depth, screens);
        } else {
            self.draw_tiled_background_inner::<false>(bg, row, depth, screens);
        }
    }

    #[inline(never)]
    fn draw_tiled_background_inner<const WINDOWED: bool>(
        &self,
        bg: usize,
        row: usize,
        depth: usize,
        screens: &mut [[Pixel; WIDTH]],
    ) {
        let mode = self.regs[5] & 7;
        let hires = matches!(mode, 5 | 6);
        let size = if self.regs[5] & (0x10 << bg) != 0 {
            16
        } else {
            8
        };
        let width = if hires { 16 } else { size };
        let base = usize::from(self.regs[0x0b + bg / 2] >> ((bg & 1) * 4) & 15) * 8192;
        let y = if hires && self.regs[0x33] & 1 != 0 {
            row * 2 + usize::from(self.field())
        } else {
            row
        };
        let direct = depth == 8 && self.regs[0x30] & 1 != 0;
        let window = if WINDOWED { Self::window_mask(&self.regs, bg) } else { [0; 4] };
        let mut x = 0;
        let limit = WIDTH << usize::from(hires);
        while x < limit {
            let (sx, sy) = self.offset_coordinates(bg, x, y);
            let entry = self.map_entry(bg, sx, sy, width, size);
            let flip = entry & 0x4000 != 0;
            let px = (sx & (width - 1)) ^ if flip { width - 1 } else { 0 };
            let py = (sy & (size - 1)) ^ if entry & 0x8000 != 0 { size - 1 } else { 0 };
            let tile = (usize::from(entry & 0x3ff) + px / 8 + py / 8 * 16) & 0x3ff;
            let data = self.tile_row(base + tile * depth * 8 + (py & 7) * 2, depth);
            let count = (8 - (sx & 7)).min(limit - x);
            if data != 0 {
                let pixels = data.to_le_bytes();
                let palette = usize::from(entry >> 10 & 7);
                let palette_base = if depth == 8 {
                    0
                } else {
                    (palette << depth) + if mode == 0 { bg * 32 } else { 0 }
                };
                let rank = self.background_priority(bg, entry) + 1;
                for (screen, line) in screens.iter_mut().enumerate() {
                    if self.regs[0x2c + screen] & (1 << bg) == 0 {
                        continue;
                    }
                    let masked = self.regs[0x2e + screen] & (1 << bg) != 0;
                    let mut dot = usize::from(hires && screen != ((x & 1) ^ 1));
                    while dot < count {
                        let index =
                            usize::from(pixels[((sx + dot) & 7) ^ if flip { 7 } else { 0 }]);
                        let screen_x = (x + dot) >> usize::from(hires);
                        dot += if hires { 2 } else { 1 };
                        if index == 0 || rank < line[screen_x].rank {
                            continue;
                        }
                        if WINDOWED && masked && Self::masked(&window, screen_x) {
                            continue;
                        }
                        line[screen_x] = Pixel {
                            color: if direct {
                                Self::direct_color(index, palette)
                            } else {
                                self.color(palette_base + index)
                            },
                            rank,
                            layer: bg as u8,
                            math: true,
                        };
                    }
                }
            }
            x += count;
        }
    }

    /// A low-resolution line's layers drawn into planes, then for each
    /// screen the highest rank it shows at each pixel, outside its windows.
    fn draw_planes(&mut self, row: usize, depths: &[usize; 4], layers: u8, screens: &mut [[Pixel; WIDTH]]) {
        let mut planes =
            Planes { colors: [[0; WIDTH]; 5], masks: [[0; 4]; 16], layers: [0; 16], ranks: 0, object_math: [0; 4] };
        let mode = self.regs[5] & 7;
        // A one-pixel mosaic can still address another row while the
        // previous size's vertical countdown runs out.
        let single = self.regs[6] >> 4 == 0 && self.raster.mosaic_left == 1;
        for (bg, &depth) in depths.iter().enumerate() {
            if depth == 0 || layers & (1 << bg) == 0 {
                continue;
            }
            if mode != 7 && (self.regs[6] & (1 << bg) == 0 || single) {
                self.draw_background_plane(bg, row + 1, depth, &mut planes);
            } else {
                for x in 0..WIDTH {
                    if let Some((color, rank)) = self.background(bg, x, row + 1, depth) {
                        planes.colors[bg][x] = color;
                        let mut mask = [0; 4];
                        mask[x / 64] = 1 << (x % 64);
                        planes.add(rank + 1, bg, mask);
                    }
                }
            }
        }
        let objects = self.objects(row);
        let mut ranks = [[0u64; 4]; 16];
        for (x, pixel) in objects.iter().enumerate() {
            if pixel.rank != 0 {
                planes.colors[4][x] = pixel.color;
                ranks[usize::from(pixel.rank)][x / 64] |= 1 << (x % 64);
                planes.object_math[x / 64] |= u64::from(pixel.math) << (x % 64);
            }
        }
        for rank in [3, 6, 9, 12] {
            planes.add(rank, 4, ranks[usize::from(rank)]);
        }
        let clipped = self.regs[0x2e] | self.regs[0x2f];
        let windows: [[u64; 4]; 5] = std::array::from_fn(|layer| {
            if clipped & (1 << layer) != 0 { Self::window_mask(&self.regs, layer) } else { [0; 4] }
        });
        for (screen, line) in screens.iter_mut().enumerate() {
            let shown = self.regs[0x2c + screen];
            let clipped = self.regs[0x2e + screen];
            let mut covered = [0u64; 4];
            let mut ranks = planes.ranks;
            while ranks != 0 {
                let rank = 15 - ranks.leading_zeros() as usize;
                ranks &= !(1 << rank);
                let layer = usize::from(planes.layers[rank]);
                if shown & (1 << layer) == 0 {
                    continue;
                }
                let window = if clipped & (1 << layer) != 0 { windows[layer] } else { [0; 4] };
                for word in 0..4 {
                    let mut take = planes.masks[rank][word] & !covered[word] & !window[word];
                    covered[word] |= take;
                    while take != 0 {
                        let x = word * 64 + take.trailing_zeros() as usize;
                        take &= take - 1;
                        line[x] = Pixel {
                            color: planes.colors[layer][x],
                            rank: rank as u8,
                            layer: layer as u8,
                            math: layer != 4 || planes.object_math[word] >> (x % 64) & 1 != 0,
                        };
                    }
                }
            }
        }
    }

    /// One low-resolution BG line without mosaic, a sliver at a time: its
    /// colors, and its pixels by the rank their tile's priority gives.
    fn draw_background_plane(&self, bg: usize, row: usize, depth: usize, planes: &mut Planes) {
        let mode = self.regs[5] & 7;
        let size = if self.regs[5] & (0x10 << bg) != 0 { 16 } else { 8 };
        let base = usize::from(self.regs[0x0b + bg / 2] >> ((bg & 1) * 4) & 15) * 8192;
        let direct = depth == 8 && self.regs[0x30] & 1 != 0;
        // Opaque pixels of low- and high-priority tiles.
        let mut opaque = [[0u64; 4]; 2];
        let colors = &mut planes.colors[bg];
        let mut x = 0;
        while x < WIDTH {
            let (sx, sy) = self.offset_coordinates(bg, x, row);
            let entry = self.map_entry(bg, sx, sy, size, size);
            let flip = if entry & 0x4000 != 0 { 7 } else { 0 };
            let px = (sx & (size - 1)) ^ if flip != 0 { size - 1 } else { 0 };
            let py = (sy & (size - 1)) ^ if entry & 0x8000 != 0 { size - 1 } else { 0 };
            let tile = (usize::from(entry & 0x3ff) + px / 8 + py / 8 * 16) & 0x3ff;
            let data = self.tile_row(base + tile * depth * 8 + (py & 7) * 2, depth);
            let count = (8 - (sx & 7)).min(WIDTH - x);
            if data != 0 {
                let pixels = data.to_le_bytes();
                let palette = usize::from(entry >> 10 & 7);
                let palette_base = if depth == 8 {
                    0
                } else {
                    (palette << depth) + if mode == 0 { bg * 32 } else { 0 }
                };
                let mut bits = 0u64;
                for (dot, color) in colors[x..x + count].iter_mut().enumerate() {
                    let index = usize::from(pixels[((sx + dot) & 7) ^ flip]);
                    *color = if direct { Self::direct_color(index, palette) } else { self.color(palette_base + index) };
                    bits |= u64::from(index != 0) << dot;
                }
                let level = &mut opaque[usize::from(entry & 0x2000 != 0)];
                level[x / 64] |= bits << (x % 64);
                if x % 64 + count > 64 {
                    level[x / 64 + 1] |= bits >> (64 - x % 64);
                }
            }
            x += count;
        }
        planes.add(self.background_priority(bg, 0) + 1, bg, opaque[0]);
        planes.add(self.background_priority(bg, 0x2000) + 1, bg, opaque[1]);
    }

    fn map_entry(&self, bg: usize, x: usize, y: usize, width: usize, height: usize) -> u16 {
        let map = self.regs[7 + bg];
        let tx = x / width;
        let ty = y / height;
        let quadrant = if map & 1 != 0 { (tx / 32) & 1 } else { 0 }
            + if map & 2 != 0 {
                ((ty / 32) & 1) * if map & 1 != 0 { 2 } else { 1 }
            } else {
                0
            };
        let addr = (usize::from(map & 0xfc) * 512 + quadrant * 2048 + (ty % 32 * 32 + tx % 32) * 2)
            & 0xffff;
        u16::from_le_bytes([self.vram[addr], self.vram[(addr + 1) & 0xffff]])
    }

    fn offset_coordinates(&self, bg: usize, x: usize, y: usize) -> (usize, usize) {
        let mode = self.regs[5] & 7;
        let hires = usize::from(matches!(mode, 5 | 6));
        let h = usize::from(self.scroll[bg * 2] & 0x3ff) << hires;
        let v = usize::from(self.scroll[bg * 2 + 1] & 0x3ff);
        let (mut px, mut py) = (x + h, y + v);
        if bg >= 2 || !matches!(mode, 2 | 4 | 6) {
            return (px, py);
        }
        let column = x + (h & 7);
        // The first (possibly partial) column uses normal scroll. The
        // offset map is fetched a column ahead of the pixel pipeline.
        if column < (8 << hires) {
            return (px, py);
        }
        let ox = column - (8 << hires) + (usize::from(self.scroll[4] & 0x3f8) << hires);
        let oy = usize::from(self.scroll[5] & 0x3ff);
        let size = if self.regs[5] & 0x40 != 0 { 16 } else { 8 };
        let width = if hires != 0 { 16 } else { size };
        let horizontal = self.map_entry(2, ox, oy, width, size);
        let valid = 0x2000 << bg;
        if mode == 4 {
            if horizontal & valid != 0 {
                if horizontal & 0x8000 != 0 {
                    py = y + usize::from(horizontal & 0x3ff);
                } else {
                    px = column + usize::from(horizontal & 0x3f8);
                }
            }
        } else {
            let vertical = self.map_entry(2, ox, oy + 8, width, size);
            if horizontal & valid != 0 {
                px = column + usize::from(horizontal & 0x3f8);
            }
            if vertical & valid != 0 {
                py = y + usize::from(vertical & 0x3ff);
            }
        }
        (px, py)
    }

    fn direct_color(pixel: usize, palette: usize) -> u16 {
        (((pixel & 7) << 2)
            | ((pixel & 0x38) << 4)
            | ((pixel & 0xc0) << 7)
            | ((palette & 1) << 1)
            | ((palette & 2) << 5)
            | ((palette & 4) << 10)) as u16
    }

    fn mode7(&self, bg: usize, x: usize, y: usize) -> Option<(u16, u8)> {
        if bg > 1 || bg == 1 && self.regs[0x33] & 0x40 == 0 {
            return None;
        }
        let sign13 = |v: u16| i32::from(v & 0x1fff ^ 0x1000) - 0x1000;
        let clip = |v: i32| if v & 0x2000 != 0 { v | !1023 } else { v & 1023 };
        let a = i32::from(self.m7[0] as i16);
        let b = i32::from(self.m7[1] as i16);
        let c = i32::from(self.m7[2] as i16);
        let d = i32::from(self.m7[3] as i16);
        let cx = sign13(self.m7[4]);
        let cy = sign13(self.m7[5]);
        let hx = clip(sign13(self.m7[6]) - cx);
        let vy = clip(sign13(self.m7[7]) - cy);
        let mosaic = usize::from((self.regs[6] >> 4) + 1);
        let x = if self.regs[6] & (1 << bg) != 0 {
            x - x % mosaic
        } else {
            x
        };
        // In EXTBG, BG2 uses BG1's vertical mosaic enable.
        let y = if self.regs[6] & 1 != 0 {
            self.mosaic_y(y)
        } else {
            y as i32
        };
        let x = if self.regs[0x1a] & 1 != 0 { 255 - x } else { x } as i32;
        let y = if self.regs[0x1a] & 2 != 0 { 255 - y } else { y };
        let px = (((a * hx) & !63) + ((b * vy) & !63) + ((b * y) & !63) + (cx << 8) + a * x) >> 8;
        let py = (((c * hx) & !63) + ((d * vy) & !63) + ((d * y) & !63) + (cy << 8) + c * x) >> 8;
        let outside = (px | py) & !1023 != 0;
        let repeat = self.regs[0x1a] >> 6;
        if outside && repeat == 2 {
            return None;
        }
        let tile = if outside && repeat == 3 {
            0
        } else {
            let map = ((py as usize & 1023) / 8 * 128 + (px as usize & 1023) / 8) * 2;
            usize::from(self.vram[map])
        };
        let address = (tile * 64 + (py as usize & 7) * 8 + (px as usize & 7)) * 2 + 1;
        let pixel = usize::from(self.vram[address]);
        let (pixel, rank) = if bg == 0 {
            (pixel, 4)
        } else {
            (pixel & 127, if pixel & 128 != 0 { 7 } else { 1 })
        };
        if pixel == 0 {
            return None;
        }
        let color = if bg == 0 && self.regs[0x30] & 1 != 0 {
            Self::direct_color(pixel, 0)
        } else {
            self.color(pixel)
        };
        Some((color, rank))
    }

    // Keep the renderer's large working set out of the CPU event loop.
    #[inline(never)]
    pub fn render_line(&mut self, row: usize) {
        if let Some(target) = self.line_target(row) {
            let mut canvas = std::mem::take(&mut self.canvas);
            self.render_line_inner::<true>(row, &mut canvas[target * MAX_WIDTH..(target + 1) * MAX_WIDTH]);
            self.canvas = canvas;
        }
    }

    /// `render_line` into another canvas's row `line_target(row)`: a drawing
    /// thread's copy draws into the machine's.
    #[inline(never)]
    pub(crate) fn render_line_to(&mut self, row: usize, output: &mut [u16]) {
        self.render_line_inner::<true>(row, output);
    }

    /// The canvas row a line is drawn on, if it is drawn.
    pub(crate) fn line_target(&self, row: usize) -> Option<usize> {
        (row < 239).then(|| if self.frame_interlace { row * 2 + usize::from(self.field()) } else { row })
    }

    /// Advance the per-line latches on copies that skip this line.
    pub(crate) fn note_line(&mut self, row: usize) {
        if row < 239 {
            self.tick_mosaic(row);
            self.raster.display.clear();
            self.hires_seen |= matches!(self.regs[5] & 7, 5 | 6) || self.regs[0x33] & 8 != 0;
            self.height_seen = self.height_seen.max(row + 1);
        }
    }

    /// The flags drawing sets in STAT77 ($213E): too many sprites, or
    /// sprite tiles, on a line.
    pub(crate) fn sprite_flags(&self) -> u8 {
        self.regs[0x3e] & 0xc0
    }

    pub(crate) fn set_sprite_flags(&mut self, flags: u8) {
        self.regs[0x3e] = self.regs[0x3e] & 0x3f | flags & 0xc0;
    }

    /// The canvas, for the drawing thread to draw into.
    pub(crate) fn canvas_mut(&mut self) -> &mut [u16] {
        &mut self.canvas
    }

    /// A copy for drawing elsewhere, without a canvas of its own.
    pub(crate) fn drawing_copy(&self) -> Ppu {
        let mut copy = self.clone();
        (copy.canvas, copy.picture) = (Vec::new(), Vec::new());
        copy
    }

    /// The per-pixel reference path, as `render_line` draws it.
    #[cfg(test)]
    fn render_line_reference(&mut self, row: usize) {
        if let Some(target) = self.line_target(row) {
            let mut canvas = std::mem::take(&mut self.canvas);
            self.render_line_inner::<false>(row, &mut canvas[target * MAX_WIDTH..(target + 1) * MAX_WIDTH]);
            self.canvas = canvas;
        }
    }

    /// Line `row` into `output`, its canvas row.
    fn render_line_inner<const TILED: bool>(&mut self, row: usize, output: &mut [u16]) {
        self.tick_mosaic(row);
        if self.raster.display.is_empty() {
            self.draw_line::<TILED>(row, output, self.regs[0]);
        } else {
            self.shade_raster::<TILED>(row, output);
        }
    }

    #[inline(never)]
    fn shade_raster<const TILED: bool>(&mut self, row: usize, output: &mut [u16]) {
        self.raster.display.resize(WIDTH, self.regs[0]);
        let blank = self.raster.display.iter().all(|d| d & 0x80 != 0);
        self.draw_line::<TILED>(row, output, if blank { 0x80 } else { 15 });
        for (&d, pair) in self.raster.display.iter().zip(output.chunks_exact_mut(2)) {
            let level = if d & 0x80 == 0 { u16::from(d & 15) } else { 0 };
            pair[0] = Self::shade(pair[0], level);
            pair[1] = Self::shade(pair[1], level);
        }
        self.raster.display.clear();
    }

    fn draw_line<const TILED: bool>(&mut self, row: usize, output: &mut [u16], display: u8) {
        let mode = self.regs[5] & 7;
        let true_hires = matches!(mode, 5 | 6);
        let hires = true_hires || self.regs[0x33] & 8 != 0;
        self.hires_seen |= hires;
        self.height_seen = self.height_seen.max(row + 1);
        // A low-resolution main pixel only reads the subscreen when color
        // math actually blends it. Fixed-color math does not read it either.
        let render_sub = !TILED || hires || self.regs[0x30] & 2 != 0 && self.regs[0x31] & 0x3f != 0;
        let screen_count = if render_sub { 2 } else { 1 };
        let layers = self.regs[0x2c] | if render_sub { self.regs[0x2d] } else { 0 };
        let backdrop = Pixel {
            color: self.color(0),
            rank: 0,
            layer: 5,
            math: true,
        };
        let mut screens = [[backdrop; WIDTH]; 2];
        let depths = match self.regs[5] & 7 {
            0 => [2, 2, 2, 2],
            1 => [4, 4, 2, 0],
            2 => [4, 4, 0, 0],
            3 => [8, 4, 0, 0],
            4 => [8, 2, 0, 0],
            5 => [4, 2, 0, 0],
            6 => [4, 0, 0, 0],
            7 => [8, 8, 0, 0],
            _ => [0; 4],
        };
        if TILED && !true_hires && display & 0x80 == 0 {
            self.draw_planes(row, &depths, layers, &mut screens[..screen_count]);
        } else if display & 0x80 == 0 {
            for bg in (0..4).rev() {
                if depths[bg] == 0 || layers & (1 << bg) == 0 {
                    continue;
                }
                if TILED && mode != 7 && self.regs[6] & (1 << bg) == 0 {
                    self.draw_tiled_background(
                        bg,
                        row + 1,
                        depths[bg],
                        &mut screens[..screen_count],
                    );
                    continue;
                }
                for x in 0..WIDTH {
                    if true_hires {
                        for (screen, line) in screens[..screen_count].iter_mut().enumerate() {
                            if !self.enabled(screen, bg, x) {
                                continue;
                            }
                            let native = x * 2 + usize::from(screen == 0);
                            if let Some((color, rank)) =
                                self.background(bg, native, row + 1, depths[bg])
                            {
                                let pixel = Pixel {
                                    color,
                                    rank: rank + 1,
                                    layer: bg as u8,
                                    math: true,
                                };
                                if pixel.rank >= line[x].rank {
                                    line[x] = pixel;
                                }
                            }
                        }
                        continue;
                    }
                    if let Some((color, rank)) = self.background(bg, x, row + 1, depths[bg]) {
                        let pixel = Pixel {
                            color,
                            rank: rank + 1,
                            layer: bg as u8,
                            math: true,
                        };
                        for (screen, line) in screens[..screen_count].iter_mut().enumerate() {
                            if self.enabled(screen, bg, x) && pixel.rank >= line[x].rank {
                                line[x] = pixel;
                            }
                        }
                    }
                }
            }
            let objects = self.objects(row);
            for (x, pixel) in objects.into_iter().enumerate() {
                if pixel.rank == 0 {
                    continue;
                }
                for (screen, line) in screens[..screen_count].iter_mut().enumerate() {
                    if self.enabled(screen, 4, x) && pixel.rank > line[x].rank {
                        line[x] = pixel;
                    }
                }
            }
        }
        let brightness = if display & 0x80 == 0 {
            u16::from(display & 15)
        } else {
            0
        };
        if TILED && !hires && self.regs[0x30] & 0xc0 == 0 && self.regs[0x31] & 0x3f == 0 {
            for (&main, pair) in screens[0].iter().zip(output.chunks_exact_mut(2)) {
                pair.fill(Self::shade(main.color, brightness));
            }
            return;
        }
        if TILED && !hires && self.regs[0x30] & 0xf0 == 0 {
            // No clipping or color-window prevention: low-resolution
            // output needs neither a per-pixel window nor the hires latch.
            let math = self.regs[0x31];
            let fixed = self.regs[0x30] & 2 == 0;
            for ((&main, &sub), pair) in screens[0]
                .iter()
                .zip(&screens[1])
                .zip(output.chunks_exact_mut(2))
            {
                let color = if main.math && math & (1 << main.layer) != 0 {
                    Self::color_math(
                        main.color,
                        if !fixed && sub.rank != 0 {
                            sub.color
                        } else {
                            self.fixed_color
                        },
                        math & 0x80 != 0,
                        math & 0x40 != 0 && (fixed || sub.rank != 0),
                    )
                } else {
                    main.color
                };
                pair.fill(Self::shade(color, brightness));
            }
            return;
        }
        let color_window = Self::window_mask(&self.regs, 5);
        if TILED && !hires {
            // The color window's clipping and prevention once for the line:
            // math_latch and composite with the window's bits looked up.
            let control = self.regs[0x30];
            let math = self.regs[0x31];
            let region = |select: u8| -> [u64; 4] {
                std::array::from_fn(|word| match select {
                    0 => 0,
                    1 => !color_window[word],
                    2 => color_window[word],
                    _ => !0,
                })
            };
            let (clip, prevent) = (region(control >> 6), region(control >> 4 & 3));
            let fixed = control & 2 == 0;
            for (x, ((&main, &sub), pair)) in
                screens[0].iter().zip(&screens[1]).zip(output.chunks_exact_mut(2)).enumerate()
            {
                let clipped = Self::masked(&clip, x);
                let color = if clipped { 0 } else { main.color };
                let color = if !Self::masked(&prevent, x) && main.math && math & (1 << main.layer) != 0 {
                    Self::color_math(
                        color,
                        if !fixed && sub.rank != 0 { sub.color } else { self.fixed_color },
                        math & 0x80 != 0,
                        math & 0x40 != 0 && !clipped && (fixed || sub.rank != 0),
                    )
                } else {
                    color
                };
                pair.fill(Self::shade(color, brightness));
            }
            return;
        }
        let mut previous = MathLatch {
            color: backdrop.color,
            clip: true,
            enabled: false,
            blend: false,
            half: false,
        };
        for (x, ((&main, &sub), pair)) in screens[0]
            .iter()
            .zip(&screens[1])
            .zip(output.chunks_exact_mut(2))
            .enumerate()
        {
            let current = Self::math_latch(&self.regs, &color_window, x, main, sub);
            let odd = Self::composite(current, sub, self.fixed_color, self.regs[0x31]);
            // In hires, the sub half-pixel precedes the main half-pixel
            // and uses the color-math latch from the preceding main pixel.
            let even = if !hires {
                odd
            } else {
                let color = if previous.clip { 0 } else { sub.color };
                if previous.enabled {
                    Self::color_math(
                        color,
                        if previous.blend {
                            previous.color
                        } else {
                            self.fixed_color
                        },
                        self.regs[0x31] & 0x80 != 0,
                        previous.half,
                    )
                } else {
                    color
                }
            };
            pair[0] = Self::shade(even, brightness);
            pair[1] = Self::shade(odd, brightness);
            previous = current;
        }
    }

    /// INIDISP's brightness scales the analog output linearly, b/15 of the
    /// colour, rounded to the nearest step as bsnes' light table and
    /// Snes9x's mul_brightness do (EarthBound's HALKEN fade, one step
    /// darker when truncated).
    fn shade(color: u16, brightness: u16) -> u16 {
        if brightness == 15 {
            return color & 0x7fff;
        }
        if brightness == 0 {
            return 0;
        }
        let scale = |c: u16| (c * brightness + 7) / 15;
        scale(color & 31) | scale(color >> 5 & 31) << 5 | scale(color >> 10 & 31) << 10
    }

    /// A set bit means this layer is masked at x. Both windows use
    /// inclusive endpoints; an inverted empty window covers the screen.
    fn window(&self, layer: usize, x: usize) -> bool {
        Self::window_at(&self.regs, layer, x)
    }

    /// `window_at` for every x of a line at once: a bit for each, from the
    /// two windows' ranges, inverted and combined as the registers say.
    fn window_mask(regs: &[u8; 64], layer: usize) -> [u64; 4] {
        let select = regs[0x23 + layer / 2] >> ((layer & 1) * 4) & 15;
        let first = select & 2 != 0;
        let second = select & 8 != 0;
        if !first && !second {
            return [0; 4];
        }
        let inside = |left: u8, right: u8, invert: bool| -> [u64; 4] {
            let (left, right) = (usize::from(left), usize::from(right));
            std::array::from_fn(|word| {
                let (low, high) = (left.max(word * 64), right.min(word * 64 + 63));
                let bits = if low <= high { (!0u64 >> (63 - (high - low))) << (low - word * 64) } else { 0 };
                if invert { !bits } else { bits }
            })
        };
        let a = inside(regs[0x26], regs[0x27], select & 1 != 0);
        let b = inside(regs[0x28], regs[0x29], select & 4 != 0);
        let logic = regs[0x2a + layer / 4] >> ((layer % 4) * 2) & 3;
        std::array::from_fn(|w| match (first, second) {
            (true, false) => a[w],
            (false, true) => b[w],
            _ => match logic {
                0 => a[w] | b[w],
                1 => a[w] & b[w],
                2 => a[w] ^ b[w],
                _ => !(a[w] ^ b[w]),
            },
        })
    }

    fn masked(mask: &[u64; 4], x: usize) -> bool {
        mask[x >> 6 & 3] >> (x & 63) & 1 != 0
    }

    fn window_at(regs: &[u8; 64], layer: usize, x: usize) -> bool {
        let select = regs[0x23 + layer / 2] >> ((layer & 1) * 4) & 15;
        let first = select & 2 != 0;
        let second = select & 8 != 0;
        if !first && !second {
            return false;
        }
        let inside = |left: u8, right: u8| usize::from(left) <= x && x <= usize::from(right);
        let a = inside(regs[0x26], regs[0x27]) ^ (select & 1 != 0);
        let b = inside(regs[0x28], regs[0x29]) ^ (select & 4 != 0);
        match (first, second) {
            (true, false) => a,
            (false, true) => b,
            _ => match regs[0x2a + layer / 4] >> ((layer % 4) * 2) & 3 {
                0 => a | b,
                1 => a & b,
                2 => a ^ b,
                _ => !(a ^ b),
            },
        }
    }

    fn enabled(&self, screen: usize, layer: usize, x: usize) -> bool {
        self.regs[0x2c + screen] & (1 << layer) != 0
            && (self.regs[0x2e + screen] & (1 << layer) == 0 || !self.window(layer, x))
    }

    fn composite(latch: MathLatch, sub: Pixel, fixed_color: u16, math: u8) -> u16 {
        let color = if latch.clip { 0 } else { latch.color };
        if !latch.enabled {
            return color;
        }
        Self::color_math(
            color,
            if latch.blend { sub.color } else { fixed_color },
            math & 0x80 != 0,
            latch.half,
        )
    }

    fn math_latch(regs: &[u8; 64], color_window: &[u64; 4], x: usize, main: Pixel, sub: Pixel) -> MathLatch {
        let control = regs[0x30];
        let math = regs[0x31];
        let needs_window =
            matches!(control & 0x30, 0x10 | 0x20) || matches!(control & 0xc0, 0x40 | 0x80);
        let inside = needs_window && Self::masked(color_window, x);
        let clip = match control >> 6 {
            0 => false,
            1 => !inside,
            2 => inside,
            _ => true,
        };
        let prevent = match control >> 4 & 3 {
            0 => false,
            1 => !inside,
            2 => inside,
            _ => true,
        };
        let fixed = control & 2 == 0;
        let half = math & 0x40 != 0 && !clip && (fixed || sub.rank != 0);
        MathLatch {
            color: main.color,
            clip,
            enabled: !prevent && main.math && math & (1 << main.layer) != 0,
            blend: !fixed && sub.rank != 0,
            half,
        }
    }

    fn color_math(main: u16, sub: u16, subtract: bool, half: bool) -> u16 {
        let a = u32::from(main & 0x7fff);
        let b = u32::from(sub & 0x7fff);
        // Remove each channel's input parity to isolate carries at bits
        // 5/10/15. Spread those bits across their own five-bit channels.
        if subtract {
            let diff = a + 0x8420 - b;
            let carry = (diff - ((a ^ b) & 0x8420)) & 0x8420;
            let color = (diff - carry) & (carry - (carry >> 5));
            if half {
                ((color & 0x7bde) >> 1) as u16
            } else {
                color as u16
            }
        } else {
            let sum = a + b;
            let even = sum - ((a ^ b) & 0x0421);
            if half {
                (even >> 1) as u16
            } else {
                let carry = even & 0x8420;
                ((sum - carry) | (carry - (carry >> 5))) as u16
            }
        }
    }

    /// OAM is evaluated one line ahead. A STAT77 read can observe the
    /// result before the usual drawing pass has accumulated these flags.
    /// Only check pending rows on a read, without an extra scan every line.
    fn catch_up_objects(&mut self, h: u16, v: u16) {
        if self.vblank || self.regs[0] & 0x80 != 0 || self.sprite_flags() == 0xc0 {
            return;
        }
        let visible = if self.regs[0x33] & 4 == 0 { 224 } else { 239 };
        if v > 0 && v <= visible && h < 274 {
            // The previous scanline completed this row's fetches. From
            // HBlank (dot 274) onward, render_line already accounted for it.
            self.scan_objects::<false>(usize::from(v - 1), 340, &mut []);
        }
        if v < visible && h >= 66 {
            self.scan_objects::<false>(usize::from(v), h, &mut []);
        }
    }

    fn objects(&mut self, row: usize) -> [Pixel; WIDTH] {
        let mut pixels = [Pixel {
            color: 0,
            rank: 0,
            layer: 4,
            math: false,
        }; WIDTH];
        self.scan_objects::<true>(row, 340, &mut pixels);
        pixels
    }

    #[inline]
    fn scan_objects<const DRAW: bool>(&mut self, row: usize, h: u16, pixels: &mut [Pixel]) {
        const SIZES: [[(usize, usize); 2]; 8] = [
            [(8, 8), (16, 16)],
            [(8, 8), (32, 32)],
            [(8, 8), (64, 64)],
            [(16, 16), (32, 32)],
            [(16, 16), (64, 64)],
            [(32, 32), (64, 64)],
            [(16, 32), (32, 64)],
            [(16, 32), (32, 32)],
        ];
        let mut selected = [0; 32];
        let mut count = 0;
        let size = usize::from(self.regs[1] >> 5);
        let interlace = self.regs[0x33] & 2 != 0;
        let dimensions = |high: u8| {
            let (width, mut height) = SIZES[size][usize::from(high >> 1)];
            // Undocumented small 16x32 objects become 16x16 in OBJ interlace.
            if interlace && size >= 6 && high & 2 == 0 {
                height = 16;
            }
            (width, height)
        };
        let first = if self.regs[3] & 0x80 != 0 {
            usize::from(self.oaddr >> 2) & 127
        } else {
            0
        };
        // Evaluation is in OAM order. X=-256 is invisible but participates
        // in both limits; other fully offscreen objects are excluded.
        // Two dots to evaluate each OAM entry.
        for n in 0..usize::from(h / 2).min(128) {
            let i = (n + first) & 127;
            let high = self.oam[512 + i / 4] >> ((i % 4) * 2) & 3;
            let (width, height) = dimensions(high);
            // OBJ evaluation is a line ahead of BG drawing: OAM Y=0 starts
            // at output row 0, while BGs use PPU scanline 1 on that row.
            let y = row.wrapping_sub(usize::from(self.oam[i * 4 + 1])) & 255;
            if y >= height >> usize::from(interlace) {
                continue;
            }
            let x = usize::from(self.oam[i * 4]) | usize::from(high & 1) << 8;
            if x > 256 && x + width <= 512 {
                continue;
            }
            if count == 32 {
                self.regs[0x3e] |= 0x40;
                break;
            }
            selected[count] = i;
            count += 1;
        }
        // 34 slivers at two dots each starting at master clock 1080.
        if !DRAW && h < 338 {
            return;
        }
        let mut tiles = 0;
        // Fetch slivers in reverse OAM order, left to right on screen.
        // Overwrite nontransparent pixels as lower OAM indices are reached:
        // their OBJ priority wins before comparing against any background.
        'fetch: for &i in selected[..count].iter().rev() {
            let high = self.oam[512 + i / 4] >> ((i % 4) * 2) & 3;
            let (width, height) = dimensions(high);
            let x = usize::from(self.oam[i * 4]) | usize::from(high & 1) << 8;
            let y = row.wrapping_sub(usize::from(self.oam[i * 4 + 1])) & 255;
            let attr = self.oam[i * 4 + 3];
            let mut y = y << usize::from(interlace);
            if attr & 0x80 != 0 {
                y = if width == height {
                    height - 1 - y
                } else if y < width {
                    width - 1 - y
                } else {
                    width * 3 - 1 - y
                };
            }
            if interlace {
                y = if attr & 0x80 == 0 {
                    y + usize::from(self.field())
                } else {
                    y.wrapping_sub(usize::from(self.field()))
                };
            }
            let tile = usize::from(self.oam[i * 4 + 2]);
            let base = usize::from(self.regs[1] & 7) * 16384
                + if attr & 1 != 0 {
                    (usize::from(self.regs[1] >> 3 & 3) + 1) * 8192
                } else {
                    0
                };
            let rank = [3, 6, 9, 12][usize::from(attr >> 4 & 3)];
            for sliver in (0..width).step_by(8) {
                let sx = (x + sliver) & 511;
                if x != 256 && sx >= 256 && sx + 8 <= 512 {
                    continue;
                }
                if tiles == 34 {
                    self.regs[0x3e] |= 0x80;
                    break 'fetch;
                }
                tiles += 1;
                if !DRAW {
                    continue;
                }
                for dot in 0..8 {
                    let screen = (sx + dot) & 511;
                    if screen >= WIDTH {
                        continue;
                    }
                    let col = sliver + dot;
                    let px = if attr & 0x40 != 0 {
                        width - 1 - col
                    } else {
                        col
                    };
                    let tile =
                        (tile & 0xf0).wrapping_add(y / 8 * 16) & 0xf0 | ((tile + px / 8) & 15);
                    let pixel = self.tile_pixel(base, tile, px % 8, y % 8, 4);
                    if pixel != 0 {
                        pixels[screen] = Pixel {
                            color: self.color(128 + usize::from(attr >> 1 & 7) * 16 + pixel),
                            rank,
                            layer: 4,
                            math: attr & 8 != 0,
                        };
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "ppu_tests.rs"]
mod tests;
