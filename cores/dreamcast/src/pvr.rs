//! The PowerVR2's drawing side in software: the strips the tile accelerator collected are rasterised into the
//! frame buffer in video RAM, and the frame buffer the video registers point to is read back as a picture.
//!
//! Strips are drawn in the order a frame needs: opaque, then punch-through, then translucent, each in the order
//! it was sent. Depth is 1/w (larger is nearer), interpolated across the triangle and compared with the mode in
//! the polygon's ISP word. Colours are interpolated across the triangle (Gouraud), texture coordinates with the
//! perspective correction the 1/w allows. There is no tile structure: the whole picture is one tile. Modifier
//! volumes (shadows) are drawn as a plain darkening and the second volume of a two-volume polygon is ignored.

use crate::holly::Holly;
use crate::machine::vram32;
use crate::ta::{Header, Strip, Vertex, Volume};

const FB_R_CTRL: u32 = 0x005F_8044;
const FB_W_CTRL: u32 = 0x005F_8048;
const FB_W_LINESTRIDE: u32 = 0x005F_804C;
const FB_R_SOF1: u32 = 0x005F_8050;
const FB_R_SIZE: u32 = 0x005F_805C;
const FB_W_SOF1: u32 = 0x005F_8060;
const FB_X_CLIP: u32 = 0x005F_8068;
const FB_Y_CLIP: u32 = 0x005F_806C;
const ISP_BACKGND_D: u32 = 0x005F_8088;
const ISP_BACKGND_T: u32 = 0x005F_808C;
const PARAM_BASE: u32 = 0x005F_8020;
const PAL_RAM_CTRL: u32 = 0x005F_8108;
const PT_ALPHA_REF: u32 = 0x005F_811C;
/// Low byte: by how much (out of 256) a shadow darkens what it covers.
const FPU_SHAD_SCALE: u32 = 0x005F_8074;
/// Bit 0: translucent polygons are blended in the order they were sent (pre-sort); clear, the chip sorts them
/// by depth at every pixel.
const ISP_FEED_CFG: u32 = 0x005F_8098;
const PALETTE: u32 = 0x005F_9000;

pub const MAX_WIDTH: usize = 1024;
pub const MAX_HEIGHT: usize = 768;

/// What the last render drew, for the host and for debugging.
#[derive(Clone, Debug, Default)]
pub struct Pvr {
    color: Vec<f32>,
    depth: Vec<f32>,
    /// Whether the opaque or punch-through polygon that left each pixel can be shadowed (its shadow bit).
    shadable: Vec<u8>,
    width: usize,
    height: usize,
    /// Triangles drawn, and pixels written, in the last render.
    pub triangles: u64,
    pub pixels: u64,
    /// Debugging: how often each combination of texture format, VQ, mipmap, shading and offset colour was drawn.
    pub usage: std::collections::BTreeMap<(u32, bool, bool, u32, bool, bool), u64>,
    /// Debugging: the render targets used: (address, width, height, format) -> renders.
    pub targets: std::collections::BTreeMap<(u32, usize, usize, u32), u64>,
    /// Debugging: the control words seen for each texture address, in the last render.
    pub addr_words: std::collections::BTreeMap<u32, std::collections::BTreeSet<u32>>,
    /// Debugging: lists (bit n for list n) not to draw.
    pub skip_lists: u8,
    /// Debugging: report every strip that writes this pixel.
    pub debug_pixel: Option<(i32, i32)>,
    /// A stretch of one row (x from, x to, y): every draw on it in the last render goes to `debug_log`.
    pub debug_row: Option<(i32, i32, i32)>,
    pub debug_log: Vec<String>,
    /// How many threads draw a picture (rows are split into bands); 0 or 1 draws on the calling thread.
    pub threads: usize,
    /// Debugging: fill `usage` and `addr_words` (a map insert per strip, so off unless asked for).
    pub debug_usage: bool,
    scratch: Vec<Scratch>,
    palette_buf: Vec<[f32; 4]>,
    /// Debugging: write the texture with this control word to a PPM once.
    pub debug_tcw: Option<(u32, String)>,
    /// Debugging: print this many strips of the common road format.
    pub debug: u32,
    /// Debugging: print the strips (up to `.1`) that touch this rectangle of the picture.
    pub debug_box: Option<([f32; 4], u32)>,
}

/// A picture: 0xAARRGGBB pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

/// The bits of `i` spread to every other bit (bit n to bit 2n): what interleaving two coordinates is made of.
const fn spread(i: u32) -> u16 {
    let mut out = 0u32;
    let mut b = 0;
    while b < 10 {
        out |= (i >> b & 1) << (2 * b);
        b += 1;
    }
    out as u16
}

const fn spread_table() -> [u16; 1024] {
    let mut t = [0u16; 1024];
    let mut i = 0;
    while i < 1024 {
        t[i] = spread(i as u32);
        i += 1;
    }
    t
}

static SPREAD: [u16; 1024] = spread_table();

/// `v / (2^bits - 1)` for every value of `bits` wide: texel channels as colours without a division per texel.
const fn unit_table<const N: usize>() -> [f32; N] {
    let mut t = [0.0f32; N];
    let mut i = 0;
    while i < N {
        t[i] = i as f32 / (N - 1) as f32;
        i += 1;
    }
    t
}

static UNIT4: [f32; 16] = unit_table();
static UNIT5: [f32; 32] = unit_table();
static UNIT6: [f32; 64] = unit_table();

/// How a twiddled texture of one size maps a texel to its place: the bits of x and y interleaved (y in the low bit
/// of each pair) over the shorter side, the longer side's extra bits following linearly.
#[derive(Clone, Copy, Debug)]
struct Twid {
    m: u32,
    mask: u32,
    x_longer: bool,
}

impl Twid {
    fn new(w: u32, h: u32) -> Twid {
        let (lw, lh) = (w.trailing_zeros(), h.trailing_zeros());
        let m = lw.min(lh);
        Twid { m, mask: (1u32 << m) - 1, x_longer: lw > lh }
    }

    #[inline]
    fn index(&self, x: u32, y: u32) -> u32 {
        let low = (SPREAD[(x & self.mask) as usize] as u32) << 1 | SPREAD[(y & self.mask) as usize] as u32;
        if self.x_longer { (x >> self.m) << (2 * self.m) | low } else { (y >> self.m) << (2 * self.m) | low }
    }
}

/// The index of a texel in a twiddled texture of `w` by `h`.
pub fn twiddle(x: u32, y: u32, w: u32, h: u32) -> u32 {
    Twid::new(w, h).index(x, y)
}

fn read16(vram: &[u8], at: usize) -> u32 {
    let at = at & (vram.len() - 1);
    vram[at] as u32 | (vram[(at + 1) & (vram.len() - 1)] as u32) << 8
}

fn unpack(format: u32, texel: u32) -> [f32; 4] {
    match format {
        0 => [(texel >> 15 & 1) as f32, UNIT5[(texel >> 10 & 31) as usize], UNIT5[(texel >> 5 & 31) as usize], UNIT5[(texel & 31) as usize]],
        1 => [1.0, UNIT5[(texel >> 11 & 31) as usize], UNIT6[(texel >> 5 & 63) as usize], UNIT5[(texel & 31) as usize]],
        _ => [UNIT4[(texel >> 12 & 15) as usize], UNIT4[(texel >> 8 & 15) as usize], UNIT4[(texel >> 4 & 15) as usize], UNIT4[(texel & 15) as usize]],
    }
}

fn palette_color(holly: &Holly, index: u32) -> [f32; 4] {
    let word = holly.reg(PALETTE + 4 * (index & 0x3FF));
    match holly.reg(PAL_RAM_CTRL) & 3 {
        0 => unpack(0, word & 0xFFFF),
        1 => unpack(1, word & 0xFFFF),
        2 => unpack(2, word & 0xFFFF),
        _ => [(word >> 24) as f32 / 255.0, (word >> 16 & 255) as f32 / 255.0, (word >> 8 & 255) as f32 / 255.0, (word & 255) as f32 / 255.0],
    }
}

/// The mipmap offsets of the PowerVR2, in units of 8 bytes of 16-bit texels, by texture size (8 to 1024).
const MIP_OFFSET: [u32; 8] = [0x6, 0x16, 0x56, 0x156, 0x556, 0x1556, 0x5556, 0x15556];

struct Texture<'a> {
    vram: &'a [u8],
    /// The palette RAM as colours, taken once per render (a register lookup per texel is far too slow).
    pal: &'a [[f32; 4]],
    tw: Twid,
    tw_vq: Twid,
    width: u32,
    height: u32,
    format: u32,
    twiddled: bool,
    vq: bool,
    /// Byte address of the base level (after the codebook of a VQ texture and the smaller mipmap levels).
    base: usize,
    codebook: usize,
    palette: u32,
    bilinear: bool,
    flip: [bool; 2],
    clamp: [bool; 2],
    stride: u32,
    /// The last four texels fetched for bilinear sampling and where they were from: a magnified texture asks
    /// for the same quad again and again.
    quad_at: std::cell::Cell<(u32, u32, u32, u32)>,
    quad: std::cell::Cell<[[f32; 4]; 4]>,
}

impl<'a> Texture<'a> {
    fn new(vram: &'a [u8], text_control: u32, pal: &'a [[f32; 4]], h: &Header) -> Texture<'a> {
        let (tsp, tcw) = (h.tsp, h.tcw);
        let (su, sv) = (tsp >> 3 & 7, tsp & 7);
        let (width, height) = (8u32 << su, 8u32 << sv);
        let format = tcw >> 27 & 7;
        let vq = tcw >> 30 & 1 == 1;
        let paletted = format == 5 || format == 6;
        let twiddled = paletted || tcw >> 26 & 1 == 0 || vq;
        let mut base = (tcw & 0x1F_FFFF) as usize * 8;
        let codebook = base;
        if vq {
            base += 2048;
        }
        if tcw >> 31 & 1 == 1 && twiddled {
            // The smaller levels come first; the base level is at the end of them.
            let units = MIP_OFFSET[su.min(sv) as usize] as usize;
            let bits = match (vq, format) {
                (true, _) => 2,
                (_, 5) => 4,
                (_, 6) => 8,
                _ => 16,
            };
            base += units * 8 * bits / 16;
        }
        let palette = match format {
            5 => (tcw >> 21 & 0x3F) << 4,
            6 => (tcw >> 25 & 3) << 8,
            _ => 0,
        };
        let stride = {
            if tcw >> 25 & 1 == 1 && !twiddled { (text_control & 0x1F) * 32 } else { width }
        };
        Texture {
            vram,
            pal,
            tw: Twid::new(width, height),
            tw_vq: Twid::new((width / 2).max(1), (height / 2).max(1)),
            width,
            height,
            format,
            twiddled,
            vq,
            base,
            codebook,
            palette,
            bilinear: tsp >> 13 & 3 != 0,
            flip: [tsp >> 18 & 1 == 1, tsp >> 17 & 1 == 1],
            clamp: [tsp >> 16 & 1 == 1, tsp >> 15 & 1 == 1],
            stride,
            quad_at: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
            quad: std::cell::Cell::new([[0.0; 4]; 4]),
        }
    }

    fn index(&self, x: u32, y: u32) -> u32 {
        if self.twiddled { self.tw.index(x, y) } else { y * self.stride + x }
    }

    fn texel(&self, x: u32, y: u32) -> [f32; 4] {
        match self.format {
            5 | 6 if !self.vq => {
                let i = self.tw.index(x, y);
                let v = if self.format == 5 {
                    let byte = self.vram[(self.base + (i >> 1) as usize) & (self.vram.len() - 1)] as u32;
                    if i & 1 == 0 { byte & 15 } else { byte >> 4 }
                } else {
                    self.vram[(self.base + i as usize) & (self.vram.len() - 1)] as u32
                };
                self.pal[((self.palette + v) & 0x3FF) as usize]
            }
            3 => {
                // YUV422: two pixels share a U and a V.
                let i = self.index(x & !1, y) as usize;
                let (a, b) = (read16(self.vram, self.base + 2 * i), read16(self.vram, self.base + 2 * i + 2));
                let (u, v) = (a & 0xFF, b & 0xFF);
                let luma = if x & 1 == 0 { a >> 8 } else { b >> 8 };
                let (yy, uu, vv) = (luma as f32, u as f32 - 128.0, v as f32 - 128.0);
                let c = |v: f32| (v / 255.0).clamp(0.0, 1.0);
                [1.0, c(yy + 1.370705 * vv), c(yy - 0.337633 * uu - 0.698001 * vv), c(yy + 1.732446 * uu)]
            }
            f => {
                let f = if f > 2 { 2 } else { f };
                let texel = if self.vq {
                    let block = self.tw_vq.index(x >> 1, y >> 1) as usize;
                    let code = self.vram[(self.base + block) & (self.vram.len() - 1)] as usize;
                    let within = ((x & 1) << 1 | (y & 1)) as usize;
                    read16(self.vram, self.codebook + code * 8 + within * 2)
                } else {
                    let i = self.index(x, y) as usize;
                    read16(self.vram, self.base + 2 * i)
                };
                unpack(f, texel)
            }
        }
    }

    fn wrap(&self, t: f32, size: u32, axis: usize) -> (u32, f32) {
        let s = t * size as f32;
        let n = size as i64;
        // floor, without a call: truncate and step down for a negative fraction.
        let trunc = s as i64;
        let i = trunc - (s < trunc as f32) as i64;
        // The sizes are powers of two: a mask is the remainder, also for negative `i`.
        let wrapped = if self.clamp[axis] {
            i.clamp(0, n - 1)
        } else if self.flip[axis] {
            let m = i & (2 * n - 1);
            if m >= n { 2 * n - 1 - m } else { m }
        } else {
            i & (n - 1)
        };
        (wrapped as u32, s - i as f32)
    }

    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        if !self.bilinear {
            let (x, _) = self.wrap(u, self.width, 0);
            let (y, _) = self.wrap(v, self.height, 1);
            return self.texel(x, y);
        }
        let (u, v) = (u - 0.5 / self.width as f32, v - 0.5 / self.height as f32);
        let (x0, fx) = self.wrap(u, self.width, 0);
        let (y0, fy) = self.wrap(v, self.height, 1);
        let x1 = self.wrap(u + 1.0 / self.width as f32, self.width, 0).0;
        let y1 = self.wrap(v + 1.0 / self.height as f32, self.height, 1).0;
        let [a, b, c, d] = if self.quad_at.get() == (x0, x1, y0, y1) {
            self.quad.get()
        } else {
            let q = [self.texel(x0, y0), self.texel(x1, y0), self.texel(x0, y1), self.texel(x1, y1)];
            self.quad_at.set((x0, x1, y0, y1));
            self.quad.set(q);
            q
        };
        let mut out = [0.0; 4];
        for k in 0..4 {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bottom = c[k] + (d[k] - c[k]) * fx;
            out[k] = top + (bottom - top) * fy;
        }
        out
    }
}

fn compare(mode: u32, new: f32, old: f32) -> bool {
    match mode {
        0 => false,
        1 => new < old,
        2 => new == old,
        3 => new <= old,
        4 => new > old,
        5 => new != old,
        6 => new >= old,
        _ => true,
    }
}

/// The blend factors of the TSP word: 0 zero, 1 one, 2 the other colour, 3 its inverse, 4 source alpha, 5 its
/// inverse, 6 destination alpha, 7 its inverse.
fn factor(code: u32, src: [f32; 4], dst: [f32; 4], source_side: bool) -> [f32; 4] {
    let other = if source_side { dst } else { src };
    let inv = |c: [f32; 4]| [1.0 - c[0], 1.0 - c[1], 1.0 - c[2], 1.0 - c[3]];
    let splat = |a: f32| [a; 4];
    match code {
        0 => [0.0; 4],
        1 => [1.0; 4],
        2 => other,
        3 => inv(other),
        4 => splat(src[0]),
        5 => splat(1.0 - src[0]),
        6 => splat(dst[0]),
        _ => splat(1.0 - dst[0]),
    }
}

/// One pixel of a translucent polygon, waiting to be blended in depth order.
#[derive(Clone, Copy, Debug)]
struct Fragment {
    at: u32,
    z: f32,
    rgba: [f32; 4],
    src_code: u8,
    dst_code: u8,
}

/// A band of whole rows of the picture, drawn on its own: a pixel only ever needs its own row, so bands can be
/// drawn at the same time and give the same picture as one pass over all the rows.
/// Buffers a band needs every frame, kept from one frame to the next so that drawing allocates nothing once the
/// sizes have settled (an allocation per band per frame is slow on musl, and its lock is shared by the threads).
#[derive(Clone, Debug, Default)]
struct Scratch {
    fragments: Vec<Fragment>,
    start: Vec<u32>,
    next: Vec<u32>,
    order: Vec<u32>,
    volume_bit: Vec<bool>,
    result: Vec<bool>,
    covered: Vec<u32>,
}

struct Band<'a> {
    y0: usize,
    rows: usize,
    width: usize,
    color: &'a mut [f32],
    depth: &'a mut [f32],
    shadable: &'a mut [u8],
    scratch: Scratch,
    palette: &'a [[f32; 4]],
    /// Triangles that got past culling (the same in every band) and pixels written here.
    triangles: u64,
    pixels: u64,
    debug_pixel: Option<(i32, i32)>,
    debug_row: Option<(i32, i32, i32)>,
    log: Vec<String>,
    /// Register values every triangle needs, read once per render (a register lookup is a hash lookup).
    alpha_ref: f32,
    presorted: bool,
    text_control: u32,
}

impl Pvr {
    /// Draws every strip the tile accelerator holds into the frame buffer in `vram`.
    pub fn render(&mut self, vram: &mut [u8], holly: &Holly, strips: &[Vec<Strip>; 5], volumes: &[Volume]) {
        let x_max = (holly.reg(FB_X_CLIP) >> 16 & 0x7FF) as usize;
        let y_max = (holly.reg(FB_Y_CLIP) >> 16 & 0x3FF) as usize;
        let (width, height) = ((x_max + 1).min(MAX_WIDTH), (y_max + 1).min(MAX_HEIGHT));
        self.width = width;
        self.height = height;
        self.debug_log.clear();
        *self.targets.entry((holly.reg(FB_W_SOF1), width, height, holly.reg(FB_W_CTRL) & 7)).or_default() += 1;
        self.triangles = 0;
        self.pixels = 0;
        self.addr_words.clear();
        let (bg, depth) = background(vram, holly);
        self.color.clear();
        self.color.resize(width * height * 4, 0.0);
        for p in self.color.chunks_exact_mut(4) {
            p.copy_from_slice(&bg);
        }
        self.depth.clear();
        self.depth.resize(width * height, depth);
        self.shadable.clear();
        self.shadable.resize(width * height, 0);
        let mut palette = std::mem::take(&mut self.palette_buf);
        palette.clear();
        palette.extend((0..1024).map(|i| palette_color(holly, i)));
        self.debug_pass(vram, holly, &palette, strips);
        {
            let vram_ro: &[u8] = vram;
            let threads = self.threads.max(1);
            // One band for the whole picture, or several small ones for the threads to take in turn.
            let band_rows = if threads == 1 { height } else { (height / (threads * 2)).max(8) };
            let (skip, debug_pixel, debug_row) = (self.skip_lists, self.debug_pixel, self.debug_row);
            let mut bands: Vec<Band> = Vec::new();
            let (mut color, mut depth, mut shadable) = (&mut self.color[..], &mut self.depth[..], &mut self.shadable[..]);
            let mut y0 = 0;
            while y0 < height {
                let rows = band_rows.min(height - y0);
                let (c, rest_c) = color.split_at_mut(rows * width * 4);
                let (d, rest_d) = depth.split_at_mut(rows * width);
                let (sh, rest_s) = shadable.split_at_mut(rows * width);
                (color, depth, shadable) = (rest_c, rest_d, rest_s);
                if self.scratch.len() <= bands.len() {
                    self.scratch.push(Scratch::default());
                }
                bands.push(Band {
                    y0,
                    rows,
                    width,
                    color: c,
                    depth: d,
                    shadable: sh,
                    scratch: std::mem::take(&mut self.scratch[bands.len()]),
                    palette: &palette,
                    triangles: 0,
                    pixels: 0,
                    debug_pixel,
                    debug_row,
                    log: Vec::new(),
                    alpha_ref: holly.reg(PT_ALPHA_REF) as f32 / 255.0,
                    presorted: holly.reg(ISP_FEED_CFG) & 1 == 1,
                    text_control: holly.reg(0x005F_80E4),
                });
                y0 += rows;
            }
            let done = if threads == 1 || bands.len() == 1 {
                for b in &mut bands {
                    b.run(vram_ro, holly, strips, volumes, skip);
                }
                bands
            } else {
                let queue = std::sync::Mutex::new(bands);
                let finished = std::sync::Mutex::new(Vec::new());
                std::thread::scope(|scope| {
                    for _ in 0..threads {
                        scope.spawn(|| {
                            loop {
                                let next = queue.lock().unwrap().pop();
                                let Some(mut band) = next else { break };
                                band.run(vram_ro, holly, strips, volumes, skip);
                                finished.lock().unwrap().push(band);
                            }
                        });
                    }
                });
                let mut done = finished.into_inner().unwrap();
                done.sort_by_key(|b| b.y0);
                done
            };
            self.triangles = done.first().map_or(0, |b| b.triangles);
            self.pixels = done.iter().map(|b| b.pixels).sum();
            for (i, b) in done.into_iter().enumerate() {
                self.debug_log.extend(b.log);
                self.scratch[i] = b.scratch;
            }
        }
        self.palette_buf = palette;
        self.store(vram, holly);
    }

    /// Debugging that looks at the strips and not at pixels, done before the bands start: which texture formats are
    /// used, a texture dump, strips that touch a box.
    fn debug_pass(&mut self, vram: &[u8], holly: &Holly, palette: &[[f32; 4]], strips: &[Vec<Strip>; 5]) {
        if !(self.debug_usage || self.debug_tcw.is_some() || self.debug_box.is_some() || self.debug > 0) {
            return;
        }
        for list in [0usize, 4, 2] {
            if self.skip_lists >> list & 1 == 1 {
                continue;
            }
            for strip in &strips[list] {
                let h = &strip.header;
                let textured = h.pcw >> 3 & 1 == 1;
                if textured {
                    if self.debug_usage {
                        self.addr_words.entry(h.tcw & 0x1F_FFFF).or_default().insert(h.tcw);
                    }
                    if let Some((tcw, path)) = self.debug_tcw.clone()
                        && tcw == h.tcw
                    {
                        let tex = Texture::new(vram, holly.reg(0x005F_80E4), palette, h);
                        // The colour on the left and the alpha, as grey, on the right.
                        let mut out = format!("P6\n{} {}\n255\n", tex.width * 2, tex.height).into_bytes();
                        for y in 0..tex.height {
                            for x in 0..tex.width {
                                let t = tex.texel(x, y);
                                out.extend_from_slice(&[(t[1] * 255.0) as u8, (t[2] * 255.0) as u8, (t[3] * 255.0) as u8]);
                            }
                            for x in 0..tex.width {
                                let a = (tex.texel(x, y)[0] * 255.0) as u8;
                                out.extend_from_slice(&[a, a, a]);
                            }
                        }
                        let _ = std::fs::write(&path, out);
                        eprintln!("wrote texture {:08x} ({}x{}, format {}, vq {}, base {:#x}) to {path}", tcw, tex.width, tex.height, tex.format, tex.vq, tex.base);
                        self.debug_tcw = None;
                    }
                    let key = (h.tcw >> 27 & 7, h.tcw >> 30 & 1 == 1, h.tcw >> 31 & 1 == 1, h.tsp >> 6 & 3, h.isp >> 24 & 1 == 1, h.tcw >> 26 & 1 == 1);
                    if self.debug_usage {
                        *self.usage.entry(key).or_default() += strip.vertices.len() as u64;
                    }
                    if self.debug > 0 && key == (1, true, true, 3, true, false) {
                        self.debug -= 1;
                        eprintln!("strip pcw {:08x} isp {:08x} tsp {:08x} tcw {:08x} face {:?}", h.pcw, h.isp, h.tsp, h.tcw, h.face);
                        for v in strip.vertices.iter().take(3) {
                            eprintln!("   {v:?}");
                        }
                    }
                }
                let v = &strip.vertices;
                if let Some((b, left)) = self.debug_box
                    && left > 0
                {
                    let (x0, x1) = (v.iter().map(|p| p.x).fold(f32::MAX, f32::min), v.iter().map(|p| p.x).fold(f32::MIN, f32::max));
                    let (y0, y1) = (v.iter().map(|p| p.y).fold(f32::MAX, f32::min), v.iter().map(|p| p.y).fold(f32::MIN, f32::max));
                    if x0 < b[2] && x1 > b[0] && y0 < b[3] && y1 > b[1] && (x1 - x0) < 400.0 {
                        self.debug_box = Some((b, left - 1));
                        eprintln!("list {list} pcw {:08x} isp {:08x} tsp {:08x} tcw {:08x}: box {x0:.0},{y0:.0} - {x1:.0},{y1:.0}, {} vertices, sprite {}", h.pcw, h.isp, h.tsp, h.tcw, v.len(), strip.sprite);
                    }
                }
            }
        }
    }

    /// Base in the 32-bit VRAM window, row pitch, active bytes per row and row count.
    pub(crate) fn framebuffer_layout(holly: &Holly) -> (usize, usize, usize, usize) {
        let base = (holly.reg(FB_W_SOF1) & 0x7F_FFFF) as usize;
        let stride = (holly.reg(FB_W_LINESTRIDE) & 0x1FF) as usize * 8;
        let width = ((holly.reg(FB_X_CLIP) >> 16 & 0x7FF) as usize + 1).min(MAX_WIDTH);
        let height = ((holly.reg(FB_Y_CLIP) >> 16 & 0x3FF) as usize + 1).min(MAX_HEIGHT);
        let bytes = match holly.reg(FB_W_CTRL) & 7 {
            0..=3 => 2,
            4 => 3,
            _ => 4,
        };
        (base, stride, width * bytes, height)
    }

    /// Estimate shading work for the asynchronous render-done interrupt.
    /// The ISP resolves opaque visibility before texturing, so overlapping
    /// opaque surfaces cost at most one screen of texture samples. Count
    /// punch-through and translucent layers separately. A triangle's area
    /// is bounded by the part of its bounding box inside the clip rectangle.
    pub fn estimate_pixels(holly: &Holly, strips: &[Vec<Strip>; 5]) -> u64 {
        let clip = |reg, mask| {
            let v = holly.reg(reg);
            ((v & mask) as f32, ((v >> 16 & mask) + 1) as f32)
        };
        let (left, right) = clip(FB_X_CLIP, 0x7ff);
        let (top, bottom) = clip(FB_Y_CLIP, 0x3ff);
        let screen = (right - left).max(0.0) * (bottom - top).max(0.0);
        let mut total = 0.0f32;
        for list in [0usize, 4, 2] {
            for strip in &strips[list] {
                for t in strip.vertices.windows(3) {
                    let (a, b, c) = (&t[0], &t[1], &t[2]);
                    let w = a.x.max(b.x).max(c.x).min(right) - a.x.min(b.x).min(c.x).max(left);
                    let h = a.y.max(b.y).max(c.y).min(bottom) - a.y.min(b.y).min(c.y).max(top);
                    let area = ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).abs() * 0.5;
                    total += area.min(w.max(0.0) * h.max(0.0));
                }
            }
            if list == 0 {
                total = total.min(screen);
            }
        }
        total as u64
    }

    /// Writes the drawn picture into the frame buffer in the format FB_W_CTRL names.
    fn store(&self, vram: &mut [u8], holly: &Holly) {
        let ctrl = holly.reg(FB_W_CTRL);
        let format = ctrl & 7;
        let base = (holly.reg(FB_W_SOF1) & 0x7F_FFFF) as usize;
        let stride = (holly.reg(FB_W_LINESTRIDE) & 0x1FF) as usize * 8;
        let threshold = (ctrl >> 8 & 0xFF) as f32 / 255.0;
        let mask = vram.len() - 1;
        for y in 0..self.height {
            let row = base + y * stride;
            for x in 0..self.width {
                let c = &self.color[(y * self.width + x) * 4..][..4];
                let q = |v: f32, bits: u32| ((v.clamp(0.0, 1.0) * ((1 << bits) - 1) as f32) + 0.5) as u32;
                let (a, r, g, b) = (c[0], c[1], c[2], c[3]);
                // The frame buffer is addressed in the 32-bit view of video RAM: consecutive words alternate banks.
                match format {
                    0..=3 => {
                        let word = match format {
                            0 => q(r, 5) << 10 | q(g, 5) << 5 | q(b, 5),
                            1 => q(r, 5) << 11 | q(g, 6) << 5 | q(b, 5),
                            2 => q(a, 4) << 12 | q(r, 4) << 8 | q(g, 4) << 4 | q(b, 4),
                            _ => ((a >= threshold) as u32) << 15 | q(r, 5) << 10 | q(g, 5) << 5 | q(b, 5),
                        };
                        let at = row + 2 * x;
                        vram[vram32(at as u32) & mask] = word as u8;
                        vram[vram32(at as u32 + 1) & mask] = (word >> 8) as u8;
                    }
                    _ => {
                        let word = q(a, 8) << 24 | q(r, 8) << 16 | q(g, 8) << 8 | q(b, 8);
                        let (at, bytes) = if format == 4 { (row + 3 * x, 3) } else { (row + 4 * x, 4) };
                        for k in 0..bytes {
                            vram[vram32((at + k) as u32) & mask] = (word >> (8 * k)) as u8;
                        }
                    }
                }
            }
        }
    }

    /// The picture the video registers point at: the frame buffer, as the video encoder reads it.
    pub fn scan_out(vram: &[u8], holly: &Holly) -> Picture {
        let mut pixels = Vec::new();
        let (width, height) = Self::scan(vram, holly, &mut pixels, |pixel| pixel, |word| {
            0xff00_0000 | ((word >> 11) * 255 / 31) << 16 | ((word >> 5 & 63) * 255 / 63) << 8 | (word & 31) * 255 / 31
        });
        Picture { width, height, pixels }
    }

    /// Scan into the game host's reusable buffer without an intermediate ARGB picture.
    pub(crate) fn scan_rgb565(vram: &[u8], holly: &Holly, pixels: &mut Vec<u16>) -> Option<(usize, usize)> {
        if holly.reg(FB_R_SIZE) == 0 {
            return None;
        }
        Some(Self::scan(vram, holly, pixels,
            |p| ((p >> 8 & 0xf800) | (p >> 5 & 0x7e0) | (p >> 3 & 31)) as u16,
            |word| word as u16,
        ))
    }

    fn scan<T>(
        vram: &[u8], holly: &Holly, pixels: &mut Vec<T>,
        argb: impl Fn(u32) -> T, rgb565: impl Fn(u32) -> T,
    ) -> (usize, usize) {
        let ctrl = holly.reg(FB_R_CTRL);
        let size = holly.reg(FB_R_SIZE);
        let format = ctrl >> 2 & 3;
        let (words, lines, modulus) = ((size & 0x3FF) as usize + 1, (size >> 10 & 0x3FF) as usize + 1, (size >> 20 & 0x3FF) as usize);
        let bytes_per_pixel = if format >= 3 { 4 } else if format == 2 { 3 } else { 2 };
        let width = words * 4 / bytes_per_pixel;
        let (width, height) = (width.min(MAX_WIDTH), lines.min(MAX_HEIGHT));
        let base = (holly.reg(FB_R_SOF1) & 0x7F_FFFF) as usize;
        // A modulus of 1 means the next line follows at once; more skips that many words less one.
        let stride = (words + modulus.saturating_sub(1)) * 4;
        let mask = vram.len() - 1;
        let byte = |a: usize| vram[vram32(a as u32) & mask] as u32;
        pixels.clear();
        pixels.reserve(width * height);
        for y in 0..height {
            let row = base + y * stride;
            for x in 0..width {
                let at = row + x * bytes_per_pixel;
                pixels.push(match format {
                    0 => {
                        let w = byte(at) | byte(at + 1) << 8;
                        let e = |v: u32| (v & 31) * 255 / 31;
                        argb(0xff00_0000 | e(w >> 10) << 16 | e(w >> 5) << 8 | e(w))
                    }
                    // Games normally display RGB565. The host can take the
                    // original word without expanding and repacking it.
                    1 => rgb565(byte(at) | byte(at + 1) << 8),
                    _ => argb(0xff00_0000 | byte(at + 2) << 16 | byte(at + 1) << 8 | byte(at)),
                });
            }
        }
        (width, height)
    }
}

/// The background plane's colour (the first vertex's) and its depth.
fn background(vram: &[u8], holly: &Holly) -> ([f32; 4], f32) {
    let tag = holly.reg(ISP_BACKGND_T);
    let skip = (tag >> 24 & 7) as usize;
    let at = (holly.reg(PARAM_BASE) & 0xF0_0000) as usize + ((tag >> 3 & 0x1F_FFFF) as usize) * 4;
    let word = |i: usize| {
        let a = (at + 4 * i) & (vram.len() - 1);
        u32::from_le_bytes(vram[a..a + 4].try_into().unwrap())
    };
    // Three header words, then vertices of x, y, z and `skip` more words, the colour being the last.
    let color = word(3 + 3 + skip - 1);
    let argb = [(color >> 24) as f32 / 255.0, (color >> 16 & 255) as f32 / 255.0, (color >> 8 & 255) as f32 / 255.0, (color & 255) as f32 / 255.0];
    (argb, f32::from_bits(holly.reg(ISP_BACKGND_D)))
}

/// Whether a triangle gets past the degenerate and culling tests: 2 drops one winding and 3 the other, 1 drops what is
/// too small to see.
fn passes_culling(h: &Header, a: &Vertex, b: &Vertex, c: &Vertex) -> bool {
    let area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
    if area == 0.0 || !area.is_finite() {
        return false;
    }
    match h.isp >> 27 & 3 {
        1 if area.abs() < 1.0 => false,
        2 if area < 0.0 => false,
        3 if area > 0.0 => false,
        _ => true,
    }
}

impl Band<'_> {
    /// Draws the whole of every list in turn, the shadows going down between the opaque and the translucent one.
    fn run(&mut self, vram: &[u8], holly: &Holly, strips: &[Vec<Strip>; 5], volumes: &[Volume], skip_lists: u8) {
        for list in [0usize, 4, 2] {
            if list == 2 {
                // The shadows are known once the opaque and punch-through polygons are down, and darken those
                // before anything translucent goes over them.
                self.shadows(volumes, holly);
            }
            if skip_lists >> list & 1 == 1 {
                continue;
            }
            for strip in &strips[list] {
                self.strip(vram, holly, strip, list);
            }
            self.composite();
        }
    }

    /// The modifier volumes of the opaque list, as the chip counts them (and Flycast's stencil version of it): every
    /// triangle fragment nearer than the surface drawn at its pixel toggles a "volume" bit (a header that is not the
    /// last of its volume and has an instruction other than "normal" sets it instead: an open volume or a quad). A
    /// header with the instruction "inside last polygon" or "outside last polygon" ends a group: over every pixel
    /// the group's triangles cover, the volume bit is folded into the result (inside: result |= volume; outside:
    /// result &= !volume) and cleared. A pixel whose result is set and whose polygon has the shadow bit is darkened
    /// by FPU_SHAD_SCALE.
    fn shadows(&mut self, volumes: &[Volume], holly: &Holly) {
        if volumes.is_empty() {
            return;
        }
        let (width, top, bottom) = (self.width as i32, self.y0 as i32, (self.y0 + self.rows) as i32 - 1);
        let y0 = self.y0;
        let scale = (holly.reg(FPU_SHAD_SCALE) & 0xFF) as f32 / 256.0;
        let n = self.width * self.rows;
        let mut volume_bit = std::mem::take(&mut self.scratch.volume_bit);
        let mut result = std::mem::take(&mut self.scratch.result);
        for v in [&mut volume_bit, &mut result] {
            v.clear();
            v.resize(n, false);
        }
        // Calls `f(pixel, z)` for every pixel the triangle covers.
        #[inline(always)]
        fn cover<F: FnMut(usize, f32)>(t: &[[f32; 3]; 3], (width, top, bottom, y0): (i32, i32, i32, usize), mut f: F) {
            let [a, b, c] = t;
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
            if area == 0.0 || !area.is_finite() {
                return;
            }
            let inv_area = 1.0 / area;
            let min_x = (a[0].min(b[0]).min(c[0]).floor() as i32).max(0);
            let max_x = (a[0].max(b[0]).max(c[0]).ceil() as i32).min(width - 1);
            let min_y = (a[1].min(b[1]).min(c[1]).floor() as i32).max(top);
            let max_y = (a[1].max(b[1]).max(c[1]).ceil() as i32).min(bottom);
            for y in min_y..=max_y {
                for x in min_x..=max_x {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let w0 = ((b[0] - px) * (c[1] - py) - (c[0] - px) * (b[1] - py)) * inv_area;
                    let w1 = ((c[0] - px) * (a[1] - py) - (a[0] - px) * (c[1] - py)) * inv_area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    f((y as usize - y0) * width as usize + x as usize, w0 * a[2] + w1 * b[2] + w2 * c[2]);
                }
            }
        }
        let frame = (width, top, bottom, y0);
        // The pixels the triangles of the group being gathered cover, for the folding at its end.
        let mut covered = std::mem::take(&mut self.scratch.covered);
        covered.clear();
        for volume in volumes.iter() {
            let instruction = volume.isp >> 29;
            let open = !volume.last && instruction > 0;
            let depth = &self.depth;
            for t in &volume.triangles {
                cover(t, frame, |at, z| {
                    covered.push(at as u32);
                    if z > depth[at] {
                        volume_bit[at] = if open { true } else { !volume_bit[at] };
                    }
                });
            }
            if instruction == 1 || instruction == 2 {
                // Over every pixel the group's triangles cover (folding twice does no harm).
                for &at in &covered {
                    let at = at as usize;
                    result[at] = if instruction == 1 { result[at] | volume_bit[at] } else { result[at] & !volume_bit[at] };
                    volume_bit[at] = false;
                }
                covered.clear();
            }
        }
        self.scratch.covered = covered;
        for (at, &dark) in result.iter().enumerate() {
            if dark && self.shadable[at] != 0 {
                for k in 1..4 {
                    self.color[at * 4 + k] *= scale;
                }
            }
        }
        self.scratch.volume_bit = volume_bit;
        self.scratch.result = result;
    }

    /// Blends the translucent fragments of the list: at each pixel from the farthest to the nearest (1/w is
    /// larger the nearer), those at the same depth in the order they were sent.
    fn composite(&mut self) {
        let pixels = self.width * self.rows;
        let n = self.scratch.fragments.len();
        if n == 0 {
            return;
        }
        // A counting sort by pixel keeps the order of arrival inside each pixel's run.
        let mut start = std::mem::take(&mut self.scratch.start);
        let mut next = std::mem::take(&mut self.scratch.next);
        let mut order = std::mem::take(&mut self.scratch.order);
        let fragments = std::mem::take(&mut self.scratch.fragments);
        start.clear();
        start.resize(pixels + 1, 0);
        for f in &fragments {
            start[f.at as usize + 1] += 1;
        }
        for i in 0..pixels {
            start[i + 1] += start[i];
        }
        next.clear();
        next.extend_from_slice(&start);
        order.clear();
        order.resize(n, 0);
        for (i, f) in fragments.iter().enumerate() {
            order[next[f.at as usize] as usize] = i as u32;
            next[f.at as usize] += 1;
        }
        for at in 0..pixels {
            let run = &mut order[start[at] as usize..start[at + 1] as usize];
            if run.len() > 1 {
                run.sort_by(|&a, &b| fragments[a as usize].z.total_cmp(&fragments[b as usize].z));
            }
            for &i in run.iter() {
                let f = &fragments[i as usize];
                let dst = [self.color[at * 4], self.color[at * 4 + 1], self.color[at * 4 + 2], self.color[at * 4 + 3]];
                let (sf, df) = (factor(f.src_code as u32, f.rgba, dst, true), factor(f.dst_code as u32, f.rgba, dst, false));
                let out = [0, 1, 2, 3].map(|k| (f.rgba[k] * sf[k] + dst[k] * df[k]).clamp(0.0, 1.0));
                self.color[at * 4..at * 4 + 4].copy_from_slice(&out);
            }
        }
        self.scratch.fragments = fragments;
        self.scratch.fragments.clear();
        self.scratch.start = start;
        self.scratch.next = next;
        self.scratch.order = order;
    }

    fn strip(&mut self, vram: &[u8], holly: &Holly, strip: &Strip, list: usize) {
        let h = &strip.header;
        let v = &strip.vertices;
        // A strip whose vertices all lie above or below the band draws nothing here; its triangles are still counted.
        let (top, bottom) = (self.y0 as f32 - 1.0, (self.y0 + self.rows) as f32 + 1.0);
        let (low, high) = v.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.y), hi.max(p.y)));
        let finite = v.iter().all(|p| p.y.is_finite());
        if finite && (high < top || low > bottom) {
            for i in 0..v.len().saturating_sub(2) {
                let (a, b, c) = if i % 2 == 0 { (&v[i], &v[i + 1], &v[i + 2]) } else { (&v[i + 1], &v[i], &v[i + 2]) };
                if passes_culling(h, a, b, c) {
                    self.triangles += 1;
                }
            }
            return;
        }
        let textured = h.pcw >> 3 & 1 == 1;
        let texture = textured.then(|| Texture::new(vram, self.text_control, self.palette, h));
        for i in 0..v.len().saturating_sub(2) {
            let (a, b, c) = if i % 2 == 0 { (&v[i], &v[i + 1], &v[i + 2]) } else { (&v[i + 1], &v[i], &v[i + 2]) };
            self.triangle(holly, h, texture.as_ref(), list, [a, b, c]);
        }
    }

    fn triangle(&mut self, _holly: &Holly, h: &Header, texture: Option<&Texture>, list: usize, t: [&Vertex; 3]) {
        let [a, b, c] = t;
        if !passes_culling(h, a, b, c) {
            return;
        }
        let area = (b.x - a.x) * (c.y - a.y) - (c.x - a.x) * (b.y - a.y);
        self.triangles += 1;
        let w = self.width as i32;
        let (band_top, band_bottom) = (self.y0 as i32, (self.y0 + self.rows) as i32 - 1);
        let min_x = (a.x.min(b.x).min(c.x).floor() as i32).max(0);
        let max_x = (a.x.max(b.x).max(c.x).ceil() as i32).min(w - 1);
        let min_y = (a.y.min(b.y).min(c.y).floor() as i32).max(band_top);
        let max_y = (a.y.max(b.y).max(c.y).ceil() as i32).min(band_bottom);
        let (depth_mode, z_write) = (h.isp >> 29, h.isp >> 26 & 1 == 0);
        let gouraud = h.isp >> 23 & 1 == 1;
        let offset_on = h.isp >> 24 & 1 == 1;
        let (src_code, dst_code) = (h.tsp >> 29, h.tsp >> 26 & 7);
        let use_alpha = h.tsp >> 20 & 1 == 1;
        let ignore_tex_alpha = h.tsp >> 19 & 1 == 1;
        let shading = h.tsp >> 6 & 3;
        let alpha_ref = self.alpha_ref;
        let translucent = list == 2;
        // Translucent polygons the chip sorts are tested against what the opaque ones left and blended later.
        let sorted = translucent && !self.presorted;
        let clip = (h.clip_mode >= 2).then_some((h.clip[0] as i32 * 32, h.clip[1] as i32 * 32, h.clip[2] as i32 * 32 + 31, h.clip[3] as i32 * 32 + 31));
        let inv_area = 1.0 / area;
        let debugging = self.debug_row.is_some() || self.debug_pixel.is_some();
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                if let Some((x0, y0, x1, y1)) = clip {
                    let inside = x >= x0 && x <= x1 && y >= y0 && y <= y1;
                    if inside != (h.clip_mode == 2) {
                        continue;
                    }
                }
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = ((b.x - px) * (c.y - py) - (c.x - px) * (b.y - py)) * inv_area;
                let w1 = ((c.x - px) * (a.y - py) - (a.x - px) * (c.y - py)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                // Inside the triangle, the edges belonging to it (a pixel on a shared edge is drawn once).
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = w0 * a.z + w1 * b.z + w2 * c.z;
                let at = (y as usize - self.y0) * self.width + x as usize;
                if if sorted { z < self.depth[at] } else { !compare(depth_mode, z, self.depth[at]) } {
                    if debugging
                        && let Some((x0, x1, row)) = self.debug_row
                        && y == row
                        && (x0..=x1).contains(&x)
                    {
                        self.log.push(format!("{x} list {list} tcw {:08x} isp {:08x} REJECTED by depth: z {z} against {}", h.tcw, h.isp, self.depth[at]));
                    }
                    continue;
                }
                // Colour: Gouraud across the triangle, or the last vertex's for flat shading.
                let (base, offset) = if gouraud {
                    let mix = |f: fn(&Vertex) -> [f32; 4]| {
                        let (ca, cb, cc) = (f(a), f(b), f(c));
                        [0, 1, 2, 3].map(|k| w0 * ca[k] + w1 * cb[k] + w2 * cc[k])
                    };
                    (mix(|v| v.base), if offset_on { mix(|v| v.offset) } else { [0.0; 4] })
                } else {
                    (c.base, c.offset)
                };
                // "Use alpha" clear means the polygon's own colour has no alpha (it counts as 1); the texture's alpha
                // still goes through the shading instruction, which is how a tree's billboard gets its shape.
                let mut base = base;
                if !use_alpha {
                    base[0] = 1.0;
                }
                let mut rgba = base;
                let mut debug_uv = (0.0f32, 0.0f32);
                if let Some(tex) = texture {
                    // Perspective correction: u and v divided by w are what is linear on the screen.
                    let wsum = z;
                    let (u, v) = if wsum != 0.0 {
                        ((w0 * a.u * a.z + w1 * b.u * b.z + w2 * c.u * c.z) / wsum, (w0 * a.v * a.z + w1 * b.v * b.z + w2 * c.v * c.z) / wsum)
                    } else {
                        (a.u, a.v)
                    };
                    debug_uv = (u, v);
                    let mut t = tex.sample(u, v);
                    if ignore_tex_alpha {
                        t[0] = 1.0;
                    }
                    rgba = match shading {
                        0 => [t[0], t[1], t[2], t[3]],
                        1 => [t[0], t[1] * base[1], t[2] * base[2], t[3] * base[3]],
                        2 => [base[0], t[1] * t[0] + base[1] * (1.0 - t[0]), t[2] * t[0] + base[2] * (1.0 - t[0]), t[3] * t[0] + base[3] * (1.0 - t[0])],
                        _ => [t[0] * base[0], t[1] * base[1], t[2] * base[2], t[3] * base[3]],
                    };
                }
                if offset_on {
                    for k in 1..4 {
                        rgba[k] += offset[k];
                    }
                }
                // The punch-through test sees the alpha the texture and the shading made.
                if list == 4 && rgba[0] < alpha_ref {
                    continue;
                }
                if sorted {
                    self.scratch.fragments.push(Fragment { at: at as u32, z, rgba, src_code: src_code as u8, dst_code: dst_code as u8 });
                    self.pixels += 1;
                    if debugging
                        && let Some((x0, x1, row)) = self.debug_row
                        && y == row
                        && (x0..=x1).contains(&x)
                    {
                        self.log.push(format!("{x} list {list} pcw {:08x} isp {:08x} tsp {:08x} tcw {:08x} uv ({:.3},{:.3}) z {z} base {:.2?} rgba {:.2?}", h.pcw, h.isp, h.tsp, h.tcw, debug_uv.0, debug_uv.1, base, rgba));
                    }
                    continue;
                }
                let dst = [self.color[at * 4], self.color[at * 4 + 1], self.color[at * 4 + 2], self.color[at * 4 + 3]];
                let out = if translucent {
                    let (sf, df) = (factor(src_code, rgba, dst, true), factor(dst_code, rgba, dst, false));
                    [0, 1, 2, 3].map(|k| (rgba[k] * sf[k] + dst[k] * df[k]).clamp(0.0, 1.0))
                } else {
                    [1.0, rgba[1].clamp(0.0, 1.0), rgba[2].clamp(0.0, 1.0), rgba[3].clamp(0.0, 1.0)]
                };
                self.color[at * 4..at * 4 + 4].copy_from_slice(&out);
                if !translucent {
                    self.shadable[at] = (h.pcw >> 7 & 1) as u8;
                }
                if z_write {
                    self.depth[at] = z;
                }
                self.pixels += 1;
                if debugging
                    && let Some((x0, x1, row)) = self.debug_row
                    && y == row
                    && (x0..=x1).contains(&x)
                {
                    self.log.push(format!("{x} list {list} tcw {:08x} uv ({:.3},{:.3}) base {:.2?} rgba {:.2?}", h.tcw, debug_uv.0, debug_uv.1, base, rgba));
                }
                if debugging && self.debug_pixel == Some((x, y)) {
                    eprintln!("pixel {x},{y} <- list {list} pcw {:08x} isp {:08x} tsp {:08x} tcw {:08x} uv {:?} base {:?} rgba {:?} -> {:?}", h.pcw, h.isp, h.tsp, h.tcw, debug_uv, base, rgba, out);
                }
            }
        }
    }
}
