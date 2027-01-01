//! Software rasterizer for the DS 3D engine: draws a swapped polygon list
//! into a 256 x 192 layer the 2D engine takes as BG0.
//!
//! Every polygon gets plane equations for its depth, 1/w and the attributes
//! divided by w, so a pixel's perspective-correct color and texture
//! coordinate are two multiplications and a division away; rows are filled
//! between the polygon's edge crossings at pixel centers, left edge in and
//! right edge out. Texture formats, modulate/decal/toon/highlight shading,
//! alpha test, alpha blending, wireframe polygons, rear-plane clear bitmap,
//! fog, edge marking, shadow volumes and the depth test follow GBATEK's DS 3D
//! chapters; anti-aliasing is not drawn yet.

use crate::gpu3d::{Frame, Polygon, Vertex};
use std::ops::Range;

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 192;
/// Rows drawn together by `Target::render_bands`.
pub const BAND: usize = 8;

/// Texture and texture-palette memory as the 3D engine sees it: four 128 KiB
/// texture slots (borrowed straight from the VRAM banks mapped there) and six
/// 16 KiB palette slots, unmapped parts reading zero.
pub struct Memory<'a> {
    pub slots: [&'a [u8]; 4],
    pub palette: std::borrow::Cow<'a, [u8]>,
}

impl Memory<'_> {
    fn texel_byte(&self, address: usize) -> u8 {
        self.slots[address >> 17 & 3]
            .get(address & 0x1ffff)
            .copied()
            .unwrap_or(0)
    }
    fn palette_color(&self, address: usize) -> u16 {
        let at = address & !1;
        match (self.palette.get(at), self.palette.get(at + 1)) {
            (Some(&lo), Some(&hi)) => u16::from_le_bytes([lo, hi]),
            _ => 0,
        }
    }
}

/// The rendering registers a frame is drawn with (0x04000060, 0x330-0x3bf).
pub struct Registers {
    pub control: u16,
    pub toon: [u16; 32],
    pub alpha_ref: u32,
    pub clear_color: u32,
    pub clear_depth: u32,
    pub clear_image_offset: [u8; 2],
    pub fog_color: u32,
    pub fog_offset: u16,
    pub fog_table: [u8; 32],
    pub edge_color: [u16; 8],
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            control: 0,
            toon: [0; 32],
            alpha_ref: 0,
            clear_color: 0,
            clear_depth: 0x7fff,
            clear_image_offset: [0, 0],
            fog_color: 0,
            fog_offset: 0,
            fog_table: [0; 32],
            edge_color: [0; 8],
        }
    }
}

impl Registers {
    pub fn read(video: &[u8], io: &[u8]) -> Self {
        let half = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let word = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        Self {
            control: half(video, 0x60),
            toon: std::array::from_fn(|i| half(io, 0x380 + i * 2)),
            alpha_ref: u32::from(io[0x340] & 31),
            clear_color: word(io, 0x350),
            clear_depth: u32::from(half(io, 0x354) & 0x7fff),
            clear_image_offset: [io[0x356], io[0x357]],
            fog_color: word(io, 0x358),
            fog_offset: half(io, 0x35c) & 0x7fff,
            fog_table: std::array::from_fn(|i| io[0x360 + i] & 0x7f),
            edge_color: std::array::from_fn(|i| half(io, 0x330 + i * 2)),
        }
    }
}

/// One drawn pixel: six-bit color, five-bit alpha (0 = nothing drawn).
#[derive(Clone, Copy, Default)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Pixel {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    id: u8,
    depth: u32,
    fog: bool,
    opaque: bool,
    stencil: bool,
}

fn widen(c5: u16) -> i32 {
    let c = i32::from(c5 & 31);
    if c == 0 { 0 } else { c * 2 + 1 }
}

/// Texel color: RGB555 widened to six bits plus a five-bit alpha.
type Texel = (i32, i32, i32, i32);

fn rgb555(c: u16, alpha: i32) -> Texel {
    (widen(c), widen(c >> 5), widen(c >> 10), alpha)
}

/// Maps a texture coordinate into 0..size.
fn wrap(coord: i32, size: i32, repeat: bool, flip: bool) -> i32 {
    // Sizes are powers of two: masking and shifting are the Euclidean
    // remainder and quotient.
    if repeat {
        let wrapped = coord & (size - 1);
        if flip && coord & size != 0 {
            size - 1 - wrapped
        } else {
            wrapped
        }
    } else {
        coord.clamp(0, size - 1)
    }
}

struct Texture {
    format: u32,
    width: i32,
    height: i32,
    base: usize,
    palette: usize,
    transparent0: bool,
    repeat: [bool; 2],
    flip: [bool; 2],
    /// The compressed block decoded last: its data address and four texels.
    block: std::cell::Cell<(usize, [Texel; 4])>,
}

impl Texture {
    fn new(polygon: &Polygon) -> Option<Self> {
        let p = polygon.tex_param;
        let format = p >> 26 & 7;
        if format == 0 {
            return None;
        }
        Some(Self {
            format,
            width: 8 << (p >> 20 & 7),
            height: 8 << (p >> 23 & 7),
            base: (p as usize & 0xffff) * 8,
            palette: polygon.pltt_base as usize * if format == 2 { 8 } else { 16 },
            transparent0: p & (1 << 29) != 0,
            repeat: [p & (1 << 16) != 0, p & (1 << 17) != 0],
            flip: [p & (1 << 18) != 0, p & (1 << 19) != 0],
            block: std::cell::Cell::new((usize::MAX, [(0, 0, 0, 0); 4])),
        })
    }

    fn coords(&self, s: i32, t: i32) -> (i32, i32) {
        (
            wrap(s >> 4, self.width, self.repeat[0], self.flip[0]),
            wrap(t >> 4, self.height, self.repeat[1], self.flip[1]),
        )
    }

    fn index16(&self, mem: &Memory, at: usize) -> u8 {
        mem.texel_byte(self.base + at / 2) >> ((at & 1) * 4) & 15
    }

    fn sample(&self, mem: &Memory, s: i32, t: i32) -> Texel {
        let (x, y) = self.coords(s, t);
        let at = (y * self.width + x) as usize;
        let pal = |index: usize, opaque: bool| {
            let c = mem.palette_color(self.palette + index * 2);
            rgb555(c, if opaque { 31 } else { 0 })
        };
        match self.format {
            1 => {
                let v = usize::from(mem.texel_byte(self.base + at));
                let a = (v >> 5) as i32;
                let (r, g, b, _) = pal(v & 31, true);
                (r, g, b, (a << 2) + (a >> 1))
            }
            2 => {
                let v = mem.texel_byte(self.base + at / 4) >> ((at & 3) * 2) & 3;
                pal(usize::from(v), !(self.transparent0 && v == 0))
            }
            3 => {
                let v = self.index16(mem, at);
                pal(usize::from(v), !(self.transparent0 && v == 0))
            }
            4 => {
                let v = mem.texel_byte(self.base + at);
                pal(usize::from(v), !(self.transparent0 && v == 0))
            }
            5 => self.compressed(mem, x, y),
            6 => {
                let v = usize::from(mem.texel_byte(self.base + at));
                let (r, g, b, _) = pal(v & 7, true);
                (r, g, b, (v >> 3) as i32)
            }
            _ => {
                let c = u16::from_le_bytes([
                    mem.texel_byte(self.base + at * 2),
                    mem.texel_byte(self.base + at * 2 + 1),
                ]);
                rgb555(c, if c & 0x8000 != 0 { 31 } else { 0 })
            }
        }
    }

    /// 4x4-texel compressed blocks: two bits per texel in slot 0 or 2, and a
    /// palette offset plus mode halfword per block in slot 1. A block's four
    /// colors are decoded once and reused for the texels that follow in it.
    fn compressed(&self, mem: &Memory, x: i32, y: i32) -> Texel {
        let blocks_per_row = (self.width / 4) as usize;
        let block = (y as usize / 4) * blocks_per_row + x as usize / 4;
        let data = self.base + block * 4;
        let colors = {
            let (cached, colors) = self.block.get();
            if cached == data {
                colors
            } else {
                let colors = self.decode_block(mem, data);
                self.block.set((data, colors));
                colors
            }
        };
        let row = mem.texel_byte(data + (y as usize & 3));
        colors[usize::from(row >> ((x as usize & 3) * 2) & 3)]
    }

    fn decode_block(&self, mem: &Memory, data: usize) -> [Texel; 4] {
        let info_at = 0x20000 + ((data & 0x1ffff) >> 1) + if data >= 0x40000 { 0x10000 } else { 0 };
        let info = u16::from_le_bytes([mem.texel_byte(info_at), mem.texel_byte(info_at + 1)]);
        let palette = self.palette + usize::from(info & 0x3fff) * 4;
        let color = |i: usize| mem.palette_color(palette + i * 2);
        let mix = |a: u16, b: u16, wa: u32, wb: u32| {
            let ch = |shift: u32| (((a >> shift & 31) as u32 * wa + (b >> shift & 31) as u32 * wb) / (wa + wb)) as u16;
            ch(0) | ch(5) << 5 | ch(10) << 10
        };
        let (c0, c1) = (color(0), color(1));
        let (c2, c3) = match info >> 14 {
            0 => (color(2), None),
            1 => (mix(c0, c1, 1, 1), None),
            2 => (color(2), Some(color(3))),
            _ => (mix(c0, c1, 5, 3), Some(mix(c0, c1, 3, 5))),
        };
        [
            rgb555(c0, 31),
            rgb555(c1, 31),
            rgb555(c2, 31),
            c3.map_or((0, 0, 0, 0), |c| rgb555(c, 31)),
        ]
    }
}

/// Plane `q(x, y) = c + dx * x + dy * y` over the screen.
#[derive(Clone, Copy, Default)]
struct Plane {
    c: f64,
    dx: f64,
    dy: f64,
}
impl Plane {
    fn at(&self, x: f64, y: f64) -> f64 {
        self.c + self.dx * x + self.dy * y
    }
}

/// Planes through three screen points carrying values `q`.
fn fit(p: &[(f64, f64); 3], det: f64, q: [f64; 3]) -> Plane {
    let (dx1, dy1) = (p[1].0 - p[0].0, p[1].1 - p[0].1);
    let (dx2, dy2) = (p[2].0 - p[0].0, p[2].1 - p[0].1);
    let (dq1, dq2) = (q[1] - q[0], q[2] - q[0]);
    let dx = (dq1 * dy2 - dq2 * dy1) / det;
    let dy = (dx1 * dq2 - dx2 * dq1) / det;
    Plane { c: q[0] - dx * p[0].0 - dy * p[0].1, dx, dy }
}

fn ceil_div(a: i64, b: i64) -> i64 {
    -((-a).div_euclid(b))
}

/// First pixel whose center is at or right of edge position `x` on row `y`:
/// the edge a -> b crosses row center y + 0.5 at x = ax + dx * t.
fn crossing(a: [i32; 2], b: [i32; 2], y: i32) -> i64 {
    // Clipped polygons sit inside the screen, where the arithmetic below fits
    // 32 bits (cheap on the Zero); the rare wild corner takes the wide path.
    if [a[0], a[1], b[0], b[1]].iter().all(|&v| (0..4096).contains(&v)) {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let (dx, dy, ax, ay) = if dy < 0 { (-dx, -dy, b[0], b[1]) } else { (dx, dy, a[0], a[1]) };
        // The row center is between the endpoints, so n is nonnegative.
        // ceil((n - dy) / (2 * dy)) needs one unsigned division.
        let n = 2 * ax * dy + dx * (2 * (y - ay) + 1);
        return i64::from((n + dy - 1) as u32 / (2 * dy) as u32);
    }
    let (dx, dy) = (i64::from(b[0] - a[0]), i64::from(b[1] - a[1]));
    let (dx, dy, ax, ay) = if dy < 0 {
        (-dx, -dy, i64::from(b[0]), i64::from(b[1]))
    } else {
        (dx, dy, i64::from(a[0]), i64::from(a[1]))
    };
    // x_edge = ax + dx * (2 (y - ay) + 1) / (2 dy); pixel = ceil(x_edge - 1/2).
    let d = 2 * dy;
    let n = 2 * ax * dy + dx * (2 * (i64::from(y) - ay) + 1);
    ceil_div(2 * n - d, 2 * d)
}

/// What a polygon's rows are drawn with, worked out once a frame.
struct Setup {
    wireframe: bool,
    alpha: i32,
    id: u8,
    mode: u32,
    equal: bool,
    /// One color at every corner.
    flat: bool,
    /// Modulated palette for flat 4 bpp polygons. Texels are either
    /// transparent or fully opaque, so no per-pixel shading remains.
    pal16: Option<[[u8; 3]; 16]>,
    flat_color: [i32; 3],
    plane_inv_w: Plane,
    plane_z: Plane,
    plane_rgb: [Plane; 3],
    plane_st: [Plane; 2],
    texture: Option<Texture>,
    /// A wireframe polygon's span on every row (a pixel is on its outline when it ends its row
    /// or has no polygon pixel above or below it).
    spans: Vec<Option<(i32, i32)>>,
    rows: Range<i32>,
}

/// The screen rows a polygon covers.
fn rows_of(polygon: &Polygon) -> Range<i32> {
    let verts = &polygon.verts[..usize::from(polygon.count)];
    let y_min = verts.iter().map(|v| v.screen[1]).min().unwrap_or(0).max(0);
    let y_max = verts.iter().map(|v| v.screen[1]).max().unwrap_or(0).min(HEIGHT as i32);
    y_min..y_max
}

/// A row's pixels between the polygon's edge crossings, clipped to the screen.
fn span(verts: &[Vertex], y: i32) -> Option<(i32, i32)> {
    let (mut left, mut right) = (i64::MAX, i64::MIN);
    let mut previous = verts.last()?.screen;
    for v in verts {
        let (a, b) = (previous, v.screen);
        previous = b;
        if a[1] == b[1] || y < a[1].min(b[1]) || y >= a[1].max(b[1]) {
            continue;
        }
        let x = crossing(a, b, y);
        left = left.min(x);
        right = right.max(x);
    }
    if left >= right {
        return None;
    }
    let (x0, x1) = (left.max(0) as i32, right.min(WIDTH as i64) as i32);
    (x0 < x1).then_some((x0, x1))
}

/// A polygon's planes and drawing modes; None when it covers no area.
fn setup(polygon: &Polygon, regs: &Registers, mem: &Memory, w_buffer: bool) -> Option<Setup> {
    let n = usize::from(polygon.count);
    let verts = &polygon.verts[..n];
    let alpha = (polygon.attr >> 16 & 31) as i32;
    if n < 3 {
        return None;
    }
    // GBATEK: Wireframe polygons (alpha 0) render only polygon outline lines with fixed alpha 31.
    let wireframe = alpha == 0;
    let alpha = if wireframe { 31 } else { alpha };
    let id = (polygon.attr >> 24 & 63) as u8;
    let mode = polygon.attr >> 4 & 3;
    // The triple with the largest area fixes every plane.
    let pt = |k: usize| (f64::from(verts[k].screen[0]), f64::from(verts[k].screen[1]));
    let (mut best, mut det) = ([0, 1, 2], 0.0f64);
    for i in 0..n {
        let t = [i, if i + 1 == n { 0 } else { i + 1 }, if i + 2 >= n { i + 2 - n } else { i + 2 }];
        let p = [pt(t[0]), pt(t[1]), pt(t[2])];
        let d = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1);
        if d.abs() > det.abs() {
            (best, det) = (t, d);
        }
    }
    if det == 0.0 {
        return None;
    }
    let p = [pt(best[0]), pt(best[1]), pt(best[2])];
    let inv_w = best.map(|k| 1.0 / f64::from(verts[k].pos[3]));
    let plane_inv_w = fit(&p, det, inv_w);
    let texture = if regs.control & 1 != 0 { Texture::new(polygon) } else { None };
    let flat = verts.iter().all(|v| v.color == verts[0].color);
    let flat_color = verts[0].color.map(|c| c.clamp(0, 63));
    let pal16 = texture.as_ref().filter(|tex| {
        flat && mode == 0 && alpha == 31 && !wireframe && tex.format == 3
    }).map(|tex| {
        std::array::from_fn(|index| {
            let (r, g, b, _) = rgb555(mem.palette_color(tex.palette + index * 2), 31);
            std::array::from_fn(|c| modulate([r, g, b][c], flat_color[c]) as u8)
        })
    });
    let rgb = if pal16.is_some() || (flat && texture.is_none()) {
        [Plane::default(); 3]
    } else {
        std::array::from_fn(|c| fit(&p, det, std::array::from_fn(|k| f64::from(verts[best[k]].color[c]) * inv_w[k])))
    };
    let st = if texture.is_none() {
        [Plane::default(); 2]
    } else {
        std::array::from_fn(|c| fit(&p, det, std::array::from_fn(|k| f64::from(verts[best[k]].tex[c]) * inv_w[k])))
    };
    let rows = rows_of(polygon);
    let spans = if wireframe {
        (0..HEIGHT as i32).map(|y| if rows.contains(&y) { span(verts, y) } else { None }).collect()
    } else {
        Vec::new()
    };
    Some(Setup {
        wireframe,
        alpha,
        id,
        mode,
        equal: polygon.attr & (1 << 14) != 0,
        flat,
        pal16,
        flat_color,
        plane_inv_w,
        plane_z: if w_buffer { Plane::default() } else { fit(&p, det, best.map(|k| f64::from(verts[k].depth))) },
        plane_rgb: rgb,
        plane_st: st,
        texture,
        spans,
        rows,
    })
}

#[derive(Clone)]
pub struct Target {
    pixels: Vec<Pixel>,
    /// The output, filled as rows are finished.
    rgba: Vec<u8>,
}

impl Target {
    pub fn new() -> Self {
        Self { pixels: vec![Pixel::default(); WIDTH * HEIGHT], rgba: vec![0; WIDTH * HEIGHT * 4] }
    }

    /// GBATEK: Clears the framebuffer to either the flat clear color/depth or
    /// the rear-plane bitmap image from texture slots 2 and 3 (DISP3DCNT bit 14).
    fn clear(&mut self, regs: &Registers, mem: &Memory, rows: Range<usize>) {
        if regs.control & (1 << 14) != 0 {
            let (ox, oy) = (regs.clear_image_offset[0] as usize, regs.clear_image_offset[1] as usize);
            let id = (regs.clear_color >> 24 & 63) as u8;
            for y in rows {
                let by = (y + oy) & 0xff;
                for x in 0..WIDTH {
                    let bx = (x + ox) & 0xff;
                    let at = (by * 256 + bx) * 2;
                    let c = match (mem.slots[2].get(at), mem.slots[2].get(at + 1)) {
                        (Some(&lo), Some(&hi)) => u16::from_le_bytes([lo, hi]),
                        _ => 0,
                    };
                    let d_raw = match (mem.slots[3].get(at), mem.slots[3].get(at + 1)) {
                        (Some(&lo), Some(&hi)) => u16::from_le_bytes([lo, hi]),
                        _ => 0,
                    };
                    let d = u32::from(d_raw & 0x7fff);
                    let depth = (d << 9) | if d == 0x7fff { 0x1ff } else { 0 };
                    self.pixels[y * WIDTH + x] = Pixel {
                        r: widen(c & 31) as u8,
                        g: widen(c >> 5 & 31) as u8,
                        b: widen(c >> 10 & 31) as u8,
                        a: if c & 0x8000 != 0 { 31 } else { 0 },
                        id,
                        depth,
                        fog: d_raw & 0x8000 != 0,
                        opaque: false,
                        stencil: false,
                    };
                }
            }
        } else {
            let c = regs.clear_color;
            let d = regs.clear_depth;
            let fill = Pixel {
                r: widen(c as u16) as u8,
                g: widen((c >> 5) as u16) as u8,
                b: widen((c >> 10) as u16) as u8,
                a: (c >> 16 & 31) as u8,
                id: (c >> 24 & 63) as u8,
                depth: (d << 9) | if d == 0x7fff { 0x1ff } else { 0 },
                fog: c & (1 << 15) != 0,
                opaque: false,
                stencil: false,
            };
            self.pixels[rows.start * WIDTH..rows.end * WIDTH].fill(fill);
        }
    }

    /// GBATEK: Edge marking (DISP3DCNT bit 5) outlines opaque polygons where they
    /// border another polygon ID or the rear plane with greater depth.
    /// Rows `rows` and the rows next to them must be drawn.
    fn apply_edge_marking(&mut self, regs: &Registers, rows: Range<usize>) {
        let clear_id = (regs.clear_color >> 24 & 63) as u8;
        for y in rows {
            for x in 0..WIDTH {
                let pixel = self.pixels[y * WIDTH + x];
                if !pixel.opaque {
                    continue;
                }
                let is_edge = {
                    let check = |nx: i32, ny: i32| -> bool {
                        if nx < 0 || nx >= WIDTH as i32 || ny < 0 || ny >= HEIGHT as i32 {
                            pixel.id != clear_id
                        } else {
                            let neighbor = self.pixels[ny as usize * WIDTH + nx as usize];
                            neighbor.id != pixel.id && pixel.depth < neighbor.depth
                        }
                    };
                    check(x as i32 - 1, y as i32)
                        || check(x as i32 + 1, y as i32)
                        || check(x as i32, y as i32 - 1)
                        || check(x as i32, y as i32 + 1)
                };
                if is_edge {
                    let c = regs.edge_color[(pixel.id >> 3) as usize & 7];
                    let p = &mut self.pixels[y * WIDTH + x];
                    p.r = widen(c & 31) as u8;
                    p.g = widen(c >> 5 & 31) as u8;
                    p.b = widen(c >> 10 & 31) as u8;
                }
            }
        }
    }

    /// GBATEK: Depth-based fog (DISP3DCNT bit 7) blends pixels whose fog flag is set
    /// toward FOG_COLOR based on the 32-entry density table.
    fn apply_fog(&mut self, regs: &Registers, rows: Range<usize>) {
        let shift = u32::from(regs.control >> 8 & 15);
        let fog_step = 0x400 >> shift;
        let offset = u32::from(regs.fog_offset);
        let alpha_only = regs.control & (1 << 6) != 0;
        let fog_r = widen((regs.fog_color & 31) as u16);
        let fog_g = widen(((regs.fog_color >> 5) & 31) as u16);
        let fog_b = widen(((regs.fog_color >> 10) & 31) as u16);
        let fog_a = ((regs.fog_color >> 16) & 31) as i32;
        let b0 = offset + fog_step;
        let b31 = offset + fog_step * 32;

        for pixel in &mut self.pixels[rows.start * WIDTH..rows.end * WIDTH] {
            if !pixel.fog {
                continue;
            }
            let d = pixel.depth >> 9;
            let density = if fog_step == 0 {
                if d < offset { regs.fog_table[0] as i32 } else { regs.fog_table[31] as i32 }
            } else if d <= b0 {
                regs.fog_table[0] as i32
            } else if d >= b31 {
                regs.fog_table[31] as i32
            } else {
                let diff = d - b0;
                let idx = (diff / fog_step) as usize;
                let rem = diff % fog_step;
                let d0 = regs.fog_table[idx] as i32;
                let d1 = regs.fog_table[idx + 1] as i32;
                d0 + (d1 - d0) * rem as i32 / fog_step as i32
            };
            let mix = |c: i32, fc: i32| ((fc * density + c * (128 - density)) >> 7) as u8;
            if !alpha_only {
                pixel.r = mix(i32::from(pixel.r), fog_r);
                pixel.g = mix(i32::from(pixel.g), fog_g);
                pixel.b = mix(i32::from(pixel.b), fog_b);
            }
            pixel.a = mix(i32::from(pixel.a), fog_a);
        }
    }

    /// Draws a frame; returns RGBA, six bits per color and five of alpha,
    /// one byte each.
    pub fn render(&mut self, frame: &Frame, regs: &Registers, mem: &Memory, out: &mut [u8]) {
        self.render_bands(frame, regs, mem, (0, 1), |rows, rgba| {
            out[rows.start * WIDTH * 4..rows.end * WIDTH * 4].copy_from_slice(rgba);
        });
    }

    /// Draws a frame `BAND` rows at a time, each band with every polygon that reaches it in the
    /// frame's order, so a pixel sees the same writes as when polygons are drawn whole. With
    /// `part` = (k, n) only every n-th band from the k-th is drawn, so that n threads can share a
    /// frame. A band's rows go to `done` as RGBA (as `render` gives it) as soon as it is drawn;
    /// with edge marking the rows next to it are drawn too, for their polygon IDs and depths.
    pub fn render_bands(
        &mut self, frame: &Frame, regs: &Registers, mem: &Memory, part: (usize, usize),
        mut done: impl FnMut(Range<usize>, &[u8]),
    ) {
        let polygons = &frame.polygons.0;
        let mut order: Vec<usize> = (0..polygons.len()).filter(|&i| !polygons[i].translucent).collect();
        let mut translucent: Vec<(i32, usize)> = (0..polygons.len())
            .filter(|&i| polygons[i].translucent)
            .map(|i| (polygons[i].y_min, i))
            .collect();
        if !frame.manual_sort {
            // Sorting on the key alone keeps submission order among equals.
            translucent.sort_by_key(|&(y, _)| y);
        }
        order.extend(translucent.into_iter().map(|(_, i)| i));
        let reach: Vec<Range<i32>> = order.iter().map(|&i| rows_of(&polygons[i])).collect();
        // A polygon is set up when the first band it reaches is drawn.
        let mut setups: Vec<Option<Option<Setup>>> = (0..order.len()).map(|_| None).collect();
        let edges = usize::from(regs.control & (1 << 5) != 0);
        for start in (0..HEIGHT).step_by(BAND).skip(part.0).step_by(part.1) {
            let rows = start..(start + BAND).min(HEIGHT);
            let drawn = rows.start.saturating_sub(edges)..(rows.end + edges).min(HEIGHT);
            self.clear(regs, mem, drawn.clone());
            let band = drawn.start as i32..drawn.end as i32;
            for (k, &i) in order.iter().enumerate() {
                if reach[k].end <= band.start || reach[k].start >= band.end {
                    continue;
                }
                if let Some(setup) = setups[k].get_or_insert_with(|| setup(&polygons[i], regs, mem, frame.w_buffer)) {
                    if setup.pal16.is_some() {
                        self.draw::<true>(setup, &polygons[i], regs, mem, frame.w_buffer, band.clone());
                    } else {
                        self.draw::<false>(setup, &polygons[i], regs, mem, frame.w_buffer, band.clone());
                    }
                }
            }
            if edges != 0 {
                self.apply_edge_marking(regs, rows.clone());
            }
            if regs.control & (1 << 7) != 0 {
                self.apply_fog(regs, rows.clone());
            }
            let rgba = &mut self.rgba[rows.start * WIDTH * 4..rows.end * WIDTH * 4];
            for (pixel, out) in self.pixels[rows.start * WIDTH..rows.end * WIDTH].iter().zip(rgba.chunks_exact_mut(4)) {
                out.copy_from_slice(&[pixel.r, pixel.g, pixel.b, pixel.a]);
            }
            done(rows, rgba);
        }
    }

    /// The common flat, opaque 16-color texture path only interpolates S
    /// and T. Sharing the scan conversion and chunk boundaries is important,
    /// as a failed depth test can change the next chunk's starting point.
    fn draw<const PAL16: bool>(
        &mut self, setup: &Setup, polygon: &Polygon, regs: &Registers,
        mem: &Memory, w_buffer: bool, band: Range<i32>,
    ) {
        let verts = &polygon.verts[..usize::from(polygon.count)];
        let Setup {
            wireframe,
            alpha,
            id,
            mode,
            equal,
            flat,
            ref pal16,
            flat_color,
            plane_inv_w,
            plane_z,
            plane_rgb,
            plane_st,
            ref texture,
            ref spans,
            rows: Range { start: y_min, end: y_max },
        } = *setup;
        if PAL16 && regs.control & 4 != 0 && regs.alpha_ref >= 31 {
            return;
        }
        for y in y_min.max(band.start)..y_max.min(band.end) {
            let Some((x0, x1)) = (if !PAL16 && wireframe { spans[y as usize] } else { span(verts, y) }) else {
                continue;
            };
            let (prev_span, next_span) = if !PAL16 && wireframe {
                (
                    if y > 0 { spans[(y - 1) as usize] } else { None },
                    if (y as usize) + 1 < HEIGHT { spans[(y + 1) as usize] } else { None },
                )
            } else {
                (None, None)
            };
            // Each plane's value at the span's first pixel center, and its step.
            let (fx0, fy) = (f64::from(x0) + 0.5, f64::from(y) + 0.5);
            let (iw0, z0) = (plane_inv_w.at(fx0, fy), plane_z.at(fx0, fy));
            let rgb0: [f64; 3] = std::array::from_fn(|c| plane_rgb[c].at(fx0, fy));
            let st0: [f64; 2] = std::array::from_fn(|c| plane_st[c].at(fx0, fy));
            // Perspective-correct colors and texture coordinates are computed
            // exactly (one division) every eight pixels and stepped between
            // in fixed point: [r, g, b] with 16 fractional bits, [s, t] in
            // 1/16 texel with 8 more.
            let attrs = |off: f64, scale: f64| {
                [
                    (rgb0[0] + plane_rgb[0].dx * off) * scale,
                    (rgb0[1] + plane_rgb[1].dx * off) * scale,
                    (rgb0[2] + plane_rgb[2].dx * off) * scale,
                    (st0[0] + plane_st[0].dx * off) * scale,
                    (st0[1] + plane_st[1].dx * off) * scale,
                ]
            };
            let (mut chunk_start, mut chunk_end) = (x0, x0);
            // [r, g, b] with 16 fractional bits, [s, t] with 8, as 32-bit
            // integers (the Zero's 64-bit arithmetic is slow).
            let (mut here, mut step) = ([0i32; 5], [0i32; 5]);
            const SCALE: [f64; 5] = [65536.0, 65536.0, 65536.0, 256.0, 256.0];
            for x in x0..x1 {
                if !PAL16 && wireframe {
                    let on_edge = x == x0
                        || x == x1 - 1
                        || prev_span.is_none_or(|(px0, px1)| x < px0 || x >= px1)
                        || next_span.is_none_or(|(nx0, nx1)| x < nx0 || x >= nx1);
                    if !on_edge {
                        continue;
                    }
                }
                let off = f64::from(x - x0);
                let iw = iw0 + plane_inv_w.dx * off;
                if iw <= 0.0 {
                    continue;
                }
                let raw_depth = if w_buffer {
                    1.0 / iw
                } else {
                    // Clamp and round positive Z by truncation, avoiding round()
                    // on ARMv7. Test 0.5 first since its predecessor plus 0.5
                    // rounds to 1.0 in f64.
                    let z = z0 + plane_z.dx * off;
                    if z < 0.5 { 0.0 } else { z + 0.5 }
                };
                let depth = raw_depth.min(16_777_215.0) as i32 as u32;
                let pixel = &mut self.pixels[y as usize * WIDTH + x as usize];
                if !PAL16 && mode == 3 {
                    // GBATEK: Shadow mode 3 with id 0 sets stencil on depth test fail;
                    // id != 0 draws where stencil is set and id differs, then clears stencil.
                    if id == 0 {
                        let near = if equal { pixel.depth.abs_diff(depth) <= 0x200 } else { depth < pixel.depth };
                        if !near {
                            pixel.stencil = true;
                        }
                        continue;
                    } else {
                        if !pixel.stencil || pixel.id == id {
                            pixel.stencil = false;
                            continue;
                        }
                        pixel.stencil = false;
                    }
                }
                let near = if equal { pixel.depth.abs_diff(depth) <= 0x200 } else { depth < pixel.depth };
                if !near {
                    continue;
                }
                let (vc, texel) = if !PAL16 && flat && texture.is_none() {
                    (flat_color, None)
                } else {
                    if x >= chunk_end {
                        // A new run of up to eight pixels from here, anchored
                        // at pixel centers; past the polygon's w it falls back
                        // to one exact pixel.
                        let run = (x1 - x).min(8);
                        let limit = f64::from(1 << 22);
                        let fix = |a: &[f64; 5], i: usize| (a[i].clamp(-limit, limit) * SCALE[i]) as i32;
                        let a = attrs(off, if w_buffer { raw_depth } else { 1.0 / iw });
                        let end = off + f64::from(run);
                        let end_iw = iw0 + plane_inv_w.dx * end;
                        if end_iw > 0.0 {
                            let b = attrs(end, 1.0 / end_iw);
                            const INVERSE: [f64; 8] = [1.0, 0.5, 1.0 / 3.0, 0.25, 0.2, 1.0 / 6.0, 1.0 / 7.0, 0.125];
                            let inverse = INVERSE[run as usize - 1];
                            for i in (if PAL16 { 3 } else { 0 })..5 {
                                here[i] = fix(&a, i);
                                step[i] = ((f64::from(fix(&b, i)) - f64::from(here[i])) * inverse) as i32;
                            }
                            (chunk_start, chunk_end) = (x, x + run);
                        } else {
                            for i in (if PAL16 { 3 } else { 0 })..5 {
                                here[i] = fix(&a, i);
                                step[i] = 0;
                            }
                            (chunk_start, chunk_end) = (x, x + 1);
                        }
                    }
                    let k = x - chunk_start;
                    let s = (here[3] + step[3] * k + 128) >> 8;
                    let t = (here[4] + step[4] * k + 128) >> 8;
                    if PAL16 {
                        let tex = texture.as_ref().unwrap();
                        let (u, v) = tex.coords(s, t);
                        let at = (v * tex.width + u) as usize;
                        let index = tex.index16(mem, at);
                        if tex.transparent0 && index == 0 {
                            continue;
                        }
                        let [r, g, b] = pal16.as_ref().unwrap()[usize::from(index)];
                        *pixel = Pixel {
                            r, g, b, a: 31,
                            id, depth, fog: polygon.attr & (1 << 15) != 0,
                            opaque: true, stencil: pixel.stencil,
                        };
                        continue;
                    }
                    let vc: [i32; 3] =
                        std::array::from_fn(|c| ((here[c] + step[c] * k + 0x8000) >> 16).clamp(0, 63));
                    let texel = texture.as_ref().map(|tex| tex.sample(mem, s, t));
                    (vc, texel)
                };
                let (rgb, a) = shade(mode, regs, vc, texel, alpha);
                if a == 0 || (regs.control & 4 != 0 && a as u32 <= regs.alpha_ref) {
                    continue;
                }
                let blend = regs.control & 8 != 0 && a < 31;
                if blend && pixel.a != 0 {
                    let mix = |s: i32, d: u8| ((s * (a + 1) + i32::from(d) * (31 - a)) >> 5) as u8;
                    pixel.r = mix(rgb[0], pixel.r);
                    pixel.g = mix(rgb[1], pixel.g);
                    pixel.b = mix(rgb[2], pixel.b);
                    pixel.a = pixel.a.max(a as u8);
                    pixel.opaque = false;
                    pixel.fog &= polygon.attr & (1 << 15) != 0;
                } else {
                    pixel.r = rgb[0] as u8;
                    pixel.g = rgb[1] as u8;
                    pixel.b = rgb[2] as u8;
                    pixel.a = a as u8;
                    if a == 31 {
                        pixel.opaque = true;
                        pixel.fog = polygon.attr & (1 << 15) != 0;
                    } else {
                        pixel.opaque = false;
                        pixel.fog &= polygon.attr & (1 << 15) != 0;
                    }
                }
                if a == 31 || polygon.attr & (1 << 11) != 0 {
                    pixel.depth = depth;
                    pixel.id = id;
                }
            }
        }
    }
}

fn modulate(t: i32, v: i32) -> i32 {
    (((t + 1) * (v + 1) - 1) >> 6).clamp(0, 63)
}

/// Combines vertex color, texel and polygon alpha: returns six-bit rgb and
/// five-bit alpha.
fn shade(mode: u32, regs: &Registers, vc: [i32; 3], texel: Option<Texel>, alpha: i32) -> ([i32; 3], i32) {
    let toon = |i: i32| {
        let c = regs.toon[(i >> 1).clamp(0, 31) as usize];
        [widen(c), widen(c >> 5), widen(c >> 10)]
    };
    match (mode, texel) {
        (1, Some((tr, tg, tb, ta))) => {
            // A fully opaque texel replaces the vertex color outright.
            let mix = |t: i32, v: i32| if ta == 31 { t } else { (t * ta + v * (31 - ta)) >> 5 };
            ([mix(tr, vc[0]), mix(tg, vc[1]), mix(tb, vc[2])], alpha)
        }
        (_, tex) => {
            let shade_color = match mode {
                2 if regs.control & 2 == 0 => toon(vc[0]),
                _ => vc,
            };
            match tex {
                Some((tr, tg, tb, ta)) => {
                    let mut rgb = [modulate(tr, shade_color[0]), modulate(tg, shade_color[1]), modulate(tb, shade_color[2])];
                    if mode == 2 && regs.control & 2 != 0 {
                        let highlight = toon(vc[0]);
                        for c in 0..3 {
                            rgb[c] = (modulate([tr, tg, tb][c], vc[0]) + highlight[c]).min(63);
                        }
                    }
                    (rgb, ((ta + 1) * (alpha + 1) - 1) >> 5)
                }
                None => {
                    let rgb = if mode == 2 && regs.control & 2 != 0 {
                        let highlight = toon(vc[0]);
                        [(vc[0] + highlight[0]).min(63), (vc[0] + highlight[1]).min(63), (vc[0] + highlight[2]).min(63)]
                    } else {
                        shade_color
                    };
                    (rgb, alpha)
                }
            }
        }
    }
}

/// What a frame is drawn from, owned so another thread can draw it: the polygons, the registers
/// as they were when drawing began and copies of the texture slots (empty when nothing reads
/// them) and of the palettes.
#[derive(Default)]
pub struct Job {
    pub frame: Frame,
    pub regs: Registers,
    pub slots: [Vec<u8>; 4],
    pub palette: Vec<u8>,
    /// What the copies were made from (`Video::copy_texture_memory` keeps them): each slot's
    /// bank as (start in VRAM, size), and the palette banks' layout.
    pub sources: [Option<(usize, usize)>; 4],
    pub palette_layout: Vec<(usize, usize, usize)>,
}

enum Message {
    /// Finished rows, RGBA.
    Rows(Range<usize>, Vec<u8>),
    /// A thread finished its part of the frame (and let go of the job).
    Done,
}

/// Threads that draw frames band by band while the machine runs on, every thread every n-th
/// band: the 2D engine waits for a row of the 3D layer only when it composes that row, and the
/// rows are the ones `Target::render` would give.
#[derive(Default)]
pub struct Worker {
    threads: Vec<Thread>,
    /// The threads' output: here, or lent for a frame to the thread that composes the 2D lines.
    rows: Option<Rows>,
    /// The last job back from the threads, kept for its storage.
    pub spare: Option<Box<Job>>,
}

struct Thread {
    jobs: std::sync::mpsc::Sender<(std::sync::Arc<Job>, (usize, usize))>,
    handle: std::thread::JoinHandle<()>,
}

/// The receiving end of the 3D threads: the rows of the frame being drawn as they come, and its
/// job once every thread is done with it.
pub struct Rows {
    results: std::sync::mpsc::Receiver<Message>,
    /// Rows of the frame being drawn that are in the layer from the top without a gap; None
    /// when no frame is being drawn.
    ready: Option<usize>,
    /// Rows that came ahead of a gap.
    arrived: [bool; HEIGHT],
    /// Threads still drawing the frame, and the frame's job.
    parts: usize,
    job: Option<std::sync::Arc<Job>>,
    done: Option<Box<Job>>,
}

impl Rows {
    /// Whether a frame is being drawn (its rows are still to come).
    pub fn drawing(&self) -> bool {
        self.ready.is_some()
    }

    /// Waits until `layer` holds row `row` of the frame being drawn, if one is.
    pub fn wait_row(&mut self, row: usize, layer: &mut [u8]) {
        while self.ready.is_some_and(|ready| ready <= row) {
            self.receive(layer);
        }
    }

    /// Waits for the frame being drawn to be finished; its job, if one was drawn.
    fn finish(&mut self, layer: &mut [u8]) -> Option<Box<Job>> {
        while self.ready.is_some() {
            self.receive(layer);
        }
        self.done.take()
    }

    fn receive(&mut self, layer: &mut [u8]) {
        match self.results.recv() {
            Ok(Message::Rows(rows, rgba)) => {
                layer[rows.start * WIDTH * 4..rows.end * WIDTH * 4].copy_from_slice(&rgba);
                self.arrived[rows].fill(true);
                if let Some(ready) = &mut self.ready {
                    while *ready < HEIGHT && self.arrived[*ready] {
                        *ready += 1;
                    }
                }
            }
            Ok(Message::Done) => {
                self.parts -= 1;
                if self.parts == 0 {
                    // Every thread let go of the job before it said so.
                    self.ready = None;
                    self.done = self.job.take().and_then(|job| std::sync::Arc::try_unwrap(job).ok()).map(Box::new);
                }
            }
            // A thread is gone (it panicked): nothing more will come.
            Err(_) => {
                self.ready = None;
                self.job = None;
            }
        }
    }
}

impl Worker {
    /// Starts the threads if they are not running (two where the host has the cores for it);
    /// whether they are.
    pub fn available(&mut self) -> bool {
        if self.threads.is_empty() {
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            let count = if cores >= 3 { 2 } else { 1 };
            let (outbox, results) = std::sync::mpsc::channel();
            for _ in 0..count {
                let (jobs, inbox) = std::sync::mpsc::channel::<(std::sync::Arc<Job>, (usize, usize))>();
                let outbox = outbox.clone();
                let spawned = std::thread::Builder::new().name("nds-3d".into()).spawn(move || {
                    let mut target = Target::new();
                    while let Ok((job, part)) = inbox.recv() {
                        {
                            let slots = [&job.slots[0][..], &job.slots[1][..], &job.slots[2][..], &job.slots[3][..]];
                            let memory = Memory { slots, palette: job.palette[..].into() };
                            // A panic loses this part's rows but still says Done, so nobody waits
                            // for them.
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                target.render_bands(&job.frame, &job.regs, &memory, part, |rows, rgba| {
                                    let _ = outbox.send(Message::Rows(rows, rgba.to_vec()));
                                })
                            }));
                        }
                        drop(job);
                        if outbox.send(Message::Done).is_err() {
                            break;
                        }
                    }
                });
                match spawned {
                    Ok(handle) => self.threads.push(Thread { jobs, handle }),
                    Err(_) => break,
                }
            }
            if !self.threads.is_empty() {
                self.rows = Some(Rows {
                    results,
                    ready: None,
                    arrived: [false; HEIGHT],
                    parts: 0,
                    job: None,
                    done: None,
                });
            }
        }
        !self.threads.is_empty() && self.rows.is_some()
    }

    /// Hands a frame to the threads (which `available` said run).
    pub fn start(&mut self, job: Box<Job>) {
        let Some(rows) = &mut self.rows else { return };
        debug_assert!(rows.ready.is_none(), "a 3D frame is already being drawn");
        let job: std::sync::Arc<Job> = job.into();
        let count = self.threads.len();
        rows.parts = 0;
        for (k, thread) in self.threads.iter().enumerate() {
            if thread.jobs.send((job.clone(), (k, count))).is_ok() {
                rows.parts += 1;
            }
        }
        if rows.parts == count {
            rows.ready = Some(0);
            rows.arrived = [false; HEIGHT];
            rows.job = Some(job);
        }
    }

    /// Waits until the layer holds row `row` of the frame being drawn, if one is.
    pub fn wait_row(&mut self, row: usize, layer: &mut [u8]) {
        if let Some(rows) = &mut self.rows {
            rows.wait_row(row, layer);
        }
    }

    /// Waits for the frame being drawn to be finished; its job, if one was being drawn.
    pub fn finish(&mut self, layer: &mut [u8]) -> Option<Box<Job>> {
        self.rows.as_mut().and_then(|rows| rows.finish(layer))
    }

    /// The threads' output for another thread to take the rows from, until `take_back`.
    pub fn lend(&mut self) -> Option<Rows> {
        self.rows.take()
    }

    pub fn take_back(&mut self, rows: Rows) {
        self.rows = Some(rows);
    }
}

impl Clone for Worker {
    /// A copy has no thread of its own and no frame in flight (machines are copied between
    /// frames, when every frame is drawn).
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.rows.take());
        for Thread { jobs, handle } in self.threads.drain(..) {
            // Without its inbox the thread's loop ends.
            drop(jobs);
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu3d::{List, Vertex};

    fn polygon(points: &[(i32, i32)], depth: i32, color: [i32; 3], attr: u32) -> Polygon {
        let mut p = Polygon { count: points.len() as u8, attr, ..Polygon::default() };
        for (i, &(x, y)) in points.iter().enumerate() {
            p.verts[i] = Vertex {
                pos: [0, 0, 0, 0x1000],
                color,
                tex: [0, 0],
                screen: [x, y],
                depth,
            };
        }
        p
    }
    fn render(polygons: Vec<Polygon>, control: u16) -> Vec<u8> {
        let frame = Frame { polygons: List(polygons), ..Frame::default() };
        let regs = Registers { control, ..Registers::default() };
        let mem = Memory { slots: [&[]; 4], palette: vec![0; 0x18000].into() };
        let mut out = vec![0; WIDTH * HEIGHT * 4];
        Target::new().render(&frame, &regs, &mem, &mut out);
        out
    }
    fn at(out: &[u8], x: usize, y: usize) -> [u8; 4] {
        out[(y * WIDTH + x) * 4..][..4].try_into().unwrap()
    }
    const OPAQUE: u32 = 31 << 16;

    #[test]
    fn clipped_crossings_match_signed_ceil_in_both_directions() {
        for ax in [0, 1, 23, 255, 256, 4095] {
            for bx in [0, 1, 29, 255, 256, 4095] {
                for dy in [1, 2, 13, 192, 4095] {
                    for y in 0..dy {
                        let n = 2 * ax * dy + (bx - ax) * (2 * y + 1);
                        let expected = ceil_div(i64::from(2 * n - 2 * dy), i64::from(4 * dy));
                        assert_eq!(crossing([ax, 0], [bx, dy], y), expected);
                        assert_eq!(crossing([bx, dy], [ax, 0], y), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn rows_fill_between_edge_crossings_at_pixel_centers() {
        let out = render(vec![polygon(&[(0, 0), (8, 0), (0, 8)], 0x1000, [63, 0, 0], OPAQUE)], 0);
        let drawn = |x, y| at(&out, x, y)[3] == 31;
        assert!(drawn(0, 0) && drawn(6, 0) && !drawn(7, 0));
        assert!(drawn(0, 6) && !drawn(1, 6) && !drawn(0, 7), "the last row's center is past the edge");
        let count = out.chunks(4).filter(|p| p[3] == 31).count();
        assert_eq!(count, 28, "pixel centers inside a right triangle of area 32");
        assert_eq!(at(&out, 3, 0), [63, 0, 0, 31]);
        assert_eq!(at(&out, 100, 100), [0, 0, 0, 0], "the clear color shows elsewhere");
    }

    #[test]
    fn the_nearer_polygon_wins_whatever_the_drawing_order() {
        let near = polygon(&[(0, 0), (16, 0), (0, 16)], 0x1000, [63, 0, 0], OPAQUE);
        let far = polygon(&[(0, 0), (16, 0), (0, 16)], 0x8000, [0, 63, 0], OPAQUE);
        assert_eq!(at(&render(vec![near, far], 0), 2, 2), [63, 0, 0, 31]);
        assert_eq!(at(&render(vec![far, near], 0), 2, 2), [63, 0, 0, 31]);
    }

    #[test]
    fn translucent_polygons_blend_after_the_opaque_ones() {
        let back = polygon(&[(0, 0), (16, 0), (0, 16)], 0x8000, [0, 0, 62], OPAQUE);
        let mut front = polygon(&[(0, 0), (16, 0), (0, 16)], 0x1000, [62, 0, 0], 15 << 16);
        front.translucent = true;
        // Listed first, drawn last; alpha blending is switched on in DISP3DCNT.
        let out = render(vec![front, back], 8);
        let p = at(&out, 2, 2);
        assert_eq!(p[0], (62 * 16 / 32) as u8, "half red over blue: {p:?}");
        assert_eq!(p[2], (62 * 16 / 32) as u8);
        assert_eq!(p[3], 31);
        // Without blending enabled the translucent polygon just overwrites.
        assert_eq!(at(&render(vec![polygon(&[(0, 0), (16, 0), (0, 16)], 0x1000, [62, 0, 0], 15 << 16)], 0), 2, 2)[3], 15);
    }

    /// Four zeroed texture slots and zeroed palettes, for tests to poke.
    struct Ram {
        texture: Vec<u8>,
        palette: Vec<u8>,
    }
    fn memory() -> Ram {
        Ram { texture: vec![0; 0x80000], palette: vec![0; 0x18000] }
    }
    impl Ram {
        fn view(&self) -> Memory<'_> {
            Memory {
                slots: std::array::from_fn(|i| &self.texture[i * 0x20000..(i + 1) * 0x20000]),
                palette: self.palette[..].into(),
            }
        }
    }
    fn texture(format: u32, size: u32, extra: u32) -> Texture {
        let polygon = Polygon { tex_param: format << 26 | size << 20 | size << 23 | extra, ..Polygon::default() };
        Texture::new(&polygon).unwrap()
    }

    #[test]
    fn flat_pal16_matches_general_shading_across_depth_and_alpha_tests() {
        let mut ram = memory();
        for (i, byte) in ram.texture[..32].iter_mut().enumerate() {
            let low = (i as u8 & 7) * 2;
            *byte = low | ((low + 1) << 4);
        }
        for (i, bytes) in ram.palette[16..48].chunks_exact_mut(2).enumerate() {
            bytes.copy_from_slice(&(i as u16 * 0x843).to_le_bytes());
        }
        let mut p = polygon(&[(0, 0), (40, 0), (40, 24), (0, 24)], 0x2000, [53, 26, 63], OPAQUE | 3 << 24 | 1 << 15);
        p.pltt_base = 1;
        for (i, (uv, w)) in [([-32, 4], 4100), ([512, 16], 6310), ([504, 490], 5620), ([-6, 480], 3900)].into_iter().enumerate() {
            p.verts[i].tex = uv;
            p.verts[i].pos[3] = w;
        }
        // The small nearer triangle shifts chunk boundaries on successive rows.
        let mut near = polygon(&[(0, 0), (15, 0), (0, 23)], 0x1000, [0, 63, 0], OPAQUE);
        for v in &mut near.verts[..3] {
            v.pos[3] = 0x800;
        }
        let mut fast = Target::new();
        let mut general = Target::new();
        for w_buffer in [false, true] {
            for flags in [0, 1 << 29, 15 << 16 | 1 << 29] {
                p.tex_param = 3 << 26 | flags;
                let mut reference = p;
                // Every triple of this rectangle has the same area. The first
                // three set the planes, so changing only the last vertex forces
                // the general path without changing the fitted color.
                reference.verts[3].color[0] = 1;
                for alpha_ref in [0, 30, 31] {
                    let regs = Registers { control: 1 | 4 | 8, alpha_ref, ..Registers::default() };
                    assert!(setup(&p, &regs, &ram.view(), w_buffer).unwrap().pal16.is_some());
                    let frame = |poly| Frame { polygons: List(vec![near, poly]), w_buffer, ..Frame::default() };
                    fast.render_bands(&frame(p), &regs, &ram.view(), (0, 1), |_, _| {});
                    general.render_bands(&frame(reference), &regs, &ram.view(), (0, 1), |_, _| {});
                    for (a, b) in fast.pixels.iter().zip(&general.pixels).take(24 * WIDTH) {
                        assert_eq!(a, b);
                    }
                }
            }
        }
    }

    #[test]
    fn direct_color_and_palette_texels_decode_with_alpha() {
        let mut mem = memory();
        mem.texture[..4].copy_from_slice(&[0x1f, 0x80, 0x00, 0x7c]); // red opaque, blue transparent
        let t = texture(7, 0, 0);
        assert_eq!(t.sample(&mem.view(), 0, 0), (63, 0, 0, 31));
        let (_, _, b, a) = t.sample(&mem.view(), 16, 0);
        assert_eq!((b, a), (63, 0));
        // 256 colors: index 3 is the third palette entry; color 0 can be transparent.
        mem.texture[0x100..0x104].copy_from_slice(&[0, 1, 2, 3]);
        mem.palette[6..8].copy_from_slice(&0x03e0u16.to_le_bytes());
        let t = texture(4, 0, 0x10 | 0x2000_0000);
        assert_eq!(t.sample(&mem.view(), 3 << 4, 0).3, 0, "needs offset: base is 0x100");
        let t = Texture { base: 0x100, ..texture(4, 0, 1 << 29) };
        assert_eq!(t.sample(&mem.view(), 3 << 4, 0), (0, 63, 0, 31));
        assert_eq!(t.sample(&mem.view(), 0, 0).3, 0, "color 0 is transparent");
        // A3I5: alpha in the top three bits scales to five.
        mem.texture[0x200] = 0b111_00001;
        mem.palette[2..4].copy_from_slice(&0x7fffu16.to_le_bytes());
        let t = Texture { base: 0x200, ..texture(1, 0, 0) };
        assert_eq!(t.sample(&mem.view(), 0, 0), (63, 63, 63, 31));
    }

    #[test]
    fn coordinates_repeat_flip_and_clamp() {
        assert_eq!([wrap(9, 8, true, false), wrap(-1, 8, true, false)], [1, 7]);
        assert_eq!([wrap(8, 8, true, true), wrap(15, 8, true, true), wrap(16, 8, true, true)], [7, 0, 0]);
        assert_eq!([wrap(9, 8, false, false), wrap(-3, 8, false, false)], [7, 0]);
    }

    #[test]
    fn compressed_blocks_mix_their_two_base_colors() {
        let mut mem = memory();
        // One 4x4 block at texture 0: row 0 holds indices 0, 1, 2, 3.
        mem.texture[0] = 0b11_10_01_00;
        // Palette info in slot 1: offset 0, mode 3 (4/8-weighted mix).
        mem.texture[0x20000..0x20002].copy_from_slice(&(3u16 << 14).to_le_bytes());
        mem.palette[0..2].copy_from_slice(&0x001fu16.to_le_bytes()); // red
        mem.palette[2..4].copy_from_slice(&0x7c00u16.to_le_bytes()); // blue
        let t = texture(5, 0, 0);
        assert_eq!(t.sample(&mem.view(), 0, 0), (63, 0, 0, 31));
        assert_eq!(t.sample(&mem.view(), 1 << 4, 0), (0, 0, 63, 31));
        let (r, _, b, a) = t.sample(&mem.view(), 2 << 4, 0);
        assert_eq!((r, b, a), (widen(19), widen(11), 31), "(5 red + 3 blue) / 8 per channel: red 31*5/8");
        let (r, _, b, _) = t.sample(&mem.view(), 3 << 4, 0);
        assert_eq!((r, b), (widen(11), widen(19)));
    }

    #[test]
    fn modulate_decal_and_toon_shading() {
        let regs = Registers { toon: [0x7fff; 32], clear_depth: 0, ..Registers::default() };
        let tex = Some((63, 32, 0, 31));
        // Modulate multiplies texel by vertex color: white vertex keeps it.
        assert_eq!(shade(0, &regs, [63, 63, 63], tex, 31), ([63, 32, 0], 31));
        assert_eq!(shade(0, &regs, [32, 32, 32], tex, 31).0[0], (64 * 33 - 1) >> 6);
        // Decal with an opaque texel shows the texel alone.
        assert_eq!(shade(1, &regs, [10, 10, 10], tex, 31), ([63, 32, 0], 31));
        // Decal with a half-transparent texel mixes in the vertex color.
        let half = Some((63, 0, 0, 16));
        assert_eq!(shade(1, &regs, [0, 63, 0], half, 31).0, [(63 * 16) >> 5, (63 * 15) >> 5, 0]);
        // Toon replaces the vertex color by the table entry.
        assert_eq!(shade(2, &regs, [5, 5, 5], tex, 31).0, [63, 32, 0]);
        // A polygon alpha of 15 and a texel alpha of 16 multiply.
        assert_eq!(shade(0, &regs, [63, 63, 63], half, 15).1, ((17 * 16) - 1) >> 5);
    }

    #[test]
    fn w_buffering_compares_perspective_correct_w_not_z() {
        // Two coplanar-in-screen triangles whose z says one thing and whose
        // w says the other: the w-buffer picks by w.
        let mut near_w = polygon(&[(0, 0), (16, 0), (0, 16)], 0xf000, [63, 0, 0], OPAQUE);
        let mut far_w = polygon(&[(0, 0), (16, 0), (0, 16)], 0x1000, [0, 63, 0], OPAQUE);
        for v in &mut near_w.verts[..3] {
            v.pos[3] = 0x1000;
        }
        for v in &mut far_w.verts[..3] {
            v.pos[3] = 0x8000;
        }
        let draw = |w_buffer: bool| {
            let frame = Frame { polygons: List(vec![far_w, near_w]), w_buffer, manual_sort: false };
            let regs = Registers::default();
            let mem = Memory { slots: [&[]; 4], palette: Vec::new().into() };
            let mut out = vec![0; WIDTH * HEIGHT * 4];
            Target::new().render(&frame, &regs, &mem, &mut out);
            at(&out, 2, 2)
        };
        assert_eq!(draw(false), [0, 63, 0, 31], "z-buffer: the smaller z wins");
        assert_eq!(draw(true), [63, 0, 0, 31], "w-buffer: the smaller w wins");
    }

    #[test]
    fn wireframe_draws_only_outline_pixels_at_full_alpha() {
        // GBATEK: Polygon alpha 0 is wireframe mode. Only the outer edge lines are
        // drawn using alpha 31; the interior remains unrendered.
        let p = polygon(&[(0, 0), (8, 0), (0, 8)], 0x1000, [63, 0, 0], 0);
        let out = render(vec![p], 0);
        // Interior pixel (2, 2) is left as clear color.
        assert_eq!(at(&out, 2, 2), [0, 0, 0, 0]);
        // Outline pixels are drawn opaque red.
        assert_eq!(at(&out, 0, 0), [63, 0, 0, 31], "top-left vertex");
        assert_eq!(at(&out, 5, 0), [63, 0, 0, 31], "top horizontal edge");
        assert_eq!(at(&out, 0, 4), [63, 0, 0, 31], "left vertical edge");
        assert_eq!(at(&out, 4, 2), [63, 0, 0, 31], "diagonal edge");
        let count = out.chunks(4).filter(|p| p[3] == 31).count();
        // A filled triangle of this size has 28 pixels; the 1-pixel outline has 18.
        assert_eq!(count, 18);
    }

    #[test]
    fn clear_image_loads_rear_plane_bitmap_from_texture_slots() {
        // GBATEK: DISP3DCNT bit 14 selects the rear-plane bitmap: 256x256 16-bit
        // color in slot 2 (bit 15 alpha) and depth in slot 3 (bit 15 fog flag),
        // offset by CLRIMAGE_OFFSET x,y.
        let mut mem = memory();
        // Slot 2: pixel (0, 0) is opaque red (RGB555: 31 red, bit 15 = 1 -> 0x801f).
        // Pixel (1, 0) is transparent green (RGB555: 31 green, bit 15 = 0 -> 0x03e0).
        mem.texture[0x40000..0x40004].copy_from_slice(&[0x1f, 0x80, 0xe0, 0x03]);
        // Pixel (5, 5) at (5 * 256 + 5) * 2 = 2570: opaque blue (RGB555: 31 blue -> 0xfc00).
        let at55 = (5 * 256 + 5) * 2;
        mem.texture[0x40000 + at55..0x40000 + at55 + 2].copy_from_slice(&0xfc00u16.to_le_bytes());

        // Slot 3: pixel (0, 0) has depth 0x1000 and fog bit 0.
        mem.texture[0x60000..0x60002].copy_from_slice(&0x1000u16.to_le_bytes());

        let frame = Frame::default();
        let regs = Registers {
            control: 1 << 14, // rear plane bitmap mode
            clear_color: 7 << 24, // clear polygon ID = 7
            ..Registers::default()
        };
        let mut out = vec![0; WIDTH * HEIGHT * 4];
        Target::new().render(&frame, &regs, &mem.view(), &mut out);

        // (0, 0) gets slot 2 texel (0, 0): red widened to 63, alpha 31.
        assert_eq!(at(&out, 0, 0), [63, 0, 0, 31]);
        // (1, 0) has bit 15 = 0, so alpha is 0.
        assert_eq!(at(&out, 1, 0), [0, 63, 0, 0]);

        // With scroll offset (5, 5), screen (0, 0) maps to bitmap (5, 5) (blue).
        let regs_scrolled = Registers {
            control: 1 << 14,
            clear_image_offset: [5, 5],
            ..Registers::default()
        };
        Target::new().render(&frame, &regs_scrolled, &mem.view(), &mut out);
        assert_eq!(at(&out, 0, 0), [0, 0, 63, 31]);
    }

    #[test]
    fn depth_based_fog_blends_color_and_alpha() {
        // GBATEK: DISP3DCNT bit 7 enables fog, bits 8-11 set shift. Each density in
        // FOG_TABLE is looked up from depth >= FOG_OFFSET with step 0x400 >> shift.
        let mut fog_table = [0u8; 32];
        fog_table[0] = 0;
        fog_table[1] = 64; // 50% density between b0 and b1
        let regs = Registers {
            control: 1 << 7, // enable fog, shift 0 -> step = 1024
            fog_offset: 0x1000, // 4096: b0 = 4096 + 1024 = 5120; b1 = 6144
            fog_color: 0x001f_7c00, // fog RGB [0, 0, 63], alpha 31
            fog_table,
            ..Registers::default()
        };
        // 15-bit depth 5632 is halfway between b0 (5120) and b1 (6144): diff = 512.
        // Interpolated density = 0 + 64 * 512 / 1024 = 32 (25% fog).
        // 24-bit depth = 5632 << 9 = 0x2c0000.
        let p = polygon(&[(0, 0), (8, 0), (0, 8)], 5632 << 9, [63, 0, 0], OPAQUE | (1 << 15));
        let frame = Frame { polygons: List(vec![p]), ..Frame::default() };
        let mem = Memory { slots: [&[]; 4], palette: Vec::new().into() };
        let mut out = vec![0; WIDTH * HEIGHT * 4];
        Target::new().render(&frame, &regs, &mem, &mut out);

        // Red 63 blended 25% with fog blue 63:
        // R = (0 * 32 + 63 * 96) / 128 = 47
        // B = (63 * 32 + 0 * 96) / 128 = 15
        // A = (31 * 32 + 31 * 96) / 128 = 31
        assert_eq!(at(&out, 0, 0), [47, 0, 15, 31]);

        // In alpha-only mode (DISP3DCNT bit 6), color channels are not modified.
        let regs_alpha_only = Registers {
            control: (1 << 7) | (1 << 6),
            fog_offset: 0x1000,
            fog_color: 0x0000_7c00, // fog alpha 0
            fog_table,
            ..Registers::default()
        };
        Target::new().render(&frame, &regs_alpha_only, &mem, &mut out);
        // Alpha blends toward 0 with 25% density: (0 * 32 + 31 * 96) / 128 = 23.
        assert_eq!(at(&out, 0, 0), [63, 0, 0, 23]);

        // Per-polygon fog disable (attr bit 15 = 0) bypasses fog entirely.
        let no_fog_p = polygon(&[(0, 0), (8, 0), (0, 8)], 5632 << 9, [63, 0, 0], OPAQUE);
        let frame_no_fog = Frame { polygons: List(vec![no_fog_p]), ..Frame::default() };
        Target::new().render(&frame_no_fog, &regs, &mem, &mut out);
        assert_eq!(at(&out, 0, 0), [63, 0, 0, 31]);
    }

    #[test]
    fn edge_marking_outlines_silhouette_boundaries_between_different_polygon_ids() {
        // GBATEK: DISP3DCNT bit 5 enables edge marking. Opaque pixels bordering a
        // pixel with a different polygon ID and greater depth take EDGE_COLOR[id >> 3].
        let mut edge_color = [0u16; 8];
        edge_color[0] = 0x7c00; // Blue: ID 0..7 map to edge_color[0] -> [0, 0, 63]
        let regs = Registers {
            control: 1 << 5, // enable edge marking
            clear_color: 0,  // rear plane polygon ID = 0, depth 0x7fff (farthest)
            edge_color,
            ..Registers::default()
        };
        // Triangle with polygon ID 1 (maps to edge color 0 = blue), closer depth 0x1000.
        let p = polygon(&[(0, 0), (16, 0), (0, 16)], 0x1000, [63, 0, 0], OPAQUE | (1 << 24));
        let frame = Frame { polygons: List(vec![p]), ..Frame::default() };
        let mem = Memory { slots: [&[]; 4], palette: Vec::new().into() };
        let mut out = vec![0; WIDTH * HEIGHT * 4];
        Target::new().render(&frame, &regs, &mem, &mut out);

        // Border pixel at (0, 0) borders rear plane with greater depth and ID 0 != 1: marked blue.
        assert_eq!(at(&out, 0, 0), [0, 0, 63, 31]);
        // Interior pixel at (2, 2) has same-ID neighbors at depth 0x1000: stays shaded red.
        assert_eq!(at(&out, 2, 2), [63, 0, 0, 31]);
        // So do the rows on either side of the first band's end.
        assert_eq!(at(&out, 2, BAND - 1), [63, 0, 0, 31]);
        assert_eq!(at(&out, 2, BAND), [63, 0, 0, 31]);

        // Translucent polygon does not mark edges even with edge marking enabled.
        let mut trans = polygon(&[(0, 0), (16, 0), (0, 16)], 0x1000, [63, 0, 0], 15 << 16 | (1 << 24));
        trans.translucent = true;
        let trans_frame = Frame { polygons: List(vec![trans]), ..Frame::default() };
        Target::new().render(&trans_frame, &regs, &mem, &mut out);
        assert_eq!(at(&out, 0, 0)[2], 0, "translucent polygon border is not marked with blue edge color");
    }

    #[test]
    fn the_worker_gives_each_row_as_render_does() {
        let regs = || Registers {
            control: 1 << 5 | 1 << 7,
            fog_table: std::array::from_fn(|i| (i * 4) as u8),
            fog_color: 0x1f << 16 | 0x7fff,
            edge_color: [0x7c00; 8],
            ..Registers::default()
        };
        let frame = || Frame {
            polygons: List(vec![
                polygon(&[(3, 2), (200, 30), (40, 180)], 0x2000, [63, 10, 0], OPAQUE | 2 << 24 | 1 << 15),
                polygon(&[(100, 5), (250, 100), (120, 190)], 0x1000, [0, 63, 20], OPAQUE | 9 << 24 | 1 << 15),
            ]),
            ..Frame::default()
        };
        let mut expected = vec![0; WIDTH * HEIGHT * 4];
        let mem = Memory { slots: [&[]; 4], palette: Vec::new().into() };
        Target::new().render(&frame(), &regs(), &mem, &mut expected);
        let mut worker = Worker::default();
        assert!(worker.available());
        let mut layer = vec![0; WIDTH * HEIGHT * 4];
        worker.start(Box::new(Job { frame: frame(), regs: regs(), ..Job::default() }));
        for row in 0..HEIGHT {
            worker.wait_row(row, &mut layer);
            let bytes = row * WIDTH * 4..(row + 1) * WIDTH * 4;
            assert_eq!(layer[bytes.clone()], expected[bytes], "row {row}");
        }
        let job = worker.finish(&mut layer).expect("the job comes back");
        assert_eq!(job.frame.polygons.0.len(), 2);
        assert!(worker.finish(&mut layer).is_none(), "nothing is in flight any more");
    }

    #[test]
    fn shadow_polygons_use_stencil_buffer_to_cast_shadow() {
        // GBATEK: Mode 3 with ID 0 is a shadow mask: sets stencil where depth test
        // fails. Mode 3 with ID != 0 renders only where stencil is set and ID differs,
        // clearing the stencil flag to prevent double-shading.
        // Ground plane at depth 0x4000, color gray [60, 60, 60], ID 1.
        let ground = polygon(&[(0, 0), (16, 0), (0, 16)], 0x4000, [60, 60, 60], OPAQUE | (1 << 24));
        // Shadow mask (mode 3, ID 0) at depth 0x6000: fails depth test against ground (0x6000 < 0x4000 is false),
        // setting stencil = true.
        let mask = polygon(&[(0, 0), (16, 0), (0, 16)], 0x6000, [0, 0, 0], (3 << 4) | (15 << 16));
        // Shadow polygon (mode 3, ID 2) at depth 0x2000, 50% alpha (15), color black [0, 0, 0].
        let mut shadow = polygon(&[(0, 0), (16, 0), (0, 16)], 0x2000, [0, 0, 0], (3 << 4) | (15 << 16) | (2 << 24));
        shadow.translucent = true;

        let frame = Frame {
            polygons: List(vec![ground, mask, shadow]),
            manual_sort: true,
            ..Frame::default()
        };
        let regs = Registers { control: 8, ..Registers::default() }; // alpha blending enabled
        let mem = Memory { slots: [&[]; 4], palette: Vec::new().into() };
        let mut out = vec![0; WIDTH * HEIGHT * 4];
        Target::new().render(&frame, &regs, &mem, &mut out);

        // Ground 60 blended with shadow black 0 at alpha 15:
        // (0 * 16 + 60 * 16) / 32 = 30.
        assert_eq!(at(&out, 2, 2), [30, 30, 30, 31], "shadow polygon darkens ground pixel");

        // Self-shadowing test: if shadow polygon has same ID as target (ID 1), it is not drawn.
        let mut self_shadow = polygon(&[(0, 0), (16, 0), (0, 16)], 0x2000, [0, 0, 0], (3 << 4) | (15 << 16) | (1 << 24));
        self_shadow.translucent = true;
        let self_frame = Frame {
            polygons: List(vec![ground, mask, self_shadow]),
            manual_sort: true,
            ..Frame::default()
        };
        Target::new().render(&self_frame, &regs, &mem, &mut out);
        assert_eq!(at(&out, 2, 2), [60, 60, 60, 31], "same ID does not receive shadow");
    }
}
