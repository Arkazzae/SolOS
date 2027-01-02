//! The HuC6270 video display controller: 32 K words of video memory, a tile map and 64 sprites, two DMA channels and
//! a raster counter, drawn a line at a time.
//!
//! The vertical state machine (sync, start, display, end) is as MAME's huc6270 (BSD) has it. The horizontal side of
//! a line is reduced to the moments a program can see, with the timing measured on the console in the notes that
//! come with HuC (examples/asm/elmer/doc/pcengine-notes.txt): where the scroll registers are taken and how long
//! before that the raster interrupt comes (`raster_time`), the vertical blank, and how long a DMA takes.

use crate::vce::Vce;
use crate::vpc::Vpc;
use savestate::state;

pub const MAX_WIDTH: usize = 1024;
pub const MAX_HEIGHT: usize = 242;

const VSW: u8 = 0;
const VDS: u8 = 1;
const VDW: u8 = 2;
const VCR: u8 = 3;

const BUSY: u8 = 0x40;
const VERTICAL_BLANK: u8 = 0x20;
const DMA_DONE: u8 = 0x10;
const SATB_DONE: u8 = 0x08;
const RASTER: u8 = 0x04;
const OVERFLOW: u8 = 0x02;
const COLLISION: u8 = 0x01;

const INCREMENT: [u16; 4] = [1, 32, 64, 128];

const DMA_NONE: u8 = 0;
const DMA_SATB: u8 = 1;
const DMA_VRAM: u8 = 2;

/// A pixel of a line's sprites: the sprite is in front of the background.
const IN_FRONT: u16 = 0x4000;

#[derive(Clone)]
pub struct Vdc {
    vram: Box<[u16; 0x8000]>,
    sat: Box<[u16; 256]>,
    status: u8,
    index: u8,
    mawr: u16,
    marr: u16,
    read_buffer: u16,
    write_latch: u16,
    cr: u16,
    rcr: u16,
    bxr: u16,
    byr: u16,
    mwr: u16,
    hsr: u16,
    hdr: u16,
    vpr: u16,
    vdw: u16,
    vcr: u16,
    dcr: u16,
    sour: u16,
    desr: u16,
    lenr: u16,
    dvssr: u16,
    /// The line of the tile map the next line starts from.
    byr_latch: u16,
    state: u8,
    to_go: i32,
    raster: u16,
    /// The vertical blank has begun in this frame: the DMA may run.
    blanked: bool,
    dvssr_written: bool,
    vblank_due: bool,
    /// Master clocks to the end of the running DMA; 0 is none.
    pub dma_left: u32,
    dma_kind: u8,
    vram_pending: bool,
    /// No background or sprites were on as the frame's blank began, so the next frame's display has nothing fetched
    /// (the "burst mode"): the program has the video memory to itself and the picture is the overscan colour.
    burst: bool,
    /// Master clocks per dot, from the VCE at the start of the line.
    divider: u32,

    // The picture; a frame's worth, made again by the next frame.
    frame: Vec<u16>,
    row: usize,
    width: usize,
    height: usize,
    background: Vec<u16>,
    sprites: Vec<u16>,
}

state!(Vdc {
    vram, sat, status, index, mawr, marr, read_buffer, write_latch, cr, rcr, bxr, byr, mwr, hsr, hdr, vpr, vdw, vcr, dcr,
    sour, desr, lenr, dvssr, byr_latch, state, to_go, raster, blanked, dvssr_written, vblank_due, dma_left, dma_kind,
    vram_pending, burst, divider
});

fn set_half(register: &mut u16, value: u8, high: bool) {
    *register = if high {
        (*register & 0x00ff) | (u16::from(value) << 8)
    } else {
        (*register & 0xff00) | u16::from(value)
    };
}

impl Vdc {
    pub fn new() -> Self {
        Self::with_frame(MAX_WIDTH * MAX_HEIGHT)
    }

    /// The second SuperGrafx controller supplies an index line to the VPC.
    /// Only the first controller needs storage for the composited frame.
    pub fn secondary() -> Self {
        Self::with_frame(0)
    }

    fn with_frame(pixels: usize) -> Self {
        Self {
            vram: vec![0; 0x8000].into_boxed_slice().try_into().unwrap(),
            sat: vec![0; 256].into_boxed_slice().try_into().unwrap(),
            status: 0,
            index: 0,
            mawr: 0,
            marr: 0,
            read_buffer: 0,
            write_latch: 0,
            cr: 0,
            rcr: 0,
            bxr: 0,
            byr: 0,
            mwr: 0,
            hsr: 0x0202,
            hdr: 0x041f,
            vpr: 0x0f02,
            vdw: 0x00ef,
            vcr: 0x0004,
            dcr: 0,
            sour: 0,
            desr: 0,
            lenr: 0,
            dvssr: 0,
            byr_latch: 0,
            state: VSW,
            to_go: 1,
            raster: 0x4000,
            blanked: false,
            dvssr_written: false,
            vblank_due: false,
            dma_left: 0,
            dma_kind: DMA_NONE,
            vram_pending: false,
            burst: false,
            divider: 4,
            frame: vec![0; pixels],
            row: 0,
            width: 256,
            height: 224,
            background: vec![0; MAX_WIDTH + 8],
            sprites: vec![0; MAX_WIDTH],
        }
    }

    pub fn validate(&self) -> bool {
        self.index < 32
            && self.state <= VCR
            && (1..=512).contains(&self.to_go)
            && self.dma_kind <= DMA_VRAM
            && matches!(self.divider, 2..=4)
            && (self.dma_left == 0) == (self.dma_kind == DMA_NONE)
    }

    pub fn irq(&self) -> bool {
        self.status & !BUSY != 0
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn frame(&self) -> &[u16] {
        &self.frame[..self.width * self.height]
    }

    pub fn vram(&self) -> &[u16] {
        &self.vram[..]
    }

    fn line_width(&self) -> usize {
        ((usize::from(self.hdr) & 0x7f) + 1) * 8
    }

    /// When the raster interrupt of the coming line is raised, in master clocks from the line's start. The scroll
    /// registers are taken at the start of the line, and the time from the interrupt to that depends on how wide the
    /// line is drawn and on the dot clock, not on the sync and start registers (Elmer's measurements, pcengine-notes).
    pub fn raster_time(&self) -> u32 {
        let reach = match self.divider {
            4 => 1288,
            3 => 1305,
            _ => 1324,
        };
        let line = (self.line_width() as u32) * self.divider;
        (crate::LINE_CLOCKS + line).saturating_sub(reach).min(crate::LINE_CLOCKS - 1)
    }

    /// When the vertical blank is due after the start of its line: nine dots, for all three dot clocks.
    pub fn vblank_time(&self) -> u32 {
        9 * self.divider
    }

    pub fn take_vblank_due(&mut self) -> bool {
        std::mem::take(&mut self.vblank_due)
    }

    fn next_state(&mut self) {
        match self.state {
            VSW => {
                self.state = VDS;
                self.to_go = i32::from(self.vpr >> 8) + 2;
            }
            VDS => {
                self.state = VDW;
                self.to_go = i32::from(self.vdw & 0x1ff) + 1;
                self.byr_latch = self.byr;
                self.blanked = false;
                self.row = 0;
            }
            VDW => {
                self.state = VCR;
                self.to_go = i32::from(self.vcr & 0xff);
                self.vblank_due = true;
            }
            _ => {
                self.state = VSW;
                self.to_go = i32::from(self.vpr & 0x1f) + 1;
            }
        }
    }

    /// The start of a line: the counters step and an active line is drawn, with the scroll registers as they are now.
    fn prepare_line(&mut self, vce: &Vce) -> Option<usize> {
        self.divider = vce.divider();
        self.byr_latch = self.byr_latch.wrapping_add(1);
        self.raster = self.raster.wrapping_add(1);
        // The counter is set a line before the display starts, so that a raster value of 64 is the display's first.
        if self.to_go == 2 && self.state == VDS {
            self.raster = 0x40;
        }
        self.to_go -= 1;
        while self.to_go == 0 {
            self.next_state();
        }
        if self.state == VDW && self.row < MAX_HEIGHT {
            if self.row == 0 {
                self.width = self.line_width();
            }
            let start = self.row * self.width;
            self.draw_indices();
            self.row += 1;
            self.height = self.row;
            Some(start)
        } else {
            None
        }
    }

    pub fn start_line(&mut self, vce: &Vce) {
        if let Some(start) = self.prepare_line(vce) {
            let pixels = &mut self.frame[start..start + self.width];
            for (dst, &index) in pixels.iter_mut().zip(&self.background) {
                *dst = vce.rgb[usize::from(index)];
            }
        }
    }

    /// HSW and HDS count eight-dot groups minus one. The VPC counter
    /// leads the VDC coordinates by 16 dots, so $0202 starts at dot 65.
    fn first_dot(&self) -> usize {
        let sync = usize::from(self.hsr & 31) + 1;
        let delay = usize::from((self.hsr >> 8) & 127) + 1;
        (sync + delay) * 8 + 17
    }

    /// The displayed rectangle follows VDC A. Each VDC still evaluates
    /// all its own sprites and raises interrupts even when hidden.
    pub fn start_pair(&mut self, other: &mut Self, vpc: &Vpc, vce: &Vce) {
        let active = other.prepare_line(vce).is_some();
        let Some(start) = self.prepare_line(vce) else { return };
        let a = self.first_dot();
        let b = other.first_dot();
        let right = if active { b + other.width } else { b };
        for (x, pixel) in self.frame[start..start + self.width].iter_mut().enumerate() {
            let dot = a + x;
            let index = if (b..right).contains(&dot) { other.background[dot - b] } else { 0x100 };
            *pixel = vce.rgb[usize::from(vpc.mix(dot, self.background[x], index))];
        }
    }

    /// The raster interrupt, for the line that just ended.
    pub fn compare_raster(&mut self) {
        if self.raster == self.rcr && self.cr & 4 != 0 {
            self.status |= RASTER;
        }
    }

    pub fn vertical_blank(&mut self) {
        if self.blanked {
            return;
        }
        if self.cr & 8 != 0 {
            self.status |= VERTICAL_BLANK;
        }
        self.blanked = true;
        if self.dvssr_written || self.dcr & 0x10 != 0 {
            self.dvssr_written = false;
            for i in 0..256 {
                self.sat[i] = self.vram[usize::from(self.dvssr.wrapping_add(i as u16)) & 0x7fff];
            }
            self.start_dma(DMA_SATB, 256);
        } else {
            self.start_pending_dma();
        }
    }

    /// The sync pulse from the VCE begins: the vertical counters restart.
    pub fn vsync_start(&mut self) {
        self.state = VCR;
        self.to_go = 0;
        while self.to_go == 0 {
            self.next_state();
        }
        self.burst = self.cr & 0xc0 == 0;
    }

    /// The pulse ends: a blank the display's own end did not bring happens now.
    pub fn vsync_end(&mut self) {
        self.vertical_blank();
    }

    fn start_dma(&mut self, kind: u8, words: u32) {
        self.dma_kind = kind;
        self.dma_left = (words * 4 + words / 16).max(1) * self.divider;
        self.status |= BUSY;
    }

    /// During the display a DMA waits for the blank, but with nothing being displayed the video memory is free: a game
    /// loading a level in burst mode expects its transfers to run at once, one after another.
    fn start_pending_dma(&mut self) {
        let free = self.blanked || self.burst || self.cr & 0xc0 == 0;
        if self.vram_pending && self.dma_kind == DMA_NONE && free {
            self.vram_pending = false;
            self.start_dma(DMA_VRAM, u32::from(self.lenr) + 1);
        }
    }

    #[inline(always)]
    pub fn tick_dma(&mut self, clocks: u32) {
        if self.dma_left != 0 {
            if self.dma_left <= clocks {
                self.finish_dma();
            } else {
                self.dma_left -= clocks;
            }
        }
    }

    /// The running DMA reaches its end.
    pub fn finish_dma(&mut self) {
        match self.dma_kind {
            DMA_SATB => {
                if self.dcr & 1 != 0 {
                    self.status |= SATB_DONE;
                }
            }
            DMA_VRAM => {
                let (source, destination) = (
                    if self.dcr & 4 != 0 { 0xffff } else { 1u16 },
                    if self.dcr & 8 != 0 { 0xffff } else { 1u16 },
                );
                loop {
                    // The upper half of the 64 K word space has no memory.
                    let data = if self.sour < 0x8000 { self.vram[usize::from(self.sour)] } else { 0 };
                    if self.desr < 0x8000 {
                        self.vram[usize::from(self.desr)] = data;
                    }
                    self.sour = self.sour.wrapping_add(source);
                    self.desr = self.desr.wrapping_add(destination);
                    self.lenr = self.lenr.wrapping_sub(1);
                    if self.lenr == 0xffff {
                        break;
                    }
                }
                if self.dcr & 2 != 0 {
                    self.status |= DMA_DONE;
                }
            }
            _ => {}
        }
        self.dma_left = 0;
        self.dma_kind = DMA_NONE;
        self.status &= !BUSY;
        self.start_pending_dma();
    }

    pub fn read(&mut self, offset: u16) -> u8 {
        match offset & 3 {
            0 => {
                let value = self.status;
                self.status &= BUSY;
                value
            }
            2 => self.read_buffer as u8,
            3 => {
                let value = (self.read_buffer >> 8) as u8;
                if self.index == 2 {
                    self.marr = self.marr.wrapping_add(INCREMENT[usize::from(self.cr >> 11) & 3]);
                    self.fill_read_buffer();
                }
                value
            }
            _ => 0,
        }
    }

    fn fill_read_buffer(&mut self) {
        self.read_buffer = if self.marr < 0x8000 { self.vram[usize::from(self.marr)] } else { 0 };
    }

    pub fn write(&mut self, offset: u16, value: u8) {
        match offset & 3 {
            0 => self.index = value & 0x1f,
            2 => self.write_register(value, false),
            3 => self.write_register(value, true),
            _ => {}
        }
    }

    fn write_register(&mut self, value: u8, high: bool) {
        match self.index {
            0x00 => set_half(&mut self.mawr, value, high),
            0x01 => {
                set_half(&mut self.marr, value, high);
                self.fill_read_buffer();
            }
            0x02 => {
                set_half(&mut self.write_latch, value, high);
                if high {
                    if self.mawr < 0x8000 {
                        self.vram[usize::from(self.mawr)] = self.write_latch;
                    }
                    self.mawr = self.mawr.wrapping_add(INCREMENT[usize::from(self.cr >> 11) & 3]);
                }
            }
            0x05 => set_half(&mut self.cr, value, high),
            0x06 => {
                set_half(&mut self.rcr, value, high);
                self.rcr &= 0x3ff;
            }
            0x07 => {
                set_half(&mut self.bxr, value, high);
                self.bxr &= 0x3ff;
            }
            0x08 => {
                set_half(&mut self.byr, value, high);
                self.byr &= 0x1ff;
                // Takes effect on the next line, with that line's step of one added.
                self.byr_latch = self.byr;
            }
            0x09 => set_half(&mut self.mwr, value, high),
            0x0a => set_half(&mut self.hsr, value, high),
            0x0b => set_half(&mut self.hdr, value, high),
            0x0c => set_half(&mut self.vpr, value, high),
            0x0d => set_half(&mut self.vdw, value, high),
            0x0e => set_half(&mut self.vcr, value, high),
            0x0f => set_half(&mut self.dcr, value, high),
            0x10 => set_half(&mut self.sour, value, high),
            0x11 => set_half(&mut self.desr, value, high),
            0x12 => {
                set_half(&mut self.lenr, value, high);
                if high {
                    self.vram_pending = true;
                    self.start_pending_dma();
                }
            }
            0x13 => {
                set_half(&mut self.dvssr, value, high);
                self.dvssr_written = true;
            }
            _ => {}
        }
    }

    /// The tile map's line as pixel colour indices, 0 for transparent, into `background`.
    fn draw_background(&mut self, width: usize) {
        let shift = [5, 6, 7, 7][usize::from(self.mwr >> 4) & 3];
        let column_mask = (1u32 << shift) - 1;
        let y = u32::from(self.byr_latch & if self.mwr & 0x40 != 0 { 0x1ff } else { 0xff });
        let row = y & 7;
        let map_row = (y >> 3) << shift;
        let mut column = u32::from(self.bxr >> 3) & column_mask;
        let mut x = 0;
        let mut skip = usize::from(self.bxr & 7);
        while x < width {
            let entry = self.vram[((map_row | column) & 0x7fff) as usize];
            let palette = entry >> 12;
            let tile = (u32::from(entry & 0x0fff) << 4) + row;
            let low = self.vram[(tile & 0x7fff) as usize];
            let high = self.vram[((tile + 8) & 0x7fff) as usize];
            for pixel in skip..8 {
                if x == width {
                    break;
                }
                let bit = 7 - pixel;
                let colour = ((low >> bit) & 1) | (((low >> (8 + bit)) & 1) << 1) | (((high >> bit) & 1) << 2)
                    | (((high >> (8 + bit)) & 1) << 3);
                self.background[x] = if colour == 0 { 0 } else { colour | (palette << 4) };
                x += 1;
            }
            skip = 0;
            column = (column + 1) & column_mask;
        }
    }

    /// The sprites on this line, into `sprites`; the first in the table wins a pixel.
    fn draw_sprites(&mut self, width: usize) {
        self.sprites[..width].fill(0);
        let characters = usize::from(self.hdr & 0x7f) + 1;
        let per_line = match self.divider {
            4 => 42,
            3 => 56,
            _ => 85,
        };
        let two_clocks = self.mwr & 0x0c != 0;
        let slots = per_line - 2usize.min(per_line) - characters.min(per_line - 2);
        let most_cells = (slots * if two_clocks { 1 } else { 2 }).min(16);
        let most_searched = (characters * 2 + usize::from(!two_clocks)).min(64);
        let raster = i32::from(self.raster) - 1;
        let mut cells = 0;
        for index in 0..most_searched {
            let at = index * 4;
            let (y, x, pattern_word, attributes) =
                (self.sat[at] & 0x3ff, self.sat[at + 1] & 0x3ff, self.sat[at + 2] & 0x7ff, self.sat[at + 3]);
            let height = [16, 32, 64, 64][usize::from(attributes >> 12) & 3];
            let mut line = raster - i32::from(y);
            if !(0..height).contains(&line) {
                continue;
            }
            if attributes & 0x8000 != 0 {
                line = height - 1 - line;
            }
            let palette = attributes & 15;
            let front = if attributes & 0x80 != 0 { IN_FRONT } else { 0 };
            let flip = attributes & 0x800 != 0;
            let wide = attributes & 0x100 != 0;
            let mut pattern = pattern_word >> 1;
            let lsb = pattern_word & 1 != 0;
            let cgy = (attributes >> 12) & 3;
            if cgy & 1 != 0 {
                pattern &= !2;
            }
            if cgy & 2 != 0 {
                pattern &= !6;
            }
            let x = i32::from(x) - 32;
            let cells_here = if wide { 2 } else { 1 };
            if wide {
                pattern &= !1;
            }
            for cell in 0..cells_here {
                if cells == most_cells {
                    if most_cells > 0 && self.cr & 2 != 0 {
                        self.status |= OVERFLOW;
                    }
                    return;
                }
                cells += 1;
                let shown = if wide && flip { 1 - cell } else { cell };
                let part = pattern + shown as u16;
                self.draw_cell(width, x + cell * 16, part, line, flip, palette, front, index as u16, lsb);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cell(
        &mut self,
        width: usize,
        x: i32,
        pattern: u16,
        line: i32,
        flip: bool,
        palette: u16,
        front: u16,
        index: u16,
        lsb: bool,
    ) {
        let pattern = u32::from(pattern) + ((line as u32 >> 4) << 1);
        let address = (pattern << 6) + (line as u32 & 15);
        let word = |this: &Self, offset: u32| this.vram[((address + offset) & 0x7fff) as usize];
        let (b0, b1, b2, b3) = if self.mwr & 0x0c == 0x04 {
            if lsb {
                (word(self, 0x20), word(self, 0x30), 0, 0)
            } else {
                (word(self, 0x00), word(self, 0x10), 0, 0)
            }
        } else {
            (word(self, 0x00), word(self, 0x10), word(self, 0x20), word(self, 0x30))
        };
        if (b0 | b1 | b2 | b3) == 0 {
            return;
        }
        for pixel in 0..16i32 {
            let bit = 15 - pixel;
            let colour = ((b0 >> bit) & 1) | (((b1 >> bit) & 1) << 1) | (((b2 >> bit) & 1) << 2) | (((b3 >> bit) & 1) << 3);
            if colour == 0 {
                continue;
            }
            let position = x + if flip { 15 - pixel } else { pixel };
            if !(0..width as i32).contains(&position) {
                continue;
            }
            let place = &mut self.sprites[position as usize];
            if *place == 0 {
                *place = front | (index << 8) | (palette << 4) | colour;
            } else if (*place >> 8) & 0x3f == 0 && index != 0 && self.cr & 1 != 0 {
                self.status |= COLLISION;
            }
        }
    }

    /// Resolve sprites over tiles while keeping the nine-bit pixel code
    /// for the priority controller. The tile row is scratch after this.
    fn draw_indices(&mut self) {
        let width = self.line_width();
        let frame_width = self.width;
        let background_on = self.cr & 0x80 != 0 && !self.burst;
        let sprites_on = self.cr & 0x40 != 0 && !self.burst;
        if background_on {
            self.draw_background(width);
        }
        if sprites_on {
            self.draw_sprites(width);
        }
        let drawn = width.min(frame_width);
        for x in 0..drawn {
            let sprite = if sprites_on { self.sprites[x] } else { 0 };
            let colour = sprite & 0xff;
            self.background[x] = if background_on {
                let tile = self.background[x];
                if colour != 0 && (sprite & IN_FRONT != 0 || tile == 0) { 0x100 | colour } else { tile }
            } else if sprites_on {
                0x100 | colour
            } else {
                0x100
            };
        }
        self.background[drawn..frame_width].fill(0x100);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn register(vdc: &mut Vdc, index: u8, value: u16) {
        vdc.write(0, index);
        vdc.write(2, value as u8);
        vdc.write(3, (value >> 8) as u8);
    }

    #[test]
    fn video_memory_is_written_at_the_high_byte_and_read_ahead() {
        let mut vdc = Vdc::new();
        register(&mut vdc, 0, 0x1234);
        register(&mut vdc, 2, 0xabcd);
        assert_eq!(vdc.vram[0x1234], 0xabcd);
        assert_eq!(vdc.mawr, 0x1235);
        register(&mut vdc, 5, 2 << 11);
        register(&mut vdc, 2, 0x5555);
        assert_eq!(vdc.mawr, 0x1235 + 64);
        vdc.vram[0x2000] = 0x1111;
        vdc.vram[0x2040] = 0x2222;
        register(&mut vdc, 1, 0x2000);
        assert_eq!(vdc.read_buffer, 0x1111);
        vdc.write(0, 2);
        assert_eq!(vdc.read(2), 0x11);
        assert_eq!(vdc.read(3), 0x11);
        assert_eq!(vdc.read_buffer, 0x2222);
    }

    #[test]
    fn the_status_read_clears_the_flags() {
        let mut vdc = Vdc::new();
        vdc.status = VERTICAL_BLANK | RASTER | BUSY;
        assert!(vdc.irq());
        assert_eq!(vdc.read(0), VERTICAL_BLANK | RASTER | BUSY);
        assert_eq!(vdc.status, BUSY);
        assert!(!vdc.irq());
    }

    #[test]
    fn a_dma_waits_for_the_blank_and_takes_its_time() {
        let mut vdc = Vdc::new();
        vdc.vram[0x100] = 0xbeef;
        vdc.vram[0x101] = 0xcafe;
        register(&mut vdc, 0x0f, 2);
        register(&mut vdc, 0x10, 0x100);
        register(&mut vdc, 0x11, 0x200);
        // The display is on and it is not the blank yet.
        register(&mut vdc, 5, 0x80);
        register(&mut vdc, 0x12, 1);
        assert_eq!(vdc.dma_left, 0);
        vdc.blanked = false;
        vdc.vertical_blank();
        assert_eq!(vdc.dma_left, (2 * 4) * 4);
        assert_eq!(vdc.status & BUSY, BUSY);
        vdc.finish_dma();
        assert_eq!((vdc.vram[0x200], vdc.vram[0x201]), (0xbeef, 0xcafe));
        assert_eq!(vdc.status & DMA_DONE, DMA_DONE);
        assert_eq!(vdc.lenr, 0xffff);
        assert_eq!(vdc.status & BUSY, 0);
    }

    #[test]
    fn with_the_display_off_a_dma_starts_at_once() {
        let mut vdc = Vdc::new();
        register(&mut vdc, 0x12, 1);
        assert_eq!(vdc.dma_left, (2 * 4) * 4);
    }

    #[test]
    fn the_sprite_table_copy_is_1040_cycles() {
        let mut vdc = Vdc::new();
        vdc.vram[0x7f00] = 123;
        register(&mut vdc, 0x13, 0x7f00);
        vdc.vertical_blank();
        assert_eq!(vdc.sat[0], 123);
        assert_eq!(vdc.dma_left, 1040 * 4);
    }

    #[test]
    fn a_sixteen_by_sixteen_sprite_lands_at_its_position() {
        let mut vdc = Vdc::new();
        let vce = Vce::new();
        vdc.divider = 4;
        // Sprite 0, at the top left of the display, pattern 1, its top line solid in colour 3.
        vdc.sat[0] = 64;
        vdc.sat[1] = 32;
        vdc.sat[2] = 1 << 1;
        vdc.sat[3] = 2;
        vdc.vram[0x40] = 0xffff;
        vdc.vram[0x50] = 0xffff;
        vdc.raster = 65;
        vdc.draw_sprites(256);
        assert_eq!(vdc.sprites[0], (2 << 4) | 3);
        assert_eq!(vdc.sprites[15], (2 << 4) | 3);
        assert_eq!(vdc.sprites[16], 0);
        let _ = vce;
    }

    #[test]
    fn a_flipped_wide_sprite_swaps_its_halves() {
        let mut vdc = Vdc::new();
        vdc.divider = 4;
        vdc.sat[0] = 64;
        vdc.sat[1] = 32;
        vdc.sat[2] = 2 << 1;
        // Wide, flipped.
        vdc.sat[3] = 0x100 | 0x800;
        // The left half of the pattern (pattern 2) is solid, the right (pattern 3) is empty.
        vdc.vram[2 << 6] = 0xffff;
        vdc.raster = 65;
        vdc.draw_sprites(256);
        assert_eq!(vdc.sprites[0], 0, "the right half of the picture is on the left now");
        assert_eq!(vdc.sprites[16], 1);
        assert_eq!(vdc.sprites[31], 1);
    }

    #[test]
    fn the_seventeenth_cell_is_not_drawn() {
        let mut vdc = Vdc::new();
        vdc.divider = 4;
        register(&mut vdc, 5, 2);
        vdc.vram[0x40] = 0xffff;
        for i in 0..17 {
            vdc.sat[i * 4] = 64;
            vdc.sat[i * 4 + 1] = 32 + (i as u16) * 16;
            vdc.sat[i * 4 + 2] = 1 << 1;
        }
        vdc.raster = 65;
        vdc.draw_sprites(320);
        assert_eq!(vdc.sprites[15 * 16] & 0xff, 1);
        assert_eq!(vdc.sprites[16 * 16], 0);
        assert_eq!(vdc.status & OVERFLOW, OVERFLOW);
    }

    #[test]
    fn a_tile_is_taken_from_the_map_and_scrolled() {
        let mut vdc = Vdc::new();
        // Map (32 wide) entry 1 of row 0 is tile $100, palette 5.
        vdc.vram[1] = 0x5100;
        vdc.vram[0x1000] = 0x00ff;
        vdc.byr_latch = 0;
        vdc.bxr = 8 + 3;
        vdc.draw_background(16);
        assert_eq!(vdc.background[0], 0x51);
        assert_eq!(vdc.background[4], 0x51);
        assert_eq!(vdc.background[5], 0, "the next map entry is empty");
    }

    #[test]
    fn raster_interrupt_time_follows_the_width() {
        let mut vdc = Vdc::new();
        vdc.divider = 4;
        vdc.hdr = 0x1f;
        assert_eq!(crate::LINE_CLOCKS - vdc.raster_time(), 264);
        vdc.hdr = 0x1d;
        assert_eq!(crate::LINE_CLOCKS - vdc.raster_time(), 264 + 16 * 4);
        vdc.divider = 3;
        vdc.hdr = 0x2b;
        assert_eq!(crate::LINE_CLOCKS - vdc.raster_time(), 249);
    }
}
