//! A texture stage of Kelvin: its registers, and sampling it.
//!
//! The stage's registers are at 0x1b00 + 0x40 * stage: the offset into the texture DMA object, the
//! format word (DMA object, dimensionality, color format, mipmap levels, log2 size), the address
//! (wrap) modes, the control words, the filter, the image rectangle (the size of a linear texture),
//! the palette and the border color. Level 0 is sampled; mipmap selection is not modelled.
//!
//! Formats and sampling follow xemu `hw/xbox/nv2a/pgraph/texture.c` and the NV2A texture state it
//! decodes; this is an independent implementation of them.

use super::{BYTE_TO_UNIT, Error, dma_address, swizzle, swizzle_masks};
use std::sync::Arc;
use crate::memory::Memory;
use std::collections::BTreeMap;

/// A texel as 8-bit alpha, red, green, blue packed `0xAARRGGBB`.
type Argb = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Layout {
    /// Texels in Morton order within the power-of-two rectangle.
    Swizzled,
    /// Rows of `pitch` bytes; coordinates are in texels, not 0..1.
    Linear,
    /// 4x4 blocks in rows of blocks.
    Blocks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Y8,
    Ay8,
    A1r5g5b5,
    X1r5g5b5,
    A4r4g4b4,
    R5g6b5,
    A8r8g8b8,
    X8r8g8b8,
    A8,
    A8y8,
    /// Fixed-point shadow maps. X8Y24 shares the surface layout with Z24S8.
    X8y24,
    Y16,
    /// A byte indexes a 256-entry palette of A8R8G8B8.
    Palette,
    Dxt1,
    Dxt3,
    Dxt5,
}

impl Kind {
    fn bytes(self) -> u32 {
        match self {
            Kind::Y8 | Kind::Ay8 | Kind::A8 | Kind::Palette => 1,
            Kind::A1r5g5b5 | Kind::X1r5g5b5 | Kind::A4r4g4b4 | Kind::R5g6b5 | Kind::A8y8 => 2,
            Kind::Y16 => 2,
            Kind::A8r8g8b8 | Kind::X8r8g8b8 | Kind::X8y24 => 4,
            Kind::Dxt1 | Kind::Dxt3 | Kind::Dxt5 => 0,
        }
    }
}

/// The color format number of the format word → what it is and how it is laid out.
fn color_format(number: u32) -> Option<(Kind, Layout)> {
    use Kind::*;
    use Layout::*;
    Some(match number {
        0x00 => (Y8, Swizzled),
        0x01 => (Ay8, Swizzled),
        0x02 => (A1r5g5b5, Swizzled),
        0x03 => (X1r5g5b5, Swizzled),
        0x04 => (A4r4g4b4, Swizzled),
        0x05 => (R5g6b5, Swizzled),
        0x06 => (A8r8g8b8, Swizzled),
        0x07 => (X8r8g8b8, Swizzled),
        0x0b => (Palette, Swizzled),
        0x0c => (Dxt1, Blocks),
        0x0e => (Dxt3, Blocks),
        0x0f => (Dxt5, Blocks),
        0x10 => (A1r5g5b5, Linear),
        0x11 => (R5g6b5, Linear),
        0x12 => (A8r8g8b8, Linear),
        0x13 => (Y8, Linear),
        0x19 => (A8, Swizzled),
        0x1a => (A8y8, Swizzled),
        0x1b => (Ay8, Linear),
        0x1c => (X1r5g5b5, Linear),
        0x1d => (A4r4g4b4, Linear),
        0x1e => (X8r8g8b8, Linear),
        0x1f => (A8, Linear),
        0x20 => (A8y8, Linear),
        0x2e => (X8y24, Linear),
        0x30 => (Y16, Linear),
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub(super) struct Stage {
    kind: Kind,
    layout: Layout,
    /// Physical address of level 0.
    base: u32,
    width: u32,
    height: u32,
    pitch: u32,
    /// For a swizzled texture, the offset (in texels) each column and each row adds.
    swizzle_x: Arc<[u32]>,
    swizzle_y: Arc<[u32]>,
    /// Physical address of the palette, for palette textures.
    palette: u32,
    wrap: [u32; 2],
    linear_filter: bool,
    border: Argb,
}

impl Stage {
    pub(super) fn depth_max(&self) -> Option<f32> {
        match self.kind {
            Kind::X8y24 => Some(0xff_ffff as f32),
            Kind::Y16 => Some(65535.0),
            _ => None,
        }
    }

    /// A transparent draw can avoid sampling only when no possible fetch
    /// can fault. Check every page of the byte texture and, for P8, all
    /// 256 palette entries the scalar sampler can address.
    pub(super) fn byte_texture_mapped(&self, memory: &Memory) -> bool {
        let mapped = |base: u32, bytes: u32| {
            let first = base / 4096;
            let last = (base + bytes - 1) / 4096;
            (first..=last).all(|page| memory.physical_bytes::<1>(page * 4096).is_some())
        };
        self.layout == Layout::Swizzled
            && matches!(self.kind, Kind::A8 | Kind::Palette)
            && mapped(self.base, self.width * self.height)
            && (self.kind != Kind::Palette || mapped(self.palette, 1024))
    }

    /// A draw may skip the texture stage on a Z rejection only when
    /// every possible fetch succeeds. Check the entire compressed level,
    /// including the padding in small or non-square final blocks.
    pub(super) fn blocks_mapped(&self, memory: &Memory) -> bool {
        if self.layout != Layout::Blocks {
            return false;
        }
        let bytes = if self.kind == Kind::Dxt1 { 8 } else { 16 };
        let size = self.width.div_ceil(4) * self.height.div_ceil(4) * bytes;
        let last = (self.base + size - 1) / 4096;
        (self.base / 4096..=last).all(|page| memory.physical_bytes::<1>(page * 4096).is_some())
    }

    /// Physical base, pitch and extents of a bilinear ARGB8888 level.
    pub(super) fn linear_argb(&self) -> Option<(u32, u32, [u32; 2])> {
        (self.kind == Kind::A8r8g8b8 && self.layout == Layout::Linear && self.linear_filter)
            .then_some((self.base, self.pitch, [self.width, self.height]))
    }

    /// The state of stage `index`, or None when the stage is off.
    pub(super) fn new(
        latch: &BTreeMap<u16, u32>,
        dma: &[Option<u32>; 10],
        memory: &Memory,
        index: u16,
    ) -> Result<Option<Self>, Error> {
        let reg = |offset: u16| latch.get(&(0x1b00 + 0x40 * index + offset)).copied().unwrap_or(0);
        if reg(0x0c) & (1 << 30) == 0 {
            return Ok(None);
        }
        let format = reg(0x04);
        let number = (format >> 8) & 0xff;
        let (kind, layout) = color_format(number)
            .ok_or(Error::Unsupported("texture color format"))?;
        if (format >> 4) & 0xf != 2 {
            return Err(Error::Unsupported("texture dimensionality other than 2D"));
        }
        if format & 4 != 0 {
            return Err(Error::Unsupported("cube map textures"));
        }
        let select = |value: u32| -> Result<u32, Error> {
            match value {
                1 => dma[1].ok_or(Error::MissingState("texture DMA object A")),
                2 => dma[2].ok_or(Error::MissingState("texture DMA object B")),
                _ => Err(Error::Unsupported("texture DMA object select")),
            }
        };
        let log2 = |shift: u32| (format >> shift) & 0xf;
        let (width, height) = if layout == Layout::Linear {
            let rect = reg(0x1c);
            (rect >> 16, rect & 0xffff)
        } else {
            (1 << log2(20), 1 << log2(24))
        };
        let size = match layout {
            Layout::Blocks => {
                let block = if kind == Kind::Dxt1 { 8 } else { 16 };
                u64::from(width.div_ceil(4)) * u64::from(height.div_ceil(4)) * block
            }
            Layout::Linear => u64::from(reg(0x10) >> 16) * u64::from(height),
            Layout::Swizzled => u64::from(width) * u64::from(height) * u64::from(kind.bytes()),
        };
        let base = dma_address(memory, select(format & 3)?, reg(0x00), size.max(1), false)?;
        let palette = if kind == Kind::Palette {
            let register = reg(0x20);
            let length = match (register >> 2) & 3 {
                0 => 256,
                1 => 128,
                2 => 64,
                _ => 32,
            };
            dma_address(
                memory,
                select(1 + (register & 1))?,
                register & 0xffff_ffc0,
                length * 4,
                false,
            )?
        } else {
            0
        };
        let address = reg(0x08);
        let filter = reg(0x14);
        let (min, mag) = ((filter >> 16) & 0xff, (filter >> 24) & 0xf);
        Ok(Some(Self {
            kind,
            layout,
            base,
            width,
            height,
            pitch: reg(0x10) >> 16,
            swizzle_x: swizzle_offsets(layout, swizzle_masks(width.max(1).ilog2(), height.max(1).ilog2()).0),
            swizzle_y: swizzle_offsets(layout, swizzle_masks(width.max(1).ilog2(), height.max(1).ilog2()).1),
            palette,
            wrap: [address & 0xf, (address >> 8) & 0xf],
            // 1 is nearest, 2 linear, 3 and up the mipmapped and convolution filters
            linear_filter: min == 2 || mag == 2,
            border: reg(0x24),
        }))
    }

    /// Packed color or raw depth of a level-0 texel. Wrap is resolved by the caller.
    fn texel(&self, memory: &Memory, x: i32, y: i32) -> Result<Argb, Error> {
        let (x, y) = (x as u32, y as u32);
        let argb = match self.kind {
            Kind::Dxt1 | Kind::Dxt3 | Kind::Dxt5 => return self.block_texel(memory, x, y),
            _ => {
                let offset = match self.layout {
                    Layout::Swizzled => {
                        (self.swizzle_x[x as usize] | self.swizzle_y[y as usize]) * self.kind.bytes()
                    }
                    _ => y * self.pitch + x * self.kind.bytes(),
                };
                let at = self.base + offset;
                let word = memory.read_physical32(at & !3)?;
                let raw = word >> ((at & 3) * 8);
                match self.kind {
                    Kind::Y8 => {
                        let y = raw & 0xff;
                        0xff00_0000 | y << 16 | y << 8 | y
                    }
                    Kind::Ay8 => {
                        let y = raw & 0xff;
                        y << 24 | y << 16 | y << 8 | y
                    }
                    Kind::A8 => (raw & 0xff) << 24,
                    Kind::A8y8 => {
                        let (a, y) = ((raw >> 8) & 0xff, raw & 0xff);
                        a << 24 | y << 16 | y << 8 | y
                    }
                    Kind::A1r5g5b5 | Kind::X1r5g5b5 => {
                        let v = raw & 0xffff;
                        let a = if self.kind == Kind::X1r5g5b5 || v & 0x8000 != 0 { 0xff } else { 0 };
                        a << 24 | expand5(v >> 10) << 16 | expand5(v >> 5) << 8 | expand5(v)
                    }
                    Kind::A4r4g4b4 => {
                        let v = raw & 0xffff;
                        expand4(v >> 12) << 24 | expand4(v >> 8) << 16 | expand4(v >> 4) << 8 | expand4(v)
                    }
                    Kind::R5g6b5 => {
                        let v = raw & 0xffff;
                        0xff00_0000 | expand5(v >> 11) << 16 | expand6(v >> 5) << 8 | expand5(v)
                    }
                    Kind::A8r8g8b8 | Kind::X8y24 => word,
                    Kind::Y16 => raw & 0xffff,
                    Kind::X8r8g8b8 => word | 0xff00_0000,
                    Kind::Palette => {
                        memory.read_physical32(self.palette + (raw & 0xff) * 4)?
                    }
                    Kind::Dxt1 | Kind::Dxt3 | Kind::Dxt5 => unreachable!(),
                }
            }
        };
        Ok(argb)
    }

    /// One texel of a block-compressed texture.
    fn block_texel(&self, memory: &Memory, x: u32, y: u32) -> Result<Argb, Error> {
        let block_bytes = if self.kind == Kind::Dxt1 { 8 } else { 16 };
        let blocks_per_row = self.width.div_ceil(4);
        let at = self.base + ((y / 4) * blocks_per_row + x / 4) * block_bytes;
        // Preserve the scalar read order on a page boundary. In particular
        // DXT3 only needs the word containing this texel's alpha.
        let read = |offset: u32| memory.read_physical32(at + offset);
        let color = block_bytes - 8;
        let endpoints = read(color)?;
        let indices = read(color + 4)?;
        let i = (y % 4) * 4 + x % 4;
        let alpha = match self.kind {
            Kind::Dxt3 => u64::from(read(4 * (i / 8))?) << (32 * (i / 8)),
            Kind::Dxt5 => u64::from(read(0)?) | u64::from(read(4)?) << 32,
            _ => 0,
        };
        Ok(self.dxt_pixel(endpoints, indices, alpha, i))
    }

    #[inline]
    fn dxt_pixel(&self, endpoints: u32, indices: u32, alphas: u64, i: u32) -> Argb {
        let (c0, c1) = (endpoints & 0xffff, endpoints >> 16);
        let rgb565 = |v: u32| [expand5(v >> 11), expand6(v >> 5), expand5(v)];
        let (p0, p1) = (rgb565(c0), rgb565(c1));
        let mix = |a: [u32; 3], b: [u32; 3], wa: u32, wb: u32, divisor: u32| {
            [0, 1, 2].map(|i| (a[i] * wa + b[i] * wb) / divisor)
        };
        let four_color = self.kind != Kind::Dxt1 || c0 > c1;
        let selected = (indices >> (2 * i)) & 3;
        let (rgb, mut alpha) = match selected {
            0 => (p0, 0xff),
            1 => (p1, 0xff),
            2 if four_color => (mix(p0, p1, 2, 1, 3), 0xff),
            2 => (mix(p0, p1, 1, 1, 2), 0xff),
            _ if four_color => (mix(p0, p1, 1, 2, 3), 0xff),
            // DXT1's transparent black
            _ => ([0, 0, 0], 0),
        };
        match self.kind {
            Kind::Dxt3 => alpha = expand4((alphas >> (4 * i)) as u32),
            Kind::Dxt5 => {
                let (a0, a1) = ((alphas & 0xff) as u32, (alphas >> 8 & 0xff) as u32);
                let code = ((alphas >> (16 + 3 * i)) & 7) as u32;
                alpha = match code {
                    0 => a0,
                    1 => a1,
                    _ if a0 > a1 => ((8 - code) * a0 + (code - 1) * a1) / 7,
                    6 => 0,
                    7 => 255,
                    _ => ((6 - code) * a0 + (code - 1) * a1) / 5,
                };
            }
            _ => {}
        }
        alpha << 24 | rgb[0] << 16 | rgb[1] << 8 | rgb[2]
    }

    /// Bilinear filtering reads between one and four 4x4 blocks. Share
    /// the endpoints and indices within each block, never between samples.
    fn dxt_quad(&self, memory: &Memory, x: u32, y: u32) -> Option<[Argb; 4]> {
        let bytes = if self.kind == Kind::Dxt1 { 8 } else { 16 };
        let stride = self.width.div_ceil(4) * bytes;
        let at = self.base + (y / 4) * stride + (x / 4) * bytes;
        let block = |base| {
            let (colors, alphas) = if bytes == 8 {
                (*memory.physical_bytes::<8>(base)?, 0)
            } else {
                let data = memory.physical_bytes::<16>(base)?.as_chunks::<8>().0;
                (data[1], u64::from_le_bytes(data[0]))
            };
            let colors = u64::from_le_bytes(colors);
            Some((colors as u32, (colors >> 32) as u32, alphas))
        };
        let get = |(ends, indices, alphas), i| self.dxt_pixel(ends, indices, alphas, i);
        let i = (y % 4) * 4 + x % 4;
        let a = block(at)?;
        let right = x % 4 == 3;
        let down = y % 4 == 3;
        let b = if right { block(at + bytes)? } else { a };
        let c = if down { block(at + stride)? } else { a };
        let d = if !down { b } else if !right { c } else { block(at + stride + bytes)? };
        let j = (i & 12) | ((x + 1) & 3);
        Some([get(a, i), get(b, j), get(c, (i + 4) & 15), get(d, (j + 4) & 15)])
    }

    /// Four neighbouring texels in sampling order, when their storage permits
    /// direct reads. The borrow lasts one sample so rendering back to a
    /// texture or its palette takes effect immediately.
    #[inline]
    fn interior_quad(&self, memory: &Memory, x: usize, y: usize) -> Option<[Argb; 4]> {
        match (self.layout, self.kind) {
            (Layout::Blocks, _) => self.dxt_quad(memory, x as u32, y as u32),
            (Layout::Swizzled, Kind::Palette | Kind::A8) => {
                let (left, right) = (self.swizzle_x[x], self.swizzle_x[x + 1]);
                let (top, bottom) = (self.swizzle_y[y], self.swizzle_y[y + 1]);
                let byte = |offset| Some(memory.physical_bytes::<1>(self.base + offset)?[0]);
                let indices = [byte(left | top)?, byte(right | top)?, byte(left | bottom)?, byte(right | bottom)?];
                if self.kind == Kind::A8 {
                    return Some(indices.map(|i| u32::from(i) << 24));
                }
                // Validate the palette page once for all four lookups. A
                // short palette near a page boundary uses the scalar path.
                let palette = memory.physical_bytes::<1024>(self.palette)?.as_chunks::<4>().0;
                Some(indices.map(|i| u32::from_le_bytes(palette[usize::from(i)])))
            }
            (Layout::Linear, Kind::A8r8g8b8 | Kind::X8r8g8b8) => {
                let first = self.base + y as u32 * self.pitch + x as u32 * 4;
                let top = memory.physical_bytes::<8>(first & !3)?.as_chunks::<4>().0;
                let bottom = memory.physical_bytes::<8>((first + self.pitch) & !3)?.as_chunks::<4>().0;
                let alpha = if self.kind == Kind::X8r8g8b8 { 0xff00_0000 } else { 0 };
                Some([top[0], top[1], bottom[0], bottom[1]].map(|bytes| u32::from_le_bytes(bytes) | alpha))
            }
            _ => None,
        }
    }

    /// Color in RGBA units or depth in surface units, before the shadow test.
    pub(super) fn sample(&self, memory: &Memory, s: f32, t: f32) -> Result<[f32; 4], Error> {
        match self.kind {
            Kind::X8y24 => self.filter(memory, s, t, |v| [(v >> 8) as f32; 4]),
            Kind::Y16 => self.filter(memory, s, t, |v| [(v & 0xffff) as f32; 4]),
            _ => self.filter(memory, s, t, unpack),
        }
    }

    fn filter(
        &self, memory: &Memory, s: f32, t: f32, decode: impl Fn(u32) -> [f32; 4],
    ) -> Result<[f32; 4], Error> {
        let (w, h) = (self.width as i32, self.height as i32);
        if w == 0 || h == 0 {
            return Ok([0.0; 4]);
        }
        let (u, v) = if self.layout == Layout::Linear {
            (s, t)
        } else {
            (s * w as f32, t * h as f32)
        };
        let fetch = |x: i32, y: i32| -> Result<[f32; 4], Error> {
            let argb = match (wrap(self.wrap[0], x, w), wrap(self.wrap[1], y, h)) {
                (Some(x), Some(y)) => self.texel(memory, x, y)?,
                _ => self.border,
            };
            Ok(decode(argb))
        };
        if !self.linear_filter {
            return fetch(u.floor() as i32, v.floor() as i32);
        }
        let (u, v) = (u - 0.5, v - 0.5);
        // Most quads are inside the texture. In that case the four texels
        // need no address wrapping, and truncation is floor on both axes.
        let (corners, fx, fy) = if u >= 0.0 && v >= 0.0 && u < (w - 1) as f32 && v < (h - 1) as f32 {
            let (x, y) = (u as i32, v as i32);
            let colors = match self.interior_quad(memory, x as usize, y as usize) {
                Some([0, 0, 0, 0]) => return Ok([0.0; 4]),
                Some(words) => words.map(&decode),
                None => {
                    let texel = |x, y| self.texel(memory, x, y).map(&decode);
                    [texel(x, y)?, texel(x + 1, y)?, texel(x, y + 1)?, texel(x + 1, y + 1)?]
                }
            };
            (colors, u - x as f32, v - y as f32)
        } else {
            let (x0, y0) = (u.floor(), v.floor());
            let (x, y) = (x0 as i32, y0 as i32);
            let (x1, y1) = (x.wrapping_add(1), y.wrapping_add(1));
            let colors = [fetch(x, y)?, fetch(x1, y)?, fetch(x, y1)?, fetch(x1, y1)?];
            (colors, u - x0, v - y0)
        };
        Ok(std::array::from_fn(|c| {
            let top = corners[0][c] * (1.0 - fx) + corners[1][c] * fx;
            let bottom = corners[2][c] * (1.0 - fx) + corners[3][c] * fx;
            top * (1.0 - fy) + bottom * fy
        }))
    }
}

/// The offsets a swizzled texture's columns (or rows) add, one per coordinate; none for the others.
fn swizzle_offsets(layout: Layout, mask: u32) -> Arc<[u32]> {
    if layout == Layout::Swizzled {
        swizzle::offsets(mask)
    } else {
        Arc::new([])
    }
}

/// A coordinate wrapped into 0..size by an address mode (1 repeat, 2 mirror, 3 and 5 clamp to
/// the edge, 4 border); None for a border texel.
fn wrap(mode: u32, i: i32, size: i32) -> Option<i32> {
    match mode {
        2 => {
            let m = i.rem_euclid(2 * size);
            Some(if m < size { m } else { 2 * size - 1 - m })
        }
        3 | 5 => Some(i.clamp(0, size - 1)),
        4 => (0..size).contains(&i).then_some(i),
        _ => Some(i.rem_euclid(size)),
    }
}

fn unpack(argb: Argb) -> [f32; 4] {
    let byte = |shift: u32| BYTE_TO_UNIT[((argb >> shift) & 0xff) as usize];
    [byte(16), byte(8), byte(0), byte(24)]
}

/// 5, 6 and 4-bit channels scaled to 8 bits (the top bits repeated into the low ones).
fn expand5(v: u32) -> u32 {
    let v = v & 31;
    v << 3 | v >> 2
}
fn expand6(v: u32) -> u32 {
    let v = v & 63;
    v << 2 | v >> 4
}
fn expand4(v: u32) -> u32 {
    let v = v & 15;
    v << 4 | v
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: u32 = 0x1000;

    fn memory_with(bytes: &[u8]) -> Memory {
        let mut memory = Memory::new();
        memory.map_zeroed(0x8000_0000 + AT, 4096).unwrap();
        memory.write_bytes(0x8000_0000 + AT, bytes).unwrap();
        memory
    }

    fn stage(kind: Kind, layout: Layout, width: u32, height: u32) -> Stage {
        Stage {
            kind,
            layout,
            base: AT,
            width,
            height,
            pitch: width * kind.bytes(),
            swizzle_x: swizzle_offsets(layout, swizzle_masks(width.max(1).ilog2(), height.max(1).ilog2()).0),
            swizzle_y: swizzle_offsets(layout, swizzle_masks(width.max(1).ilog2(), height.max(1).ilog2()).1),
            palette: 0,
            wrap: [3, 3],
            linear_filter: false,
            border: 0x8011_2233,
        }
    }

    #[test]
    fn shadow_depth_uses_the_pitch_border_and_filter_before_comparison() {
        let m = memory_with(&[2, 0, 4, 0, 99, 99, 99, 99, 6, 0, 9, 0]);
        let mut s = stage(Kind::Y16, Layout::Linear, 2, 2);
        s.pitch = 8;
        s.wrap = [4, 4];
        s.border = 0xffff_ffff;
        assert_eq!(s.sample(&m, 1.5, 1.5), Ok([9.0; 4]));
        assert_eq!(s.sample(&m, -1.0, 1.0), Ok([65535.0; 4]));
        s.linear_filter = true;
        assert_eq!(s.sample(&m, 1.0, 1.0), Ok([5.25; 4]));
        assert!(s.sample(&Memory::new(), 0.5, 0.5).is_err());
    }

    #[test]
    fn sixteen_bit_formats_scale_their_channels_to_eight_bits() {
        let memory = memory_with(&[0x1f, 0xf8, 0xe0, 0x07, 0x1f, 0x00, 0x00, 0x00]);
        let s = stage(Kind::R5g6b5, Layout::Linear, 4, 1);
        // red 0xf81f = red and blue full; 0x07e0 green full; 0x001f blue full.
        assert_eq!(s.texel(&memory, 0, 0), Ok(0xffff_00ff));
        assert_eq!(s.texel(&memory, 1, 0), Ok(0xff00_ff00));
        assert_eq!(s.texel(&memory, 2, 0), Ok(0xff00_00ff));
        let s = stage(Kind::A1r5g5b5, Layout::Linear, 4, 1);
        let memory = memory_with(&[0xff, 0xff, 0xff, 0x7f]);
        assert_eq!(s.texel(&memory, 0, 0), Ok(0xffff_ffff));
        assert_eq!(s.texel(&memory, 1, 0), Ok(0x00ff_ffff));
        let s = stage(Kind::A4r4g4b4, Layout::Linear, 2, 1);
        let memory = memory_with(&[0x0f, 0x8f, 0x00, 0x00]);
        // 0x8f0f: alpha 8 (0x88), red f, green 0, blue f
        assert_eq!(s.texel(&memory, 0, 0), Ok(0x88ff_00ff));
    }

    #[test]
    fn single_channel_formats_replicate_or_land_in_alpha() {
        let memory = memory_with(&[0x40, 0x80]);
        assert_eq!(stage(Kind::Y8, Layout::Linear, 2, 1).texel(&memory, 1, 0), Ok(0xff80_8080));
        assert_eq!(stage(Kind::Ay8, Layout::Linear, 2, 1).texel(&memory, 0, 0), Ok(0x4040_4040));
        assert_eq!(stage(Kind::A8, Layout::Linear, 2, 1).texel(&memory, 1, 0), Ok(0x8000_0000));
    }

    #[test]
    fn swizzled_textures_interleave_x_and_y_bits() {
        // A 4x2 texture: x has two bits, y one: offsets x0 y0 x1 ... as the surface masks give.
        let mut bytes = [0u8; 8];
        let s = stage(Kind::Y8, Layout::Swizzled, 4, 2);
        for (x, y, value) in [(0u32, 0u32, 1u8), (1, 0, 2), (0, 1, 3), (1, 1, 4), (2, 0, 5), (3, 1, 6)] {
            let at = (s.swizzle_x[x as usize] | s.swizzle_y[y as usize]) as usize;
            bytes[at] = value;
        }
        // Morton order x, y, x: (0,0) (1,0) (0,1) (1,1) (2,0) (3,0) (2,1) (3,1).
        assert_eq!(bytes, [1, 2, 3, 4, 5, 0, 0, 6]);
        let memory = memory_with(&bytes);
        assert_eq!(s.texel(&memory, 3, 1), Ok(0xff06_0606));
        assert_eq!(s.texel(&memory, 2, 0), Ok(0xff05_0505));
    }

    #[test]
    fn dxt_blocks_decode_colors_and_alpha() {
        // DXT1, four-color block: c0 = red, c1 = blue, indices 0 1 2 3 across the first row.
        let mut block = Vec::new();
        block.extend(0xf800u16.to_le_bytes());
        block.extend(0x001fu16.to_le_bytes());
        block.extend(0b11_10_01_00u32.to_le_bytes());
        let memory = memory_with(&block);
        let s = stage(Kind::Dxt1, Layout::Blocks, 4, 4);
        assert_eq!(s.texel(&memory, 0, 0), Ok(0xffff_0000));
        assert_eq!(s.texel(&memory, 1, 0), Ok(0xff00_00ff));
        // two thirds red, one third blue: 8-bit red 255 * 2 / 3 = 170
        assert_eq!(s.texel(&memory, 2, 0), Ok(0xffaa_0055));
        assert_eq!(s.texel(&memory, 3, 0), Ok(0xff55_00aa));
        // Three-color form (c0 <= c1): index 2 is the midpoint, 3 transparent black.
        let mut block = Vec::new();
        block.extend(0x001fu16.to_le_bytes());
        block.extend(0xf800u16.to_le_bytes());
        block.extend(0b11_10u32.to_le_bytes());
        let memory = memory_with(&block);
        assert_eq!(s.texel(&memory, 0, 0), Ok(0xff7f_007f));
        assert_eq!(s.texel(&memory, 1, 0), Ok(0x0000_0000));
        // DXT3: explicit four-bit alpha, the low nibble of the first byte is the first texel's.
        let mut block = vec![0xa5, 0, 0, 0, 0, 0, 0, 0];
        block.extend(0xffffu16.to_le_bytes());
        block.extend(0xffffu16.to_le_bytes());
        block.extend(0u32.to_le_bytes());
        let memory = memory_with(&block);
        let s = stage(Kind::Dxt3, Layout::Blocks, 4, 4);
        assert_eq!(s.texel(&memory, 0, 0), Ok(0x55ff_ffff));
        assert_eq!(s.texel(&memory, 1, 0), Ok(0xaaff_ffff));
        // DXT5: alpha endpoints 255 and 0 with the interpolated codes: code 0 = a0, 1 = a1,
        // 2 = (6 a0 + a1) / 7.
        let mut block = vec![255, 0, 0b0000_1000, 0b0000_0000, 0, 0, 0, 0];
        block.extend(0xffffu16.to_le_bytes());
        block.extend(0xffffu16.to_le_bytes());
        block.extend(0u32.to_le_bytes());
        let memory = memory_with(&block);
        let s = stage(Kind::Dxt5, Layout::Blocks, 4, 4);
        // texel 0 has code 0 (a0 = 255), texel 1 code 1 (a1 = 0), texel 2 code 0...
        assert_eq!(s.texel(&memory, 0, 0), Ok(0xffff_ffff));
        assert_eq!(s.texel(&memory, 1, 0), Ok(0x00ff_ffff));
    }

    #[test]
    fn address_modes_wrap_mirror_clamp_and_border() {
        assert_eq!((wrap(1, -1, 4), wrap(1, 5, 4)), (Some(3), Some(1)));
        assert_eq!((wrap(2, -1, 4), wrap(2, 4, 4), wrap(2, 8, 4)), (Some(0), Some(3), Some(0)));
        assert_eq!((wrap(3, -3, 4), wrap(3, 9, 4)), (Some(0), Some(3)));
        assert_eq!((wrap(4, -1, 4), wrap(4, 2, 4), wrap(4, 4, 4)), (None, Some(2), None));
    }

    #[test]
    fn interior_quads_match_scalar_reads_including_morton_carries_and_padded_rows() {
        let data: Vec<_> = (0..4096u32).map(|i| (i * 197 + i / 7) as u8).collect();
        let memory = memory_with(&data);
        for (kind, layout) in [
            (Kind::Dxt1, Layout::Blocks),
            (Kind::Dxt3, Layout::Blocks),
            (Kind::Dxt5, Layout::Blocks),
            (Kind::Palette, Layout::Swizzled),
            (Kind::A8, Layout::Swizzled),
            (Kind::A8r8g8b8, Layout::Linear),
            (Kind::X8r8g8b8, Layout::Linear),
        ] {
            let mut s = stage(kind, layout, 16, 8);
            s.palette = AT + 1024;
            s.pitch += 12;
            for y in 0..7 {
                for x in 0..15 {
                    let expected = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)]
                        .map(|(x, y)| s.texel(&memory, x, y).unwrap());
                    assert_eq!(s.interior_quad(&memory, x as usize, y as usize), Some(expected), "{kind:?} {x} {y}");
                }
            }
        }
    }

    #[test]
    fn dxt_quads_observe_writes_and_retry_split_blocks_in_sample_order() {
        let mut memory = memory_with(&[0; 32]);
        for kind in [Kind::Dxt1, Kind::Dxt3, Kind::Dxt5] {
            let mut s = stage(kind, Layout::Blocks, 8, 4);
            s.linear_filter = true;
            let color = AT + if kind == Kind::Dxt1 { 0 } else { 8 };
            memory.write_physical(AT, &[0xff; 32]).unwrap();
            memory.write_physical(color, &[0; 8]).unwrap();
            assert_eq!(s.interior_quad(&memory, 0, 0), Some([0xff00_0000; 4]));
            memory.write_physical(color, &[0, 0xf8]).unwrap();
            assert_eq!(s.interior_quad(&memory, 0, 0), Some([0xffff_0000; 4]));

            // Left block available, right block missing. Retry via texel()
            // to report the address of the first word actually needed.
            s.base = AT + 4096 - if kind == Kind::Dxt1 { 8 } else { 16 };
            assert!(s.interior_quad(&memory, 3, 0).is_none());
            assert_eq!(s.sample(&memory, 0.5, 0.25).unwrap_err(), s.texel(&memory, 4, 0).unwrap_err());
            s.base -= 1;
            assert!(s.interior_quad(&memory, 3, 1).is_none());
        }
    }

    #[test]
    fn bilinear_palette_reads_observe_writes_and_only_fault_on_referenced_entries() {
        let mut memory = memory_with(&[0, 0, 0, 0]);
        let mut s = stage(Kind::Palette, Layout::Swizzled, 2, 2);
        s.linear_filter = true;
        s.palette = AT + 128;
        assert_eq!(s.sample(&memory, 0.5, 0.5), Ok([0.0; 4]));
        memory.write_physical(s.palette, &u32::MAX.to_le_bytes()).unwrap();
        assert_eq!(s.sample(&memory, 0.5, 0.5), Ok([1.0; 4]));

        // Only entry zero is mapped. Later entries must not fault until used.
        s.palette = AT + 4092;
        memory.write_physical(s.palette, &u32::MAX.to_le_bytes()).unwrap();
        assert_eq!(s.sample(&memory, 0.5, 0.5), Ok([1.0; 4]));
        memory.write_physical(AT, &[0, 7, 1, 0]).unwrap();
        let first = s.texel(&memory, 1, 0).unwrap_err();
        assert_eq!(s.sample(&memory, 0.5, 0.5), Err(first));
    }

    #[test]
    fn linear_quad_straddling_pages_retries_both_texels_in_order() {
        let mut memory = memory_with(&[]);
        let mut s = stage(Kind::A8r8g8b8, Layout::Linear, 2, 2);
        s.base = AT + 4092;
        s.linear_filter = true;
        assert_eq!(s.interior_quad(&memory, 0, 0), None);
        let first = s.texel(&memory, 1, 0).unwrap_err();
        assert_eq!(s.sample(&memory, 1.0, 1.0), Err(first));
        memory.map_zeroed(0x8000_0000 + AT + 4096, 4096).unwrap();
        memory.write_physical(AT + 4096, &u32::MAX.to_le_bytes()).unwrap();
        assert_eq!(s.sample(&memory, 1.0, 1.0), Ok([0.25; 4]));
    }

    #[test]
    fn bilinear_sampling_handles_interior_and_wrapping_neighbors() {
        let memory = memory_with(&[0, 255, 255, 0]);
        let mut s = stage(Kind::A8, Layout::Swizzled, 2, 2);
        s.linear_filter = true;
        s.wrap = [1, 1];
        // The same weights from opposite sides of the wrap.
        for u in [0.375, 0.125, 1.125] {
            assert_eq!(s.sample(&memory, u, 0.25), Ok([0.0, 0.0, 0.0, 0.25]));
        }
        s.wrap = [4, 4];
        s.border = 0xff00_0000;
        assert_eq!(s.sample(&memory, 0.25, 0.0), Ok([0.0, 0.0, 0.0, 0.5]));
    }

    #[test]
    fn nearest_and_bilinear_sampling() {
        let memory = memory_with(&[0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0xff, 0, 0, 0, 0xff]);
        let mut s = stage(Kind::A8r8g8b8, Layout::Linear, 2, 2);
        // Texels (0,0) black, (1,0) white, (0,1) white, (1,1) black, in coordinates of texels.
        assert_eq!(s.sample(&memory, 1.25, 0.25), Ok([1.0, 1.0, 1.0, 1.0]));
        assert_eq!(s.sample(&memory, 0.25, 0.25), Ok([0.0, 0.0, 0.0, 1.0]));
        // Outside the texture with a border mode, the border color.
        s.wrap = [4, 4];
        let border = s.sample(&memory, 5.0, 0.5).unwrap();
        assert!((border[3] - 128.0 / 255.0).abs() < 1e-6);
        s.wrap = [3, 3];
        s.linear_filter = true;
        // Halfway between the centres of texel (0,0) and (1,0): the mean of black and white.
        let v = s.sample(&memory, 1.0, 0.5).unwrap();
        assert!((v[0] - 0.5).abs() < 1e-6 && v[3] == 1.0);
        // On a centre it is that texel.
        assert_eq!(s.sample(&memory, 0.5, 0.5), Ok([0.0, 0.0, 0.0, 1.0]));
    }
}
