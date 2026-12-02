//! Pictures (game screenshots, console art) in one texture, the image atlas,
//! so all the pictures of a layer take one draw call. Pictures are uploaded
//! at the size they are shown, so the GPU samples them 1:1 and needs no
//! mipmaps; scaling happens on the CPU, off the frame loop.
//!
//! Each picture has a gutter of copies of its edge pixels, so linear
//! filtering and the antialiased rounded corners, which sample just outside
//! it, never pick up a neighbour.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use glow::HasContext;

const SIZE: u32 = 2048;
const GUTTER: u32 = 2;
/// Room at the atlas's foot for the largest pictures (the Library's console
/// art, 860 x 573, the setup screens' illustrations): two slots side by
/// side, each taken by one such picture at a time, over the one before. A
/// walk through the consoles filled the shelves with their art and emptied
/// the atlas every few consoles.
pub const SLOTS: usize = 2;
const SLOT_W: u32 = SIZE / SLOTS as u32;
const SLOT_H: u32 = 584;
/// The shelves end where the slots start.
const SHELVES: u32 = SIZE - SLOT_H;

/// A picture in the atlas.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    /// Its region of the atlas, in texture coordinates.
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    /// Its size in pixels.
    pub w: u32,
    pub h: u32,
    /// No transparent pixels: drawn with blending off.
    pub opaque: bool,
}

impl Image {
    /// The texture coordinates at a fraction (fx, fy) across the picture.
    pub fn uv(&self, fx: f32, fy: f32) -> (f32, f32) {
        (self.u0 + (self.u1 - self.u0) * fx, self.v0 + (self.v1 - self.v0) * fy)
    }

    /// The part of the picture from fractions (fx0, fy0) to (fx1, fy1) of
    /// its width and height.
    pub fn crop(self, fx0: f32, fy0: f32, fx1: f32, fy1: f32) -> Image {
        let (u0, v0) = self.uv(fx0, fy0);
        let (u1, v1) = self.uv(fx1, fy1);
        let w = (self.w as f32 * (fx1 - fx0)).round() as u32;
        let h = (self.h as f32 * (fy1 - fy0)).round() as u32;
        Image { u0, v0, u1, v1, w, h, ..self }
    }
}

/// A row of pictures in the atlas: where it starts, how tall it is, and the
/// spans its pictures take (from x to x, in order).
#[derive(Clone, Debug)]
struct Shelf {
    y: u32,
    h: u32,
    spans: Vec<(u32, u32)>,
}

impl Shelf {
    /// Where along it a picture w wide fits, at the first gap.
    fn gap(&self, w: u32) -> Option<u32> {
        let mut x = 0;
        for &(from, to) in &self.spans {
            if from - x >= w {
                return Some(x);
            }
            x = to;
        }
        (SIZE - x >= w).then_some(x)
    }
}

/// The pictures' rows, top down: under the last one the room is free.
#[derive(Default)]
struct Shelves(Vec<Shelf>);

impl Shelves {
    /// Where a picture pw x ph (with its gutter) goes: on a shelf about as
    /// tall as it with room left, else on a new one, else on any it fits (an
    /// empty one taller than it is cut to its height). Shelves are made in
    /// steps of 8 px, for pictures a pixel or two apart to share them. None
    /// when it fits on none.
    fn place(&mut self, pw: u32, ph: u32) -> Option<(u32, u32)> {
        let top = self.0.last().map_or(0, |s| s.y + s.h);
        let height = ph.next_multiple_of(8).min((SHELVES - top).max(ph));
        let fits = |s: &Shelf| s.h >= ph && s.gap(pw).is_some();
        let close = |s: &Shelf| fits(s) && (s.spans.is_empty() || s.h <= height + ph / 4);
        let lowest = |ok: &dyn Fn(&Shelf) -> bool| {
            let shelves = self.0.iter().enumerate().filter(|(_, s)| ok(s));
            shelves.min_by_key(|(_, s)| (s.h, s.spans.is_empty())).map(|(i, _)| i)
        };
        let i = match lowest(&close) {
            Some(i) => i,
            None if pw <= SIZE && top + height <= SHELVES => {
                self.0.push(Shelf { y: top, h: height, spans: Vec::new() });
                self.0.len() - 1
            }
            None => lowest(&fits)?,
        };
        let shelf = &mut self.0[i];
        if shelf.spans.is_empty() && shelf.h > height {
            let rest = Shelf { y: shelf.y + height, h: shelf.h - height, spans: Vec::new() };
            shelf.h = height;
            self.0.insert(i + 1, rest);
        }
        let shelf = &mut self.0[i];
        let x = shelf.gap(pw)?;
        let at = shelf.spans.partition_point(|&(from, _)| from < x);
        shelf.spans.insert(at, (x, x + pw));
        Some((x, shelf.y))
    }

    /// The shelf at a row (None: under them, in a slot).
    fn at(&self, y: u32) -> Option<usize> {
        self.0.iter().position(|s| s.y <= y && y < s.y + s.h)
    }

    /// Gives the room of the picture placed at (x, y) back.
    fn release(&mut self, x: u32, y: u32) {
        if let Some(i) = self.at(y) {
            self.0[i].spans.retain(|&(from, _)| from != x);
        }
    }

    /// Empty neighbouring shelves become one, and the room under the last
    /// one in use is free again.
    fn tidy(&mut self) {
        let mut shelves: Vec<Shelf> = Vec::new();
        for shelf in self.0.drain(..) {
            match shelves.last_mut() {
                Some(last) if last.spans.is_empty() && shelf.spans.is_empty() => last.h += shelf.h,
                _ => shelves.push(shelf),
            }
        }
        if shelves.last().is_some_and(|s| s.spans.is_empty()) {
            shelves.pop();
        }
        self.0 = shelves;
    }
}

pub struct Images {
    texture: glow::Texture,
    rgb565: bool,
    shelves: Shelves,
}

impl Images {
    /// An empty atlas on texture unit 1, in RGBA, or in RGB565 (half the
    /// memory and bandwidth, opaque pictures only); filtered linearly, or
    /// with nearest for crisp pixels when magnified.
    pub fn new(gl: &glow::Context, rgb565: bool, nearest: bool) -> Result<Images, String> {
        let filter = if nearest { glow::NEAREST } else { glow::LINEAR };
        let (format, kind) = if rgb565 {
            (glow::RGB, glow::UNSIGNED_SHORT_5_6_5)
        } else {
            (glow::RGBA, glow::UNSIGNED_BYTE)
        };
        unsafe {
            let texture = gl.create_texture()?;
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                format as i32,
                SIZE as i32,
                SIZE as i32,
                0,
                format,
                kind,
                glow::PixelUnpackData::Slice(None),
            );
            for (param, value) in [
                (glow::TEXTURE_MIN_FILTER, filter),
                (glow::TEXTURE_MAG_FILTER, filter),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, param, value as i32);
            }
            gl.active_texture(glow::TEXTURE0);
            Ok(Images { texture, rgb565, shelves: Shelves::default() })
        }
    }

    /// Empties the atlas, slots too: the pictures in it are no longer drawn
    /// from it.
    pub fn reset(&mut self) {
        self.shelves = Shelves::default();
    }

    /// Adds a w x h picture in straight (not premultiplied) RGBA. None when
    /// the atlas is full.
    pub fn add(&mut self, gl: &glow::Context, w: u32, h: u32, rgba: &[u8]) -> Option<Image> {
        self.put(gl, &pad(w, h, rgba).ok()?)
    }

    /// Adds a picture made ready for it (pad) on the shelves (Shelves::place).
    /// None when it fits on none.
    pub fn put(&mut self, gl: &glow::Context, picture: &Padded) -> Option<Image> {
        let (x, y) = self.shelves.place(picture.w + 2 * GUTTER, picture.h + 2 * GUTTER)?;
        Some(self.upload(gl, x, y, picture))
    }

    /// Whether a picture is on the shelves (not in a slot).
    pub fn shelved(&self, image: &Image) -> bool {
        self.shelves.at(corner(image).1).is_some()
    }

    /// Gives a picture's room on its shelf back, for pictures to come; then
    /// tidy, once they are all given back.
    pub fn release(&mut self, image: &Image) {
        let (x, y) = corner(image);
        self.shelves.release(x, y);
    }

    pub fn tidy(&mut self) {
        self.shelves.tidy();
    }

    /// Whether a picture takes a slot rather than room on the shelves: it
    /// fits one, and it would take more than half of one.
    pub fn slotted(picture: &Padded) -> bool {
        let (pw, ph) = (picture.w + 2 * GUTTER, picture.h + 2 * GUTTER);
        pw <= SLOT_W && ph <= SLOT_H && 2 * pw * ph > SLOT_W * SLOT_H
    }

    /// Puts a large picture (Images::slotted) in a slot, over the one in it.
    pub fn put_in_slot(&mut self, gl: &glow::Context, slot: usize, picture: &Padded) -> Image {
        self.upload(gl, slot as u32 * SLOT_W, SHELVES, picture)
    }

    fn upload(&self, gl: &glow::Context, x: u32, y: u32, picture: &Padded) -> Image {
        let Padded { w, h, ref pixels, opaque } = *picture;
        let padded = pixels;
        let (pw, ph) = (w + 2 * GUTTER, h + 2 * GUTTER);
        unsafe {
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            if self.rgb565 {
                let pixels: Vec<u16> = padded
                    .iter()
                    .map(|&[r, g, b, _]| (u16::from(r) >> 3) << 11 | (u16::from(g) >> 2) << 5 | u16::from(b) >> 3)
                    .collect();
                let bytes = std::slice::from_raw_parts(pixels.as_ptr().cast(), pixels.len() * 2);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    x as i32,
                    y as i32,
                    pw as i32,
                    ph as i32,
                    glow::RGB,
                    glow::UNSIGNED_SHORT_5_6_5,
                    glow::PixelUnpackData::Slice(Some(bytes)),
                );
            } else {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    x as i32,
                    y as i32,
                    pw as i32,
                    ph as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(padded.as_flattened())),
                );
            }
            gl.active_texture(glow::TEXTURE0);
        }

        let s = SIZE as f32;
        let (x0, y0) = ((x + GUTTER) as f32, (y + GUTTER) as f32);
        Image {
            u0: x0 / s,
            v0: y0 / s,
            u1: (x0 + w as f32) / s,
            v1: (y0 + h as f32) / s,
            w,
            h,
            opaque: opaque || self.rgb565,
        }
    }
}

/// Where a picture's room in the atlas starts: its gutter's top left.
fn corner(image: &Image) -> (u32, u32) {
    let at = |t: f32| ((t * SIZE as f32).round() as u32).saturating_sub(GUTTER);
    (at(image.u0), at(image.v0))
}

/// A picture ready for the atlas: premultiplied, with its gutter (its edge
/// pixels repeated outwards), and whether it is opaque. Made off the frame
/// loop, on the threads that decode, so the loop only uploads it.
pub struct Padded {
    pub w: u32,
    pub h: u32,
    pub pixels: Vec<[u8; 4]>,
    pub opaque: bool,
}

impl Padded {
    /// What it takes in the atlas, in bytes.
    pub fn bytes(&self) -> usize {
        self.pixels.len() * 4
    }
}

/// A w x h picture in straight RGBA, made ready for the atlas. An error for a picture with a side of
/// nothing, or whose pixels are not w x h of them.
pub fn pad(w: u32, h: u32, rgba: &[u8]) -> Result<Padded, String> {
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) * 4 != rgba.len() as u64 {
        return Err(format!("a picture {w} x {h} with {} bytes", rgba.len()));
    }
    let (pw, ph) = (w + 2 * GUTTER, h + 2 * GUTTER);
    let mut opaque = true;
    let mut pixels = Vec::with_capacity(pw as usize * ph as usize);
    for py in 0..ph {
        let sy = py.saturating_sub(GUTTER).min(h - 1) as usize;
        for px in 0..pw {
            let sx = px.saturating_sub(GUTTER).min(w - 1) as usize;
            let i = (sy * w as usize + sx) * 4;
            let [r, g, b, a] = [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]];
            opaque &= a == 255;
            let premultiply = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            pixels.push([premultiply(r), premultiply(g), premultiply(b), a]);
        }
    }
    Ok(Padded { w, h, pixels, opaque })
}

/// The largest picture that is decoded: a side, and all its pixels. Three threads decode at once (ui/paint.rs)
/// on a console with 512 MB and no swap, and a corrupt header or a picture put on the card by hand may claim
/// gigabytes: the dimensions are read first, and a picture over these counts as none. The largest Sol ships is
/// 1080 x 720.
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u64 = 8 << 20;

/// Whether a picture of this size may be decoded: no side of nothing, none too large.
fn allowed(w: u32, h: u32) -> Result<(), &'static str> {
    if w == 0 || h == 0 {
        Err("empty picture")
    } else if w > MAX_SIDE || h > MAX_SIDE || u64::from(w) * u64::from(h) > MAX_PIXELS {
        Err("picture too large")
    } else {
        Ok(())
    }
}

/// A decoded picture: width, height and straight RGBA.
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

impl Pixels {
    /// A picture of w x h pixels, if that is what the bytes are.
    fn new(w: u32, h: u32, rgba: Vec<u8>) -> Result<Pixels, &'static str> {
        allowed(w, h)?;
        if u64::from(w) * u64::from(h) * 4 != rgba.len() as u64 {
            return Err("pixels do not fit the size");
        }
        Ok(Pixels { w, h, rgba })
    }

    /// Decodes a picture: a binary PPM (the game host's frames and saves),
    /// a PNG (box art fetched by sold covers), else WebP.
    pub fn load(path: &Path) -> Result<Pixels, String> {
        match path.extension().and_then(|e| e.to_str()) {
            Some("ppm") => Pixels::load_ppm(path),
            Some("png") => Pixels::load_png(path),
            _ => Pixels::load_webp(path),
        }
    }

    /// A PNG of any kind, as 8-bit RGBA: palettes and grey expanded, 16 bits
    /// cut to 8.
    pub fn load_png(path: &Path) -> Result<Pixels, String> {
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let file = File::open(path).map_err(|e| fail(&e))?;
        // The pixels are not bounded by this, the chunks around them are: what the decoder may keep of a
        // profile or a text, which a corrupt file makes as large as the default 64 MiB a picture.
        let mut decoder = png::Decoder::new_with_limits(BufReader::new(file), png::Limits { bytes: 4 << 20 });
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().map_err(|e| fail(&e))?;
        // The header says how large it is: before a byte of it is made room for.
        let (w, h) = (reader.info().width, reader.info().height);
        allowed(w, h).map_err(|e| fail(&e))?;
        let mut data = vec![0; reader.output_buffer_size().ok_or_else(|| fail(&"too large"))?];
        let info = reader.next_frame(&mut data).map_err(|e| fail(&e))?;
        data.truncate(info.buffer_size());
        let rgba = match info.color_type {
            png::ColorType::Rgba => data,
            png::ColorType::Rgb => data.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => data.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            _ => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        };
        Pixels::new(info.width, info.height, rgba).map_err(|e| fail(&e))
    }

    /// A binary PPM (P6, 8 bits), its header's comments skipped.
    pub fn load_ppm(path: &Path) -> Result<Pixels, String> {
        use std::io::Read;
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        // No more than the largest picture and a long header: what comes after is not read.
        let mut data = Vec::new();
        let file = File::open(path).map_err(|e| fail(&e))?;
        file.take(MAX_PIXELS * 3 + (1 << 16)).read_to_end(&mut data).map_err(|e| fail(&e))?;
        // Four fields (P6, width, height, the largest value), each after
        // white space or a comment line, then one byte of white space.
        let (mut fields, mut at) = (Vec::new(), 0);
        while fields.len() < 4 {
            match data.get(at) {
                Some(b'#') => at += data[at..].iter().position(|&b| b == b'\n').ok_or_else(|| fail(&"bad header"))?,
                Some(b) if b.is_ascii_whitespace() => at += 1,
                Some(_) => {
                    let len = data[at..].iter().position(|b| b.is_ascii_whitespace());
                    let end = at + len.ok_or_else(|| fail(&"bad header"))?;
                    fields.push(std::str::from_utf8(&data[at..end]).map_err(|e| fail(&e))?);
                    at = end;
                }
                None => return Err(fail(&"bad header")),
            }
        }
        let number = |s: &str| s.parse::<u32>().map_err(|e| fail(&e));
        let (w, h) = (number(fields[1])?, number(fields[2])?);
        if fields[0] != "P6" || number(fields[3])? != 255 {
            return Err(fail(&"not an 8-bit binary PPM"));
        }
        allowed(w, h).map_err(|e| fail(&e))?;
        // Bounded by the largest picture, so it neither wraps nor overflows a 32-bit usize.
        let size = (u64::from(w) * u64::from(h) * 3) as usize;
        let rgb = data.get(at + 1..).and_then(|rest| rest.get(..size)).ok_or_else(|| fail(&"short"))?;
        Pixels::new(w, h, rgb.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect()).map_err(|e| fail(&e))
    }

    /// Decodes a WebP file (lossy or lossless, with or without alpha).
    pub fn load_webp(path: &Path) -> Result<Pixels, String> {
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let file = File::open(path).map_err(|e| fail(&e))?;
        let mut decoder = image_webp::WebPDecoder::new(BufReader::new(file)).map_err(|e| fail(&e))?;
        let (w, h) = decoder.dimensions();
        allowed(w, h).map_err(|e| fail(&e))?;
        let size = decoder.output_buffer_size().ok_or_else(|| fail(&"too large"))?;
        let mut data = vec![0; size];
        decoder.read_image(&mut data).map_err(|e| fail(&e))?;
        let rgba = if decoder.has_alpha() {
            data
        } else {
            data.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect()
        };
        Pixels::new(w, h, rgba).map_err(|e| fail(&e))
    }

    /// Shrinks the picture to w x h by averaging the pixels each new one
    /// covers, weighted by alpha, so transparent pixels leave no dark fringe.
    /// Blurred, covering a box of `w` by `h` (no larger than a side of the
    /// picture needs): shrunk to a twentieth of it, box blurred, and grown
    /// back with linear steps, so the atlas's nearest filtering has smooth
    /// colours to magnify. A background of a game's own colours.
    pub fn blurred(self, (w, h): (u32, u32)) -> Pixels {
        let (kx, ky) = (w as f32 / self.w as f32, h as f32 / self.h as f32);
        let k = kx.max(ky);
        let (cw, ch) = ((self.w as f32 * k).round().max(1.0) as u32, (self.h as f32 * k).round().max(1.0) as u32);
        let (tw, th) = (cw.div_ceil(20).clamp(2, self.w), ch.div_ceil(20).clamp(2, self.h));
        let mut tiny = self.shrink(tw, th);
        // Two box blurs of radius 1 each way, edges held.
        let (xs, ys) = (tw as i64 - 1, th as i64 - 1);
        let at = |x: i64, y: i64| ((y.clamp(0, ys) as u32 * tw + x.clamp(0, xs) as u32) * 4) as usize;
        for _ in 0..2 {
            for across in [true, false] {
                let src = tiny.rgba.clone();
                for y in 0..th as i64 {
                    for x in 0..tw as i64 {
                        let near = |d: i64| if across { at(x + d, y) } else { at(x, y + d) };
                        for c in 0..4 {
                            let sum: u32 = (-1..=1).map(|d| u32::from(src[near(d) + c])).sum();
                            tiny.rgba[at(x, y) + c] = ((sum + 1) / 3) as u8;
                        }
                    }
                }
            }
        }
        // Grown back, each pixel the four nearest of the small one mixed by distance.
        let mut rgba = Vec::with_capacity((cw * ch * 4) as usize);
        for y in 0..ch {
            let fy = ((y as f32 + 0.5) * th as f32 / ch as f32 - 0.5).clamp(0.0, th as f32 - 1.0);
            let (y0, ty) = (fy.floor() as i64, fy.fract());
            for x in 0..cw {
                let fx = ((x as f32 + 0.5) * tw as f32 / cw as f32 - 0.5).clamp(0.0, tw as f32 - 1.0);
                let (x0, tx) = (fx.floor() as i64, fx.fract());
                for c in 0..4 {
                    let p = |x: i64, y: i64| f32::from(tiny.rgba[at(x, y) + c]);
                    let top = p(x0, y0) + (p(x0 + 1, y0) - p(x0, y0)) * tx;
                    let bottom = p(x0, y0 + 1) + (p(x0 + 1, y0 + 1) - p(x0, y0 + 1)) * tx;
                    rgba.push((top + (bottom - top) * ty).round() as u8);
                }
            }
        }
        Pixels { w: cw, h: ch, rgba }
    }

    pub fn shrink(self, w: u32, h: u32) -> Pixels {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let span = |i: u32, from: u32, to: u32| (i * from / to, ((i + 1) * from).div_ceil(to).max(i * from / to + 1));
        for y in 0..h {
            let (y0, y1) = span(y, self.h, h);
            for x in 0..w {
                let (x0, x1) = span(x, self.w, w);
                let mut sum = [0u32; 4];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let i = ((sy * self.w + sx) * 4) as usize;
                        let a = u32::from(self.rgba[i + 3]);
                        for (s, &c) in sum.iter_mut().zip(&self.rgba[i..i + 3]) {
                            *s += u32::from(c) * a;
                        }
                        sum[3] += a;
                    }
                }
                let n = (x1 - x0) * (y1 - y0);
                let a = sum[3];
                let channel = |c: usize| if a == 0 { 0 } else { ((sum[c] + a / 2) / a) as u8 };
                rgba.extend_from_slice(&[channel(0), channel(1), channel(2), ((a + n / 2) / n) as u8]);
            }
        }
        Pixels { w, h, rgba }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures a pixel apart share a shelf; a released one's room is taken
    /// again; empty shelves join and give their room back.
    #[test]
    fn shelves_take_room_back() {
        let mut shelves = Shelves::default();
        assert_eq!(shelves.place(206, 291), Some((0, 0)));
        assert_eq!(shelves.place(206, 292), Some((206, 0)));
        assert_eq!(shelves.place(500, 100), Some((0, 296)));
        shelves.release(0, 0);
        assert_eq!(shelves.place(200, 290), Some((0, 0)));
        assert_eq!(shelves.place(SIZE, SHELVES), None);
        for (x, y) in [(0, 0), (206, 0), (0, 296)] {
            shelves.release(x, y);
        }
        shelves.tidy();
        assert!(shelves.0.is_empty());
        assert_eq!(shelves.place(SIZE, SHELVES), Some((0, 0)));
    }

    /// Start's pictures with three box arts in its row (shown 400 x 448):
    /// as they came, the short ones took the shelves' height and left the
    /// last box art none; the tallest first, they all go in
    /// (Pictures::refill).
    #[test]
    fn the_tallest_first_fit() {
        // Snaps, consoles' art and box arts, with their gutters, in an order they came in.
        let (snap, art) = ((260, 228), (296, 199));
        let mut pictures = vec![(516, 336), art, art, snap, art, snap, (244, 164), art, art, art, (404, 404), art, (318, 452), (404, 452)];
        let fit = |pictures: &[(u32, u32)]| {
            let mut shelves = Shelves::default();
            pictures.iter().all(|&(w, h)| shelves.place(w, h).is_some())
        };
        assert!(!fit(&pictures));
        pictures.sort_by_key(|&(_, h)| std::cmp::Reverse(h));
        assert!(fit(&pictures));
    }

    /// A game's frame blurred for a background: it covers the box, a flat
    /// colour stays itself, and a hard edge turns into a slope with no step
    /// larger than a few levels.
    #[test]
    fn blurred_covers_the_box_smoothly() {
        let (w, h) = (256u32, 240u32);
        let half = move |x| if x < w / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
        let rgba: Vec<u8> = (0..h).flat_map(|_| (0..w).flat_map(half)).collect();
        let b = Pixels { w, h, rgba }.blurred((480, 270));
        assert_eq!((b.w, b.h), (480, 450), "covering 480 by 270");
        let at = |x: u32, y: u32| &b.rgba[((y * b.w + x) * 4) as usize..][..4];
        assert_eq!(at(0, 200), [255, 0, 0, 255]);
        assert_eq!(at(479, 200), [0, 0, 255, 255]);
        let steps = (1..b.w).map(|x| at(x, 200)[0].abs_diff(at(x - 1, 200)[0])).max().unwrap();
        assert!(steps <= 8, "the edge a slope: largest step {steps}");
    }

    /// The game host's frames: a comment in the header, then the pixels.
    #[test]
    fn ppm_frames_load() {
        let path = std::env::temp_dir().join(format!("solui-ppm-{}.ppm", std::process::id()));
        std::fs::write(&path, b"P6\n# played 120\n2 1\n255\n\xff\x00\x00\x00\x00\xff").unwrap();
        let p = Pixels::load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!((p.w, p.h, p.rgba), (2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]));
    }

    /// Writes bytes where a loader reads them and returns what it answers.
    fn loaded(name: &str, bytes: &[u8], load: fn(&Path) -> Result<Pixels, String>) -> Result<Pixels, String> {
        let path = std::env::temp_dir().join(format!("solui-{name}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let result = load(&path);
        std::fs::remove_file(&path).unwrap();
        result
    }

    /// The cap is on a side and on the pixels in all, and a picture of nothing is no picture.
    #[test]
    fn the_largest_picture_and_the_empty_one() {
        assert!(allowed(1080, 720).is_ok() && allowed(MAX_SIDE, (MAX_PIXELS / u64::from(MAX_SIDE)) as u32).is_ok());
        assert!(allowed(MAX_SIDE, (MAX_PIXELS / u64::from(MAX_SIDE)) as u32 + 1).is_err());
        assert!(allowed(MAX_SIDE + 1, 1).is_err() && allowed(1, MAX_SIDE + 1).is_err());
        assert!(allowed(0, 0).is_err() && allowed(0, 5).is_err() && allowed(5, 0).is_err());
    }

    /// A PPM header that asks for gigabytes, or for a size that wraps in 32 bits to a few bytes, or for
    /// nothing, is refused; none of them gets pixels of another size than it says.
    #[test]
    fn ppm_headers_that_lie_are_refused() {
        let pixels = [1u8, 2, 3, 4, 5, 6];
        for (header, why) in [
            ("P6\n65535 65535\n255\n", "too large"),
            // 1431655766 x 3 x 3 is 6 modulo 2^32: the six bytes below once passed for it.
            ("P6\n1431655766 3\n255\n", "too large"),
            ("P6\n4294967295 4294967295\n255\n", "too large"),
            ("P6\n0 0\n255\n", "empty"),
            ("P6\n0 7\n255\n", "empty"),
        ] {
            let bytes = [header.as_bytes(), &pixels].concat();
            let err = loaded("ppm-lie", &bytes, Pixels::load_ppm).err().unwrap();
            assert!(err.contains(why), "{header:?}: {err}");
        }
        // Short for its header, as before.
        let err = loaded("ppm-short", b"P6\n4 4\n255\n\0\0\0", Pixels::load_ppm).err().unwrap();
        assert!(err.contains("short"), "{err}");
    }

    /// The bytes of a 1 x 1 PNG with its header made to claim w x h, its checksum put right.
    fn png_claiming(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[1, 2, 3, 4]).unwrap();
        }
        bytes[16..20].copy_from_slice(&w.to_be_bytes());
        bytes[20..24].copy_from_slice(&h.to_be_bytes());
        let crc = crc32(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        bytes
    }

    /// The CRC-32 of a chunk's name and data.
    fn crc32(bytes: &[u8]) -> u32 {
        let table: Vec<u32> = (0..256u32)
            .map(|n| (0..8).fold(n, |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
            .collect();
        !bytes.iter().fold(!0u32, |crc, &b| table[((crc ^ u32::from(b)) & 0xff) as usize] ^ crc >> 8)
    }

    /// A flat 30000 x 30000 PNG is small on the card and asks for 3.6 GB: refused from its header, with
    /// the buffer never made.
    #[test]
    fn a_png_that_claims_gigabytes_is_refused() {
        let err = loaded("png-big", &png_claiming(30000, 30000), Pixels::load_png).err().unwrap();
        assert!(err.contains("too large"), "{err}");
        assert!(loaded("png-empty", &png_claiming(0, 0), Pixels::load_png).is_err());
        // The real one still loads.
        let p = loaded("png-one", &png_claiming(1, 1), Pixels::load_png).unwrap();
        assert_eq!((p.w, p.h, p.rgba), (1, 1, vec![1, 2, 3, 4]));
    }

    /// A 1 x 1 PNG with a text of 6 MiB before its pixels, as a corrupt file or a bomb in a profile or a text
    /// has: the decoder is not to keep what is not the picture beyond a few MiB.
    #[test]
    fn a_png_with_a_huge_chunk_is_refused() {
        let mut bytes = png_claiming(1, 1);
        let mut chunk = (6u32 << 20).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(b"k\0");
        chunk.resize(8 + (6 << 20), b'x');
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        // After the header chunk (8 bytes of signature, 25 of IHDR).
        bytes.splice(33..33, chunk);
        let err = loaded("png-chunk", &bytes, Pixels::load_png).err().unwrap();
        assert!(err.contains("limits"), "{err}");
        // The same file with the text small is the picture.
        let mut small = png_claiming(1, 1);
        let mut chunk = 3u32.to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXtk\0x");
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        small.splice(33..33, chunk);
        assert_eq!(loaded("png-text", &small, Pixels::load_png).unwrap().rgba, [1, 2, 3, 4]);
    }

    /// A WebP of 16383 x 16383 in a header and nothing more: refused as the PNG is.
    #[test]
    fn a_webp_that_claims_gigabytes_is_refused() {
        // RIFF, WEBP, a lossless chunk of five bytes: the signature and 14 + 14 bits of size less one.
        let header = 0x3ffeu32 | 0x3ffe << 14;
        let mut bytes = b"RIFF\x11\0\0\0WEBPVP8L\x05\0\0\0\x2f".to_vec();
        bytes.extend_from_slice(&header.to_le_bytes());
        let err = loaded("webp-big", &bytes, Pixels::load_webp).err().unwrap();
        assert!(err.contains("too large"), "{err}");
    }

    /// Making a picture ready for the atlas answers a picture of nothing or one whose bytes are not its
    /// size with an error, where it once indexed past them.
    #[test]
    fn pad_refuses_what_it_cannot_index() {
        assert!(pad(0, 0, &[]).is_err());
        assert!(pad(0, 3, &[]).is_err());
        assert!(pad(2, 2, &[0; 12]).is_err());
        assert!(pad(u32::MAX, 3, &[0; 12]).is_err());
        let p = pad(1, 1, &[10, 20, 30, 255]).unwrap();
        assert_eq!((p.w, p.h, p.pixels.len(), p.opaque), (1, 1, 25, true));
        assert!(p.pixels.iter().all(|&px| px == [10, 20, 30, 255]));
    }
}
