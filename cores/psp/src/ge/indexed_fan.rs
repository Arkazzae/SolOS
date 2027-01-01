//! Small textured rectangles submitted as triangle fans, often the same glyphs
//! over a different background. Cache only the source side of the blend.
use super::{Color, GeError, Memory, Pipeline, Target, Vertex, inside_clip};
use crate::memory::VRAM_SIZE;
use std::collections::HashMap;

const MAX_PIXELS: usize = 512;
const MAX_ENTRIES: usize = 256;
const MAX_SPAN: usize = 8192;

#[derive(Clone, Default)]
pub(super) struct Cache {
    // One entry per screen origin. All other inputs are compared on lookup.
    entries: HashMap<[i32; 2], Entry>,
    fragments: Vec<(i32, i32, Color, [f32; 2])>,
}

#[derive(Clone, PartialEq)]
struct Key {
    // Screen x and y, uv and RGBA. The fast path requires unit w and q.
    vertices: [[f32; 8]; 4],
    width: usize,
    height: usize,
    layout: [u32; 5],
}

#[derive(Clone)]
struct Entry {
    key: Key,
    // Source RGB multiplied by source alpha and truncated, plus 255 - alpha.
    pixels: Vec<Color>,
    palette: Box<[u8]>,
    offset: usize,
    indices: Box<[u8]>,
}

impl Entry {
    fn blend(&self, memory: &mut Memory, start: u32, pitch: usize) {
        for (y, src) in self.pixels.chunks_exact(self.key.width).enumerate() {
            let address = start + (y * pitch) as u32;
            let row = memory
                .plain_row(address, src.len() * 4)
                .expect("checked linear VRAM");
            for (dst, src) in row.chunks_exact_mut(4).zip(src) {
                let scale = u16::from(src[3]);
                for i in 0..3 {
                    dst[i] = src[i] + (u16::from(dst[i]) * scale / 255) as u8;
                }
            }
        }
    }
}

impl Cache {
    pub(super) fn draw(
        &mut self,
        p: &Pipeline,
        memory: &mut Memory,
        corners: &[Vertex],
    ) -> Result<Option<u64>, GeError> {
        let Some(tex) = &p.texture else { return Ok(None) };
        let t = &p.tests;
        let r = &p.ge.registers;
        if p.format != 3
            || tex.format != 5
            || tex.lod.max_level != 0
            || !tex.lod.minify_linear
            || !tex.lod.magnify_linear
            || r[0x50] & 1 == 0
            || r[0xc9] & 0x1_0107 != 0x100
            || !p.blend.is_some_and(|b| b.alpha && b.dest == 3)
            || t.fog.is_some()
            || t.stencil
            || t.depth_test
            || t.alpha_test.is_some()
            || t.color_test.is_some()
            || t.logic.is_some()
            || t.write_mask & 0xff_ffff != 0
            || !matches!(tex.stores[0], Some((true, _)))
        {
            return Ok(None);
        }
        let Some((_, stride, w, _)) = tex.levels[0] else {
            return Ok(None);
        };
        if stride < w as usize {
            return Ok(None);
        }
        let mut vertices = [[0.0; 8]; 4];
        for (out, &v) in vertices.iter_mut().zip(corners) {
            if v.position[3] != 1.0
                || v.tex_q != 1.0
                || v.secondary != [0.0; 3]
                || (!p.through && !inside_clip(v))
            {
                return Ok(None);
            }
            let Some(screen) = p.screen(v) else {
                return Ok(None);
            };
            if screen.position[0].abs() > 32768.0 || screen.position[1].abs() > 32768.0 {
                return Ok(None);
            }
            out[..2].copy_from_slice(&screen.position[..2]);
            out[2..4].copy_from_slice(&v.uv);
            out[4..].copy_from_slice(&v.color);
        }
        let [a, b, c, d] = vertices;
        if a[1] != b[1]
            || b[0] != c[0]
            || c[1] != d[1]
            || d[0] != a[0]
            || a[0] >= b[0]
            || a[1] == d[1]
            || (!p.through && r[0x1d] & 1 != 0 && (a[1] < d[1]) != (r[0x9b] & 1 != 0))
        {
            return Ok(None);
        }
        let edge = |v: f32| (v - 0.5).ceil() as i32;
        let x = edge(a[0]).max(p.bounds.left);
        let y = edge(a[1].min(d[1])).max(p.bounds.top);
        let right = edge(b[0]).min(p.bounds.right);
        let bottom = edge(a[1].max(d[1])).min(p.bounds.bottom);
        if right <= x || bottom <= y {
            return Ok(None);
        }
        let width = (right - x) as usize;
        let height = (bottom - y) as usize;
        let size = width * height;
        let start = p.frame + ((y as usize * p.stride + x as usize) * 4) as u32;
        if size > MAX_PIXELS
            || p.stride < width
            || (start as usize - super::VRAM_BASE as usize) + ((height - 1) * p.stride + width) * 4
                > VRAM_SIZE
        {
            return Ok(None);
        }
        let Some((ram, base, span)) = tex.store_span(memory, 0) else {
            return Ok(None);
        };
        let data = &ram[base..base + span];
        let key = Key {
            vertices,
            width,
            height,
            layout: [r[0xa8], r[0xb8], r[0xc2], r[0xc5], r[0xc7]],
        };
        // At level zero CLUT8 can address only the first 1024 bytes in
        // either palette format. A partial reload can leave old entries.
        let palette = &p.ge.clut[..1024];
        let origin = [x, y];
        if let Some(entry) = self.entries.get(&origin)
            && entry.key == key
            && palette == &*entry.palette
            && data.get(entry.offset..entry.offset + entry.indices.len()) == Some(&*entry.indices)
        {
            entry.blend(memory, start, p.stride * 4);
            return Ok(Some(size as u64));
        }
        // Keep the triangle rasterizer's subpixel rules and its exact f32
        // interpolation, including the diagonal shared by the two triangles.
        self.fragments.clear();
        p.triangles_into(&mut Target::Source(&mut self.fragments), corners, 5, y..bottom)?;
        if self.fragments.len() != size {
            return Ok(None);
        }
        let Some(fast) = tex.fast_level(memory, 0) else {
            return Ok(None);
        };
        let mut pixels = vec![[0, 0, 0, 255]; size];
        let (mut lo, mut hi) = (span, 0);
        for &(px, py, tint, uv) in &self.fragments {
            if !(x..right).contains(&px) || !(y..bottom).contains(&py) {
                return Ok(None);
            }
            let (u, fx) = tex.axis(0, uv[0], true)?;
            let (v, fy) = tex.axis(0, uv[1], false)?;
            let (l, right) = (fast.column(u), fast.column(u + 1));
            let (top, bottom) = (fast.row(v), fast.row(v + 1));
            // Include all four taps even across a wrap or swizzled tile boundary.
            lo = lo.min(top.min(bottom) - base + l.0.min(right.0));
            hi = hi.max(top.max(bottom) - base + l.0.max(right.0) + 1);
            if hi > span || hi - lo > MAX_SPAN {
                return Ok(None);
            }
            let [Some(a), Some(b), Some(c), Some(d)] = [
                fast.fetch(top, l),
                fast.fetch(top, right),
                fast.fetch(bottom, l),
                fast.fetch(bottom, right),
            ] else {
                return Ok(None);
            };
            let mut color = tex.combine(tint, super::bilinear([a, b, c, d], fx, fy));
            let alpha = u16::from(color[3]);
            for channel in &mut color[..3] {
                *channel = (u16::from(*channel) * alpha / 255) as u8;
            }
            color[3] = 255 - color[3];
            pixels[(py - y) as usize * width + (px - x) as usize] = color;
        }
        let entry = Entry {
            key,
            pixels,
            palette: palette.into(),
            offset: lo,
            indices: data[lo..hi].into(),
        };
        if self.entries.len() >= MAX_ENTRIES && !self.entries.contains_key(&origin) {
            self.entries.clear();
        }
        entry.blend(memory, start, p.stride * 4);
        self.entries.insert(origin, entry);
        Ok(Some(size as u64))
    }
}
