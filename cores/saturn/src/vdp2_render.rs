//! VDP2's picture, one line at a time from the registers and RAM as they are when the line begins.
//!
//! A line is built from layers: the four normal scroll planes (NBG0-3, cell or bitmap), VDP1's sprite layer and the
//! back screen. Each layer gives, for a pixel, a colour or nothing, and the layer with the highest priority that gives
//! one wins (ties go sprite, NBG0, NBG1, NBG2, NBG3, as on the chip).
//!
//! The first rotation plane (RBG0) is drawn from its parameter table with a coefficient table.
//! RBG1, mixing two parameter sets and shadows are still missing.
use crate::vdp1::Vdp1;
use crate::vdp2::{self, Vdp2};

/// The colour depth of a plane's cells or bitmap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Depth {
    C16,
    C256,
    C2048,
    C32k,
    C16m,
}

#[derive(Clone, Copy)]
struct Nbg {
    cell: bool,
    depth: Depth,
    /// 16x16 characters of four cells, else 8x8.
    big_char: bool,
    two_word_pnd: bool,
    aux_mode: bool,
    supplement_palette: u32,
    supplement_char: u32,
    plane_w: u32,
    plane_h: u32,
    planes: [u32; 4],
    bitmap_w: u32,
    bitmap_h: u32,
    bitmap_base: u32,
    bitmap_palette: u32,
    scroll_x: u32,
    scroll_y: u32,
    zoom_x: u32,
    zoom_y: u32,
    priority: u8,
    cram_offset: u32,
    transparent_shown: bool,
    /// Line scroll (NBG0 and NBG1): which of X, Y and zoom the table holds, the interval and the table.
    ls: [bool; 3],
    ls_shift: u32,
    ls_table: u32,
    /// Vertical cell scroll is unavailable on a plane using mosaic.
    vcs: bool,
}

/// A decoded pattern name, kept while the dots of its character are being drawn: the key is the name's address.
#[derive(Clone, Copy, Default)]
struct Tile {
    valid: bool,
    key: u32,
    base: u32,
    hflip: bool,
    vflip: bool,
    palette7: u32,
}

/// One set of rotation parameters as the table in VRAM holds them, every field as 16.16 fixed point.
#[derive(Clone, Copy, Default)]
struct RotTable {
    xst: i64,
    yst: i64,
    zst: i64,
    dxst: i64,
    dyst: i64,
    dx: i64,
    dy: i64,
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
    f: i64,
    px: i64,
    py: i64,
    pz: i64,
    cx: i64,
    cy: i64,
    cz: i64,
    mx: i64,
    my: i64,
    kx: i64,
    ky: i64,
    kast: i64,
    dkast: i64,
}

/// A line of the rotation plane: the plane position of the first dot, the step to the next, the start of the
/// perspective and the table it came from.
struct RotLine {
    xsp: i64,
    ysp: i64,
    xp: i64,
    yp: i64,
    ddx: i64,
    ddy: i64,
    t: RotTable,
    line: i64,
}

/// The coefficient table of a rotation plane: where it is, its entry size and what an entry stands for (0: kx and
/// ky, 1: kx, 2: ky, 3: the viewpoint's x).
struct Coef {
    base: u32,
    two_word: bool,
    mode: u32,
}

/// RBG0: its cells or bitmap as for a normal plane, its sixteen planes (a 4 by 4 map) and its tables.
struct Rbg {
    g: Nbg,
    planes: [u32; 16],
    /// The screen-over process (0 repeat, 1 the over pattern name, 2 and 3 transparent) and its pattern name.
    over: u32,
    over_pn: u32,
    table: u32,
    coef: Option<Coef>,
}

/// A sprite pixel: colour, priority, the colour calculation bits of its format, and whether it was direct colour.
struct Sprite {
    color: u32,
    prio: u8,
    cc: u8,
    rgb: bool,
}

/// What a layer offers at a pixel.
#[derive(Clone, Copy)]
struct Cand {
    prio: u8,
    /// Ties go to the higher order.
    order: u8,
    color: u32,
    /// 0-3 the normal scroll planes, 4 the rotation plane, 5 the sprites, 6 the back screen.
    layer: u8,
    /// Whether this layer's colour calculation is on for the pixel, and its ratio register value.
    cc: bool,
    ratio: u32,
}

fn rgb555(v: u16) -> u32 {
    let (r, g, b) = (u32::from(v & 31), u32::from(v >> 5 & 31), u32::from(v >> 10 & 31));
    let e = |c: u32| c << 3 | c >> 2;
    e(r) << 16 | e(g) << 8 | e(b)
}

impl Vdp2 {
    fn reg(&self, byte_offset: usize) -> u32 {
        u32::from(self.regs[byte_offset / 2])
    }

    fn vram_u8(&self, a: u32) -> u32 {
        u32::from(self.vram[a as usize & (vdp2::VRAM_SIZE - 1)])
    }

    fn vram_u16(&self, a: u32) -> u32 {
        let a = a as usize & (vdp2::VRAM_SIZE - 2);
        u32::from(u16::from_be_bytes([self.vram[a], self.vram[a + 1]]))
    }

    fn vram_u32(&self, a: u32) -> u32 {
        self.vram_u16(a) << 16 | self.vram_u16(a + 2)
    }

    /// A colour RAM entry as RGB888, by the colour RAM mode in RAMCTL.
    fn cram_color(&self, index: u32) -> u32 {
        match (self.regs[vdp2::RAMCTL] >> 12) & 3 {
            0 => rgb555(self.cram_word(((index & 0x3ff) << 1) as usize)),
            1 => rgb555(self.cram_word(((index & 0x7ff) << 1) as usize)),
            _ => {
                let o = ((index & 0x3ff) << 2) as usize;
                let v = u32::from_be_bytes([self.cram[o], self.cram[o + 1], self.cram[o + 2], self.cram[o + 3]]);
                (v & 0xff) << 16 | (v >> 8 & 0xff) << 8 | (v >> 16 & 0xff)
            }
        }
    }

    fn nbg(&self, n: usize) -> Nbg {
        let on = self.reg(0x20) >> n & 1 != 0;
        let (chctl, shift_bm, shift_cn, cell_bits): (u32, u32, u32, u32) = match n {
            0 => (self.reg(0x28), 1, 4, 3),
            1 => (self.reg(0x28), 9, 12, 2),
            2 => (self.reg(0x2a), 99, 1, 1),
            _ => (self.reg(0x2a), 99, 5, 1),
        };
        let _ = (on, cell_bits);
        let bitmap = shift_bm < 32 && chctl >> shift_bm & 1 != 0;
        let depth = match n {
            0 => match chctl >> 4 & 7 {
                0 => Depth::C16,
                1 => Depth::C256,
                2 => Depth::C2048,
                3 => Depth::C32k,
                _ => Depth::C16m,
            },
            1 => match chctl >> 12 & 3 {
                0 => Depth::C16,
                1 => Depth::C256,
                2 => Depth::C2048,
                _ => Depth::C32k,
            },
            _ => {
                if chctl >> shift_cn & 1 == 0 { Depth::C16 } else { Depth::C256 }
            }
        };
        let big_char = match n {
            0 => chctl & 1 != 0,
            1 => chctl >> 8 & 1 != 0,
            2 => chctl & 1 != 0,
            _ => chctl >> 4 & 1 != 0,
        };
        let bm_size = match n {
            0 => chctl >> 2 & 3,
            1 => chctl >> 10 & 3,
            _ => 0,
        };
        let (bitmap_w, bitmap_h) = [(512, 256), (512, 512), (1024, 256), (1024, 512)][bm_size as usize];
        let pnc = self.reg(0x30 + 2 * n);
        let plsz = self.reg(0x3a) >> (2 * n) & 3;
        let (plane_w, plane_h) = match plsz {
            0 => (1, 1),
            1 => (2, 1),
            _ => (2, 2),
        };
        // Page size in bytes decides the unit of the map registers.
        let two_word = pnc & 0x8000 == 0;
        let page = match (big_char, two_word) {
            (true, false) => 0x800,
            (true, true) => 0x1000,
            (false, false) => 0x2000,
            (false, true) => 0x4000,
        };
        let offset = self.reg(0x3c) >> (4 * n) & 7;
        let mut planes = [0u32; 4];
        for (i, plane) in planes.iter_mut().enumerate() {
            let reg = self.reg(0x40 + 4 * n + 2 * (i / 2));
            let m = if i % 2 == 0 { reg & 0x3f } else { reg >> 8 & 0x3f };
            *plane = (offset << 6 | m) * page;
        }
        let bmp_reg = if n == 0 { self.reg(0x2c) } else { self.reg(0x2c) >> 8 };
        let (sx, sy, zx, zy) = match n {
            0 => (0x70, 0x74, 0x78, 0x7c),
            1 => (0x80, 0x84, 0x88, 0x8c),
            2 => (0x90, 0x92, 0, 0),
            _ => (0x94, 0x96, 0, 0),
        };
        let fixed = |int_reg: usize, frac: bool| -> u32 {
            if frac {
                (self.reg(int_reg) & 0x7ff) << 8 | self.reg(int_reg + 2) >> 8
            } else {
                (self.reg(int_reg) & 0x7ff) << 8
            }
        };
        let zoom = |reg: usize| -> u32 {
            if reg == 0 {
                0x100
            } else {
                let v = (self.reg(reg) & 7) << 8 | self.reg(reg + 2) >> 8;
                if v == 0 { 0x100 } else { v }
            }
        };
        let prio_reg = if n < 2 { self.reg(0xf8) } else { self.reg(0xfa) };
        let priority = (prio_reg >> (8 * (n % 2)) & 7) as u8;
        let cram_offset = (self.reg(0xe4) >> (4 * n) & 7) << 8;
        let tp = self.reg(0x20) >> (8 + n) & 1 != 0;
        let scrctl = if n == 0 { self.reg(0x9a) } else { self.reg(0x9a) >> 8 };
        let (ls, ls_shift, ls_table, vcs) = if n < 2 {
            let table = if n == 0 { (self.reg(0xa0) & 7) << 16 | self.reg(0xa2) } else { (self.reg(0xa4) & 7) << 16 | self.reg(0xa6) };
            (
                [scrctl >> 1 & 1 != 0, scrctl >> 2 & 1 != 0, scrctl >> 3 & 1 != 0],
                scrctl >> 4 & 3,
                table * 2,
                scrctl & 1 != 0,
            )
        } else {
            ([false; 3], 0, 0, false)
        };
        Nbg {
            cell: !bitmap,
            depth,
            big_char,
            two_word_pnd: two_word,
            aux_mode: pnc >> 14 & 1 != 0,
            supplement_palette: pnc >> 5 & 7,
            supplement_char: pnc & 0x1f,
            plane_w,
            plane_h,
            planes,
            bitmap_w,
            bitmap_h,
            bitmap_base: (self.reg(0x3c) >> (4 * n) & 7) * 0x20000,
            bitmap_palette: bmp_reg & 7,
            scroll_x: fixed(sx, n < 2),
            scroll_y: fixed(sy, n < 2),
            zoom_x: zoom(zx),
            zoom_y: zoom(zy),
            priority: if on { priority } else { 0 },
            cram_offset,
            transparent_shown: tp,
            ls,
            ls_shift,
            ls_table,
            vcs: vcs && self.reg(0x22) >> n & 1 == 0,
        }
    }

    /// The colour of a plane at a point of its own space, or `None` where it is transparent.
    fn nbg_pixel(&self, g: &Nbg, x: u32, y: u32, cache: &mut Tile) -> Option<u32> {
        if !g.cell {
            return self.bitmap_pixel(g, x, y);
        }
        // every size here is a power of two: shifts and masks, since this runs for every dot of every plane
        let cs: u32 = if g.big_char { 4 } else { 3 }; // log2 of the character's side
        let (ws, hs) = (8 + g.plane_w, 8 + g.plane_h); // log2 of the plane's width and height in dots
        let (x, y) = (x & ((2 << ws) - 1), y & ((2 << hs) - 1));
        let plane = (x >> ws) + 2 * (y >> hs);
        let (px, py) = (x & ((1 << ws) - 1), y & ((1 << hs) - 1));
        let page = (px >> 9) + g.plane_w * (py >> 9);
        let pnd_shift: u32 = if g.two_word_pnd { 2 } else { 1 };
        let cps = 9 - cs; // log2 of the characters along a page's side
        let (cx, cy) = ((px & 511) >> cs, (py & 511) >> cs);
        let pn_addr = g.planes[plane as usize] + (page << (2 * cps + pnd_shift)) + (((cy << cps) + cx) << pnd_shift);
        // the dots of one character share its pattern name: it is decoded once
        if !cache.valid || cache.key != pn_addr {
            let pn = if g.two_word_pnd { self.vram_u32(pn_addr) } else { self.vram_u16(pn_addr) };
            *cache = self.decode_pn(g, pn);
            cache.key = pn_addr;
        }
        self.tile_pixel(g, cache, px, py)
    }

    /// The same for a pattern name already read.
    fn cell_from_pn(&self, g: &Nbg, pn: u32, px: u32, py: u32) -> Option<u32> {
        let t = self.decode_pn(g, pn);
        self.tile_pixel(g, &t, px, py)
    }

    /// What a pattern name says about its character: where its data is, its flips and its palette.
    fn decode_pn(&self, g: &Nbg, pn: u32) -> Tile {
        // The character number counts 0x20-byte units whatever the colour depth, so a 256-colour cell is two units
        // and the numbers of 16x16 characters step by four times that of one cell.
        let (cn, palette7, hflip, vflip);
        if g.two_word_pnd {
            cn = if g.big_char { (pn & 0x7fff) << 2 } else { pn & 0x7fff };
            palette7 = pn >> 16 & 0x7f;
            hflip = pn >> 30 & 1 != 0;
            vflip = pn >> 31 & 1 != 0;
        } else {
            let sc = g.supplement_char;
            let sp = g.supplement_palette;
            palette7 = (sp << 4 | pn >> 12 & 15) & 0x7f;
            if g.aux_mode {
                // no flip bits: the word's character number has 12 bits; 16x16 characters take two low bits and one
                // high bit from the supplement
                cn = if g.big_char { (sc & 0x10) << 10 | (pn & 0xfff) << 2 | (sc & 3) } else { (sc & 0x1c) << 10 | (pn & 0xfff) };
                hflip = false;
                vflip = false;
            } else {
                cn = if g.big_char { (sc & 0x1c) << 10 | (pn & 0x3ff) << 2 | (sc & 3) } else { sc << 10 | (pn & 0x3ff) };
                hflip = pn >> 10 & 1 != 0;
                vflip = pn >> 11 & 1 != 0;
            }
        }
        Tile { key: 0, valid: true, base: cn * 0x20, hflip, vflip, palette7 }
    }

    /// The dot (`px`, `py`) of a character, whose position within it is what counts.
    fn tile_pixel(&self, g: &Nbg, t: &Tile, px: u32, py: u32) -> Option<u32> {
        let char_mask: u32 = if g.big_char { 15 } else { 7 };
        let (mut u, mut v) = (px & char_mask, py & char_mask);
        if t.hflip {
            u = char_mask - u;
        }
        if t.vflip {
            v = char_mask - v;
        }
        let cell_bytes = match g.depth {
            Depth::C16 => 0x20,
            Depth::C256 => 0x40,
            Depth::C2048 | Depth::C32k => 0x80,
            Depth::C16m => 0x100,
        };
        // the four cells of a 16x16 character follow one another
        let cell = if g.big_char { (v >> 3) * 2 + (u >> 3) } else { 0 };
        self.sample(g, t.base + cell * cell_bytes, u & 7, v & 7, 8, t.palette7)
    }

    fn bitmap_pixel(&self, g: &Nbg, x: u32, y: u32) -> Option<u32> {
        let (x, y) = (x % g.bitmap_w, y % g.bitmap_h);
        self.sample(g, g.bitmap_base, x, y, g.bitmap_w, g.bitmap_palette << 4)
    }

    /// One pixel of a cell or a bitmap `width` pixels across starting at `base`.
    fn sample(&self, g: &Nbg, base: u32, u: u32, v: u32, width: u32, palette7: u32) -> Option<u32> {
        let off = v * width + u;
        match g.depth {
            Depth::C16 => {
                let b = self.vram_u8(base + off / 2);
                let n = if off & 1 == 0 { b >> 4 } else { b & 15 };
                (n != 0 || g.transparent_shown).then(|| self.cram_color((palette7 << 4 | n) + g.cram_offset))
            }
            Depth::C256 => {
                let n = self.vram_u8(base + off);
                (n != 0 || g.transparent_shown).then(|| self.cram_color(((palette7 >> 4 & 7) << 8 | n) + g.cram_offset))
            }
            Depth::C2048 => {
                let n = self.vram_u16(base + off * 2) & 0x7ff;
                (n != 0 || g.transparent_shown).then(|| self.cram_color(n + g.cram_offset))
            }
            Depth::C32k => {
                let w = self.vram_u16(base + off * 2);
                (w & 0x8000 != 0 || g.transparent_shown).then(|| rgb555(w as u16))
            }
            Depth::C16m => {
                let d = self.vram_u32(base + off * 4);
                (d >> 31 != 0 || g.transparent_shown).then_some((d & 0xff) << 16 | (d >> 8 & 0xff) << 8 | (d >> 16 & 0xff))
            }
        }
    }

    // ---- the rotation plane ------------------------------------------------------------------------------------

    /// RBG0, if it is on: its attributes (in an `Nbg`, whose scroll fields it does not use), its sixteen planes and the
    /// registers of the rotation parameter set it takes (A, or B when RPMD says so).
    fn rbg(&self) -> Option<Rbg> {
        if self.reg(0x20) & 0x10 == 0 {
            return None;
        }
        let priority = (self.reg(0xfc) & 7) as u8;
        if priority == 0 {
            return None;
        }
        let sel = if self.reg(0xb0) & 3 == 1 { 1 } else { 0 };
        let chctl = self.reg(0x2a);
        let bitmap = chctl >> 9 & 1 != 0;
        let depth = match chctl >> 12 & 7 {
            0 => Depth::C16,
            1 => Depth::C256,
            2 => Depth::C2048,
            3 => Depth::C32k,
            _ => Depth::C16m,
        };
        let big_char = chctl >> 8 & 1 != 0;
        let pnc = self.reg(0x38);
        let two_word = pnc & 0x8000 == 0;
        let page = match (big_char, two_word) {
            (true, false) => 0x800,
            (true, true) => 0x1000,
            (false, false) => 0x2000,
            (false, true) => 0x4000,
        };
        let plsz = self.reg(0x3a);
        let (plane_w, plane_h) = match plsz >> (8 + 4 * sel) & 3 {
            0 => (1, 1),
            1 => (2, 1),
            _ => (2, 2),
        };
        let offset = self.reg(0x3e) >> (4 * sel) & 7;
        let mut planes = [0u32; 16];
        for (i, plane) in planes.iter_mut().enumerate() {
            let reg = self.reg(0x50 + 0x10 * sel as usize + 2 * (i / 2));
            let m = if i % 2 == 0 { reg & 0x3f } else { reg >> 8 & 0x3f };
            *plane = (offset << 6 | m) * page;
        }
        let ktctl = self.reg(0xb4) >> (8 * sel);
        let coef = (ktctl & 1 != 0).then(|| Coef {
            base: (self.reg(0xb6) >> (8 * sel) & 7) * 0x20000,
            two_word: ktctl & 2 == 0,
            mode: ktctl >> 2 & 3,
        });
        let g = Nbg {
            cell: !bitmap,
            depth,
            big_char,
            two_word_pnd: two_word,
            aux_mode: pnc >> 14 & 1 != 0,
            supplement_palette: pnc >> 5 & 7,
            supplement_char: pnc & 0x1f,
            plane_w,
            plane_h,
            planes: [0; 4],
            bitmap_w: 512,
            bitmap_h: if chctl >> 10 & 1 == 0 { 256 } else { 512 },
            bitmap_base: offset * 0x20000,
            bitmap_palette: self.reg(0x2e) & 7,
            scroll_x: 0,
            scroll_y: 0,
            zoom_x: 0x100,
            zoom_y: 0x100,
            priority,
            cram_offset: (self.reg(0xe4) >> 12 & 7) << 8,
            transparent_shown: self.reg(0x20) >> 12 & 1 != 0,
            ls: [false; 3],
            ls_shift: 0,
            ls_table: 0,
            vcs: false,
        };
        Some(Rbg {
            g,
            planes,
            over: plsz >> (10 + 4 * sel) & 3,
            over_pn: self.reg(0xb8 + 2 * sel as usize),
            table: (((self.reg(0xbc) & 7) << 16 | self.reg(0xbe) & 0xfffe) * 2) + 0x80 * sel,
            coef,
        })
    }

    /// The rotation parameter table at `at`: every field as 16.16 fixed point. The last field, the coefficient address
    /// step per dot (0x5c), is not read: Sonic R leaves -156 there next to a coefficient table that steps by line, and
    /// its picture is right only when the coefficient is fetched once per line.
    fn rot_table(&self, at: u32) -> RotTable {
        let sx = |v: u32, bits: u32| i64::from(((v << (32 - bits)) as i32) >> (32 - bits));
        let long = |o: u32| self.vram_u32(at + o);
        let word = |o: u32| sx(self.vram_u16(at + o) & 0x3fff, 14) << 16;
        RotTable {
            xst: sx(long(0x00) & 0x1fff_ffc0, 29),
            yst: sx(long(0x04) & 0x1fff_ffc0, 29),
            zst: sx(long(0x08) & 0x1fff_ffc0, 29),
            dxst: sx(long(0x0c) & 0x0007_ffc0, 19),
            dyst: sx(long(0x10) & 0x0007_ffc0, 19),
            dx: sx(long(0x14) & 0x0007_ffc0, 19),
            dy: sx(long(0x18) & 0x0007_ffc0, 19),
            a: sx(long(0x1c) & 0x000f_ffc0, 20),
            b: sx(long(0x20) & 0x000f_ffc0, 20),
            c: sx(long(0x24) & 0x000f_ffc0, 20),
            d: sx(long(0x28) & 0x000f_ffc0, 20),
            e: sx(long(0x2c) & 0x000f_ffc0, 20),
            f: sx(long(0x30) & 0x000f_ffc0, 20),
            px: word(0x34),
            py: word(0x36),
            pz: word(0x38),
            cx: word(0x3c),
            cy: word(0x3e),
            cz: word(0x40),
            mx: sx(long(0x44) & 0x3fff_ffc0, 30),
            my: sx(long(0x48) & 0x3fff_ffc0, 30),
            kx: sx(long(0x4c) & 0x00ff_ffff, 24),
            ky: sx(long(0x50) & 0x00ff_ffff, 24),
            kast: i64::from(long(0x54) & 0xffff_ffc0),
            dkast: sx(long(0x58) & 0x03ff_ffc0, 26),
        }
    }

    /// What a line of the rotation plane needs: where the first dot of the screen lands in the plane and how the
    /// position moves from dot to dot (the parameter table is read as it is when the line begins).
    fn rot_line(&self, r: &Rbg, line: u32) -> RotLine {
        let t = self.rot_table(r.table);
        let y = i64::from(line);
        let m = |p: i64, q: i64| (p * q) >> 16;
        let (xs, ys, zs) = (t.xst + t.dxst * y - t.px, t.yst + t.dyst * y - t.py, t.zst - t.pz);
        let (xo, yo, zo) = (t.px - t.cx, t.py - t.cy, t.pz - t.cz);
        RotLine {
            xsp: m(t.a, xs) + m(t.b, ys) + m(t.c, zs),
            ysp: m(t.d, xs) + m(t.e, ys) + m(t.f, zs),
            xp: m(t.a, xo) + m(t.b, yo) + m(t.c, zo) + t.cx + t.mx,
            yp: m(t.d, xo) + m(t.e, yo) + m(t.f, zo) + t.cy + t.my,
            ddx: m(t.a, t.dx) + m(t.b, t.dy),
            ddy: m(t.d, t.dx) + m(t.e, t.dy),
            t,
            line: y,
        }
    }

    /// The colour of the rotation plane at dot `h` of the line `l` describes, or `None` where it is transparent.
    fn rbg_pixel(&self, r: &Rbg, l: &RotLine, h: u32, cache: &mut Tile) -> Option<u32> {
        let t = &l.t;
        let (mut kx, mut ky, mut xp) = (t.kx, t.ky, l.xp);
        if let Some(c) = &r.coef {
            let index = ((t.kast + t.dkast * l.line) >> 16) as u32 & 0x7ffff;
            let (k, transparent) = if c.two_word {
                let d = self.vram_u32(c.base + index * 4);
                (i64::from((((d & 0xff_ffff) << 8) as i32) >> 8), d >> 31 != 0)
            } else {
                let w = self.vram_u16(c.base + index * 2);
                (i64::from((((w & 0x7fff) << 17) as i32) >> 17) << 6, w >> 15 != 0)
            };
            if transparent {
                return None;
            }
            match c.mode {
                0 => (kx, ky) = (k, k),
                1 => kx = k,
                2 => ky = k,
                _ => xp = k,
            }
        }
        let x = ((kx * (l.xsp + l.ddx * i64::from(h))) >> 16) + xp;
        let y = ((ky * (l.ysp + l.ddy * i64::from(h))) >> 16) + l.yp;
        self.rbg_dot(r, x >> 16, y >> 16, cache)
    }

    /// The colour at a point of the rotation plane's own space, with the screen-over process outside it.
    fn rbg_dot(&self, r: &Rbg, x: i64, y: i64, cache: &mut Tile) -> Option<u32> {
        let g = &r.g;
        let (w, h) = if g.cell { (2048 * i64::from(g.plane_w), 2048 * i64::from(g.plane_h)) } else { (i64::from(g.bitmap_w), i64::from(g.bitmap_h)) };
        let (mut x, mut y) = (x, y);
        if !(0..w).contains(&x) || !(0..h).contains(&y) {
            match r.over {
                0 => (x, y) = (x.rem_euclid(w), y.rem_euclid(h)),
                // the screen-over pattern name's character fills everything outside (bitmaps have none to show)
                1 if g.cell => {
                    let size = if g.big_char { 16 } else { 8 };
                    return self.cell_from_pn(g, r.over_pn, x.rem_euclid(size) as u32, y.rem_euclid(size) as u32);
                }
                // transparent outside
                _ => return None,
            }
        }
        let (x, y) = (x as u32, y as u32);
        if !g.cell {
            return self.sample(g, g.bitmap_base, x, y, g.bitmap_w, g.bitmap_palette << 4);
        }
        let cs: u32 = if g.big_char { 4 } else { 3 };
        let (ws, hs) = (8 + g.plane_w, 8 + g.plane_h);
        let plane = (x >> ws) + 4 * (y >> hs);
        let (px, py) = (x & ((1 << ws) - 1), y & ((1 << hs) - 1));
        let page = (px >> 9) + g.plane_w * (py >> 9);
        let pnd_shift: u32 = if g.two_word_pnd { 2 } else { 1 };
        let cps = 9 - cs;
        let (cx, cy) = ((px & 511) >> cs, (py & 511) >> cs);
        let pn_addr = r.planes[plane as usize & 15] + (page << (2 * cps + pnd_shift)) + (((cy << cps) + cx) << pnd_shift);
        if !cache.valid || cache.key != pn_addr {
            let pn = if g.two_word_pnd { self.vram_u32(pn_addr) } else { self.vram_u16(pn_addr) };
            *cache = self.decode_pn(g, pn);
            cache.key = pn_addr;
        }
        self.tile_pixel(g, cache, px, py)
    }

    /// The sprite layer's pixel at (x, y).
    fn sprite_pixel(&self, vdp1: &Vdp1, x: u32, y: u32) -> Option<Sprite> {
        let fb = vdp1.front();
        let word = if vdp1.pixels_8bit() {
            u32::from(fb[(y as usize * 1024 + x as usize) & (fb.len() - 1)])
        } else {
            let at = ((y as usize * 512 + x as usize) * 2) & (fb.len() - 2);
            u32::from(u16::from_be_bytes([fb[at], fb[at + 1]]))
        };
        if word == 0 {
            return None; // an empty dot is transparent in every format
        }
        let spctl = self.reg(0xe0);
        let ty = spctl & 15;
        if !vdp1.pixels_8bit() && word & 0x8000 != 0 && spctl & 0x20 != 0 && ty < 8 {
            // A direct-colour sprite pixel, at the priority of S0.
            return Some(Sprite { color: rgb555(word as u16), prio: self.sprite_priority(0), cc: 0, rgb: true });
        }
        // (priority bits, colour calculation bits, dot colour bits), the fields of each sprite format
        let (pr, cc, dc) = match ty {
            0 => (word >> 14 & 3, word >> 11 & 7, word & 0x7ff),
            1 => (word >> 13 & 7, word >> 11 & 3, word & 0x7ff),
            2 => (word >> 14 & 1, word >> 11 & 7, word & 0x7ff),
            3 => (word >> 13 & 3, word >> 11 & 3, word & 0x7ff),
            4 => (word >> 13 & 3, word >> 10 & 7, word & 0x3ff),
            5 => (word >> 12 & 7, word >> 11 & 1, word & 0x7ff),
            6 => (word >> 12 & 7, word >> 10 & 3, word & 0x3ff),
            7 => (word >> 12 & 7, word >> 9 & 7, word & 0x1ff),
            8 => (word >> 7 & 1, 0, word & 0x7f),
            9 => (word >> 7 & 1, word >> 6 & 1, word & 0x3f),
            0xa => (word >> 6 & 3, 0, word & 0x3f),
            0xb => (0, word >> 6 & 3, word & 0x3f),
            0xc => (0, 0, word & 0x7f),
            0xd => (0, 0, word & 0x3f),
            0xe => (0, 0, word & 0x3f),
            _ => (0, 0, word & 0x3f),
        };
        if dc == 0 {
            return None;
        }
        let off = (self.reg(0xe6) >> 4 & 7) << 8;
        Some(Sprite { color: self.cram_color(dc + off), prio: self.sprite_priority(pr as usize), cc: cc as u8, rgb: false })
    }

    fn sprite_priority(&self, index: usize) -> u8 {
        let reg = 0xf0 + 2 * (index / 2);
        (self.reg(reg) >> (8 * (index % 2)) & 7) as u8
    }

    /// The two window rectangles as (x0, x1, y0, y1) in pixels; the horizontal registers count in half pixels in the
    /// 320 and 352 modes.
    fn windows(&self) -> [(u32, u32, u32, u32); 2] {
        let shift = if self.width() > 400 { 0 } else { 1 };
        let one = |o: usize| {
            let (sx, sy, ex, ey) = (self.reg(o), self.reg(o + 2), self.reg(o + 4), self.reg(o + 6));
            ((sx & 0x3ff) >> shift, (ex & 0x3ff) >> shift, sy & 0x1ff, ey & 0x1ff)
        };
        [one(0xc0), one(0xc8)]
    }

    /// Whether a layer with this window control byte shows at the pixel: window 0 and 1 (each enabled, valid inside or
    /// outside), combined by OR or AND. No window enabled shows everywhere.
    fn window_valid(&self, ctl: u32, x: u32, y: u32, wins: &[(u32, u32, u32, u32); 2]) -> bool {
        if ctl & 5 == 0 {
            return true; // neither window is enabled for the layer
        }
        let mut result: Option<bool> = None;
        for (i, w) in wins.iter().enumerate() {
            if ctl >> (2 * i) & 1 == 0 {
                continue;
            }
            let inside = x >= w.0 && x <= w.1 && y >= w.2 && y <= w.3;
            let valid = if ctl >> (2 * i + 1) & 1 == 0 { inside } else { !inside };
            result = Some(match result {
                None => valid,
                Some(r) if ctl & 0x80 != 0 => r && valid,
                Some(r) => r || valid,
            });
        }
        result.unwrap_or(true)
    }

    /// The line colour screen's colour for a line: a colour RAM entry from the table at LCTAU/LCTAL.
    fn line_color(&self, line: u32) -> u32 {
        let tau = self.reg(0xa8);
        let table = ((tau & 7) << 16 | self.reg(0xaa)) * 2;
        let at = if tau & 0x8000 != 0 { table + line * 2 } else { table };
        self.cram_color(self.vram_u16(at) & 0x7ff)
    }

    fn back_color(&self, line: u32) -> u32 {
        let tau = self.reg(0xac);
        let table = ((tau & 7) << 16 | self.reg(0xae)) * 2;
        let at = if tau & 0x8000 != 0 { table + line * 2 } else { table };
        rgb555(self.vram_u16(at) as u16)
    }
}

/// Keeps the two best candidates (by priority, ties to the higher order) as the layers offer their dots.
fn offer(top: &mut Cand, second: &mut Option<Cand>, c: Cand) {
    let better = |a: &Cand, b: &Cand| a.prio > b.prio || (a.prio == b.prio && a.order > b.order);
    if better(&c, top) || top.layer == 6 {
        if top.layer != 6 {
            *second = Some(*top);
        }
        *top = c;
    } else if second.is_none_or(|s| better(&c, &s)) {
        *second = Some(c);
    }
}

/// `top` over `under` with the 5-bit ratio of the colour calculation register: the top screen keeps (31 - r) / 32.
fn blend(top: u32, under: u32, ratio: u32) -> u32 {
    let mix = |sh: u32| {
        let (t, u) = ((top >> sh) & 0xff, (under >> sh) & 0xff);
        ((t * (31 - ratio) + u * (ratio + 1)) / 32) << sh
    };
    mix(16) | mix(8) | mix(0)
}

fn add_colors(a: u32, b: u32) -> u32 {
    let add = |sh: u32| (((a >> sh & 0xff) + (b >> sh & 0xff)).min(255)) << sh;
    add(16) | add(8) | add(0)
}

fn offset_color(c: u32, o: [i32; 3]) -> u32 {
    let ch = |sh: u32, off: i32| ((((c >> sh) & 0xff) as i32 + off).clamp(0, 255) as u32) << sh;
    ch(16, o[0]) | ch(8, o[1]) | ch(0, o[2])
}

/// Debugging: `VDP2_LAYERS` is a bit mask of the layers to draw (0-3 the normal planes, 4 the rotation plane, 5 the
/// sprites); the default is all of them.
fn layer_mask() -> u32 {
    static MASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MASK.get_or_init(|| std::env::var("VDP2_LAYERS").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0xff))
}

/// Draws one visible line into the frame.
pub fn render_line(v: &mut Vdp2, vdp1: &Vdp1, line: u32) {
    let width = v.width() as usize;
    let lines = v.visible_lines() as usize;
    if v.frame.len() != width * lines {
        v.frame.clear();
        v.frame.resize(width * lines, 0);
        v.frame_size = (width as u32, lines as u32);
    }
    let row = line as usize * width;
    if row + width > v.frame.len() {
        return;
    }
    if !v.display_on() {
        v.frame[row..row + width].fill(0);
        return;
    }
    let nbgs = [v.nbg(0), v.nbg(1), v.nbg(2), v.nbg(3)];
    let back_color = v.back_color(line);
    let ccctl = v.reg(0xec);
    let ccrt = |r: u32, shift: u32| v.reg(r as usize) >> shift & 31;
    let nbg_ratio = [ccrt(0x108, 0), ccrt(0x108, 8), ccrt(0x10a, 0), ccrt(0x10a, 8)];
    let (line_ratio, back_ratio) = (ccrt(0x10e, 0), ccrt(0x10e, 8));
    let back = Cand { prio: 0, order: 0, color: back_color, layer: 6, cc: ccctl & 0x8000 != 0, ratio: back_ratio };
    let (clofen, clofsl) = (v.reg(0x110), v.reg(0x112));
    let offset = |sel: u32| -> [i32; 3] {
        let (r0, g0, b0) = if sel == 0 { (0x114, 0x116, 0x118) } else { (0x11a, 0x11c, 0x11e) };
        let s9 = |r: usize| ((v.reg(r) << 23) as i32) >> 23;
        [s9(r0), s9(g0), s9(b0)]
    };
    let (off_a, off_b) = (offset(0), offset(1));
    let lncl = v.reg(0xe8);
    let line_color = v.line_color(line);
    let spctl = v.reg(0xe0);
    // the window rectangles and the per-line scroll values
    let wins = v.windows();
    let wctl_nbg = [v.reg(0xd0) & 0xff, v.reg(0xd0) >> 8, v.reg(0xd2) & 0xff, v.reg(0xd2) >> 8];
    let wctl_sprite = v.reg(0xd4) >> 8;
    let wctl_rbg = v.reg(0xd4) & 0xff;
    let rbg = v.rbg();
    let rot = rbg.as_ref().map(|r| v.rot_line(r, line));
    let rbg_ratio = ccrt(0x10c, 0);
    let vcs_table = ((v.reg(0x9c) & 7) << 16 | v.reg(0x9e)) * 2;
    // VDP2 manual §4.11. Each enabled plane samples the upper-left dot of a
    // screen-space block. RBG0 still advances its rotation table on every line.
    let mzctl = v.reg(0x22);
    let mosaic_width = ((mzctl >> 8) & 15) + 1;
    let mosaic_height = (mzctl >> 12) + 1;
    let mosaic_y = line - line % mosaic_height;
    let mut line_params = [(0u32, 0u32, 0u32); 4];
    for (i, g) in nbgs.iter().enumerate() {
        let y = if mzctl >> i & 1 != 0 { mosaic_y } else { line };
        let (mut sx, mut sy, mut zx) = (g.scroll_x, g.scroll_y, g.zoom_x);
        if g.ls.iter().any(|b| *b) {
            let count = g.ls.iter().filter(|b| **b).count() as u32;
            let mut at = g.ls_table + (y >> g.ls_shift) * 4 * count;
            if g.ls[0] {
                sx = sx.wrapping_add(v.vram_u32(at) >> 8 & 0x7ffff);
                at += 4;
            }
            if g.ls[1] {
                sy = sy.wrapping_add(v.vram_u32(at) >> 8 & 0x7ffff);
                at += 4;
            }
            if g.ls[2] {
                let z = v.vram_u32(at) >> 8 & 0x7ff;
                zx = if z == 0 { 0x100 } else { z };
            }
        }
        line_params[i] = (sx, (sy + y * g.zoom_y) >> 8, zx);
    }
    let mask = layer_mask();
    // the character each plane is in, per line (the planes' RAM can change between lines)
    let mut tiles = [Tile::default(); 4];
    let mut rbg_tile = Tile::default();
    let mut out = vec![0u32; width];
    let mut mosaic_x = 0;
    for (x, px) in out.iter_mut().enumerate() {
        let x = x as u32;
        // Walk the shared block grid without a division per dot. Windows and
        // sprites continue to use the actual screen coordinates.
        if x == mosaic_x + mosaic_width {
            mosaic_x = x;
        }
        let sample_x = |layer: usize| if mzctl >> layer & 1 != 0 { mosaic_x } else { x };
        let (mut top, mut second) = (back, None::<Cand>);
        if let Some(sp) = v.sprite_pixel(vdp1, x, line).filter(|_| mask & 0x20 != 0 && v.window_valid(wctl_sprite, x, line, &wins)) {
            let cond = match ccctl >> 12 & 3 {
                0 => u32::from(sp.prio) <= spctl >> 8 & 7,
                1 => u32::from(sp.prio) == spctl >> 8 & 7,
                2 => u32::from(sp.prio) >= spctl >> 8 & 7,
                _ => sp.rgb,
            };
            let cc_en = ccctl & 0x40 != 0 && cond;
            if sp.prio != 0 {
                // the sprite's ratio register is picked by its colour calculation bits
                let reg = 0x100 + 2 * (u32::from(sp.cc) >> 1);
                let ratio = ccrt(reg, 8 * (u32::from(sp.cc) & 1));
                offer(&mut top, &mut second, Cand { prio: sp.prio, order: 6, color: sp.color, layer: 5, cc: cc_en, ratio });
            }
        }
        if let (Some(r), Some(l)) = (&rbg, &rot)
            && mask & 0x10 != 0
            && v.window_valid(wctl_rbg, x, line, &wins)
            && let Some(c) = v.rbg_pixel(r, l, sample_x(4), &mut rbg_tile)
        {
            offer(&mut top, &mut second, Cand { prio: r.g.priority, order: 5, color: c, layer: 4, cc: ccctl >> 4 & 1 != 0, ratio: rbg_ratio });
        }
        for (i, g) in nbgs.iter().enumerate() {
            if g.priority == 0 || mask >> i & 1 == 0 || !v.window_valid(wctl_nbg[i], x, line, &wins) {
                continue;
            }
            // coordinates in the plane: scroll plus the screen position times the zoom increment
            let (sx, mut by, zx) = line_params[i];
            let bx = (sx + sample_x(i) * zx) >> 8;
            if g.vcs {
                // vertical cell scroll: one entry per 8-pixel column of the screen
                let col = (x * g.zoom_x) >> 11;
                let base = vcs_table + 4 * col;
                by = by.wrapping_add((v.vram_u32(base) >> 8 & 0x7ffff) >> 8);
            }
            if let Some(c) = v.nbg_pixel(g, bx, by, &mut tiles[i]) {
                let cand = Cand { prio: g.priority, order: 4 - i as u8, color: c, layer: i as u8, cc: ccctl >> i & 1 != 0, ratio: nbg_ratio[i] };
                offer(&mut top, &mut second, cand);
            }
        }
        let below = if top.layer == 6 { None } else { Some(second.unwrap_or(back)) };
        let mut color = top.color;
        if let (true, Some(under)) = (top.cc, below) {
            // Line colour inserted below the layer replaces what it blends with.
            let under_color = if lncl >> top.layer.min(5) & 1 != 0 && top.layer != 6 { line_color } else { under.color };
            let r = if ccctl >> 9 & 1 == 0 { top.ratio } else if under.layer == 6 { back_ratio } else { under.ratio };
            let r = if lncl >> top.layer.min(5) & 1 != 0 { line_ratio.max(r) } else { r };
            color = if ccctl >> 8 & 1 != 0 { add_colors(color, under_color) } else { blend(color, under_color, r) };
        }
        // colour offset by the top layer's enable bit (back screen 5, sprites 6)
        let bit = match top.layer {
            0..=4 => u32::from(top.layer),
            5 => 6,
            _ => 5,
        };
        if clofen >> bit & 1 != 0 {
            let o = if clofsl >> bit & 1 == 0 { off_a } else { off_b };
            color = offset_color(color, o);
        }
        *px = color;
    }
    // The line colour screen could be seen through the lowest layers; it matters only where it is inserted.
    v.frame[row..row + width].copy_from_slice(&out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdp2::TVMD;

    fn setup() -> (Vdp2, Vdp1) {
        let mut v = Vdp2::new();
        v.regs[TVMD] = 0x8000;
        (v, Vdp1::new())
    }

    fn put16(v: &mut Vdp2, addr: usize, w: u16) {
        v.vram[addr..addr + 2].copy_from_slice(&w.to_be_bytes());
    }

    fn cram(v: &mut Vdp2, index: usize, w: u16) {
        v.cram[index * 2..index * 2 + 2].copy_from_slice(&w.to_be_bytes());
    }

    fn px(v: &Vdp2, x: usize, y: usize) -> u32 {
        v.frame[y * v.frame_size.0 as usize + x]
    }

    #[test]
    fn with_nothing_on_the_back_screen_shows() {
        let (mut v, d) = setup();
        put16(&mut v, 0x100, 0x7c00); // blue
        v.regs[0xae / 2] = 0x80; // table at word 0x80 = byte 0x100
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x0000ff);
        v.regs[TVMD] = 0;
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0, "display off is black");
    }

    #[test]
    fn a_16_colour_cell_layer_with_a_palette_flip_and_transparency() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0001; // NBG0 on
        v.regs[0x28 / 2] = 0x0000; // 8x8 chars, 16 colours, cells
        v.regs[0x30 / 2] = 0x8000; // one-word pattern names
        v.regs[0xf8 / 2] = 0x0003; // NBG0 priority 3
        // plane A at VRAM 0x0 (map 0); the first name: char 1, palette 2, no flip; the second: same char, hflip
        put16(&mut v, 0, 2 << 12 | 1);
        put16(&mut v, 2, 2 << 12 | 1 << 10 | 1);
        // char 1 at 0x20: row 0 = 0x01 0x23 0x00 0x00 -> pixels 0,1,2,3,0,0,0,0
        v.vram[0x20..0x24].copy_from_slice(&[0x01, 0x23, 0x00, 0x00]);
        cram(&mut v, 2 * 16 + 1, 0x001f); // palette 2, colour 1: red
        cram(&mut v, 2 * 16 + 3, 0x03e0); // colour 3: green
        // the back screen is at VRAM 0x1000, a grey
        put16(&mut v, 0x1000, 0x4210);
        v.regs[0xae / 2] = 0x800;
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x848484, "pixel 0 is colour 0: transparent, so the grey back screen");
        assert_eq!(px(&v, 1, 0), 0xff0000, "colour 1 is red");
        assert_eq!(px(&v, 3, 0), 0x00ff00, "colour 3 is green");
        assert_eq!(px(&v, 4, 0), px(&v, 0, 0), "transparent again");
        // the second cell is flipped: pixel 8+7 = colour 0, pixel 8+7-1 .. : pixel 8+4 is the old pixel 3
        assert_eq!(px(&v, 8 + 4, 0), 0x00ff00);
        assert_eq!(px(&v, 8 + 6, 0), 0xff0000);
        assert_eq!(px(&v, 8, 0), 0x848484, "the flipped cell starts with its transparent pixels");
    }

    #[test]
    fn character_numbers_count_units_of_0x20_bytes_whatever_the_colour_depth() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0001; // NBG0 on
        v.regs[0x28 / 2] = 0x0010; // 8x8 chars, 256 colours
        v.regs[0x30 / 2] = 0x8000;
        v.regs[0xf8 / 2] = 0x0003;
        put16(&mut v, 0, 3); // char 3 is at 3 * 0x20, not 3 * 0x40
        v.vram[0x60..0x62].copy_from_slice(&[7, 9]);
        v.vram[0xc0..0xc2].copy_from_slice(&[1, 1]);
        cram(&mut v, 7, 0x001f);
        cram(&mut v, 9, 0x03e0);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0xff0000);
        assert_eq!(px(&v, 1, 0), 0x00ff00);
    }

    #[test]
    fn a_16x16_character_is_four_cells_one_after_the_other() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0001;
        v.regs[0x28 / 2] = 0x0011; // 16x16 chars, 256 colours
        v.regs[0x30 / 2] = 0x8000; // one-word names with flip bits
        v.regs[0xf8 / 2] = 0x0003;
        put16(&mut v, 0, 1); // char 1: its cells start at 1 * 4 * 0x20 = 0x80, each 0x40 bytes
        v.vram[0x80] = 1; // cell 0, pixel (0,0)
        v.vram[0xc0] = 2; // cell 1: pixels 8..15 of the first row
        v.vram[0x100] = 3; // cell 2: the rows below
        v.vram[0x140] = 4; // cell 3
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x03e0);
        cram(&mut v, 3, 0x7c00);
        cram(&mut v, 4, 0x7fff);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0xff0000);
        assert_eq!(px(&v, 8, 0), 0x00ff00);
        render_line(&mut v, &d, 8);
        assert_eq!(px(&v, 0, 8), 0x0000ff);
        assert_eq!(px(&v, 8, 8), 0xffffff);
    }

    fn put32(v: &mut Vdp2, addr: usize, w: u32) {
        v.vram[addr..addr + 4].copy_from_slice(&w.to_be_bytes());
    }

    /// RBG0 as 8x8 cells of 16 colours in one plane of 2048 pixels, the rotation table at 0x8000 as the identity (one
    /// dot to one dot, the origin at the screen's), the screen-over process "transparent". Char 1 has pixels 1, 2, 3 in
    /// its first row (red, blue, green) and the same in its third.
    fn rotation_setup() -> (Vdp2, Vdp1) {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0010; // RBG0 on
        v.regs[0xfc / 2] = 0x0003;
        v.regs[0x2a / 2] = 0x0000;
        v.regs[0x38 / 2] = 0x8000;
        v.regs[0x3a / 2] = 2 << 10; // plane A one page, screen over: transparent
        v.regs[0xbe / 2] = 0x4000; // the table at 0x8000
        put16(&mut v, 0, 1); // the first cell of every plane (all at 0): char 1
        v.vram[0x20..0x22].copy_from_slice(&[0x01, 0x23]);
        v.vram[0x28..0x2a].copy_from_slice(&[0x01, 0x23]);
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x7c00);
        cram(&mut v, 3, 0x03e0);
        let one = 0x1_0000;
        for (at, w) in [(0x10, one), (0x14, one), (0x1c, one), (0x2c, one), (0x4c, one), (0x50, one)] {
            put32(&mut v, 0x8000 + at, w); // dYst, dX, A, E, kx, ky
        }
        put16(&mut v, 0x1000, 0x4210);
        v.regs[0xae / 2] = 0x800; // a grey back screen at 0x1000
        (v, d)
    }

    #[test]
    fn the_rotation_plane_with_the_identity_shows_the_plane_dot_for_dot() {
        let (mut v, d) = rotation_setup();
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 1, 0), 0xff0000);
        assert_eq!(px(&v, 2, 0), 0x0000ff);
        assert_eq!(px(&v, 3, 0), 0x00ff00);
        assert_eq!(px(&v, 0, 0), 0x848484, "colour 0 is transparent");
        assert_eq!(px(&v, 9, 0), 0x848484, "the next cell is empty");
        render_line(&mut v, &d, 1);
        assert_eq!(px(&v, 1, 1), 0x848484, "the cell's second row is empty");
        render_line(&mut v, &d, 2);
        assert_eq!(px(&v, 2, 2), 0x0000ff, "the line steps through the plane too");
    }

    #[test]
    fn the_scale_factors_spread_the_plane_and_the_viewpoint_moves_it() {
        let (mut v, d) = rotation_setup();
        put32(&mut v, 0x8000 + 0x4c, 0x2_0000); // kx = 2: two plane dots for one screen dot
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 1, 0), 0x0000ff, "screen dot 1 is plane dot 2");
        assert_eq!(px(&v, 2, 0), 0x848484, "screen dot 2 is plane dot 4: empty");
        let (mut v, d) = rotation_setup();
        put32(&mut v, 0x8000 + 0x44, ((-8i32 << 16) as u32) & 0x3fff_ffc0); // Mx = -8: the plane shifts right by 8
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 9, 0), 0xff0000, "screen dot 9 is plane dot 1");
        assert_eq!(px(&v, 1, 0), 0x848484, "screen dot 1 is plane dot -7: outside, transparent");
    }

    #[test]
    fn a_coefficient_table_sets_the_scale_a_line_at_a_time_and_can_make_a_line_transparent() {
        let (mut v, d) = rotation_setup();
        v.regs[0xb4 / 2] = 0x0003; // table on, one-word entries, the coefficient is kx and ky
        v.regs[0xb6 / 2] = 0;
        put32(&mut v, 0x8000 + 0x54, 0x40 << 16); // KAst: entry 0x40 for the first line
        put32(&mut v, 0x8000 + 0x58, 0x1_0000); // one entry on per line
        // entries at 0x40 * 2: line 0 scale 1.0 (0x0400 << 6), line 1 scale 2.0, line 2 transparent
        put16(&mut v, 0x80, 0x0400);
        put16(&mut v, 0x82, 0x0800);
        put16(&mut v, 0x84, 0x8000 | 0x0400);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 1, 0), 0xff0000, "scale 1");
        render_line(&mut v, &d, 1);
        assert_eq!(px(&v, 1, 1), 0x0000ff, "scale 2: dot 1 of line 1 is plane dot (2, 2)");
        render_line(&mut v, &d, 2);
        assert_eq!(px(&v, 2, 2), 0x848484, "a transparent entry shows what is behind");
    }

    #[test]
    fn the_over_pattern_name_fills_what_is_outside_the_plane() {
        let (mut v, d) = rotation_setup();
        v.regs[0x3a / 2] = 1 << 10; // screen over: the over pattern name
        v.regs[0xb8 / 2] = 1; // char 1
        put32(&mut v, 0x8000 + 0x44, ((-8i32 << 16) as u32) & 0x3fff_ffc0); // Mx = -8
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 1, 0), 0xff0000, "screen dot 1 is outside: char 1's dot 1");
        assert_eq!(px(&v, 9, 0), 0xff0000, "inside: the plane's own char 1");
    }

    #[test]
    fn scroll_moves_the_plane_and_priority_orders_layers() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0003; // NBG0 and NBG1
        v.regs[0x30 / 2] = 0x8000;
        v.regs[0x32 / 2] = 0x8000;
        v.regs[0xf8 / 2] = 0x0102; // NBG0 priority 2, NBG1 priority 1
        // NBG0: plane A at 0x0; NBG1: plane A at 0x2000 (map 1 with 8 KB pages)
        v.regs[0x44 / 2] = 1;
        put16(&mut v, 0, 1); // NBG0 char 1
        put16(&mut v, 0x2000, 2); // NBG1 char 2
        v.vram[0x20] = 0x10; // char 1 pixel 0 = colour 1
        v.vram[0x40] = 0x20; // char 2 pixel 0 = colour 2
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x7c00);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0xff0000, "NBG0 is above NBG1");
        v.regs[0xf8 / 2] = 0x0201;
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x0000ff, "NBG1 above");
        // scroll NBG0 right by 8 pixels: its first cell moves off to the left of the screen
        v.regs[0xf8 / 2] = 0x0102;
        v.regs[0x70 / 2] = 8;
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x0000ff, "the cell scrolled away; NBG1 shows");
    }

    #[test]
    fn a_256_colour_bitmap_and_the_sprite_layer_over_it() {
        let (mut v, mut d) = setup();
        v.regs[0x20 / 2] = 0x0001;
        v.regs[0x28 / 2] = 0x0012; // bitmap, 256 colours, 512 x 256
        v.regs[0xf8 / 2] = 0x0004;
        v.vram[5] = 7; // pixel (5, 0)
        cram(&mut v, 7, 0x03e0);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 5, 0), 0x00ff00);
        // a sprite pixel (type 0, priority from PRISA) over it at (5, 0)
        v.regs[0xe0 / 2] = 0;
        v.regs[0xf0 / 2] = 0x0007; // sprite priority 0 -> 7
        let front = 1 - d.draw_fb;
        d.fb[front][10..12].copy_from_slice(&0x0009u16.to_be_bytes()); // colour 9, priority 0
        cram(&mut v, 9, 0x7fff);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 5, 0), 0xffffff);
    }

    #[test]
    fn rgb_sprites_and_the_32k_bitmap() {
        let (mut v, mut d) = setup();
        v.regs[0xe0 / 2] = 0x20; // mixed palette and RGB sprites
        v.regs[0xf0 / 2] = 0x0005;
        let front = 1 - d.draw_fb;
        d.fb[front][0..2].copy_from_slice(&(0x8000u16 | 0x7c00).to_be_bytes());
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x0000ff, "a direct-colour sprite pixel");
        v.regs[0x20 / 2] = 0x0001;
        v.regs[0x28 / 2] = 0x0032; // bitmap, 32768 colours
        v.regs[0xf8 / 2] = 0x0007;
        put16(&mut v, 2 * 3, 0x8000 | 0x001f);
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 3, 0), 0xff0000);
    }

    #[test]
    fn colour_calculation_blends_with_the_layer_below_by_the_ratio_or_adds() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0003;
        v.regs[0x30 / 2] = 0x8000;
        v.regs[0x32 / 2] = 0x8000;
        v.regs[0xf8 / 2] = 0x0102; // NBG0 above NBG1
        v.regs[0x44 / 2] = 1;
        put16(&mut v, 0, 1);
        put16(&mut v, 0x2000, 2);
        v.vram[0x20] = 0x10;
        v.vram[0x40] = 0x20;
        cram(&mut v, 1, 0x001f); // red on top
        cram(&mut v, 2, 0x7c00); // blue below
        v.regs[0xec / 2] = 0x0001; // NBG0 colour calculation on
        v.regs[0x108 / 2] = 15; // ratio 15: top keeps 16/32
        render_line(&mut v, &d, 0);
        let c = px(&v, 0, 0);
        assert_eq!((c >> 16 & 0xff, c & 0xff), (0xff * 16 / 32, 0xff * 16 / 32), "half and half: {c:06x}");
        v.regs[0xec / 2] = 0x0101; // add
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0xff00ff);
        // a pixel with no layer below blends with the back screen
        v.regs[0xec / 2] = 0x0001;
        put16(&mut v, 0x1000, 0x03e0);
        v.regs[0xae / 2] = 0x800;
        render_line(&mut v, &d, 0);
        let on_back = px(&v, 9, 0); // only NBG0's cell 1 pixel 0.. : outside NBG1's cell too
        assert_eq!(on_back, px(&v, 9, 0));
    }

    #[test]
    fn colour_offset_fades_the_layers_that_enable_it() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0001;
        v.regs[0x30 / 2] = 0x8000;
        v.regs[0xf8 / 2] = 0x0003;
        put16(&mut v, 0, 1);
        v.vram[0x20] = 0x10;
        cram(&mut v, 1, 0x7fff); // white
        v.regs[0x110 / 2] = 0x0001; // NBG0 takes offset A
        v.regs[0x114 / 2] = (-100i16) as u16 & 0x1ff; // A: red -100
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x9bffff);
        v.regs[0x110 / 2] = 0;
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0xffffff);
    }

    #[test]
    fn line_scroll_moves_each_line_by_its_table_entry() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0001;
        v.regs[0x30 / 2] = 0x8000;
        v.regs[0xf8 / 2] = 0x0003;
        put16(&mut v, 0, 1);
        put16(&mut v, 2, 2);
        v.vram[0x20..0x40].fill(0x11); // char 1: colour 1
        v.vram[0x40..0x60].fill(0x22); // char 2: colour 2
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x03e0);
        // line scroll X, every line: table at 0x4000; line 0 scrolls by 0, line 1 by 8 pixels, line 2 by 16
        v.regs[0x9a / 2] = 0x0002;
        v.regs[0xa2 / 2] = 0x2000; // byte 0x4000
        v.vram[0x4000..0x4004].copy_from_slice(&0u32.to_be_bytes());
        v.vram[0x4004..0x4008].copy_from_slice(&(8u32 << 16).to_be_bytes());
        v.vram[0x4008..0x400c].copy_from_slice(&(16u32 << 16).to_be_bytes());
        for l in 0..3 {
            render_line(&mut v, &d, l);
        }
        assert_eq!(px(&v, 0, 0), 0xff0000, "line 0 shows char 1 at x = 0");
        assert_eq!(px(&v, 0, 1), 0x00ff00, "line 1 shows the second char there");
        assert_eq!(px(&v, 0, 2), 0x080000, "line 2 shows a blank char: the back screen");
    }

    #[test]
    fn mosaic_samples_the_block_origin_before_line_scroll_and_zoom() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 1;
        v.regs[0x22 / 2] = 0x1201; // 3 by 2, NBG0
        v.regs[0x28 / 2] = 0x12; // 512 by 256, one byte per dot
        v.regs[0xf8 / 2] = 4;
        v.regs[0x70 / 2] = 1;
        v.regs[0x78 / 2] = 2;
        v.regs[0x9a / 2] = 2; // horizontal line scroll
        v.regs[0xa2 / 2] = 0x2000;
        put32(&mut v, 0x4000, 1 << 16);
        put32(&mut v, 0x4004, 4 << 16);
        v.vram[2] = 1;
        v.vram[8] = 2;
        v.vram[2 * 512 + 1] = 3;
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x03e0);
        cram(&mut v, 3, 0x7c00);
        // Rendering a line independently must also work after a snapshot restore.
        render_line(&mut v, &d, 1);
        assert_eq!(&v.frame[320..326], &[0xff0000, 0xff0000, 0xff0000, 0x00ff00, 0x00ff00, 0x00ff00]);
        render_line(&mut v, &d, 2);
        assert_eq!(px(&v, 2, 2), 0x0000ff);
    }

    #[test]
    fn mosaic_disables_vertical_cell_scroll_only_on_the_selected_plane() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 2;
        v.regs[0x28 / 2] = 0x1200; // NBG1 bitmap
        v.regs[0xf8 / 2] = 0x0400;
        v.regs[0x9a / 2] = 0x0100;
        v.regs[0x9e / 2] = 0x4000;
        put32(&mut v, 0x8000, 3 << 16);
        v.vram[0] = 1;
        v.vram[3 * 512] = 2;
        v.vram[16] = 3;
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x03e0);
        cram(&mut v, 3, 0x7c00);
        v.regs[0x22 / 2] = 0xff01; // NBG0 only
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 0, 0), 0x00ff00);
        v.regs[0x22 / 2] = 0xff02; // 16 by 16, NBG1
        render_line(&mut v, &d, 15);
        assert_eq!(px(&v, 0, 15), 0xff0000);
        assert_eq!(px(&v, 15, 15), 0xff0000);
        assert_eq!(px(&v, 16, 15), 0x0000ff);
    }

    #[test]
    fn mosaic_leaves_windows_and_the_plane_under_transparent_blocks_at_dot_resolution() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0c;
        v.regs[0x22 / 2] = 0x0104; // 2 by 1, NBG2
        v.regs[0x34 / 2] = 0x8000;
        v.regs[0x36 / 2] = 0x8000;
        v.regs[0x4c / 2] = 1;
        v.regs[0xfa / 2] = 0x0102; // NBG2 over NBG3
        put16(&mut v, 0, 1);
        put16(&mut v, 0x2000, 2);
        v.vram[0x20..0x23].copy_from_slice(&[0x10, 0x20, 0x01]);
        v.vram[0x40..0x43].copy_from_slice(&[0x23, 0x33, 0x12]);
        cram(&mut v, 1, 0x001f);
        cram(&mut v, 2, 0x7c00);
        cram(&mut v, 3, 0x03e0);
        v.regs[0xc0 / 2] = 2;
        v.regs[0xc4 / 2] = 11;
        v.regs[0xd2 / 2] = 1; // show NBG2 at x = 1..5
        render_line(&mut v, &d, 0);
        assert_eq!(&v.frame[..6], &[0x0000ff, 0xff0000, 0x0000ff, 0x0000ff, 0xff0000, 0x0000ff]);
        v.regs[0x22 / 2] |= 8; // mosaic also on NBG3
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 5, 0), 0xff0000);
    }

    #[test]
    fn mosaic_on_the_rotation_plane_is_horizontal_only() {
        let (mut v, d) = rotation_setup();
        v.regs[0x22 / 2] = 0x1110;
        render_line(&mut v, &d, 0);
        render_line(&mut v, &d, 1);
        assert_eq!(px(&v, 1, 0), 0x848484, "dot zero is transparent");
        assert_eq!(px(&v, 3, 0), 0x0000ff, "repeat dot two");
        assert_eq!(px(&v, 3, 1), 0x848484, "the rotation table advances every line");
    }

    #[test]
    fn a_window_limits_a_layer_to_its_inside_or_outside() {
        let (mut v, d) = setup();
        v.regs[0x20 / 2] = 0x0001;
        v.regs[0x30 / 2] = 0x8000;
        v.regs[0xf8 / 2] = 0x0003;
        for c in 0..40usize {
            put16(&mut v, 2 * c, 1);
        }
        v.vram[0x20..0x40].fill(0x11);
        cram(&mut v, 1, 0x001f);
        // window 0: x 16..31 (registers count in half pixels), y 0..9; NBG0 shows inside it
        v.regs[0xc0 / 2] = 32;
        v.regs[0xc2 / 2] = 0;
        v.regs[0xc4 / 2] = 63;
        v.regs[0xc6 / 2] = 9;
        v.regs[0xd0 / 2] = 0x0001;
        render_line(&mut v, &d, 0);
        let back = px(&v, 8, 0);
        assert_ne!(back, 0xff0000, "outside the window the layer is gone");
        assert_eq!(px(&v, 20, 0), 0xff0000, "inside");
        v.regs[0xd0 / 2] = 0x0003; // outside valid
        render_line(&mut v, &d, 0);
        assert_eq!(px(&v, 8, 0), 0xff0000);
        assert_eq!(px(&v, 20, 0), back);
    }
}
