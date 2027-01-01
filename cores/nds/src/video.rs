//! The two DS 2D engines and their nine independently routed VRAM banks.
//!
//! Scanline rendering follows GBATEK's DS Video and VRAM chapters. Pixels
//! are RGB555, with the upper LCD first in the host's 256 by 384 picture.
//! BG0 in 3D mode shows the layer `raster3d` drew for the last swapped frame.

use savestate::state;

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 192;
const CLEAR: u16 = 0x8000;
const START: [usize; 9] = [
    0, 0x20000, 0x40000, 0x60000, 0x80000, 0x90000, 0x94000, 0x98000, 0xa0000,
];
const SIZE: [usize; 9] = [
    0x20000, 0x20000, 0x20000, 0x20000, 0x10000, 0x4000, 0x4000, 0x8000, 0x4000,
];
const SPRITE_SIZES: [[(i32, i32); 4]; 3] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],
    [(16, 8), (32, 8), (32, 16), (64, 32)],
    [(8, 16), (8, 32), (16, 32), (32, 64)],
];

// Distinct internal spaces also represent banks not mapped to either CPU.
const BG_A: u8 = 0;
const BG_B: u8 = 1;
const OBJ_A: u8 = 2;
const OBJ_B: u8 = 3;
const BG_PAL_A: u8 = 4;
const BG_PAL_B: u8 = 5;
const OBJ_PAL_A: u8 = 6;
const OBJ_PAL_B: u8 = 7;
const ARM7: u8 = 8;
const LCDC: u8 = 9;
// 3D engine memories: four 128 KiB texture slots, six 16 KiB palette slots.
const TEX: u8 = 10;
const TEXPAL: u8 = 11;

#[derive(Clone)]
pub struct Video {
    pub frames: u64,
    pub line: u16,
    pub vram: Vec<u8>,
    pub palette: Vec<u8>,
    pub oam: Vec<u8>,
    pub regs: Vec<u8>,
    pub vramcnt: [u8; 9],
    pub powcnt: u16,
    picture: Vec<u16>,
    /// BG2 and BG3, first of A and then B; signed 20.8 coordinates.
    internal: [[i32; 2]; 4],
    capture_active: bool,
    /// The 3D layer, one RGBA pixel per byte quadruple: six-bit colors and a
    /// five-bit alpha.
    pub layer3d: Vec<u8>,
    /// Per space, the banks mapped into it as (start in `vram`, base offset in
    /// the space, size); derived from `vramcnt`, rebuilt when it changes.
    layout: [Vec<(usize, usize, usize)>; 12],
    /// Per space, the VRAM offset behind each 16 KiB page of it when exactly
    /// one bank serves the page (`UNMAPPED` when none, `OVERLAP` when
    /// several do), so a read is one lookup.
    pages: Vec<[u32; PAGES]>,
    /// Banks written (one bit each) since the 3D engine's copy of them was made.
    written: u16,
    /// The same since the 2D line thread's copy was brought up to date.
    lines_written: u16,
    /// Affine reference points (bit per engine, background and axis) a register write reloaded
    /// since the line thread's copy was made.
    reloaded: u8,
    /// In the line thread's copy: banks display capture wrote, and whether it reached the last
    /// line (which clears the capture bit in DISPCAPCNT).
    captured: u16,
    capture_finished: bool,
    /// The capture control's last byte (its enable bit) was written since the line thread's copy
    /// was made: the capture the thread finished does not clear the bit when it is taken.
    capture_rewritten: bool,
}

const PAGES: usize = 64;
const UNMAPPED: u32 = u32::MAX;
const OVERLAP: u32 = u32::MAX - 1;

state!(Video {
    frames,
    line,
    vram,
    palette,
    oam,
    regs,
    vramcnt,
    powcnt,
    picture,
    internal,
    capture_active,
    layer3d
});

impl Video {
    pub fn new() -> Self {
        Self {
            frames: 0,
            line: 0,
            vram: vec![0; 0xa4000],
            palette: vec![0; 0x800],
            oam: vec![0; 0x800],
            regs: vec![0; 0x2000],
            vramcnt: [0; 9],
            powcnt: 0x820f,
            picture: vec![0x7fff; WIDTH * HEIGHT * 2],
            internal: [[0; 2]; 4],
            capture_active: false,
            layer3d: vec![0; WIDTH * HEIGHT * 4],
            layout: Default::default(),
            written: 0x1ff,
            lines_written: 0x1ff,
            reloaded: 0,
            captured: 0,
            capture_finished: false,
            capture_rewritten: false,
            pages: vec![[UNMAPPED; PAGES]; 12],
        }
    }

    /// Sets one VRAMCNT register and refreshes the bank layout.
    pub fn set_vramcnt(&mut self, bank: usize, value: u8) {
        self.vramcnt[bank] = value;
        self.rebuild_layout();
    }

    /// Recomputes which banks serve each space; call after loading a state.
    pub fn rebuild_layout(&mut self) {
        // (After a state load nothing is known about the banks' contents.)
        self.written = 0x1ff;
        self.lines_written = 0x1ff;
        let mut layout: [Vec<(usize, usize, usize)>; 12] = Default::default();
        for bank in 0..9 {
            if let Some((space, base)) = self.mapping(bank) {
                layout[usize::from(space)].push((START[bank], base, SIZE[bank]));
            }
        }
        let mut pages = vec![[UNMAPPED; PAGES]; 12];
        for (space, entries) in layout.iter().enumerate() {
            for &(start, base, size) in entries {
                let first = base >> 14;
                for (page, slot) in pages[space].iter_mut().enumerate().take(((base + size) >> 14).min(PAGES)).skip(first) {
                    let at = (start + (page << 14) - base) as u32;
                    *slot = if *slot == UNMAPPED { at } else { OVERLAP };
                }
            }
        }
        self.layout = layout;
        self.pages = pages;
    }

    /// Texture and texture-palette memory as the 3D engine reads it: the
    /// texture slots are the mapped banks themselves, the palettes a copy of
    /// banks E to G laid out as one 96 KiB space (overlaps read OR-ed).
    pub fn texture_memory(&self, palettes: bool) -> crate::raster3d::Memory<'_> {
        let mut slots: [&[u8]; 4] = [&[]; 4];
        for &(start, base, size) in &self.layout[usize::from(TEX)] {
            slots[base >> 17 & 3] = &self.vram[start..start + size];
        }
        let mut palette = Vec::new();
        if palettes {
            palette = vec![0u8; 0x18000];
            for &(start, base, size) in &self.layout[usize::from(TEXPAL)] {
                let bytes = &self.vram[start..start + size];
                for (dst, src) in palette.iter_mut().skip(base).zip(bytes) {
                    *dst |= src;
                }
            }
        }
        crate::raster3d::Memory { slots, palette: palette.into() }
    }

    /// A bank's destination and byte offset, or no mapping when disabled.
    fn mapping(&self, bank: usize) -> Option<(u8, usize)> {
        let control = self.vramcnt[bank];
        if control & 0x80 == 0 {
            return None;
        }
        let mst = control & if !(2..7).contains(&bank) { 3 } else { 7 };
        let ofs = usize::from(control >> 3 & 3);
        if mst == 0 {
            return Some((LCDC, START[bank]));
        }
        match (bank, mst) {
            (0..=3, 1) => Some((BG_A, ofs * 0x20000)),
            (0..=3, 3) => Some((TEX, ofs * 0x20000)),
            (4, 3) => Some((TEXPAL, 0)),
            (5..=6, 3) => Some((TEXPAL, (ofs & 1) * 0x4000 + (ofs & 2) * 0x8000)),
            (0..=1, 2) => Some((OBJ_A, (ofs & 1) * 0x20000)),
            (2..=3, 2) => Some((ARM7, (ofs & 1) * 0x20000)),
            (2, 4) => Some((BG_B, 0)),
            (3, 4) => Some((OBJ_B, 0)),
            (4, 1) => Some((BG_A, 0)),
            (4, 2) => Some((OBJ_A, 0)),
            (4, 4) => Some((BG_PAL_A, 0)),
            (5..=6, 1) => Some((BG_A, (ofs & 1) * 0x4000 + (ofs & 2) * 0x8000)),
            (5..=6, 2) => Some((OBJ_A, (ofs & 1) * 0x4000 + (ofs & 2) * 0x8000)),
            (5..=6, 4) => Some((BG_PAL_A, (ofs & 1) * 0x4000)),
            (5..=6, 5) => Some((OBJ_PAL_A, 0)),
            (7, 1) => Some((BG_B, 0)),
            (7, 2) => Some((BG_PAL_B, 0)),
            (8, 1) => Some((BG_B, 0x8000)),
            (8, 2) => Some((OBJ_B, 0)),
            (8, 3) => Some((OBJ_PAL_B, 0)),
            _ => None,
        }
    }

    fn read_space(&self, space: u8, offset: usize) -> u8 {
        // Overlapping VRAM banks are wired together: reads OR their data,
        // and a write reaches each selected bank.
        match self.pages[usize::from(space)].get(offset >> 14) {
            Some(&UNMAPPED) | None => return 0,
            Some(&at) if at != OVERLAP => return self.vram[at as usize + (offset & 0x3fff)],
            _ => {}
        }
        let mut value = 0;
        for &(start, base, size) in &self.layout[usize::from(space)] {
            if offset >= base && offset - base < size {
                value |= self.vram[start + offset - base];
            }
        }
        value
    }

    fn space16(&self, space: u8, offset: usize) -> u16 {
        u16::from(self.read_space(space, offset))
            | u16::from(self.read_space(space, offset + 1)) << 8
    }

    fn cpu_space(arm9: bool, addr: u32) -> Option<(u8, usize)> {
        if addr >> 24 != 6 {
            return None;
        }
        let a = addr as usize;
        if !arm9 {
            return Some((ARM7, a & 0x3ffff));
        }
        Some(match addr & 0x00e0_0000 {
            0x0000_0000 => (BG_A, a & 0x7ffff),
            0x0020_0000 => (BG_B, a & 0x1ffff),
            0x0040_0000 => (OBJ_A, a & 0x3ffff),
            0x0060_0000 => (OBJ_B, a & 0x1ffff),
            _ => (LCDC, a & 0xfffff),
        })
    }

    /// Whether a CPU write to VRAM at `addr` lands in the bank display capture writes to.
    pub fn captures_into(&self, arm9: bool, addr: u32) -> bool {
        let dest = (read32(&self.regs, 0x64) >> 16 & 3) as usize;
        let Some((space, offset)) = Self::cpu_space(arm9, addr) else {
            return false;
        };
        self.layout[usize::from(space)]
            .iter()
            .any(|&(start, base, size)| offset >= base && offset - base < size && bank_of(start) == dest)
    }

    pub fn read_vram(&self, arm9: bool, addr: u32) -> u8 {
        Self::cpu_space(arm9, addr).map_or(0, |(space, offset)| self.read_space(space, offset))
    }

    /// Writes one byte lane. The caller must suppress CPU STRB writes on
    /// the ARM9 side; STRH/STR writes call this for each of their lanes.
    pub fn write_vram(&mut self, arm9: bool, addr: u32, value: u8) {
        let Some((space, offset)) = Self::cpu_space(arm9, addr) else {
            return;
        };
        for &(start, base, size) in &self.layout[usize::from(space)] {
            if offset >= base && offset - base < size {
                self.vram[start + offset - base] = value;
                self.written |= 1 << bank_of(start);
                self.lines_written |= 1 << bank_of(start);
            }
        }
    }

    /// Brings `job`'s copy of the texture slots, and with `palettes` of the texture palettes, up
    /// to date for a 3D frame drawn on another thread: a slot or the palettes are copied again
    /// only when another bank serves them or their bank was written since the last copy.
    pub fn copy_texture_memory(&mut self, job: &mut crate::raster3d::Job, palettes: bool) {
        let mut sources = [None; 4];
        for &(start, base, size) in &self.layout[usize::from(TEX)] {
            sources[base >> 17 & 3] = Some((start, size));
        }
        let mut copied = 0;
        for ((slot, source), &now) in job.slots.iter_mut().zip(&mut job.sources).zip(&sources) {
            let unchanged = *source == now && now.is_none_or(|(start, _)| self.written & 1 << bank_of(start) == 0);
            if !unchanged {
                slot.clear();
                if let Some((start, size)) = now {
                    slot.extend_from_slice(&self.vram[start..start + size]);
                }
                *source = now;
            }
            copied |= now.map_or(0, |(start, _)| 1 << bank_of(start));
        }
        self.written &= !copied;
        if palettes {
            let layout = &self.layout[usize::from(TEXPAL)];
            let banks = layout.iter().fold(0, |banks, &(start, ..)| banks | 1 << bank_of(start));
            if job.palette.len() != 0x18000 || job.palette_layout != *layout || self.written & banks != 0 {
                job.palette.clear();
                job.palette.resize(0x18000, 0);
                // Overlapping banks read OR-ed.
                for &(start, base, size) in layout {
                    for (dst, src) in job.palette.iter_mut().skip(base).zip(&self.vram[start..start + size]) {
                        *dst |= src;
                    }
                }
                job.palette_layout.clone_from(layout);
                self.written &= !banks;
            }
        }
    }

    pub fn read_register(&self, offset: usize) -> u8 {
        self.regs.get(offset).copied().unwrap_or(0)
    }

    pub fn write_register(&mut self, offset: usize, value: u8) {
        let Some(byte) = self.regs.get_mut(offset) else {
            return;
        };
        *byte = value;
        self.capture_rewritten |= offset == 0x67;
        let (engine, reg) = (offset / 0x1000, offset & 0xfff);
        if engine < 2 && ((0x28..=0x2f).contains(&reg) || (0x38..=0x3f).contains(&reg)) {
            let bg = (reg - 0x20) / 0x10;
            let axis = (reg & 0xf) / 4 - 2;
            let base = engine * 0x1000 + 0x28 + bg * 0x10 + axis * 4;
            self.internal[engine * 2 + bg][axis] = signed28(read32(&self.regs, base));
            self.reloaded |= 1 << ((engine * 2 + bg) * 2 + axis);
        }
    }

    pub fn frame(&self) -> &[u16] {
        &self.picture
    }
    pub fn top_frame(&self) -> &[u16] {
        &self.picture[..WIDTH * HEIGHT]
    }
    pub fn bottom_frame(&self) -> &[u16] {
        &self.picture[WIDTH * HEIGHT..]
    }

    /// What line 0 latches: whether capture runs this frame, and the affine backgrounds'
    /// reference points.
    fn start_frame(&mut self) {
        self.capture_active = read32(&self.regs, 0x64) & 0x8000_0000 != 0;
        for engine in 0..2 {
            for bg in 0..2 {
                for axis in 0..2 {
                    self.internal[engine * 2 + bg][axis] = signed28(read32(
                        &self.regs,
                        engine * 0x1000 + 0x28 + bg * 0x10 + axis * 4,
                    ));
                }
            }
        }
    }

    /// What every line does after it is drawn: the affine reference points move on.
    fn next_line(&mut self) {
        for engine in 0..2 {
            for bg in 0..2 {
                let base = engine * 0x1000 + 0x20 + bg * 0x10;
                self.internal[engine * 2 + bg][0] = self.internal[engine * 2 + bg][0]
                    .wrapping_add(i32::from(read16(&self.regs, base + 2) as i16));
                self.internal[engine * 2 + bg][1] = self.internal[engine * 2 + bg][1]
                    .wrapping_add(i32::from(read16(&self.regs, base + 6) as i16));
            }
        }
    }

    pub fn render_line(&mut self, line: usize) {
        if line >= HEIGHT {
            return;
        }
        if line == 0 {
            self.start_frame();
        }
        let mut main = self.render_engine(0, line, false);
        let mut sub = self.render_engine(1, line, false);
        if self.capture_active {
            // Only a capture using the composited graphics output needs a
            // separate draw when engine A is displaying VRAM, FIFO or white.
            let control = read32(&self.regs, 0x64);
            let uses_graphics = control >> 29 & 3 != 1 && control & (1 << 24) == 0;
            if !uses_graphics || read32(&self.regs, 0) >> 16 & 3 == 1 {
                self.capture_line(line, &main);
            } else {
                let capture = self.render_engine(0, line, true);
                self.capture_line(line, &capture);
            }
        }
        self.master_bright(0, &mut main);
        self.master_bright(1, &mut sub);
        let main_top = self.powcnt & 0x8000 != 0;
        let main_at = (if main_top { 0 } else { HEIGHT } + line) * WIDTH;
        let sub_at = (if main_top { HEIGHT } else { 0 } + line) * WIDTH;
        self.picture[main_at..main_at + WIDTH].copy_from_slice(&main);
        self.picture[sub_at..sub_at + WIDTH].copy_from_slice(&sub);
        self.next_line();
    }

    /// Whether display capture is switched on (lines are then drawn here, in order).
    pub fn capturing(&self) -> bool {
        read32(&self.regs, 0x64) & 0x8000_0000 != 0
    }

    /// Brings `copy` (the line thread's video state) to what this one is now: registers,
    /// palettes, OAM, the bank layout, the banks written since the last time, and the 3D layer
    /// unless a 3D frame's rows are on their way to it.
    pub fn copy_into(&mut self, copy: &mut Video, rows_coming: bool) {
        self.capture_rewritten = false;
        copy.regs.copy_from_slice(&self.regs);
        copy.palette.copy_from_slice(&self.palette);
        copy.oam.copy_from_slice(&self.oam);
        copy.powcnt = self.powcnt;
        if copy.vramcnt != self.vramcnt {
            copy.vramcnt = self.vramcnt;
            copy.rebuild_layout();
        }
        for bank in (0..9).filter(|bank| self.lines_written & 1 << bank != 0) {
            let range = START[bank]..START[bank] + SIZE[bank];
            copy.vram[range.clone()].copy_from_slice(&self.vram[range]);
        }
        self.lines_written = 0;
        self.reloaded = 0;
        copy.captured = 0;
        copy.capture_finished = false;
        copy.internal = self.internal;
        if !rows_coming {
            copy.layer3d.copy_from_slice(&self.layer3d);
        }
    }

    /// Whether `copy` captured anything: the frame cannot be taken in part, since the lines
    /// drawn past the ones that were due have written VRAM.
    pub fn captured(copy: &Video) -> bool {
        copy.captured != 0
    }

    /// Takes the first `lines` lines of both screens from `copy`, which drew them, and its 3D
    /// layer (with the 3D rows it received), and moves on as drawing those lines here would.
    /// Display capture's results come with a whole frame (see `captured`).
    pub fn take_lines(&mut self, copy: &mut Video, lines: usize) {
        std::mem::swap(&mut self.layer3d, &mut copy.layer3d);
        if lines == HEIGHT {
            // Both screens were completely redrawn. Reuse the old allocation
            // on the worker instead of copying 192 KiB on the CPU thread.
            std::mem::swap(&mut self.picture, &mut copy.picture);
            for bank in (0..9).filter(|bank| copy.captured & 1 << bank != 0) {
                let range = START[bank]..START[bank] + SIZE[bank];
                self.vram[range.clone()].copy_from_slice(&copy.vram[range]);
                self.written |= 1 << bank;
            }
            copy.captured = 0;
            if std::mem::take(&mut copy.capture_finished) && !self.capture_rewritten {
                self.regs[0x67] &= 0x7f;
            }
            // The whole frame was drawn there, and vblank may have changed the registers since:
            // the reference points are the thread's, but for those a write reloaded here.
            self.capture_active = copy.capture_active;
            for (i, (here, there)) in self.internal.iter_mut().zip(copy.internal).enumerate() {
                for axis in 0..2 {
                    if self.reloaded & 1 << (i * 2 + axis) == 0 {
                        here[axis] = there[axis];
                    }
                }
            }
            return;
        }
        // Taken back before anything they show was written: the registers are still those of
        // line 0, so moving on as drawing would is exact.
        if lines > 0 {
            let n = lines * WIDTH;
            let bottom = HEIGHT * WIDTH;
            self.picture[..n].copy_from_slice(&copy.picture[..n]);
            self.picture[bottom..bottom + n].copy_from_slice(&copy.picture[bottom..bottom + n]);
            self.start_frame();
        }
        for _ in 0..lines {
            self.next_line();
        }
    }

    fn palette_color(&self, engine: usize, obj: bool, index: usize) -> u16 {
        read16(
            &self.palette,
            engine * 0x400 + usize::from(obj) * 0x200 + (index & 255) * 2,
        ) & 0x7fff
    }

    fn bg_color(
        &self,
        engine: usize,
        bg: usize,
        cnt: usize,
        index: usize,
        pal: usize,
        extended: bool,
    ) -> u16 {
        if index == 0 {
            return CLEAR;
        }
        if extended {
            let slot = if bg < 2 {
                bg + if cnt & 0x2000 != 0 { 2 } else { 0 }
            } else {
                bg
            };
            let space = if engine == 0 { BG_PAL_A } else { BG_PAL_B };
            self.space16(space, slot * 0x2000 + pal * 512 + index * 2) & 0x7fff
        } else {
            self.palette_color(engine, false, index)
        }
    }

    fn text_pixel(&self, engine: usize, bg: usize, x: usize, line: usize) -> u16 {
        let base = engine * 0x1000;
        let display = read32(&self.regs, base);
        let cnt = usize::from(read16(&self.regs, base + 8 + bg * 2));
        let mosaic = cnt & 0x40 != 0;
        let mos = usize::from(read16(&self.regs, base + 0x4c));
        let x = if mosaic { x - x % ((mos & 15) + 1) } else { x };
        let line = if mosaic {
            line - line % ((mos >> 4 & 15) + 1)
        } else {
            line
        };
        let (width, height) = (
            if cnt & 0x4000 != 0 { 512 } else { 256 },
            if cnt & 0x8000 != 0 { 512 } else { 256 },
        );
        let px = (x + usize::from(read16(&self.regs, base + 0x10 + bg * 4) & 0x1ff)) & (width - 1);
        let py =
            (line + usize::from(read16(&self.regs, base + 0x12 + bg * 4) & 0x1ff)) & (height - 1);
        let space = if engine == 0 { BG_A } else { BG_B };
        let char_base = ((cnt >> 2) & 15) * 0x4000
            + if engine == 0 {
                ((display >> 24 & 7) as usize) * 0x10000
            } else {
                0
            };
        let screen_base = ((cnt >> 8) & 31) * 0x800
            + if engine == 0 {
                ((display >> 27 & 7) as usize) * 0x10000
            } else {
                0
            };
        let block = (py / 256) * (width / 256) + px / 256;
        let entry = usize::from(self.space16(
            space,
            screen_base + block * 0x800 + ((py / 8) & 31) * 64 + ((px / 8) & 31) * 2,
        ));
        let (tx, ty) = (
            if entry & 0x400 != 0 {
                7 - px % 8
            } else {
                px % 8
            },
            if entry & 0x800 != 0 {
                7 - py % 8
            } else {
                py % 8
            },
        );
        let pal = entry >> 12;
        if cnt & 0x80 != 0 {
            let index =
                usize::from(self.read_space(space, char_base + (entry & 0x3ff) * 64 + ty * 8 + tx));
            self.bg_color(engine, bg, cnt, index, pal, display & (1 << 30) != 0)
        } else {
            let byte = self.read_space(space, char_base + (entry & 0x3ff) * 32 + ty * 4 + tx / 2);
            let index = usize::from(byte >> ((tx & 1) * 4) & 15);
            if index == 0 {
                CLEAR
            } else {
                self.palette_color(engine, false, pal * 16 + index)
            }
        }
    }

    /// A contiguous row when a single bank serves the entire span.
    fn space_slice(&self, space: u8, offset: usize, n: usize) -> Option<&[u8]> {
        if let Some(&at) = self.pages[usize::from(space)].get(offset >> 14)
            && at < OVERLAP
            && (offset & 0x3fff) + n <= 0x4000
        {
            let i = at as usize + (offset & 0x3fff);
            return Some(&self.vram[i..i + n]);
        }
        None
    }

    fn space_row<const N: usize>(&self, space: u8, offset: usize) -> [u8; N] {
        if let Some(row) = self.space_slice(space, offset, N) {
            return row.try_into().unwrap();
        }
        std::array::from_fn(|k| self.read_space(space, offset + k))
    }

    /// A whole line of one text background without mosaic: the tile entry is
    /// fetched once per tile and its row decoded for the pixels it covers.
    /// Returns false for a fully blank row, which can be omitted from
    /// composition. The caller has already filled the output with CLEAR.
    fn text_line(&self, engine: usize, bg: usize, line: usize, out: &mut [u16; WIDTH]) -> bool {
        let base = engine * 0x1000;
        let display = read32(&self.regs, base);
        let cnt = usize::from(read16(&self.regs, base + 8 + bg * 2));
        let (width, height) = (
            if cnt & 0x4000 != 0 { 512 } else { 256 },
            if cnt & 0x8000 != 0 { 512 } else { 256 },
        );
        let hofs = usize::from(read16(&self.regs, base + 0x10 + bg * 4) & 0x1ff);
        let py = (line + usize::from(read16(&self.regs, base + 0x12 + bg * 4) & 0x1ff)) & (height - 1);
        let space = if engine == 0 { BG_A } else { BG_B };
        let char_base = ((cnt >> 2) & 15) * 0x4000
            + if engine == 0 { ((display >> 24 & 7) as usize) * 0x10000 } else { 0 };
        let screen_base = ((cnt >> 8) & 31) * 0x800
            + if engine == 0 { ((display >> 27 & 7) as usize) * 0x10000 } else { 0 };
        let extended = display & (1 << 30) != 0;
        let (row_block, row_tile) = ((py / 256) * (width / 256), (py / 8) & 31);
        let mut drawn = false;
        let mut x = 0;
        let mut previous = None;
        while x < WIDTH {
            let px = (x + hofs) & (width - 1);
            let inner = px & 7;
            let n = (8 - inner).min(WIDTH - x);
            let entry = usize::from(u16::from_le_bytes(self.space_row::<2>(
                space,
                screen_base + (row_block + px / 256) * 0x800 + row_tile * 64 + ((px / 8) & 31) * 2,
            )));
            // Same map entry, including flip bits and palette. Only reuse
            // complete tiles so a scrolled left or right edge never leaks.
            if n == 8 && previous == Some(entry) {
                out.copy_within(x - 8..x, x);
                x += 8;
                continue;
            }
            previous = (n == 8).then_some(entry);
            let ty = if entry & 0x800 != 0 { 7 - py % 8 } else { py % 8 };
            let tile = entry & 0x3ff;
            let pal = entry >> 12;
            let column = |k: usize| if entry & 0x400 != 0 { 7 - (inner + k) } else { inner + k };
            if cnt & 0x80 != 0 {
                let row = self.space_row::<8>(space, char_base + tile * 64 + ty * 8);
                if row == [0; 8] {
                    x += n;
                    continue;
                }
                for k in 0..n {
                    let color = self.bg_color(engine, bg, cnt, usize::from(row[column(k)]), pal, extended);
                    out[x + k] = color;
                }
            } else {
                let row = self.space_row::<4>(space, char_base + tile * 32 + ty * 4);
                if row == [0; 4] {
                    x += n;
                    continue;
                }
                // This tile's 16 colors (palette entry pal * 16 + index of the background palette).
                let colors = &self.palette[engine * 0x400 + pal * 32..][..32];
                for k in 0..n {
                    let tx = column(k);
                    let index = usize::from(row[tx / 2] >> ((tx & 1) * 4) & 15);
                    out[x + k] = if index == 0 {
                        CLEAR
                    } else {
                        u16::from_le_bytes([colors[index * 2], colors[index * 2 + 1]]) & 0x7fff
                    };
                }
            }
            drawn = true;
            x += n;
        }
        drawn
    }

    /// For an unscaled, axis-aligned direct-colour bitmap the whole line
    /// can often be fetched with a single VRAM lookup. Fall back to the
    /// per-pixel transform for clipping, crossing a seam or bank overlap.
    fn bitmap_row(&self, engine: usize, bg: usize, cnt: u16) -> Option<&[u8]> {
        let matrix = engine * 0x1000 + 0x20 + (bg - 2) * 0x10;
        if read16(&self.regs, matrix) != 0x100 || read16(&self.regs, matrix + 4) != 0 {
            return None;
        }
        let (w, h) = [(128, 128), (256, 256), (512, 256), (512, 512)][usize::from(cnt >> 14)];
        let [mut x, mut y] = self.internal[engine * 2 + bg - 2].map(|n| n >> 8);
        if cnt & 0x2000 != 0 {
            x &= w - 1;
            y &= h - 1;
        }
        if x < 0 || x + WIDTH as i32 > w || y < 0 || y >= h {
            return None;
        }
        let offset = usize::from(cnt >> 8 & 31) * 0x4000 + (y * w + x) as usize * 2;
        self.space_slice(if engine == 0 { BG_A } else { BG_B }, offset, WIDTH * 2)
    }

    fn affine_pixel(&self, engine: usize, bg: usize, x: usize, line: usize, kind: u8) -> u16 {
        let base = engine * 0x1000;
        let display = read32(&self.regs, base);
        let cnt = usize::from(read16(&self.regs, base + 8 + bg * 2));
        let matrix = base + 0x20 + (bg - 2) * 0x10;
        let mosaic = cnt & 0x40 != 0;
        let mos = usize::from(read16(&self.regs, base + 0x4c));
        let mx = if mosaic { x - x % ((mos & 15) + 1) } else { x };
        let my = if mosaic {
            line % ((mos >> 4 & 15) + 1)
        } else {
            0
        };
        let [mut x0, mut y0] = self.internal[engine * 2 + bg - 2];
        x0 = x0.wrapping_sub(i32::from(read16(&self.regs, matrix + 2) as i16) * my as i32);
        y0 = y0.wrapping_sub(i32::from(read16(&self.regs, matrix + 6) as i16) * my as i32);
        let mut px =
            (x0.wrapping_add(i32::from(read16(&self.regs, matrix) as i16) * mx as i32)) >> 8;
        let mut py =
            (y0.wrapping_add(i32::from(read16(&self.regs, matrix + 4) as i16) * mx as i32)) >> 8;
        let extended_bitmap = kind == 2 && cnt & 0x80 != 0;
        let large = kind == 3;
        let (width, height) = if large {
            match cnt >> 14 {
                0 => (512, 1024),
                1 => (1024, 512),
                _ => return CLEAR,
            }
        } else if extended_bitmap {
            [(128, 128), (256, 256), (512, 256), (512, 512)][cnt >> 14]
        } else {
            let size = 128 << (cnt >> 14);
            (size, size)
        };
        if cnt & 0x2000 != 0 {
            px &= width as i32 - 1;
            py &= height as i32 - 1;
        } else if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
            return CLEAR;
        }
        let (px, py) = (px as usize, py as usize);
        let space = if engine == 0 { BG_A } else { BG_B };
        if extended_bitmap || large {
            let screen = if large { 0 } else { ((cnt >> 8) & 31) * 0x4000 };
            let index = py * width + px;
            if !large && cnt & 4 != 0 {
                let color = self.space16(space, screen + index * 2);
                return if color & 0x8000 == 0 {
                    CLEAR
                } else {
                    color & 0x7fff
                };
            }
            let index = usize::from(self.read_space(space, screen + index));
            return if index == 0 {
                CLEAR
            } else {
                self.palette_color(engine, false, index)
            };
        }
        let char_base = ((cnt >> 2) & 15) * 0x4000
            + if engine == 0 {
                ((display >> 24 & 7) as usize) * 0x10000
            } else {
                0
            };
        let screen_base = ((cnt >> 8) & 31) * 0x800
            + if engine == 0 {
                ((display >> 27 & 7) as usize) * 0x10000
            } else {
                0
            };
        if kind == 1 {
            let tile =
                usize::from(self.read_space(space, screen_base + (py / 8) * (width / 8) + px / 8));
            let index = usize::from(
                self.read_space(space, char_base + tile * 64 + (py & 7) * 8 + (px & 7)),
            );
            return if index == 0 {
                CLEAR
            } else {
                self.palette_color(engine, false, index)
            };
        }
        let entry =
            usize::from(self.space16(space, screen_base + ((py / 8) * (width / 8) + px / 8) * 2));
        let (tx, ty) = (
            if entry & 0x400 != 0 {
                7 - px % 8
            } else {
                px % 8
            },
            if entry & 0x800 != 0 {
                7 - py % 8
            } else {
                py % 8
            },
        );
        let index =
            usize::from(self.read_space(space, char_base + (entry & 0x3ff) * 64 + ty * 8 + tx));
        self.bg_color(
            engine,
            bg,
            cnt,
            index,
            entry >> 12,
            display & (1 << 30) != 0,
        )
    }

    fn sprite_line(&self, engine: usize, line: usize) -> (Objects, [bool; WIDTH]) {
        let base = engine * 0x1000;
        let display = read32(&self.regs, base);
        let mut objects = Objects { pixels: [ObjPixel::CLEAR; WIDTH], priorities: 0, semi: false };
        let out = &mut objects.pixels;
        let mut window = [false; WIDTH];
        if display & (1 << 12) == 0 {
            return (objects, window);
        }
        let mos = usize::from(read16(&self.regs, base + 0x4c));
        let (mx, my) = ((mos >> 8 & 15) + 1, (mos >> 12 & 15) + 1);
        let space = if engine == 0 { OBJ_A } else { OBJ_B };
        for sprite in 0..128 {
            let oam = engine * 0x400 + sprite * 8;
            // (Attribute 0 first: most sprites are hidden or nowhere near this line, and then
            // attributes 1 and 2 are never read; the biggest sprite is 128 lines tall.)
            let a0 = usize::from(read16(&self.oam, oam));
            let (affine, shape, mode) = (a0 & 0x100 != 0, a0 >> 14, a0 >> 10 & 3);
            if (!affine && a0 & 0x200 != 0) || shape == 3 {
                continue;
            }
            let mut row = (line as i32 - (a0 & 255) as i32) & 255;
            // Only a double-size affine sprite can extend beyond row 63.
            // This also rejects ordinary sprites hidden at Y=192.
            let double = affine && a0 & 0x200 != 0;
            let max_height = if double { 128 } else { 64 };
            if row >= max_height {
                continue;
            }
            let a1 = usize::from(read16(&self.oam, oam + 2));
            let (w, h) = SPRITE_SIZES[shape][a1 >> 14];
            let (bw, bh) = if double { (2 * w, 2 * h) } else { (w, h) };
            if row >= bh {
                continue;
            }
            let a2 = usize::from(read16(&self.oam, oam + 4));
            let mosaic = a0 & 0x1000 != 0;
            if mosaic {
                row = (row - (line % my) as i32).max(0);
            }
            let left = if a1 & 0x100 != 0 {
                (a1 & 0x1ff) as i32 - 512
            } else {
                (a1 & 0x1ff) as i32
            };
            let matrix = if affine {
                let at = engine * 0x400 + (a1 >> 9 & 31) * 32;
                [6, 14, 22, 30].map(|offset| i32::from(read16(&self.oam, at + offset) as i16))
            } else {
                [0; 4]
            };
            let priority = (a2 >> 10 & 3) as u8;
            let pal = a2 >> 12;
            let color256 = a0 & 0x2000 != 0;
            for sx in left.max(0)..(left + bw).min(WIDTH as i32) {
                let x = sx as usize;
                if mode != 2 && out[x].color != CLEAR && out[x].priority <= priority {
                    continue;
                }
                let mut col = sx - left;
                if mosaic {
                    col = (col - sx % mx as i32).max(0);
                }
                let (px, py) = if affine {
                    let (cx, cy) = (col - bw / 2, row - bh / 2);
                    let px = ((matrix[0] * cx + matrix[1] * cy) >> 8) + w / 2;
                    let py = ((matrix[2] * cx + matrix[3] * cy) >> 8) + h / 2;
                    if px < 0 || py < 0 || px >= w || py >= h {
                        continue;
                    }
                    (px as usize, py as usize)
                } else {
                    (
                        if a1 & 0x1000 != 0 { w - 1 - col } else { col } as usize,
                        if a1 & 0x2000 != 0 { h - 1 - row } else { row } as usize,
                    )
                };
                let tile = a2 & 0x3ff;
                let color = if mode == 3 {
                    // Bitmap OBJs use direct colors, with bit 15 as alpha;
                    // attr2's palette field is their 1..16 alpha factor.
                    if pal == 0 {
                        continue;
                    }
                    let addr = if display & (1 << 6) != 0 {
                        let boundary = if engine == 0 && display & (1 << 22) != 0 {
                            256
                        } else {
                            128
                        };
                        tile * boundary + (py * w as usize + px) * 2
                    } else {
                        let stride = if display & (1 << 5) != 0 { 256 } else { 128 };
                        let tile_x = if stride == 256 { tile & 31 } else { tile & 15 };
                        let tile_y = if stride == 256 { tile >> 5 } else { tile >> 4 };
                        ((tile_y * 8 + py) * stride + tile_x * 8 + px) * 2
                    };
                    let color = self.space16(space, addr);
                    if color & 0x8000 == 0 {
                        continue;
                    }
                    color & 0x7fff
                } else {
                    let unit = if color256 { 2 } else { 1 };
                    let one_d = display & (1 << 4) != 0;
                    let boundary = 32 << (display >> 20 & 3);
                    let addr = if one_d {
                        tile * boundary as usize
                            + ((py / 8) * (w as usize / 8) + px / 8) * unit * 32
                    } else {
                        ((if color256 { tile & !1 } else { tile })
                            + (py / 8) * 32
                            + (px / 8) * unit)
                            * 32
                    };
                    let index = if color256 {
                        usize::from(self.read_space(space, addr + (py & 7) * 8 + (px & 7)))
                    } else {
                        usize::from(
                            self.read_space(space, addr + (py & 7) * 4 + (px & 7) / 2)
                                >> ((px & 1) * 4)
                                & 15,
                        )
                    };
                    if index == 0 {
                        continue;
                    }
                    if color256 && display & (1 << 31) != 0 {
                        self.space16(
                            if engine == 0 { OBJ_PAL_A } else { OBJ_PAL_B },
                            pal * 512 + index * 2,
                        ) & 0x7fff
                    } else {
                        self.palette_color(
                            engine,
                            true,
                            if color256 { index } else { pal * 16 + index },
                        )
                    }
                };
                if mode == 2 {
                    window[x] = true;
                } else {
                    out[x] = ObjPixel {
                        color,
                        priority,
                        semi: mode == 1 || mode == 3,
                        alpha: if mode == 3 { (pal + 1) as u8 } else { 0 },
                    };
                    // (Sprites drawn over later may leave these covering more than is left.)
                    objects.priorities |= 1 << priority;
                    objects.semi |= mode == 1 || mode == 3;
                }
            }
        }
        (objects, window)
    }

    fn window_mask(&self, engine: usize, x: usize, y: usize, obj_window: bool) -> u8 {
        let base = engine * 0x1000;
        let display = read32(&self.regs, base);
        if display & 0xe000 == 0 {
            return 0x3f;
        }
        for w in 0..2 {
            if display & (1 << (13 + w)) != 0
                && in_window(read16(&self.regs, base + 0x40 + w * 2), x)
                && in_window(read16(&self.regs, base + 0x44 + w * 2), y)
            {
                return self.regs[base + 0x48 + w] & 0x3f;
            }
        }
        self.regs[base + 0x4a + usize::from(obj_window && display & 0x8000 != 0)] & 0x3f
    }

    fn render_engine(&self, engine: usize, line: usize, force_graphics: bool) -> [u16; WIDTH] {
        let base = engine * 0x1000;
        let display = read32(&self.regs, base);
        let power = self.powcnt & if engine == 0 { 2 } else { 0x200 } != 0;
        if self.powcnt & 1 == 0
            || !power
            || display & 0x80 != 0
            || !force_graphics && display >> 16 & 3 == 0
        {
            return [0x7fff; WIDTH];
        }
        if !force_graphics && engine == 0 && display >> 16 & 3 == 2 {
            let bank = (display >> 18 & 3) as usize;
            let mut out = [0; WIDTH];
            if self.mapping(bank).is_some_and(|(space, _)| space == LCDC) {
                let start = START[bank] + line * WIDTH * 2;
                for (color, pair) in out.iter_mut().zip(self.vram[start..start + WIDTH * 2].chunks_exact(2)) {
                    *color = u16::from_le_bytes([pair[0], pair[1]]) & 0x7fff;
                }
            }
            return out;
        }
        // Main-memory display FIFO is deliberately not fabricated.
        if !force_graphics && engine == 0 && display >> 16 & 3 == 3 {
            return [0; WIDTH];
        }
        let mode = display & 7;
        let backdrop = self.palette_color(engine, false, 0);
        let (objects, obj_window) = self.sprite_line(engine, line);
        let masks: [u8; WIDTH] = if display & 0xe000 == 0 {
            [0x3f; WIDTH] // no window is on: every layer and effect everywhere
        } else {
            std::array::from_fn(|x| self.window_mask(engine, x, line, obj_window[x]))
        };
        // Each shown background's line, and the order layers cover each other in: by priority,
        // sprites of a priority in front of its backgrounds, a lower background in front of a
        // higher one. A sprite slot is 0x10 | its priority.
        let mut lines = [[CLEAR; WIDTH]; 4];
        let mut by_priority = [[0u8; 4]; 4];
        let mut counts = [0usize; 4];
        let mut drawn = 0u16;
        let mut partial_3d = false;
        for (bg, out) in lines.iter_mut().enumerate() {
            let cnt = read16(&self.regs, base + 8 + bg * 2);
            if display & (1 << (8 + bg)) == 0 {
                continue;
            }
            let kind = match (mode, bg) {
                (0, 0) | (1, 0) | (2, 0) | (3, 0) | (4, 0) | (5, 0) if engine == 0 && display & 8 != 0 => 4,
                (0, _) | (1, 0..=2) | (2, 0..=1) | (3, 0..=2) | (4, 0..=1) | (5, 0..=1) => 0,
                (1, 3) | (2, 2..=3) | (4, 2) => 1,
                (3..=4, 3) | (5, 2..=3) => 2,
                (6, 2) if engine == 0 => 3,
                _ => continue,
            };
            if kind == 0 && cnt & 0x40 == 0 {
                // Without mosaic a text background is decoded a tile at a time.
                if !self.text_line(engine, bg, line, out) {
                    continue;
                }
            } else if kind == 4 {
                // Window masks are applied again when composing the layers.
                partial_3d = self.line_3d(line, out);
            } else if kind == 2 && cnt & 0xc4 == 0x84
                && let Some(row) = self.bitmap_row(engine, bg, cnt)
            {
                for (color, pair) in out.iter_mut().zip(row.chunks_exact(2)) {
                    let pixel = u16::from_le_bytes([pair[0], pair[1]]);
                    *color = if pixel & 0x8000 != 0 { pixel & 0x7fff } else { CLEAR };
                }
            } else {
                for (x, (color, mask)) in out.iter_mut().zip(masks).enumerate() {
                    if mask & (1 << bg) != 0 {
                        *color = match kind {
                            0 => self.text_pixel(engine, bg, x, line),
                            _ => self.affine_pixel(engine, bg, x, line, kind),
                        };
                    }
                }
            }
            drawn |= 1 << bg;
            let priority = usize::from(cnt & 3);
            by_priority[priority][counts[priority]] = bg as u8;
            counts[priority] += 1;
        }
        let (mut slots, mut layers) = ([0u8; 8], 0);
        for priority in 0..4 {
            if objects.priorities & (1 << priority) != 0 {
                slots[layers] = 0x10 | priority as u8;
                layers += 1;
            }
            for &bg in &by_priority[priority][..counts[priority]] {
                slots[layers] = bg;
                layers += 1;
            }
        }
        let slots = &slots[..layers];
        let bldcnt = read16(&self.regs, base + 0x50);
        let alpha = read16(&self.regs, base + 0x52);
        let (eva, evb, evy) = (
            (alpha & 31).min(16),
            (alpha >> 8 & 31).min(16),
            (read16(&self.regs, base + 0x54) & 31).min(16),
        );
        let effect = bldcnt >> 6 & 3;
        // On engine A, 3D BG0 uses the polygon's own alpha against a second
        // target, even when BLDCNT doesn't select a colour effect.
        let bg0_3d = engine == 0 && display & 0x108 == 0x108;
        // An alpha effect on a 3D pixel with alpha 31 always gives that
        // pixel unchanged. Many lines then have no need of a second layer.
        let ordinary = (drawn & !u16::from(bg0_3d)) | (u16::from(objects.priorities != 0) << 4) | 0x20;
        let blends = (effect >= 2 && evy != 0)
            || (effect == 1 && bldcnt & ordinary != 0)
            || objects.semi
            || (partial_3d && bldcnt & 0x3e00 != 0);
        if !blends {
            // Every pixel is its frontmost layer: paint them back to front.
            let mut out = [backdrop; WIDTH];
            for &slot in slots.iter().rev() {
                if slot & 0x10 != 0 {
                    for ((out, obj), mask) in out.iter_mut().zip(&objects.pixels).zip(&masks) {
                        if obj.color != CLEAR && obj.priority == slot & 3 && mask & 0x10 != 0 {
                            *out = obj.color;
                        }
                    }
                } else {
                    let bit = 1 << slot;
                    for ((out, &color), mask) in out.iter_mut().zip(&lines[usize::from(slot)]).zip(&masks) {
                        if color != CLEAR && mask & bit != 0 {
                            *out = color;
                        }
                    }
                }
            }
            return out;
        }
        let mut out = [0; WIDTH];
        for (x, out) in out.iter_mut().enumerate() {
            let (mask, obj) = (masks[x], objects.pixels[x]);
            // The two frontmost layers drawn here; the backdrop under everything.
            let (mut top, mut top_id, mut under, mut under_id) = (backdrop, 5u8, backdrop, 5u8);
            let mut found = false;
            for &slot in slots {
                let (color, id) = if slot & 0x10 != 0 {
                    if obj.color == CLEAR || obj.priority != slot & 3 || mask & 0x10 == 0 {
                        continue;
                    }
                    (obj.color, 4)
                } else {
                    let color = lines[usize::from(slot)][x];
                    if color == CLEAR || mask & (1 << slot) == 0 {
                        continue;
                    }
                    (color, slot)
                };
                if found {
                    (under, under_id) = (color, id);
                    break;
                }
                (top, top_id, found) = (color, id, true);
            }
            let first = bldcnt & (1 << top_id) != 0;
            let second = bldcnt & (0x100 << under_id) != 0;
            let semi = top_id == 4 && obj.semi;
            *out = if semi && second {
                let oa = obj.alpha;
                if oa != 0 {
                    blend(top, under, u16::from(oa), 16 - u16::from(oa))
                } else {
                    blend(top, under, eva, evb)
                }
            } else if bg0_3d && top_id == 0 && second {
                let at = (line * WIDTH + x) * 4;
                let p = &self.layer3d[at..at + 4];
                if p[3] >= 31 {
                    top
                } else {
                    // Keep the 3D channel's sixth bit until after the mix.
                    let weight = u16::from(p[3]) + 1;
                    let mix = |c: usize| {
                        let back = (under >> (5 * c) & 31) << 1;
                        (u16::from(p[c]) * weight + back * (32 - weight)) >> 6
                    };
                    mix(0) | mix(1) << 5 | mix(2) << 10
                }
            } else if mask & 0x20 != 0 && first {
                match effect {
                    1 if second => blend(top, under, eva, evb),
                    2 => fade(top, true, evy),
                    3 => fade(top, false, evy),
                    _ => top,
                }
            } else {
                top
            };
        }
        out
    }

    /// BG0's line from the 3D layer. Report any partially transparent pixels.
    fn line_3d(&self, line: usize, out: &mut [u16; WIDTH]) -> bool {
        let at = line * WIDTH * 4;
        let mut partial = false;
        for (color, p) in out.iter_mut().zip(self.layer3d[at..at + WIDTH * 4].chunks_exact(4)) {
            partial |= p[3].wrapping_sub(1) < 30;
            if p[3] != 0 {
                *color = u16::from(p[0] >> 1) | u16::from(p[1] >> 1) << 5 | u16::from(p[2] >> 1) << 10;
            }
        }
        partial
    }

    fn master_bright(&self, engine: usize, line: &mut [u16; WIDTH]) {
        let value = read16(&self.regs, engine * 0x1000 + 0x6c);
        let factor = (value & 31).min(16);
        match value >> 14 & 3 {
            1 => line.iter_mut().for_each(|p| *p = fade(*p, true, factor)),
            2 => line.iter_mut().for_each(|p| *p = fade(*p, false, factor)),
            _ => (),
        }
    }

    /// Display capture writes only banks currently in LCDC mode. Sources
    /// are the composited main engine, the 3D layer and the selected LCDC
    /// read bank; main-memory FIFO input awaits that engine.
    fn capture_line(&mut self, line: usize, main: &[u16; WIDTH]) {
        let control = read32(&self.regs, 0x64);
        if !self.capture_active || control & 0x8000_0000 == 0 {
            return;
        }
        let (width, height) =
            [(128, 128), (256, 64), (256, 128), (256, 192)][(control >> 20 & 3) as usize];
        if line < height {
            let dest = (control >> 16 & 3) as usize;
            if self.mapping(dest).is_some_and(|(space, _)| space == LCDC) {
                let source = (read32(&self.regs, 0) >> 18 & 3) as usize;
                let mode = control >> 29 & 3;
                let (eva, evb) = (
                    (control & 31).min(16) as u16,
                    (control >> 8 & 31).min(16) as u16,
                );
                let read_offset = if read32(&self.regs, 0) >> 16 & 3 == 2 {
                    0
                } else {
                    (control >> 26 & 3) as usize * 0x8000
                };
                let write_offset = (control >> 18 & 3) as usize * 0x8000;
                // Capture rows are aligned to their width (128 or 256 pixels).
                // A wrap can only happen between rows. Reading B first is safe
                // even for in-place blending: the rows coincide or are disjoint.
                let mut row = [0; WIDTH * 2];
                let row = &mut row[..width * 2];
                if mode != 0 && control & (1 << 25) == 0
                    && self.mapping(source).is_some_and(|(space, _)| space == LCDC)
                {
                    let at = START[source] + ((read_offset + line * WIDTH * 2) & 0x1ffff);
                    row.copy_from_slice(&self.vram[at..at + width * 2]);
                }
                if mode != 1 {
                    let at = line * WIDTH * 4;
                    let rgba = self.layer3d[at..at + width * 4].chunks_exact(4);
                    for ((pair, &pixel), p) in row.chunks_exact_mut(2).zip(main).zip(rgba) {
                        let a = if control & (1 << 24) == 0 {
                            pixel | 0x8000
                        } else {
                            let rgb = u16::from(p[0] >> 1) | u16::from(p[1] >> 1) << 5 | u16::from(p[2] >> 1) << 10;
                            rgb | if p[3] > 0 { 0x8000 } else { 0 }
                        };
                        let color = if mode == 0 {
                            a
                        } else {
                            let b = u16::from_le_bytes([pair[0], pair[1]]);
                            let wa = if a & 0x8000 != 0 { eva } else { 0 };
                            let wb = if b & 0x8000 != 0 { evb } else { 0 };
                            blend(a, b, wa, wb) | if wa | wb != 0 { 0x8000 } else { 0 }
                        };
                        pair.copy_from_slice(&color.to_le_bytes());
                    }
                }
                let at = START[dest] + ((write_offset + line * width * 2) & 0x1ffff);
                self.vram[at..at + width * 2].copy_from_slice(row);
                self.written |= 1 << dest;
                self.lines_written |= 1 << dest;
                self.captured |= 1 << dest;
            }
        }
        if line == HEIGHT - 1 {
            self.regs[0x67] &= 0x7f;
            self.capture_active = false;
            self.capture_finished = true;
        }
    }
}

/// A frame's lines for the line thread: its own copy of the video state, the 3D thread's rows
/// for the frame (lent), and how many lines it drew.
pub struct Lines {
    pub video: Box<Video>,
    pub rows3d: Option<crate::raster3d::Rows>,
    drawn: usize,
}

/// A thread that draws a frame's 2D lines from a copy of the video state taken at line 0,
/// while the machine runs on. The machine takes the lines back at vblank, or as soon as it
/// writes anything the lines are drawn from: it lowers `limit` to the lines whose turn has come,
/// takes those and draws the rest itself, so every line sees the state it would have seen.
#[derive(Default)]
pub struct LineWorker {
    thread: Option<LineThread>,
    /// Lines the thread may draw.
    limit: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The job: here between frames, with the thread while it draws.
    pub spare: Option<Box<Lines>>,
    busy: bool,
}

struct LineThread {
    jobs: std::sync::mpsc::Sender<Box<Lines>>,
    results: std::sync::mpsc::Receiver<Box<Lines>>,
    handle: std::thread::JoinHandle<()>,
}

impl LineWorker {
    /// Starts the thread if it is not running; whether it is.
    pub fn available(&mut self) -> bool {
        if self.thread.is_none() {
            let (jobs, inbox) = std::sync::mpsc::channel::<Box<Lines>>();
            let (outbox, results) = std::sync::mpsc::channel();
            let limit = self.limit.clone();
            let spawned = std::thread::Builder::new().name("nds-2d".into()).spawn(move || {
                use std::sync::atomic::Ordering::Acquire;
                while let Ok(mut lines) = inbox.recv() {
                    let mut line = 0;
                    while line < HEIGHT && line < limit.load(Acquire) {
                        let Lines { video, rows3d, .. } = &mut *lines;
                        if let Some(rows) = rows3d {
                            rows.wait_row(line, &mut video.layer3d);
                        }
                        video.render_line(line);
                        line += 1;
                    }
                    lines.drawn = line;
                    if outbox.send(lines).is_err() {
                        break;
                    }
                }
            });
            if let Ok(handle) = spawned {
                self.thread = Some(LineThread { jobs, results, handle });
            }
        }
        self.thread.is_some()
    }

    /// Whether a frame's lines are with the thread.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Hands a frame's lines to the thread (which `available` said runs).
    pub fn start(&mut self, lines: Box<Lines>) {
        self.limit.store(HEIGHT, std::sync::atomic::Ordering::Release);
        if let Some(thread) = &self.thread
            && thread.jobs.send(lines).is_ok()
        {
            self.busy = true;
        }
    }

    /// Stops the thread after its first `lines` lines (drawing those first if it has not yet)
    /// and takes the job back.
    pub fn finish(&mut self, lines: usize) -> Option<Box<Lines>> {
        if !self.busy {
            return None;
        }
        self.busy = false;
        self.limit.store(lines, std::sync::atomic::Ordering::Release);
        let job = self.thread.as_ref().and_then(|thread| thread.results.recv().ok());
        if job.is_none() {
            // The thread is gone (it panicked) and the lines with it.
            self.thread = None;
        }
        job
    }
}

impl Lines {
    pub fn new() -> Self {
        Self { video: Box::new(Video::new()), rows3d: None, drawn: 0 }
    }
}

impl Clone for LineWorker {
    /// A copy has no thread and no frame in flight (machines are copied between frames).
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Drop for LineWorker {
    fn drop(&mut self) {
        if let Some(LineThread { jobs, results, handle }) = self.thread.take() {
            drop((jobs, results));
            let _ = handle.join();
        }
    }
}

impl Default for Video {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy)]
struct ObjPixel {
    color: u16,
    priority: u8,
    semi: bool,
    alpha: u8,
}
impl ObjPixel {
    const CLEAR: Self = Self {
        color: CLEAR,
        priority: 4,
        semi: false,
        alpha: 0,
    };
}

/// One line of sprites: each pixel's frontmost sprite, the priorities and whether a
/// semi-transparent sprite may be among them.
struct Objects {
    pixels: [ObjPixel; WIDTH],
    priorities: u8,
    semi: bool,
}

/// The bank (A = 0 to I = 8) that starts at `start` in `Video::vram`.
fn bank_of(start: usize) -> usize {
    START.iter().rposition(|&bank| bank <= start).unwrap_or(0)
}

fn read16(bytes: &[u8], at: usize) -> u16 {
    bytes
        .get(at..at + 2)
        .map_or(0, |b| u16::from_le_bytes(b.try_into().unwrap()))
}
fn read32(bytes: &[u8], at: usize) -> u32 {
    bytes
        .get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn signed28(value: u32) -> i32 {
    ((value << 4) as i32) >> 4
}
fn in_window(range: u16, at: usize) -> bool {
    let (start, end) = ((range >> 8) as usize, (range & 255) as usize);
    if start <= end {
        (start..end).contains(&at)
    } else {
        at >= start || at < end
    }
}
fn blend(a: u16, b: u16, eva: u16, evb: u16) -> u16 {
    let channel = |shift: u16| (((a >> shift & 31) * eva + (b >> shift & 31) * evb) >> 4).min(31);
    channel(0) | channel(5) << 5 | channel(10) << 10
}
fn fade(a: u16, white: bool, factor: u16) -> u16 {
    let channel = |shift: u16| {
        let c = a >> shift & 31;
        if white {
            c + (((31 - c) * factor) >> 4)
        } else {
            c - ((c * factor) >> 4)
        }
    };
    channel(0) | channel(5) << 5 | channel(10) << 10
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg16(v: &mut Video, engine: usize, at: usize, value: u16) {
        for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
            v.write_register(engine * 0x1000 + at + i, byte);
        }
    }
    fn reg32(v: &mut Video, engine: usize, at: usize, value: u32) {
        for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
            v.write_register(engine * 0x1000 + at + i, byte);
        }
    }
    fn color(v: &mut Video, engine: usize, object: bool, index: usize, value: u16) {
        let at = engine * 0x400 + usize::from(object) * 512 + index * 2;
        v.palette[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn disable_sprites(v: &mut Video) {
        for i in 0..256 {
            v.oam[i * 8 + 1] = 2;
        }
    }

    #[test]
    fn vram_routes_banks_mirrors_and_overlapping_writes() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x80);
        v.write_vram(true, 0x0680_0000, 0x12);
        assert_eq!(v.read_vram(true, 0x0600_0000), 0);
        v.set_vramcnt(0, 0x81);
        assert_eq!(v.read_vram(true, 0x0600_0000), 0x12);
        assert_eq!(v.read_vram(true, 0x0608_0000), 0x12);
        v.set_vramcnt(1, 0x81);
        v.vram[0x20000] = 0x80;
        assert_eq!(v.read_vram(true, 0x0600_0000), 0x92);
        v.write_vram(true, 0x0600_0000, 0xa5);
        assert_eq!((v.vram[0], v.vram[0x20000]), (0xa5, 0xa5));
        v.set_vramcnt(2, 0x8a);
        v.write_vram(false, 0x0602_0000, 0x66);
        assert_eq!(v.vram[0x40000], 0x66);
        assert_eq!(v.read_vram(true, 0x0602_0000), 0);
        v.set_vramcnt(7, 0x81);
        v.set_vramcnt(8, 0x81);
        v.write_vram(true, 0x0620_8000, 0x77);
        assert_eq!(v.vram[0xa0000], 0x77);
    }

    #[test]
    fn main_vram_display_and_lcd_swap() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x80);
        v.vram[..2].copy_from_slice(&0x801fu16.to_le_bytes());
        reg32(&mut v, 0, 0, 2 << 16);
        v.render_line(0);
        assert_eq!(v.top_frame()[0], 0x1f);
        assert_eq!(v.bottom_frame()[0], 0x7fff);
        v.powcnt &= !0x8000;
        v.render_line(0);
        assert_eq!(v.bottom_frame()[0], 0x1f);
        assert_eq!(v.top_frame()[0], 0x7fff);
    }

    #[test]
    fn text_background_flips_palette_and_transparency() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x81);
        reg32(&mut v, 0, 0, 1 << 16 | 1 << 8);
        // Tile memory at 0x4000, map at 0; tile 1, flipped horizontally.
        reg16(&mut v, 0, 8, 4);
        v.vram[..2].copy_from_slice(&0x2401u16.to_le_bytes());
        v.vram[0x4023] = 0x30;
        color(&mut v, 0, false, 0, 0x03e0);
        color(&mut v, 0, false, 35, 0x001f);
        v.render_line(0);
        assert_eq!(v.top_frame()[0], 0x001f);
        assert_eq!(v.top_frame()[1], 0x03e0);
    }

    #[test]
    fn sub_engine_text_has_its_own_palette_and_vram() {
        let mut v = Video::new();
        v.set_vramcnt(2, 0x84);
        reg32(&mut v, 1, 0, 1 << 16 | 1 << 8);
        reg16(&mut v, 1, 8, 4 | 0x80);
        v.vram[0x40000] = 1;
        v.vram[0x44040] = 2;
        color(&mut v, 1, false, 2, 0x7c00);
        v.render_line(0);
        assert_eq!(v.bottom_frame()[0], 0x7c00);
    }

    #[test]
    fn repeated_text_tiles_match_scrolled_pixel_reads() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x81);
        for i in 1..256 {
            color(&mut v, 0, false, i, i as u16);
        }
        for (i, entry) in v.vram[..64].chunks_exact_mut(2).enumerate() {
            let tile = [0x1001u16, 0, 0x2401, 0x1801][i / 8];
            entry.copy_from_slice(&tile.to_le_bytes());
        }
        for (cnt, size) in [(4, 32), (0x84, 64)] {
            reg16(&mut v, 0, 8, cnt);
            v.vram[0x4000..0x4000 + size].fill(0);
            for i in 0..size {
                v.vram[0x4000 + size + i] = (i * 13) as u8;
            }
            for scroll in [0, 1, 7, 64, 253, 511] {
                reg16(&mut v, 0, 0x10, scroll);
                let mut row = [CLEAR; WIDTH];
                assert!(v.text_line(0, 0, 0, &mut row));
                assert_eq!(row, std::array::from_fn(|x| v.text_pixel(0, 0, x, 0)));
            }
            let mut row = [CLEAR; WIDTH];
            assert!(!v.text_line(0, 0, 8, &mut row));
            assert_eq!(row, [CLEAR; WIDTH]);
        }
    }

    #[test]
    fn direct_bitmap_rows_match_affine_reads_at_edges_and_overlap() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x81);
        reg32(&mut v, 0, 0, 1 << 16 | 1 << 10 | 5);
        reg16(&mut v, 0, 0x20, 0x100);
        for (i, pair) in v.vram[..WIDTH * 2].chunks_exact_mut(2).enumerate() {
            pair.copy_from_slice(&((i as u16).wrapping_mul(12345)).to_le_bytes());
        }
        v.vram[START[1]..START[1] + WIDTH * 2].fill(0x80);
        for (x, cnt, overlap, contiguous) in [
            (0, 0x4084, false, true),
            (-1, 0x4084, false, false),
            (1, 0x6084, false, false),
            (-256, 0x6084, false, true),
            (0, 0x4084, true, false),
        ] {
            v.set_vramcnt(1, if overlap { 0x81 } else { 0 });
            reg16(&mut v, 0, 0x0c, cnt);
            v.internal[0] = [x << 8, 0];
            assert_eq!(v.bitmap_row(0, 2, cnt).is_some(), contiguous);
            let expected = std::array::from_fn(|x| match v.affine_pixel(0, 2, x, 0, 2) {
                CLEAR => 0,
                c => c,
            });
            assert_eq!(v.render_engine(0, 0, false), expected);
        }
    }

    #[test]
    fn affine_direct_bitmap_honors_alpha_and_reference_reload() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x81);
        reg32(&mut v, 0, 0, 1 << 16 | 1 << 10 | 5);
        reg16(&mut v, 0, 0x0c, 0x84);
        reg16(&mut v, 0, 0x20, 0x100);
        reg16(&mut v, 0, 0x26, 0x100);
        v.vram[..4].copy_from_slice(&[0x1f, 0x80, 0xe0, 0x03]);
        color(&mut v, 0, false, 0, 0x7c00);
        v.render_line(0);
        assert_eq!(v.top_frame()[0], 0x1f);
        assert_eq!(v.top_frame()[1], 0x7c00);
        reg32(&mut v, 0, 0x28, 0);
        reg32(&mut v, 0, 0x2c, 0);
        v.render_line(1);
        assert_eq!(v.top_frame()[WIDTH], 0x1f);
    }

    #[test]
    fn three_d_bg0_uses_pixel_alpha_instead_of_bldalpha() {
        let mut v = Video::new();
        reg32(&mut v, 0, 0, 0x10108);
        color(&mut v, 0, false, 0, 0x7c00);
        v.layer3d[..12].copy_from_slice(&[63, 0, 0, 31, 63, 0, 0, 15, 63, 0, 0, 0]);
        // Scribblenauts sets both BLDALPHA coefficients to 16. Adding
        // the backdrop to opaque text would wash the text out entirely.
        reg16(&mut v, 0, 0x52, 0x1010);
        for control in [0x3e41, 0x2000] {
            reg16(&mut v, 0, 0x50, control);
            assert_eq!(v.render_engine(0, 0, false)[..3], [0x001f, 0x3c0f, 0x7c00]);
        }
        reg16(&mut v, 0, 0x50, 0);
        assert_eq!(v.render_engine(0, 0, false)[1], 0x001f);
        // A whole row of opaque or clear pixels can bypass the second-layer lookup.
        v.layer3d[7] = 31;
        reg16(&mut v, 0, 0x50, 0x3e41);
        assert_eq!(v.render_engine(0, 0, false)[..3], [0x001f, 0x001f, 0x7c00]);
    }

    #[test]
    fn sprite_priority_window_blend_and_brightness() {
        let mut v = Video::new();
        disable_sprites(&mut v);
        v.set_vramcnt(0, 0x82);
        reg32(&mut v, 0, 0, 1 << 16 | 1 << 12 | 1 << 4);
        v.oam[0..6].copy_from_slice(&[0, 4, 0, 0, 0, 0]); // Semi-transparent 8x8 OBJ.
        v.vram[0] = 1;
        color(&mut v, 0, true, 1, 0x1f);
        color(&mut v, 0, false, 0, 0x7c00);
        reg16(&mut v, 0, 0x50, 0x2000);
        reg16(&mut v, 0, 0x52, 0x0808);
        v.render_line(0);
        assert_eq!(v.top_frame()[0], 0x3c0f);
        reg16(&mut v, 0, 0x6c, 0x4010);
        v.render_line(0);
        assert_eq!(v.top_frame()[0], 0x7fff);
    }

    #[test]
    fn extended_palette_and_display_capture() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x81);
        v.set_vramcnt(4, 0x84);
        v.set_vramcnt(1, 0x80);
        reg32(&mut v, 0, 0, 1 << 16 | 1 << 8 | 1 << 30);
        reg16(&mut v, 0, 8, 4 | 0x80);
        v.vram[..2].copy_from_slice(&0x3001u16.to_le_bytes());
        v.vram[0x4040] = 2;
        v.vram[0x80604..0x80606].copy_from_slice(&0x03e0u16.to_le_bytes());
        reg32(&mut v, 0, 0x64, 0x8001_0000);
        v.render_line(0);
        assert_eq!(v.top_frame()[0], 0x03e0);
        assert_eq!(read16(&v.vram, 0x20000), 0x83e0);
        v.render_line(191);
        assert_eq!(v.regs[0x67] & 0x80, 0);
    }

    #[test]
    fn display_capture_blends_in_place_across_vram_wrap() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x80);
        reg32(&mut v, 0, 0, 1 << 16);
        // Source B and destination use bank A's last 32 KiB block. Line 64 wraps to zero.
        reg32(&mut v, 0, 0x64, 0xc030_040c | (3 << 18) | (3 << 26));
        v.capture_active = true;
        v.vram[..2].copy_from_slice(&0xfc00u16.to_le_bytes());
        v.vram[WIDTH * 2 - 2..WIDTH * 2].copy_from_slice(&0x83e0u16.to_le_bytes());
        v.capture_line(64, &[0x001f; WIDTH]);
        assert_eq!(read16(&v.vram, 0), 0x8000 | (7 << 10) | 23);
        assert_eq!(read16(&v.vram, 2), 0x8000 | 23);
        assert_eq!(read16(&v.vram, WIDTH * 2 - 2), 0x8000 | (7 << 5) | 23);
        assert_eq!(read16(&v.vram, WIDTH * 2), 0);
        assert_eq!(v.captured, 1);
    }

    #[test]
    fn display_capture_source_3d_only() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x80); // VRAM-A in LCDC
        v.set_vramcnt(1, 0x80); // VRAM-B in LCDC
        reg32(&mut v, 0, 0, 1 << 16); // Engine A display on
        // Populate 3D layer pixels:
        // (0, 0): red 62 (5-bit 31), alpha 31 -> RGB555 0x001f, alpha bit set -> 0x801f
        // (1, 0): green 62 (5-bit 31), alpha 0 (transparent) -> RGB555 0x03e0, alpha bit clear -> 0x03e0
        // (2, 0): blue 62 (5-bit 31), alpha 1 -> RGB555 0x7c00, alpha bit set -> 0xfc00
        v.layer3d[0..4].copy_from_slice(&[62, 0, 0, 31]);
        v.layer3d[4..8].copy_from_slice(&[0, 62, 0, 0]);
        v.layer3d[8..12].copy_from_slice(&[0, 0, 62, 1]);
        // DISPCAPCNT: enable (bit 31), source A = 3D (bit 24), dest VRAM-B (bit 16), mode 0 (source A)
        reg32(&mut v, 0, 0x64, 0x8101_0000);
        v.render_line(0);
        assert_eq!(read16(&v.vram, 0x20000), 0x801f);
        assert_eq!(read16(&v.vram, 0x20002), 0x03e0);
        assert_eq!(read16(&v.vram, 0x20004), 0xfc00);
        // Test blended mode: DISPCAPCNT with mode 2 (blend), EVA=8, EVB=8, source B = VRAM-A
        v.vram[..4].copy_from_slice(&[0xe0, 0x83, 0xe0, 0x83]); // pixels 0 and 1 in VRAM-A: 0x83e0
        reg32(&mut v, 0, 0x64, 0xc101_0808);
        v.render_line(0);
        assert_eq!(read16(&v.vram, 0x20000), 0x81ef);
        assert_eq!(read16(&v.vram, 0x20002), 0x81e0);
    }

    #[test]
    fn only_a_write_to_the_capture_bank_is_the_captures_business() {
        let mut v = Video::new();
        v.set_vramcnt(0, 0x80); // VRAM-A in LCDC
        v.set_vramcnt(1, 0x80); // VRAM-B in LCDC
        reg32(&mut v, 0, 0x64, 0x8001_0000); // capture into VRAM-B
        assert!(v.captures_into(true, 0x0682_0000), "the first byte of VRAM-B");
        assert!(v.captures_into(true, 0x0683_ffff), "the last");
        assert!(!v.captures_into(true, 0x0680_0000), "VRAM-A is not written by the capture");
        assert!(!v.captures_into(true, 0x0500_0000), "nor is anything but VRAM");
        reg32(&mut v, 0, 0x64, 0x8000_0000); // into VRAM-A
        assert!(v.captures_into(true, 0x0680_0000) && !v.captures_into(true, 0x0682_0000));
    }

    #[test]
    fn a_finished_capture_clears_its_enable_bit_unless_the_control_was_written_since() {
        for rewritten in [false, true] {
            let mut main = Video::new();
            let mut thread = Video::new();
            main.set_vramcnt(0, 0x80);
            thread.set_vramcnt(0, 0x80);
            reg32(&mut main, 0, 0x64, 0x8000_0000);
            main.copy_into(&mut thread, false);
            // The thread's copy captured a frame and reached the last line.
            thread.captured = 1;
            thread.capture_finished = true;
            if rewritten {
                // The game arms the next capture in vblank, before the frame is taken back.
                main.write_register(0x67, 0x80);
            }
            main.take_lines(&mut thread, HEIGHT);
            assert_eq!(main.regs[0x67] & 0x80 != 0, rewritten, "rewritten: {rewritten}");
        }
    }
}
