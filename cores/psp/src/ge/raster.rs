use super::{Ge, GeError, HandedOff, SpriteBlend, SpriteDraw, Surface, TextureImage};
use crate::memory::{Memory, VRAM_BASE};
use std::sync::Arc;

#[path = "clear_strip.rs"]
mod clear_strip;
#[path = "indexed_fan.rs"]
mod indexed_fan;
#[path = "patch.rs"]
mod patch;
#[path = "scene.rs"]
pub(crate) mod scene;

type Color = [u8; 4];
type ClearRect = ([i32; 4], Color, u16);

/// A sprite, a triangle and a batch of them with at least this many pixels are drawn on several
/// cores' row bands (`Ge::set_draw_threads`), when a pixel is cheap: waking the pool's threads
/// costs more than their share of a small fill. `PSP_GE_PARALLEL_CHEAP=N` overrides it.
fn parallel_pixels_cheap() -> usize {
    static CHEAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CHEAP.get_or_init(|| {
        std::env::var("PSP_GE_PARALLEL_CHEAP").ok().and_then(|value| value.parse().ok()).unwrap_or(8192)
    })
}

/// The same threshold when a pixel is dear (a filtered or palette texture, which takes 100 to 230 ns a
/// pixel on a Pi 5): even a few thousand pixels repay the threads. `PSP_GE_PARALLEL=N` overrides it.
fn parallel_pixels_dear() -> usize {
    static DEAR: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *DEAR.get_or_init(|| {
        std::env::var("PSP_GE_PARALLEL").ok().and_then(|value| value.parse().ok()).unwrap_or(4096)
    })
}

/// `value.floor() as i32` without a call to the maths library where the CPU has no rounding instruction.
#[inline(always)]
fn floor_i32(value: f32) -> i32 {
    let truncated = value as i32;
    truncated.saturating_sub(i32::from(value < truncated as f32))
}

/// FNV-1a over bytes, a word at a time: cheap enough to hash a whole texture per draw,
/// which is what keeps a decoded one honest when the game rewrites its bytes in place.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut words = bytes.chunks_exact(8);
    for word in &mut words {
        hash ^= u64::from_le_bytes(word.try_into().unwrap());
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for byte in words.remainder() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn pixel_bytes(format: u32) -> Result<usize, GeError> {
    match format {
        0..=2 => Ok(2),
        3 => Ok(4),
        _ => Err(GeError::Invalid("invalid framebuffer pixel format")),
    }
}

fn unpack(value: u32, format: u32) -> Color {
    let five = |value: u32| ((value & 31) << 3 | (value & 31) >> 2) as u8;
    let six = |value: u32| ((value & 63) << 2 | (value & 63) >> 4) as u8;
    match format {
        0 => [five(value), six(value >> 5), five(value >> 11), 255],
        1 => [
            five(value),
            five(value >> 5),
            five(value >> 10),
            if value & 0x8000 != 0 { 255 } else { 0 },
        ],
        2 => std::array::from_fn(|channel| (((value >> (channel * 4)) & 15) * 17) as u8),
        _ => value.to_le_bytes(),
    }
}

fn pack(color: Color, format: u32) -> u32 {
    let [r, g, b, a] = color.map(u32::from);
    match format {
        0 => (r >> 3) | ((g >> 2) << 5) | ((b >> 3) << 11),
        1 => (r >> 3) | ((g >> 3) << 5) | ((b >> 3) << 10) | ((a >> 7) << 15),
        2 => (r >> 4) | ((g >> 4) << 4) | ((b >> 4) << 8) | ((a >> 4) << 12),
        _ => u32::from_le_bytes(color),
    }
}

fn read_color(memory: &Memory, address: u32, format: u32) -> Result<Color, GeError> {
    let value = if format == 3 {
        memory.read_u32(address)?
    } else {
        u32::from(memory.read_u16(address)?)
    };
    Ok(unpack(value, format))
}

fn write_color(
    memory: &mut Memory,
    address: u32,
    color: Color,
    format: u32,
) -> Result<(), GeError> {
    let value = pack(color, format);
    if format == 3 {
        memory.write_u32(address, value)?;
    } else {
        memory.write_u16(address, value as u16)?;
    }
    Ok(())
}

/// Read a host-visible frame without row padding. Colors use RGBA byte order;
/// PSP 5551/4444 alpha is the stored stencil component, not synthesized alpha.
pub fn framebuffer_rgba(
    memory: &Memory,
    address: u32,
    stride: usize,
    width: usize,
    height: usize,
    format: u32,
) -> Result<Vec<u8>, GeError> {
    let bpp = pixel_bytes(format)?;
    if width > 1024 || height > 1024 || stride < width || stride > 2048 {
        return Err(GeError::Invalid("invalid framebuffer dimensions or stride"));
    }
    if address as usize & (bpp - 1) != 0 {
        return Err(GeError::Invalid("misaligned framebuffer"));
    }
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let size = ((height - 1) * stride + width) * bpp;
    memory.check_range(address, size)?;
    // Scan out a row at a time. 8888 is already RGBA in guest byte order. A copying
    // read also handles rows split across translated VRAM and skips the stride padding.
    let mut rgba = vec![0; width * height * 4];
    let mut packed = [0; 1024 * 2];
    for (y, row) in rgba.chunks_exact_mut(width * 4).enumerate() {
        let start = address + (y * stride * bpp) as u32;
        if format == 3 {
            memory.read_into(start, row)?;
        } else {
            let source = &mut packed[..width * 2];
            memory.read_into(start, source)?;
            for (dst, src) in row.chunks_exact_mut(4).zip(source.chunks_exact(2)) {
                let value = u16::from_le_bytes([src[0], src[1]]);
                dst.copy_from_slice(&unpack(u32::from(value), format));
            }
        }
    }
    Ok(rgba)
}

/// Read directly into the host's RGB565 surface (red in the high bits).
/// The LCD ignores the stencil, so an 8888 row needs only its first three channels.
pub fn framebuffer_rgb565(
    memory: &Memory,
    address: u32,
    stride: usize,
    width: usize,
    height: usize,
    format: u32,
    out: &mut [u16],
) -> Result<(), GeError> {
    let bpp = pixel_bytes(format)?;
    if width > 1024 || height > 1024 || stride < width || stride > 2048 {
        return Err(GeError::Invalid("invalid framebuffer dimensions or stride"));
    }
    if address as usize & (bpp - 1) != 0 {
        return Err(GeError::Invalid("misaligned framebuffer"));
    }
    if out.len() != width * height {
        return Err(GeError::Invalid("invalid RGB565 output length"));
    }
    if out.is_empty() {
        return Ok(());
    }
    memory.check_range(address, ((height - 1) * stride + width) * bpp)?;
    let rgb565 = |r: u8, g: u8, b: u8| {
        (u16::from(r) >> 3) << 11 | (u16::from(g) >> 2) << 5 | u16::from(b) >> 3
    };
    let mut scratch = [0; 1024 * 4];
    for (y, row) in out.chunks_exact_mut(width).enumerate() {
        let start = address + (y * stride * bpp) as u32;
        // Most rows can be borrowed whole. A translated VRAM mirror may split one.
        let source = match memory.read(start, width * bpp) {
            Ok(bytes) => bytes,
            Err(crate::MemoryError::NonContiguous { .. }) => {
                let bytes = &mut scratch[..width * bpp];
                memory.read_into(start, bytes)?;
                bytes
            }
            Err(e) => return Err(e.into()),
        };
        if format == 3 {
            for (dst, p) in row.iter_mut().zip(source.chunks_exact(4)) {
                *dst = rgb565(p[0], p[1], p[2]);
            }
        } else {
            for (dst, p) in row.iter_mut().zip(source.chunks_exact(2)) {
                let value = u16::from_le_bytes([p[0], p[1]]);
                let [r, g, b, _] = unpack(u32::from(value), format);
                *dst = rgb565(r, g, b);
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct Vertex {
    position: [f32; 4],
    color: [f32; 4],
    secondary: [f32; 3],
    uv: [f32; 2],
    tex_q: f32,
    fog: f32,
}

impl Vertex {
    fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            position: std::array::from_fn(|i| {
                self.position[i] + (other.position[i] - self.position[i]) * t
            }),
            color: std::array::from_fn(|i| self.color[i] + (other.color[i] - self.color[i]) * t),
            secondary: std::array::from_fn(|i| {
                self.secondary[i] + (other.secondary[i] - self.secondary[i]) * t
            }),
            uv: std::array::from_fn(|i| self.uv[i] + (other.uv[i] - self.uv[i]) * t),
            tex_q: self.tex_q + (other.tex_q - self.tex_q) * t,
            fog: self.fog + (other.fog - self.fog) * t,
        }
    }

    fn finite(self) -> bool {
        self.position.iter().all(|value| value.is_finite())
    }
}

struct Layout {
    weights: Option<(usize, usize, usize)>,
    uv: Option<(usize, usize)>,
    color: Option<(usize, u32)>,
    normal: Option<(usize, usize)>,
    position: usize,
    position_kind: usize,
    stride: usize,
    one_size: usize,
    morph_count: usize,
    index_bytes: usize,
    through: bool,
}

#[derive(Clone, Copy, Default)]
struct ModelVertex {
    position: [f32; 4],
    normal: [f32; 4],
    color: [f32; 4],
    uv: [f32; 2],
}

impl Layout {
    fn new(ge: &Ge) -> Result<Self, GeError> {
        let value = ge.registers[0x12];
        let weight_kind = (value >> 9) as usize & 3;
        let morph_count = (((value >> 18) & 7) + 1) as usize;
        let through = value & (1 << 23) != 0;
        let sizes = [0, 1, 2, 4];
        let mut offset = 0;
        let mut largest = 1;
        let mut attribute = |kind: usize, count: usize| {
            let size = sizes[kind];
            if size == 0 {
                return None;
            }
            offset = (offset + size - 1) & !(size - 1);
            let start = offset;
            offset += size * count;
            largest = largest.max(size);
            Some((start, size))
        };
        let weight_count = (((value >> 14) & 7) + 1) as usize;
        let weights =
            attribute(weight_kind, weight_count).map(|(offset, size)| (offset, size, weight_count));
        let uv = attribute(value as usize & 3, 2);
        let color_kind = (value >> 2) & 7;
        let color = match color_kind {
            0 => None,
            4..=7 => {
                let (start, _) = attribute(if color_kind == 7 { 3 } else { 2 }, 1).unwrap();
                Some((start, color_kind - 4))
            }
            _ => return Err(ge.unsupported("vertex color format")),
        };
        let normal = attribute((value >> 5) as usize & 3, 3);
        let position_kind = (value >> 7) as usize & 3;
        let Some((position, _)) = attribute(position_kind, 3) else {
            return Err(ge.unsupported("missing vertex position"));
        };
        let one_size = (offset + largest - 1) & !(largest - 1);
        let stride = one_size * morph_count;
        let index_bytes = match (value >> 11) & 3 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4, // Hardware ignores the upper 16 bits of a 32-bit index.
        };
        // Generated coordinates replace the vertex UVs unless the texture
        // matrix takes them as its source. Through mode always uses raw UVs.
        let mapping = ge.registers[0xc0];
        let use_uv = through || match mapping & 3 {
            1 => (mapping >> 8) & 3 == 1,
            2 => false,
            _ => true,
        };
        Ok(Self {
            // Through mode still consumes the full stride, but bypasses skinning.
            weights: weights.filter(|_| !through),
            uv: uv.filter(|_| use_uv),
            color,
            normal,
            position,
            position_kind,
            stride,
            one_size,
            morph_count,
            index_bytes,
            through,
        })
    }

    fn vertex(&self, ge: &Ge, memory: &Memory, index: usize) -> Result<Vertex, GeError> {
        self.transform(ge, self.decode(ge, memory, index)?)
    }

    fn lit(ge: &Ge) -> bool {
        ge.registers[0x17] & 1 != 0 && ge.registers[0xd3] & 1 == 0
    }

    fn decode(&self, ge: &Ge, memory: &Memory, index: usize) -> Result<ModelVertex, GeError> {
        let offset = index
            .checked_mul(self.stride)
            .ok_or(GeError::Invalid("vertex offset overflow"))?;
        let address = ge
            .vertex_address
            .checked_add(offset as u32)
            .ok_or(GeError::Invalid("vertex address overflow"))?;
        // Vertices generally lie in plain RAM. Only a translated VRAM row that
        // crosses a physical boundary needs to be assembled before decoding.
        let copied;
        let bytes = match memory.read(address, self.stride) {
            Ok(bytes) => bytes,
            Err(crate::MemoryError::NonContiguous { .. }) => {
                copied = memory.read_copy(address, self.stride)?;
                &copied
            }
            Err(e) => return Err(e.into()),
        };
        self.decode_bytes(ge, bytes)
    }

    fn decode_bytes(&self, ge: &Ge, bytes: &[u8]) -> Result<ModelVertex, GeError> {
        let short = |offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
        let float =
            |offset: usize| f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        let scale8 = if self.through { 1.0 } else { 1.0 / 128.0 };
        let scale16 = if self.through { 1.0 } else { 1.0 / 32768.0 };
        let unsigned = |at: usize, size: usize| match size {
            1 => f32::from(bytes[at]) * scale8,
            2 => f32::from(short(at)) * scale16,
            _ => float(at),
        };
        let signed = |at: usize, size: usize| match size {
            1 => bytes[at] as i8 as f32 / 128.0,
            2 => short(at) as i16 as f32 / 32768.0,
            _ => float(at),
        };
        let mut position = [0.0; 4];
        let mut normal = [0.0; 4];
        let mut color = [0.0; 4];
        let mut uv = [0.0; 2];
        let mut weights = [0.0; 8];
        let morphs = if self.through { 1 } else { self.morph_count };
        // Lighting and environment mapping read world normals. Texture projection
        // can also use a raw or normalized model normal. Other draws use neither.
        let mapping = ge.registers[0xc0];
        let need_normal = !self.through
            && (Self::lit(ge) || mapping & 3 == 2 || (mapping & 3 == 1 && mapping & 0x200 != 0));
        let normal_attr = self.normal.filter(|_| need_normal);
        let position_size = [0, 1, 2, 4][self.position_kind];
        for morph in 0..morphs {
            let base = morph * self.one_size;
            let factor = if morphs == 1 {
                1.0
            } else {
                f32::from_bits(ge.registers[0x2c + morph] << 8)
            };
            for i in 0..3 {
                let at = base + self.position + i * position_size;
                let value = if self.through {
                    match self.position_kind {
                        1 => 0.0,
                        2 if i == 2 => f32::from(short(at)),
                        2 => short(at) as i16 as f32,
                        _ => float(at),
                    }
                } else {
                    signed(at, position_size)
                };
                position[i] += value * factor;
                if let Some((offset, size)) = normal_attr {
                    normal[i] += signed(base + offset + i * size, size) * factor;
                }
            }
            if let Some((offset, format)) = self.color {
                let offset = base + offset;
                let value = if format == 3 {
                    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
                } else {
                    u32::from(short(offset))
                };
                for (out, value) in color.iter_mut().zip(unpack(value, format)) {
                    *out += f32::from(value) * factor;
                }
            }
            if let Some((offset, size)) = self.uv {
                for (i, out) in uv.iter_mut().enumerate() {
                    *out += unsigned(base + offset + i * size, size) * factor;
                }
            }
            if let Some((offset, size, count)) = self.weights {
                for (bone, out) in weights[..count].iter_mut().enumerate() {
                    *out += unsigned(base + offset + bone * size, size) * factor;
                }
            }
        }
        if self.color.is_none() {
            let rgb = ge.registers[0x55].to_le_bytes();
            color = [
                f32::from(rgb[0]),
                f32::from(rgb[1]),
                f32::from(rgb[2]),
                (ge.registers[0x58] & 255) as f32,
            ];
        }
        position[3] = 1.0;
        if self.through {
            position[2] = (position[2] as i32).clamp(0, 65535) as f32;
        } else if let Some((_, _, count)) = self.weights {
            let mut skinned_position = [0.0, 0.0, 0.0, 1.0];
            let mut skinned_normal = [0.0; 4];
            for (bone, &weight) in weights.iter().enumerate().take(count) {
                let matrix: &[f32; 12] = ge.bones[bone * 12..bone * 12 + 12].try_into().unwrap();
                let point = transform43(matrix, position);
                for i in 0..3 {
                    skinned_position[i] += point[i] * weight;
                }
                if need_normal {
                    let direction = transform43(matrix, normal);
                    for i in 0..3 {
                        skinned_normal[i] += direction[i] * weight;
                    }
                }
            }
            position = skinned_position;
            normal = skinned_normal;
        }
        Ok(ModelVertex {
            position,
            normal,
            color,
            uv,
        })
    }

    fn transform(&self, ge: &Ge, model: ModelVertex) -> Result<Vertex, GeError> {
        let ModelVertex {
            mut position,
            normal,
            mut color,
            mut uv,
        } = model;
        let mut fog = 1.0;
        let mut secondary = [0.0; 3];
        let mut tex_q = 1.0;
        let model_position = position;
        let model_normal = normal;
        if !self.through {
            let world_position = transform43(&ge.world, position);
            let lit = Self::lit(ge);
            let world_normal = if lit || ge.registers[0xc0] & 3 == 2 {
                transform43(&ge.world, normal)
            } else {
                normal
            };
            if lit {
                (color, secondary) =
                    light_vertex(ge, world_position, world_normal, color, self.color.is_some())?;
            }
            position = transform43(&ge.view, world_position);
            fog = (position[2] + f32::from_bits(ge.registers[0xcd] << 8))
                * f32::from_bits(ge.registers[0xce] << 8);
            position = transform44(&ge.projection, position);
            match ge.registers[0xc0] & 3 {
                1 => {
                    let source = match (ge.registers[0xc0] >> 8) & 3 {
                        0 => model_position,
                        1 => [uv[0], uv[1], 0.0, 1.0],
                        2 => {
                            let n = normalize([model_normal[0], model_normal[1], model_normal[2]]);
                            [n[0], n[1], n[2], 1.0]
                        }
                        _ => [model_normal[0], model_normal[1], model_normal[2], 1.0],
                    };
                    let generated = transform43(&ge.texture_matrix, source);
                    uv = [generated[0], generated[1]];
                    tex_q = generated[2];
                }
                2 => {
                    let n = normalize([world_normal[0], world_normal[1], world_normal[2]]).map(
                        |value| {
                            if ge.registers[0x51] & 1 == 0 {
                                value
                            } else {
                                -value
                            }
                        },
                    );
                    for (axis, out) in uv.iter_mut().enumerate() {
                        let light = ((ge.registers[0xc1] >> (axis * 8)) & 3) as usize;
                        let light_position: [f32; 3] = std::array::from_fn(|i| {
                            f32::from_bits(ge.registers[0x63 + light * 3 + i] << 8)
                        });
                        let difference = if (ge.registers[0x5f + light] >> 8) & 3 == 0 {
                            light_position
                        } else {
                            std::array::from_fn(|i| light_position[i] - world_position[i])
                        };
                        let mut direction = normalize(difference);
                        if ge.registers[0x5f + light] & 3 == 1 {
                            let view = view_direction(ge);
                            direction = normalize(std::array::from_fn(|i| direction[i] + view[i]));
                        }
                        *out = (1.0 + dot(n, direction)) * 0.5;
                    }
                }
                _ => {
                    for (i, out) in uv.iter_mut().enumerate() {
                        *out = *out * f32::from_bits(ge.registers[0x48 + i] << 8)
                            + f32::from_bits(ge.registers[0x4a + i] << 8);
                    }
                }
            }
            for (i, out) in uv.iter_mut().enumerate() {
                *out *= (1u32 << ((ge.registers[0xb8] >> (i * 8)) & 15)) as f32;
            }
        }
        Ok(Vertex {
            position,
            color,
            secondary,
            uv,
            tex_q,
            fog,
        })
    }
}

fn transform43(matrix: &[f32; 12], vertex: [f32; 4]) -> [f32; 4] {
    let mut out = [0.0, 0.0, 0.0, 1.0];
    for row in 0..3 {
        out[row] = (0..4)
            .map(|column| matrix[column * 3 + row] * vertex[column])
            .sum();
    }
    out
}

fn transform44(matrix: &[f32; 16], vertex: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|row| {
        (0..4)
            .map(|column| matrix[column * 4 + row] * vertex[column])
            .sum()
    })
}

fn normalize(vector: [f32; 3]) -> [f32; 3] {
    let length = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if length > 0.0 {
        vector.map(|value| value / length)
    } else {
        [0.0; 3]
    }
}

fn dot(left: [f32; 3], right: [f32; 3]) -> f32 {
    (0..3).map(|i| left[i] * right[i]).sum()
}

fn view_direction(ge: &Ge) -> [f32; 3] {
    let direction = normalize([ge.view[2], ge.view[5], ge.view[8]]);
    if direction == [0.0; 3] {
        [0.0, 0.0, 1.0]
    } else {
        direction
    }
}

fn light_vertex(
    ge: &Ge,
    position: [f32; 4],
    normal: [f32; 4],
    color: [f32; 4],
    has_color: bool,
) -> Result<([f32; 4], [f32; 3]), GeError> {
    let r = &ge.registers;
    let rgb = |command: usize| {
        let bytes = r[command].to_le_bytes();
        [
            f32::from(bytes[0]),
            f32::from(bytes[1]),
            f32::from(bytes[2]),
        ]
    };
    let vector = |command: usize| std::array::from_fn(|i| f32::from_bits(r[command + i] << 8));
    let material = |command: usize, flag: u32| {
        if has_color && r[0x53] & flag != 0 {
            [color[0], color[1], color[2]]
        } else {
            rgb(command)
        }
    };
    let ambient = material(0x55, 1);
    let diffuse = material(0x56, 2);
    let specular = material(0x57, 4);
    let alpha = if has_color && r[0x53] & 1 != 0 {
        color[3]
    } else {
        (r[0x58] & 255) as f32
    };
    let global = rgb(0x5c);
    let emissive = rgb(0x54);
    let mut result: [f32; 3] =
        std::array::from_fn(|i| emissive[i] + ambient[i] * global[i] / 255.0);
    let mut specular_sum = [0.0; 3];
    let normal = normalize([normal[0], normal[1], normal[2]])
        .map(|value| if r[0x51] & 1 == 0 { value } else { -value });
    let power = f32::from_bits(r[0x5b] << 8).max(0.0);
    for light in 0..4 {
        if r[0x18 + light] & 1 == 0 {
            continue;
        }
        let kind = (r[0x5f + light] >> 8) & 3;
        let light_position = vector(0x63 + light * 3);
        let difference = if kind == 0 {
            light_position
        } else {
            std::array::from_fn(|i| light_position[i] - position[i])
        };
        let mut direction = normalize(difference);
        let mut attenuation = 1.0;
        if kind != 0 {
            let distance = dot(difference, difference).sqrt();
            if distance == 0.0 {
                direction = [0.0, 0.0, 1.0];
            }
            let coefficients = vector(0x7b + light * 3);
            let denominator = coefficients[0]
                + coefficients[1] * distance
                + coefficients[2] * distance * distance;
            attenuation = if denominator > 0.0 {
                denominator.recip().min(1.0)
            } else {
                0.0
            };
            if kind >= 2 {
                let spot = normalize(vector(0x6f + light * 3));
                let cosine = dot(direction, spot);
                let cutoff = f32::from_bits(r[0x8b + light] << 8);
                attenuation *= if cosine >= cutoff {
                    cosine
                        .max(0.0)
                        .powf(f32::from_bits(r[0x87 + light] << 8).max(0.0))
                } else {
                    0.0
                };
            }
        }
        let ambient_light = rgb(0x8f + light * 3);
        let diffuse_light = rgb(0x90 + light * 3);
        let raw_diffuse_dot = dot(normal, direction);
        let diffuse_dot = raw_diffuse_dot.max(0.0);
        let powered = r[0x5f + light] & 3 == 2;
        let diffuse_strength = if powered {
            diffuse_dot.powf(power)
        } else {
            diffuse_dot
        };
        let specular_strength = if r[0x5f + light] & 3 == 1 && raw_diffuse_dot >= 0.0 {
            let view = view_direction(ge);
            let half = normalize(std::array::from_fn(|i| direction[i] + view[i]));
            dot(normal, half).max(0.0).powf(power)
        } else {
            0.0
        };
        let specular_light = rgb(0x91 + light * 3);
        for channel in 0..3 {
            result[channel] += attenuation
                * (ambient[channel] * ambient_light[channel]
                    + diffuse_strength * diffuse[channel] * diffuse_light[channel])
                / 255.0;
            specular_sum[channel] +=
                attenuation * specular_strength * specular[channel] * specular_light[channel]
                    / 255.0;
        }
    }
    if r[0x5e] & 1 == 0 {
        for channel in 0..3 {
            result[channel] += specular_sum[channel];
        }
        specular_sum = [0.0; 3];
    }
    Ok((
        [
            result[0].clamp(0.0, 255.0),
            result[1].clamp(0.0, 255.0),
            result[2].clamp(0.0, 255.0),
            (alpha * (r[0x5d] & 255) as f32 / 255.0).clamp(0.0, 255.0),
        ],
        specular_sum,
    ))
}

struct Fragment {
    depth: f32,
    color: Color,
    secondary: [f32; 3],
    uv: [f32; 2],
    fog: f32,
    gradient: f32,
    reciprocal_w: f32,
}

impl Fragment {
    fn from_vertex(vertex: Vertex) -> Self {
        Self {
            depth: vertex.position[2],
            color: vertex.color.map(|value| value.clamp(0.0, 255.0) as u8),
            secondary: vertex.secondary,
            uv: vertex.uv.map(|value| value / vertex.tex_q),
            fog: vertex.fog,
            gradient: 0.0,
            reciprocal_w: vertex.position[3].recip(),
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

/// A batch of rows drawn on one core: the framebuffer's rows (and, when the batch touches depth,
/// the depth's rows) as they are now, shaded from and into their bytes, and written back in order.
/// An error stops its band at its own row, with the rows before it applied.
struct Band {
    /// The band's first row, the region's first column, and its width.
    top: i32,
    left: i32,
    width: usize,
    bpp: usize,
    /// The framebuffer's rows: `width` pixels of `bpp` bytes each - or, for a band whose draw
    /// fills every byte it writes, the one row its region is filled with.
    bytes: Vec<u8>,
    /// The depth's rows, when they are staged: `width` pixels of two bytes each.
    depth: Vec<u8>,
    /// Whether `bytes` is the fill's one row rather than one row per staged row.
    filled: bool,
    /// The shaded rows, up to the failed one, and the band's written pixels.
    applied: usize,
    pixels: u64,
    /// The first error the band met, after the rows before it.
    error: Option<GeError>,
}

impl Band {
    /// Stages the region's rows of `ys` as they are now, one band's rows at a time. `contents`
    /// says the staged bytes matter: a sprite that clears every channel fills its rows and its
    /// depth from the fragment's color alone, so its band stages the zeros to fill and skips the
    /// reads of bytes it only writes over - and stages one row for the band, since every row a
    /// fill shades holds the same bytes.
    fn stage(
        p: &Pipeline,
        memory: &Memory,
        region: Rect,
        ys: std::ops::Range<i32>,
        depth: bool,
        contents: bool,
    ) -> Band {
        let width = (region.right - region.left) as usize;
        let rows = (ys.end - ys.start) as usize;
        let mut band = Band {
            top: ys.start,
            left: region.left,
            width,
            bpp: p.bpp,
            bytes: vec![0; if contents { rows } else { 1 } * width * p.bpp],
            depth: Vec::new(),
            applied: 0,
            pixels: 0,
            error: None,
            filled: !contents,
        };
        if depth {
            band.depth = vec![0; rows * width * 2];
        }
        for row in 0..rows {
            if contents {
                let y = ys.start + row as i32;
                // `Pipeline::new` checked these rows' ranges, so the staged reads cannot fail.
                memory
                    .read_into(
                        p.frame + ((y as usize * p.stride + region.left as usize) * p.bpp) as u32,
                        &mut band.bytes[row * width * p.bpp..(row + 1) * width * p.bpp],
                    )
                    .expect("a staged framebuffer row outside the checked range");
                if depth {
                    memory
                        .read_into(
                            p.depth + ((y as usize * p.depth_stride + region.left as usize) * 2) as u32,
                            &mut band.depth[row * width * 2..(row + 1) * width * 2],
                        )
                        .expect("a staged depth row inside the checked range");
                }
            }
            band.applied = row + 1;
        }
        band
    }

    /// Writes the band's shaded rows back in order, colour and (when staged) depth.
    fn apply(&self, p: &Pipeline, memory: &mut Memory) -> Result<(), GeError> {
        for row in 0..self.applied {
            let y = self.top + row as i32;
            // A fill's band holds the one row every applied row writes.
            let at = if self.filled { 0 } else { row * self.width * self.bpp };
            memory.load(
                p.frame + ((y as usize * p.stride + self.left as usize) * self.bpp) as u32,
                &self.bytes[at..at + self.width * self.bpp],
            )?;
            if !self.depth.is_empty() {
                memory.load(
                    p.depth + ((y as usize * p.depth_stride + self.left as usize) * 2) as u32,
                    &self.depth[row * self.width * 2..(row + 1) * self.width * 2],
                )?;
            }
        }
        Ok(())
    }
}

/// Direct draws write to memory and parallel draws to each worker's band.
/// Source collects the position, tint and UV for the indexed fan cache before blending.
enum Target<'m> {
    Direct(&'m mut Memory),
    Source(&'m mut Vec<(i32, i32, Color, [f32; 2])>),
    Band { memory: &'m Memory, band: &'m mut Band },
}

/// Which pixels of a row a triangle covers, from its edges in whole sixteenths of a pixel. Screen corners
/// are snapped to sixteenths, so within ±32768 pixels the `f64` edge functions the pixels are tested with
/// are exact (products of at most 40 bits), and 256 times each is the integer `k - 16·dy·x` here: the same
/// test, solved for x once a row instead of tried at every pixel of the bounding box.
struct Spans {
    /// Each edge's start (x, y), its direction (dx, dy) and 1 when a pixel exactly on it is left out.
    edges: [[i64; 5]; 3],
}

impl Spans {
    fn new(edges: [(Vertex, Vertex); 3], include: [bool; 3]) -> Option<Self> {
        let fixed = |value: f32| (value.abs() <= 32768.0).then_some((value * 16.0) as i64);
        let mut out = [[0; 5]; 3];
        for (slot, ((p, q), included)) in out.iter_mut().zip(edges.into_iter().zip(include)) {
            let (px, py) = (fixed(p.position[0])?, fixed(p.position[1])?);
            let (qx, qy) = (fixed(q.position[0])?, fixed(q.position[1])?);
            *slot = [px, py, qx - px, qy - py, i64::from(!included)];
        }
        Some(Self { edges: out })
    }

    /// The covered pixels of row `y` within `left..right`.
    fn row(&self, y: i32, left: i32, right: i32) -> std::ops::Range<i32> {
        let (mut from, mut to) = (i64::from(left), i64::from(right));
        let sample_y = 16 * i64::from(y) + 8;
        for &[px, py, dx, dy, bias] in &self.edges {
            // At pixel x, 256 times the edge function is k + bias - step·x; the pixel is in from bias up.
            let k = dx * (sample_y - py) - dy * (8 - px) - bias;
            let step = 16 * dy;
            match step.cmp(&0) {
                std::cmp::Ordering::Equal if k < 0 => return left..left,
                std::cmp::Ordering::Equal => {}
                std::cmp::Ordering::Greater => to = to.min(k.div_euclid(step) + 1),
                std::cmp::Ordering::Less => from = from.max(-k.div_euclid(-step)),
            }
        }
        if from >= to { left..left } else { from as i32..to as i32 }
    }
}

struct Pipeline<'a> {
    ge: &'a Ge,
    bounds: Rect,
    format: u32,
    bpp: usize,
    frame: u32,
    stride: usize,
    depth: u32,
    depth_stride: usize,
    clear: u32,
    through: bool,
    pretransformed: bool,
    texture: Option<Texture<'a>>,
    /// The blend's registers, read once a primitive; None when blending is off.
    blend: Option<Blend>,
    tests: Tests,
}

/// The registers of the tests and writes after texturing, read once a primitive.
#[derive(Clone, Copy, PartialEq)]
struct Tests {
    /// The stored alpha's bits that are stencil, by framebuffer format.
    stencil_mask: u8,
    stencil: bool,
    stencil_function: u32,
    stencil_test_mask: u8,
    stencil_reference: u8,
    /// The stencil operations on a failed stencil test, a failed depth test and a pass.
    stencil_ops: [u32; 3],
    /// The stored alpha bits the write mask keeps.
    alpha_keep: u8,
    depth_test: bool,
    depth_function: u32,
    depth_write: bool,
    /// The secondary color's factor: 2 with a texture and color doubling.
    doubling: f32,
    /// The fog color, when fog is on.
    fog: Option<[u8; 4]>,
    /// The alpha test's function, mask and masked reference.
    alpha_test: Option<(u32, u8, u8)>,
    /// The color test's function, mask and masked reference.
    color_test: Option<(u32, u32, u32)>,
    logic: Option<u32>,
    /// The dither matrix by row and column, when dithering is on.
    dither: Option<[[i32; 4]; 4]>,
    write_mask: u32,
}

impl Tests {
    fn new(r: &[u32], format: u32, through: bool, textured: bool) -> Tests {
        let stencil_mask = [0u8, 0x80, 0xf0, 0xff][format as usize];
        let color_mask = r[0xda] & 0x00ff_ffff;
        Tests {
            stencil_mask,
            stencil: r[0x24] & 1 != 0,
            stencil_function: r[0xdc] & 7,
            stencil_test_mask: (r[0xdc] >> 16) as u8 & stencil_mask,
            stencil_reference: (r[0xdc] >> 8) as u8 & stencil_mask,
            stencil_ops: [r[0xdd] & 7, (r[0xdd] >> 8) & 7, (r[0xdd] >> 16) & 7],
            alpha_keep: r[0xe9] as u8,
            depth_test: r[0x23] & 1 != 0,
            depth_function: r[0xde] & 7,
            depth_write: r[0x23] & 1 != 0 && r[0xe7] & 1 == 0,
            doubling: if textured && r[0xc9] & 0x1_0000 != 0 { 2.0 } else { 1.0 },
            fog: (!through && r[0x1f] & 1 != 0).then(|| r[0xcf].to_le_bytes()),
            alpha_test: (r[0x22] & 1 != 0).then(|| {
                let mask = (r[0xdb] >> 16) as u8;
                (r[0xdb] & 7, mask, (r[0xdb] >> 8) as u8 & mask)
            }),
            color_test: (r[0x27] & 1 != 0).then_some((r[0xd8] & 3, color_mask, r[0xd9] & color_mask)),
            logic: (r[0x28] & 1 != 0).then_some(r[0xe6] & 15),
            dither: (format != 3 && r[0x20] & 1 != 0).then(|| {
                std::array::from_fn(|y| {
                    std::array::from_fn(|x| (((r[0xe2 + y] >> (x * 4)) & 15) << 28) as i32 >> 28)
                })
            }),
            write_mask: (r[0xe8] & 0x00ff_ffff) | ((r[0xe9] & 255) << 24),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Blend {
    source: u32,
    dest: u32,
    equation: u32,
    fixed_source: [i32; 3],
    fixed_dest: [i32; 3],
    /// The blend almost every 2D draw uses: the source's alpha for the source, and for the destination
    /// one minus it or the fixed color, added. `Pipeline::back` takes a shorter way for it.
    alpha: bool,
}

impl Blend {
    fn new(r: &[u32]) -> Option<Blend> {
        let fixed = |value: u32| std::array::from_fn(|channel| ((value >> (channel * 8)) & 255) as i32);
        (r[0x21] & 1 != 0).then(|| {
            let (source, dest, equation) = (r[0xdf] & 15, (r[0xdf] >> 4) & 15, (r[0xdf] >> 8) & 7);
            Blend {
                source,
                dest,
                equation,
                fixed_source: fixed(r[0xe0]),
                fixed_dest: fixed(r[0xe1]),
                alpha: source == 2 && equation == 0 && (dest == 3 || dest == 10),
            }
        })
    }

    /// `blend_factor`, with the fixed colors ready.
    #[inline(always)]
    fn factor(kind: u32, source: Color, dest: Color, other: Color, fixed: [i32; 3]) -> [i32; 3] {
        match kind {
            0 => [other[0], other[1], other[2]].map(i32::from),
            1 => [other[0], other[1], other[2]].map(|c| 255 - i32::from(c)),
            2 => [i32::from(source[3]); 3],
            3 => [255 - i32::from(source[3]); 3],
            4 => [i32::from(dest[3]); 3],
            5 => [255 - i32::from(dest[3]); 3],
            6 => [i32::from(source[3]) * 2; 3],
            7 => [(255 - i32::from(source[3]) * 2).max(0); 3],
            8 => [i32::from(dest[3]) * 2; 3],
            9 => [(255 - i32::from(dest[3]) * 2).max(0); 3],
            _ => fixed,
        }
    }
}

impl<'a> Pipeline<'a> {
    fn new(ge: &'a Ge, memory: &Memory, through: bool) -> Result<Self, GeError> {
        let r = &ge.registers;
        let clear = if r[0xd3] & 1 != 0 { r[0xd3] } else { 0 };
        if clear == 0 {
            if r[0x25] & 1 != 0 {
                return Err(ge.unsupported("line antialiasing"));
            }
            if r[0x21] & 1 != 0 && (r[0xdf] >> 8) & 7 > 5 {
                return Err(ge.unsupported("blend equation"));
            }
        }
        let format = r[0xd2] & 3;
        let bpp = pixel_bytes(format)?;
        let frame = VRAM_BASE | (r[0x9c] & 0x001f_fff0);
        let stride = r[0x9d] as usize & 0x7fc;
        // Writing through the matching depth view stores the actual hardware
        // layout in physical VRAM. CPU and texture reads through that same
        // mirror then see linear depth values for the active translation.
        let depth_view = if format == 3 {
            0x0460_0000
        } else {
            0x0420_0000
        };
        let depth = depth_view | (r[0x9e] & 0x001f_fff0);
        let depth_stride = r[0x9f] as usize & 0x7fc;
        let left = (r[0x15] & 1023).max(r[0xd4] & 1023) as i32;
        let top = ((r[0x15] >> 10) & 1023).max((r[0xd4] >> 10) & 1023) as i32;
        let right = ((r[0x16] & 1023).min(r[0xd5] & 1023) + 1) as i32;
        let bottom = (((r[0x16] >> 10) & 1023).min((r[0xd5] >> 10) & 1023) + 1) as i32;
        let bounds = Rect {
            left,
            top,
            right,
            bottom,
        };
        if right > left && bottom > top {
            memory.check_range(
                frame,
                ((bottom as usize - 1) * stride + right as usize) * bpp,
            )?;
            if (clear == 0 && r[0x23] & 1 != 0) || clear & 0x400 != 0 {
                memory.check_range(
                    depth,
                    ((bottom as usize - 1) * depth_stride + right as usize) * 2,
                )?;
            }
        }
        let texture = if clear == 0 && r[0x1e] & 1 != 0 {
            Some(Texture::new(ge, memory, through)?)
        } else {
            None
        };
        Ok(Self {
            blend: Blend::new(r),
            tests: Tests::new(r, format, through, texture.is_some()),
            ge,
            bounds,
            format,
            bpp,
            frame,
            stride,
            depth,
            depth_stride,
            clear,
            through,
            pretransformed: false,
            texture,
        })
    }

    fn screen(&self, mut vertex: Vertex) -> Option<Vertex> {
        if !vertex.finite() {
            return None;
        }
        if !self.through && !self.pretransformed {
            let w = vertex.position[3];
            if w <= 0.0 {
                return None;
            }
            for i in 0..3 {
                let scale = f32::from_bits(self.ge.registers[0x42 + i] << 8);
                let center = f32::from_bits(self.ge.registers[0x45 + i] << 8);
                vertex.position[i] = vertex.position[i] / w * scale + center;
                if i < 2 {
                    vertex.position[i] -= (self.ge.registers[0x4c + i] & 0xffff) as f32 / 16.0;
                }
            }
        }
        vertex.position[0] = (vertex.position[0] * 16.0).trunc() / 16.0;
        vertex.position[1] = (vertex.position[1] * 16.0).trunc() / 16.0;
        vertex.finite().then_some(vertex)
    }

    fn pixel(
        &self,
        memory: &mut Memory,
        x: i32,
        y: i32,
        fragment: Fragment,
    ) -> Result<bool, GeError> {
        self.pixel_planned(memory, x, y, fragment, None)
    }

    #[inline]
    fn pixel_planned(
        &self,
        memory: &mut Memory,
        x: i32,
        y: i32,
        fragment: Fragment,
        plan: Option<SamplePlan>,
    ) -> Result<bool, GeError> {
        if !self.bounds.contains(x, y) {
            return Ok(false);
        }
        let address = self.frame + ((y as usize * self.stride + x as usize) * self.bpp) as u32;
        let previous = read_color(memory, address, self.format)?;
        let z = (fragment.depth as i32).clamp(0, 65535) as u16;
        if self.clear != 0 {
            if self.clear & 0x400 != 0 {
                let depth_address =
                    self.depth + ((y as usize * self.depth_stride + x as usize) * 2) as u32;
                memory.write_u16(depth_address, z)?;
            }
            write_color(memory, address, self.cleared(fragment.color, previous), self.format)?;
            return Ok(true);
        }
        let Some(color) = self.front(memory, &fragment, plan)? else {
            return Ok(false);
        };
        let t = &self.tests;
        let stencil = previous[3] & t.stencil_mask;
        let stencil_pass = !t.stencil
            || compare(
                t.stencil_function,
                u32::from(t.stencil_reference & t.stencil_test_mask),
                u32::from(stencil & t.stencil_test_mask),
            );
        let depth_address = self.depth + ((y as usize * self.depth_stride + x as usize) * 2) as u32;
        let depth_pass = !t.depth_test
            || compare(t.depth_function, u32::from(z), u32::from(memory.read_u16(depth_address)?));
        if !stencil_pass || !depth_pass {
            if t.stencil {
                let action = t.stencil_ops[usize::from(stencil_pass)];
                let mut value = previous;
                value[3] = stencil_op(action, stencil, t.stencil_reference, t.stencil_mask);
                value[3] = (value[3] & !t.alpha_keep) | (previous[3] & t.alpha_keep);
                write_color(memory, address, value, self.format)?;
            }
            return Ok(false);
        }
        if t.depth_write {
            memory.write_u16(depth_address, z)?;
        }
        // Framebuffer alpha is the stencil surface. Fragment alpha is used by
        // blending/testing, and only stencil operations change stored alpha.
        let stored_alpha = if t.stencil {
            stencil_op(t.stencil_ops[2], stencil, t.stencil_reference, t.stencil_mask)
        } else {
            previous[3]
        };
        write_color(memory, address, self.back(x, y, color, previous, stored_alpha), self.format)?;
        Ok(true)
    }

    /// A clear-mode fragment's color over `previous`: the channels the clear does not write keep theirs.
    #[inline]
    fn cleared(&self, mut color: Color, previous: Color) -> Color {
        if self.clear & 0x100 == 0 {
            color[..3].copy_from_slice(&previous[..3]);
        }
        if self.clear & 0x200 == 0 {
            color[3] = previous[3];
        }
        color
    }

    /// The stencil and depth tests of a fragment of depth `z` that passed `front`, over `previous` with the
    /// stored depth `stored_depth` (0 without a depth test), as `pixel_planned` applies them. Ok(the alpha
    /// to store) when it passes; Err(Some(color)) when it fails with the stencil on, the pixel then written
    /// as `color` (its stencil updated); Err(None) when it fails and nothing is written.
    #[inline]
    fn stencil_depth(&self, z: u16, stored_depth: u16, previous: Color) -> Result<u8, Option<Color>> {
        let t = &self.tests;
        let stencil = previous[3] & t.stencil_mask;
        let stencil_pass = !t.stencil
            || compare(
                t.stencil_function,
                u32::from(t.stencil_reference & t.stencil_test_mask),
                u32::from(stencil & t.stencil_test_mask),
            );
        let depth_pass = !t.depth_test || compare(t.depth_function, u32::from(z), u32::from(stored_depth));
        if !stencil_pass || !depth_pass {
            return Err(t.stencil.then(|| {
                let action = t.stencil_ops[usize::from(stencil_pass)];
                let mut value = previous;
                value[3] = stencil_op(action, stencil, t.stencil_reference, t.stencil_mask);
                value[3] = (value[3] & !t.alpha_keep) | (previous[3] & t.alpha_keep);
                value
            }));
        }
        Ok(if t.stencil {
            stencil_op(t.stencil_ops[2], stencil, t.stencil_reference, t.stencil_mask)
        } else {
            previous[3]
        })
    }

    /// The fragment's color after texturing, the secondary color and fog, or None when the alpha or color
    /// test discards it.
    #[inline]
    fn front(
        &self,
        memory: &Memory,
        fragment: &Fragment,
        plan: Option<SamplePlan>,
    ) -> Result<Option<Color>, GeError> {
        let texel = match &self.texture {
            Some(texture) => {
                let plan = plan.unwrap_or_else(|| texture.plan(fragment));
                Some(texture.sample_planned(memory, fragment.uv, plan)?)
            }
            None => None,
        };
        Ok(self.front_texel(fragment, texel))
    }

    /// `front` with the texture already sampled (None without a texture).
    #[inline]
    fn front_texel(&self, fragment: &Fragment, texel: Option<Color>) -> Option<Color> {
        let t = &self.tests;
        let mut color = fragment.color;
        if let (Some(texture), Some(texel)) = (&self.texture, texel) {
            color = texture.combine(color, texel);
        }
        if fragment.secondary != [0.0; 3] {
            for (channel, value) in color[..3].iter_mut().enumerate() {
                *value = (f32::from(*value) + fragment.secondary[channel] * t.doubling).clamp(0.0, 255.0)
                    as u8;
            }
        }
        if let Some(fog_color) = t.fog {
            let fog = fragment.fog.clamp(0.0, 1.0);
            for channel in 0..3 {
                color[channel] = (f32::from(color[channel]) * fog
                    + f32::from(fog_color[channel]) * (1.0 - fog))
                    .clamp(0.0, 255.0) as u8;
            }
        }
        if let Some((function, mask, reference)) = t.alpha_test
            && !compare(function, u32::from(color[3] & mask), u32::from(reference))
        {
            return None;
        }
        if let Some((function, mask, reference)) = t.color_test {
            let actual = u32::from_le_bytes(color) & mask;
            let passes = match function {
                0 => false,
                1 => true,
                2 => actual == reference,
                _ => actual != reference,
            };
            if !passes {
                return None;
            }
        }
        Some(color)
    }

    /// What a fragment that passed every test writes over `previous`: blending, the logic op, the stored
    /// alpha (the stencil), dither and the write mask.
    #[inline]
    fn back(&self, x: i32, y: i32, mut color: Color, previous: Color, stored_alpha: u8) -> Color {
        let t = &self.tests;
        if let Some(blend) = &self.blend
            && blend.alpha
            && t.logic.is_none()
            && t.dither.is_none()
        {
            // The general path below for a source-alpha blend: the same arithmetic without its tables.
            let alpha = i32::from(color[3]);
            let dest_factor = if blend.dest == 3 { [255 - alpha; 3] } else { blend.fixed_dest };
            for channel in 0..3 {
                let source = i32::from(color[channel]) * alpha / 255;
                let dest = i32::from(previous[channel]) * dest_factor[channel] / 255;
                color[channel] = (source + dest).clamp(0, 255) as u8;
            }
            color[3] = stored_alpha;
            let mask = t.write_mask;
            let value = (u32::from_le_bytes(color) & !mask) | (u32::from_le_bytes(previous) & mask);
            return value.to_le_bytes();
        }
        if let Some(blend) = &self.blend {
            let source_factor = Blend::factor(blend.source, color, previous, previous, blend.fixed_source);
            let dest_factor = Blend::factor(blend.dest, color, previous, color, blend.fixed_dest);
            for channel in 0..3 {
                let source = i32::from(color[channel]) * source_factor[channel] / 255;
                let dest = i32::from(previous[channel]) * dest_factor[channel] / 255;
                color[channel] = match blend.equation {
                    0 => source + dest,
                    1 => source - dest,
                    2 => dest - source,
                    3 => i32::from(color[channel].min(previous[channel])),
                    4 => i32::from(color[channel].max(previous[channel])),
                    _ => (source - dest).abs(),
                }
                .clamp(0, 255) as u8;
            }
        }
        if let Some(function) = t.logic {
            for channel in 0..3 {
                color[channel] = logic(function, color[channel], previous[channel]);
            }
        }
        color[3] = stored_alpha;
        if let Some(matrix) = &t.dither {
            let dither = matrix[y as usize & 3][x as usize & 3];
            for value in &mut color[..3] {
                *value = (i32::from(*value) + dither).clamp(0, 255) as u8;
            }
        }
        let mask = t.write_mask;
        let value = (u32::from_le_bytes(color) & !mask) | (u32::from_le_bytes(previous) & mask);
        value.to_le_bytes()
    }

    /// A short description of how this pipeline draws, for `PSP_GE_STATES`: the texture and its sampling,
    /// the blend, and the tests and writes that cost per pixel.
    fn signature(&self, primitive: u32) -> String {
        let t = &self.tests;
        let r = &self.ge.registers;
        let texture = match &self.texture {
            None => "untextured".to_string(),
            Some(texture) => format!(
                "tex fmt{} {}b{} {}{}{} fn{}{}",
                texture.format,
                texture.bits,
                if texture.swizzled { " swz" } else { "" },
                if texture.lod.minify_linear { "min-lin " } else { "min-near " },
                if texture.lod.magnify_linear { "mag-lin" } else { "mag-near" },
                if texture.lod.max_level > 0 { format!(" mip{}", texture.lod.max_level) } else { String::new() },
                r[0xc9] & 7,
                if r[0xc9] & 0x100 != 0 { "a" } else { "" },
            ),
        };
        let blend = match &self.blend {
            None => "noblend".to_string(),
            Some(b) => format!("blend {}/{}/{}", b.source, b.dest, b.equation),
        };
        format!(
            "{} {} {} {}bpp{}{}{}{}{}{}{}{} {}",
            ["pt", "ln", "ls", "tr", "ts", "tf", "sp", "?"][primitive as usize & 7],
            texture,
            blend,
            self.bpp * 8,
            if t.fog.is_some() { " fog" } else { "" },
            if t.alpha_test.is_some() { " atest" } else { "" },
            if t.color_test.is_some() { " ctest" } else { "" },
            if t.logic.is_some() { " logic" } else { "" },
            if t.dither.is_some() { " dither" } else { "" },
            if t.depth_test { " z" } else { "" },
            if t.depth_write { "w" } else { "" },
            if t.stencil { " stencil" } else { "" },
            if self.through { "through" } else if r[0x50] & 1 != 0 { "gouraud" } else { "flat" },
        )
    }

    /// Whether the texture level a plan samples could lie in this framebuffer's VRAM, or in the depth buffer
    /// the draw writes, so that a pixel drawn earlier in a row could be read back as a texel.
    fn texture_may_read_frame(&self, plan: Option<SamplePlan>) -> bool {
        let (Some(texture), Some(plan)) = (&self.texture, plan) else {
            return false;
        };
        let frame_start = self.frame as usize & 0x1f_ffff;
        let frame_end = frame_start + self.bounds.bottom.max(0) as usize * self.stride * self.bpp;
        // The depth buffer too, where the draw writes it: a texel read from it sees earlier pixels' depth.
        let depth_written = self.clear & 0x400 != 0 || (self.clear == 0 && self.tests.depth_write);
        let depth_start = self.depth as usize & 0x1f_ffff;
        let depth_end = depth_start + self.bounds.bottom.max(0) as usize * self.depth_stride * 2;
        (plan.level..=plan.level + usize::from(plan.fraction != 0)).any(|level| {
            let Some(Some((address, stride, _, height))) = texture.levels.get(level).copied() else {
                return true;
            };
            let in_vram = (0x0400_0000..0x0480_0000).contains(&(address & 0x3fff_ffff));
            let start = address as usize & 0x1f_ffff;
            // Up to four bytes a texel and whole rows: a generous bound for every format.
            let end = start + stride * height as usize * 4;
            in_vram
                && ((start < frame_end && frame_start < end)
                    || (depth_written && start < depth_end && depth_start < end))
        })
    }

    /// Whether a sprite's rows can be drawn whole through `shade_row`: states that read and write nothing
    /// but the framebuffer and the depth (a clear, a plain shade, a depth test, a stencil test), rows
    /// that do not overlap, and no texel that could be read back from this frame. Each row then gives the
    /// same pixels as `pixel_planned` at each pixel.
    fn rows_apply(&self, width: usize, plan: Option<SamplePlan>) -> bool {
        let r = &self.ge.registers;
        let plain = self.clear != 0 || r[0x23] & 1 == 0;
        let depth = self.clear == 0 && r[0x23] & 1 != 0 && self.depth_stride >= width;
        (plain || depth)
            && self.stride >= width
            && (self.clear & 0x400 == 0 || self.depth_stride >= width)
            && !self.texture_may_read_frame(plan)
    }

    /// Whether the depth buffer's rows over `rect` share bytes with the framebuffer's, when the draw
    /// stages the depth: a write to one is then a write to the other, which only a pixel at a time orders
    /// as the draw does.
    fn depth_overlaps_frame(&self, rect: Rect) -> bool {
        if !self.depth_staged() || rect.right <= rect.left || rect.bottom <= rect.top {
            return false;
        }
        let span = |base: u32, stride: usize, size: usize| {
            let start = base as usize & 0x1f_ffff;
            let first = start + (rect.top as usize * stride + rect.left as usize) * size;
            let last = start + ((rect.bottom as usize - 1) * stride + rect.right as usize) * size;
            first..last
        };
        let frame = span(self.frame, self.stride, self.bpp);
        let depth = span(self.depth, self.depth_stride, 2);
        frame.start < depth.end && depth.start < frame.end
    }

    /// Whether the depth's rows go to the bands with the framebuffer's: a clear writes it, a test reads it.
    fn depth_staged(&self) -> bool {
        self.clear & 0x400 != 0 || (self.clear == 0 && self.tests.depth_test)
    }

    /// The `clut_blend` table for a color and level, kept in the draw buffers from draw to draw.
    /// A game changes a sprite's color as often as it can change little else, and a sprite drawn
    /// without the table decodes its whole palette again - thousands of times over a level. The
    /// caches hold tables with everything they were built from, newest last, and answer a
    /// draw whose color, level, guards and palette are all as one of theirs was: a game mixing
    /// three text colors per line hits a cache that holds three, where one would thrash. A draw
    /// that misses pays the table's build and joins the caches, dropping the least recent. The
    /// size guard is the table's own: a small sprite of even a cached table draws without one,
    /// as it would without a cache.
    fn clut_table<'c>(
        &self,
        color: Color,
        level: usize,
        pixels: usize,
        cache: &'c mut Vec<ClutCache>,
    ) -> Option<&'c ClutBlend> {
        let texture = self.texture.as_ref()?;
        if !matches!(texture.bits, 4 | 8) || pixels < 1usize << texture.bits {
            return None;
        }
        match cache.iter().rev().position(|cache| cache.answers(self, color, level)) {
            Some(held) => {
                // The caches read newest first; the hit moves to the back, where misses join.
                let entry = cache.remove(cache.len() - 1 - held);
                cache.push(entry);
            }
            None => {
                let table = self.clut_blend(color, level, pixels)?;
                if cache.len() == 8 {
                    cache.remove(0);
                }
                cache.push(ClutCache::new(self, color, level, table));
            }
        }
        Some(&cache[cache.len() - 1].table)
    }

    /// The table `shade_row` runs instead of `front` and `back` per pixel, for a CLUT4/CLUT8 sprite
    /// sampled nearest from one level with a constant fragment color and nothing else after the
    /// combine: no clear, no stencil, depth or color test, no fog, no secondary color, logic op,
    /// dither or write mask, a 32-bit frame, no staged depth, and no blend or the source-alpha
    /// one `back` already takes a short way through. An alpha test answers per texel value, as one
    /// pass bit per entry. None when any of that fails or a palette entry does not decode (then
    /// the general loop answers, errors included).
    fn clut_blend(&self, color: Color, level: usize, pixels: usize) -> Option<ClutBlend> {
        if self.clear != 0 || self.format != 3 || self.depth_staged() {
            return None;
        }
        let t = &self.tests;
        if t.stencil
            || t.depth_test
            || t.depth_write
            || t.color_test.is_some()
            || t.fog.is_some()
            || t.logic.is_some()
            || t.dither.is_some()
            || t.write_mask != 0
        {
            return None;
        }
        let blend = match &self.blend {
            None => false,
            Some(blend) if blend.alpha => true,
            Some(_) => return None,
        };
        let texture = self.texture.as_ref()?;
        let entries = 1usize << texture.bits;
        if texture.bits != 4 && texture.bits != 8 || entries > 256 || pixels < entries {
            return None;
        }
        let palette = texture.palette(level);
        if texture.bits != 4 {
            // A CLUT8's tables, each collected straight into its box - one allocation a table,
            // and None if an entry cannot decode (the general loop answers, errors included).
            let colors = palette
                .iter()
                .map(|entry| Some(texture.combine(color, (*entry)?)))
                .collect::<Option<Box<[[u8; 4]]>>>()?;
            let parts = blend.then(|| {
                colors
                    .iter()
                    .map(|color| Self::blend_parts(self.blend.as_ref(), *color))
                    .collect::<Box<[_]>>()
            });
            // An alpha test asks one question of the combined color, which per texel value the
            // table answers once: the entry passes as `front_texel` would have, and a failing
            // pixel keeps its bytes as the general loop leaves it.
            let skip = t.alpha_test.map(|(function, mask, reference)| {
                colors
                    .iter()
                    .map(|color| compare(function, u32::from(color[3] & mask), u32::from(reference)))
                    .collect::<Box<[_]>>()
            });
            return Some(ClutBlend::Eight { colors, parts, skip });
        }
        // A CLUT4's tables live on the stack whole: the small sprites these tables serve are
        // exactly the ones for which an allocation per draw would cost more than the table saves.
        let mut colors = [[0u8; 4]; 16];
        for (slot, entry) in colors.iter_mut().zip(palette) {
            // `front_texel` of a texel: the combine of the fragment's color, which never changes
            // over a sprite, and no secondary, fog or test to apply (checked away above).
            *slot = texture.combine(color, (*entry)?);
        }
        let parts = blend.then(|| colors.map(|color| Self::blend_parts(self.blend.as_ref(), color)));
        let skip = t.alpha_test.map(|(function, mask, reference)| {
            colors.map(|color| compare(function, u32::from(color[3] & mask), u32::from(reference)))
        });
        Some(ClutBlend::Four { colors, parts, skip })
    }

    /// A table entry's blend halves: the source's `color * alpha / 255` per channel and its
    /// destination factor, one minus that alpha or the blend's fixed one.
    fn blend_parts(blend: Option<&Blend>, color: Color) -> [u8; 6] {
        let alpha = u32::from(color[3]);
        let (source, dest) = blend.map_or(([0u8; 3], [0u8; 3]), |blend| {
            (
                [0, 1, 2].map(|channel| (u32::from(color[channel]) * alpha / 255) as u8),
                if blend.dest == 3 {
                    [255 - color[3]; 3]
                } else {
                    blend.fixed_dest.map(|factor| factor as u8)
                },
            )
        });
        [source[0], source[1], source[2], dest[0], dest[1], dest[2]]
    }

    /// The row loop `shade_row` runs instead of its general loop, for a nearest 32-bit sprite with
    /// a constant fragment color and nothing per pixel but the decode, the combine, an alpha test
    /// and the blend: the same guards `clut_blend` keeps (no clear, no stencil, depth or color
    /// test, no fog, logic, dither or write mask, a 32-bit frame, no staged depth) and a 32-bit
    /// texture - any blend goes, `back`'s own arithmetic needs no more than the two rows. None
    /// when any of that fails.
    fn direct32(&self, color: Color) -> Option<Direct32> {
        if self.clear != 0 || self.format != 3 || self.depth_staged() {
            return None;
        }
        let t = &self.tests;
        if t.stencil
            || t.depth_test
            || t.depth_write
            || t.color_test.is_some()
            || t.fog.is_some()
            || t.logic.is_some()
            || t.dither.is_some()
            || t.write_mask != 0
        {
            return None;
        }
        if self.texture.as_ref()?.format != 3 {
            return None;
        }
        Some(Direct32 { color, test: t.alpha_test, blend: self.blend })
    }

    /// The same row loop for a filtered sprite: `fast_level` fetches and blends the texel where
    /// `direct32_row` read its bytes, and it samples plain stores only, formats `FastLevel`
    /// decodes. The guards are `direct32`'s; a row that cannot fetch within its level answers in
    /// the general loop, sampler fallbacks and errors included.
    fn direct_linear(&self, color: Color) -> Option<Direct32> {
        if self.clear != 0 || self.format != 3 || self.depth_staged() {
            return None;
        }
        let t = &self.tests;
        if t.stencil
            || t.depth_test
            || t.depth_write
            || t.color_test.is_some()
            || t.fog.is_some()
            || t.logic.is_some()
            || t.dither.is_some()
            || t.write_mask != 0
        {
            return None;
        }
        if self.texture.as_ref()?.format > 5 {
            return None;
        }
        Some(Direct32 { color, test: t.alpha_test, blend: self.blend })
    }

    /// The row blend for pixels that all share one fragment color - an untextured sprite's, a flat
    /// triangle's - drawn over a 32-bit frame with nothing sampling the fragment or reading a pixel
    /// back: no clear, no texture, the stencil, depth and color tests, fog, logic, dither and the
    /// write mask all off. The alpha test of a constant color answers once (Some(None): the draw
    /// writes nothing), and the blend's factors are constants whenever neither side reads what a
    /// pixel brings - the frame's alpha (kinds 4, 5, 8 and 9) for either side, or the frame as the
    /// source's factor (kinds 0 and 1, where the destination may still read the color).
    fn const_blend(
        &self,
        mut color: Color,
        secondary: [f32; 3],
        z: u16,
    ) -> Option<Option<ConstBlend>> {
        if self.format != 3 || self.texture.is_some() {
            return None;
        }
        // A clear-mode draw ignores the tests and the blend and stores the mode's channel halves
        // outright - and its depth, when the mode writes it.
        if self.clear != 0 {
            let depth = (self.clear & 0x400 != 0).then_some(z);
            let mode = match self.clear & 0x300 {
                0x100 => ConstMode::Store,
                0x200 => ConstMode::Alpha,
                0x300 => ConstMode::Full,
                _ => return None,
            };
            return Some(Some(ConstBlend { color, mode, depth }));
        }
        let t = &self.tests;
        if t.stencil
            || t.depth_test
            || t.depth_write
            || t.color_test.is_some()
            || t.fog.is_some()
            || t.logic.is_some()
            || t.dither.is_some()
            || t.write_mask != 0
        {
            return None;
        }
        // The color every pixel's `front_texel` answers, up to the test.
        if secondary != [0.0; 3] {
            for (channel, value) in color[..3].iter_mut().enumerate() {
                *value = (f32::from(*value) + secondary[channel] * t.doubling)
                    .clamp(0.0, 255.0) as u8;
            }
        }
        if let Some((function, mask, reference)) = t.alpha_test
            && !compare(function, u32::from(color[3] & mask), u32::from(reference))
        {
            return Some(None);
        }
        let mode = match &self.blend {
            None => ConstMode::Store,
            Some(blend) => {
                if !matches!(blend.source, 2 | 3 | 6 | 7 | 10..=15)
                    || !matches!(blend.dest, 0 | 1 | 2 | 3 | 6 | 7 | 10..=15)
                {
                    return None;
                }
                // The refused kinds are the only ones that read the frame (as `dest`) or the pixel;
                // what is left reads the color, its alpha, or the fixed registers alone.
                let source = Blend::factor(blend.source, color, color, color, blend.fixed_source);
                let dest = Blend::factor(blend.dest, color, color, color, blend.fixed_dest);
                let source = std::array::from_fn(|channel| i32::from(color[channel]) * source[channel] / 255);
                ConstMode::Blend(blend.equation, source, dest)
            }
        };
        Some(Some(ConstBlend { color, mode, depth: None }))
    }

    /// One sprite row from the framebuffer as it is now into `row`, the bytes to write at `xs.start`,
    /// and its depth row into `depth_row` when the batch stages depth; `staged` says `row` already
    /// holds the framebuffer's row (a band's staged one). Returns how many of its pixels are written
    /// (a discarded one keeps its bytes).
    #[allow(clippy::too_many_arguments)]
    fn shade_row(
        &self,
        memory: &Memory,
        y: i32,
        xs: std::ops::Range<i32>,
        fragment: impl Fn(i32) -> Fragment,
        plan: Option<SamplePlan>,
        columns: Option<&TexelColumns>,
        linear: Option<&LinearColumns>,
        clut: Option<&ClutBlend>,
        direct: Option<&Direct32>,
        constant: Option<&ConstBlend>,
        row: &mut [u8],
        staged: bool,
        mut depth_row: Option<&mut [u8]>,
    ) -> Result<u64, GeError> {
        let address = self.frame + ((y as usize * self.stride + xs.start as usize) * self.bpp) as u32;
        if self.clear & 0x300 == 0x300 {
            // A clear of every channel writes the sprite's color, and its depth, whatever was there.
            let value = pack(fragment(xs.start).color, self.format);
            let z = (fragment(xs.start).depth as i32).clamp(0, 65535) as u16;
            for bytes in row.chunks_exact_mut(self.bpp) {
                bytes.copy_from_slice(&value.to_le_bytes()[..self.bpp]);
            }
            if let Some(depth_row) = &mut depth_row {
                for bytes in depth_row.chunks_exact_mut(2) {
                    bytes.copy_from_slice(&z.to_le_bytes());
                }
            }
            return Ok(xs.len() as u64);
        }
        if !staged {
            memory.read_into(address, row)?;
        }
        // Every pixel is the same answer of one color over the row's bytes. No test reads a pixel
        // back and no pixel is discarded (`const_blend` already answered the one alpha test); a
        // clear's depth fills its staged row, as the pixel path would.
        if let Some(constant) = constant {
            constant.row(row);
            if let Some(z) = constant.depth
                && let Some(depth_row) = &mut depth_row
            {
                for bytes in depth_row.chunks_exact_mut(2) {
                    bytes.copy_from_slice(&z.to_le_bytes());
                }
            }
            return Ok(xs.len() as u64);
        }
        // The sprite row's texel row, borrowed once, when the texels lie in plainly mapped memory.
        let texels = match (columns, &self.texture) {
            (Some(columns), Some(texture)) if self.clear == 0 => texture
                .row_address(fragment(xs.start).uv[1], columns.level)
                .and_then(|address| address.checked_add(columns.first))
                .and_then(|address| memory.read(address, columns.span).ok())
                .map(|bytes| (texture, columns, bytes)),
            _ => None,
        };
        // A CLUT sprite whose combine and blend are worked out per texel value: a pixel takes its
        // texel byte, looks the entry up, and mixes it over the frame with `back`'s own arithmetic.
        // A row whose texels are not plainly borrowed answers in the general loop below.
        if let (Some(clut), Some((_, columns, texel_bytes)), None) = (clut, texels.as_ref(), &depth_row)
        {
            return Ok(Self::clut_row(texel_bytes, columns, clut, row));
        }
        // A 32-bit sprite whose pixels take only the combine, the test and the blend: the same
        // row's texel bytes, the same borrow pair, no table to look up. A filtered sprite's
        // `direct` is the linear row below, not this one.
        if let (Some(direct), Some((texture, columns, texel_bytes)), None) =
            (direct, texels.as_ref(), &depth_row)
            && linear.is_none()
        {
            return Ok(Self::direct32_row(texture, texel_bytes, columns, direct, row));
        }
        // The bilinear sprite row's texel rows and vertical fraction, worked out once: with the level's
        // reader, and None when anything about the row cannot be read that way (then every pixel takes the
        // general sampler).
        let bilinear_row = match (linear, &self.texture) {
            (Some(linear), Some(texture)) if self.clear == 0 => texture
                .axis(linear.level, fragment(xs.start).uv[1], false)
                .ok()
                .and_then(|(y, fraction)| {
                    let fast = texture.fast_level(memory, linear.level)?;
                    Some((linear, fast.row(y), fast.row(y.saturating_add(1)), fraction, fast))
                }),
            _ => None,
        };
        // The filtered sprite whose only per-pixel work is the fetch, the blend, the test and the
        // blend: the row's own fetches and fractions, without the general loop's unpack, probes
        // and calls. A row whose texels reach past the level's store keeps the general loop, the
        // sampler's fallbacks and errors included.
        if let (Some(direct), Some((linear, top, bottom, fraction, fast)), None) =
            (direct, bilinear_row.as_ref(), &depth_row)
        {
            let len = fast.bytes.len();
            if *top + linear.reach <= len && *bottom + linear.reach <= len {
                let texture = self.texture.as_ref().expect("the filtered row's texture");
                return Ok(Self::linear_row(texture, linear, *top, *bottom, *fraction, fast, direct, row));
            }
        }
        let mut written = 0;
        let first = xs.start;
        // A sprite's fragments differ only in their texture coordinates: the depth, and without a texture
        // the color that `front` makes (the alpha test included), are the same at every pixel.
        let first_fragment = fragment(first);
        let z = (first_fragment.depth as i32).clamp(0, 65535) as u16;
        let constant_front =
            (self.clear == 0 && self.texture.is_none()).then(|| self.front_texel(&first_fragment, None));
        for (x, bytes) in xs.zip(row.chunks_exact_mut(self.bpp)) {
            let raw = if self.bpp == 4 {
                u32::from_le_bytes(bytes.try_into().unwrap())
            } else {
                u32::from(u16::from_le_bytes(bytes.try_into().unwrap()))
            };
            let previous = unpack(raw, self.format);
            let depth = (x - first) as usize * 2;
            let color = if self.clear != 0 {
                if let Some(depth_row) = &mut depth_row {
                    depth_row[depth..depth + 2].copy_from_slice(&z.to_le_bytes());
                }
                self.cleared(first_fragment.color, previous)
            } else {
                let quick = bilinear_row.as_ref().and_then(|(linear, top, bottom, fraction, fast)| {
                    let (left, right, across) = linear.entries[(x - linear.left) as usize];
                    let colors = [
                        fast.fetch(*top, left)?,
                        fast.fetch(*top, right)?,
                        fast.fetch(*bottom, left)?,
                        fast.fetch(*bottom, right)?,
                    ];
                    Some(bilinear(colors, across, *fraction))
                });
                let front = if let Some(front) = constant_front {
                    front
                } else if let Some(texel) = quick {
                    self.front_texel(&first_fragment, Some(texel))
                } else if let Some((texture, columns, texels)) = texels {
                    let fragment = fragment(x);
                    let (offset, shift) = columns.offsets[(x - columns.left) as usize];
                    let at = (offset - columns.first) as usize;
                    let raw = match columns.bits {
                        4 => u32::from((texels[at] >> shift) & 15),
                        8 => u32::from(texels[at]),
                        16 => u32::from(u16::from_le_bytes([texels[at], texels[at + 1]])),
                        _ => u32::from_le_bytes(texels[at..at + 4].try_into().unwrap()),
                    };
                    self.front_texel(&fragment, Some(texture.decode(raw, columns.level)?))
                } else {
                    self.front(memory, &fragment(x), plan)?
                };
                let Some(color) = front else {
                    continue;
                };
                // The staged depth row decides the depth test; a failed pixel keeps its stored depth.
                let stored = depth_row
                    .as_ref()
                    .map_or(0, |depth_row| u16::from_le_bytes(depth_row[depth..depth + 2].try_into().unwrap()));
                match self.stencil_depth(z, stored, previous) {
                    Err(Some(value)) => {
                        // A failed stencil or depth test still updates the stored stencil.
                        let value = pack(value, self.format);
                        if self.bpp == 4 {
                            bytes.copy_from_slice(&value.to_le_bytes());
                        } else {
                            bytes.copy_from_slice(&(value as u16).to_le_bytes());
                        }
                        continue;
                    }
                    Err(None) => continue,
                    Ok(stored_alpha) => {
                        if let Some(depth_row) = &mut depth_row
                            && self.tests.depth_write
                        {
                            depth_row[depth..depth + 2].copy_from_slice(&z.to_le_bytes());
                        }
                        self.back(x, y, color, previous, stored_alpha)
                    }
                }
            };
            let value = pack(color, self.format);
            if self.bpp == 4 {
                bytes.copy_from_slice(&value.to_le_bytes());
            } else {
                bytes.copy_from_slice(&(value as u16).to_le_bytes());
            }
            written += 1;
        }
        Ok(written)
    }

    /// A CLUT sprite's row over its texel row: the table walk `shade_row` answers with, on its
    /// own for a row shaded in place over the frame's bytes (`split_row`'s borrow pair) as well
    /// as for a staged row. The row covers the sprite's whole width, as its columns do.
    fn clut_row(texels: &[u8], columns: &TexelColumns, clut: &ClutBlend, row: &mut [u8]) -> u64 {
        let (colors, parts, skip) = (clut.colors(), clut.parts(), clut.skip());
        let first = columns.first as usize;
        let mut written = 0;
        match parts {
            Some(parts) => {
                for ((offset, shift), bytes) in columns.offsets.iter().zip(row.chunks_exact_mut(4)) {
                    let at = (*offset - first as u32) as usize;
                    let raw = match columns.bits {
                        4 => usize::from((texels[at] >> shift) & 15),
                        _ => usize::from(texels[at]),
                    };
                    if skip.is_some_and(|skip| !skip[raw]) {
                        continue;
                    }
                    let previous = u32::from_le_bytes(bytes.try_into().unwrap()).to_le_bytes();
                    let part = &parts[raw];
                    // `back`'s source-alpha fast path: the source per channel was worked out
                    // with the entry, the destination is its factor times the frame's byte.
                    let [r, g, b, _] = previous.map(u32::from);
                    bytes.copy_from_slice(&[
                        (u32::from(part[0]) + r * u32::from(part[3]) / 255).min(255) as u8,
                        (u32::from(part[1]) + g * u32::from(part[4]) / 255).min(255) as u8,
                        (u32::from(part[2]) + b * u32::from(part[5]) / 255).min(255) as u8,
                        previous[3],
                    ]);
                    written += 1;
                }
            }
            None => {
                for ((offset, shift), bytes) in columns.offsets.iter().zip(row.chunks_exact_mut(4)) {
                    let at = (*offset - first as u32) as usize;
                    let raw = match columns.bits {
                        4 => usize::from((texels[at] >> shift) & 15),
                        _ => usize::from(texels[at]),
                    };
                    if skip.is_some_and(|skip| !skip[raw]) {
                        continue;
                    }
                    let mut color = colors[raw];
                    color[3] = bytes[3];
                    bytes.copy_from_slice(&color);
                    written += 1;
                }
            }
        }
        written
    }

    /// A 32-bit sprite's row over its texel row: `shade_row`'s general loop reduced to what the
    /// `Direct32` states leave it - a 32-bit texel is its bytes, the combine is `Texture`'s, the
    /// test is `front_texel`'s and the blend is `back`'s branch, each without the unpack, the
    /// sampler's probes, the stored depth or the two calls around them. A failing pixel keeps its
    /// bytes, as the general loop leaves them.
    fn direct32_row(
        texture: &Texture,
        texels: &[u8],
        columns: &TexelColumns,
        direct: &Direct32,
        row: &mut [u8],
    ) -> u64 {
        let first = columns.first as usize;
        let mut written = 0;
        for ((offset, _), bytes) in columns.offsets.iter().zip(row.chunks_exact_mut(4)) {
            let at = (*offset - first as u32) as usize;
            // A 32-bit texel decodes to its bytes (`unpack`'s last arm) - the one format this
            // row serves, checked by `direct32`, so no palette can fail to decode here.
            debug_assert_eq!(columns.bits, 32);
            let texel = u32::from_le_bytes(texels[at..at + 4].try_into().unwrap()).to_le_bytes();
            written += u64::from(Self::direct_pixel(texture, direct, texel, bytes));
        }
        written
    }

    /// One pixel of a `Direct32` row: the texel through the combine, `front_texel`'s alpha test,
    /// `back`'s blend branch over the frame's bytes, and the frame's alpha byte stored. Whether
    /// the pixel was written (a failing test leaves the frame's bytes).
    #[inline(always)]
    fn direct_pixel(texture: &Texture, direct: &Direct32, texel: Color, bytes: &mut [u8]) -> bool {
        let mut color = texture.combine(direct.color, texel);
        if let Some((function, mask, reference)) = direct.test
            && !compare(function, u32::from(color[3] & mask), u32::from(reference))
        {
            // `front_texel`'s alpha test, over the combined color.
            return false;
        }
        let previous = u32::from_le_bytes(bytes.try_into().unwrap()).to_le_bytes();
        if let Some(blend) = &direct.blend {
            // `back`'s general branch: the factors and the equation, on the two rows and the
            // fixed colors it reads, with no tests, logic, dither or mask around them.
            let source_factor =
                Blend::factor(blend.source, color, previous, previous, blend.fixed_source);
            let dest_factor = Blend::factor(blend.dest, color, previous, color, blend.fixed_dest);
            for channel in 0..3 {
                let source = i32::from(color[channel]) * source_factor[channel] / 255;
                let dest = i32::from(previous[channel]) * dest_factor[channel] / 255;
                color[channel] = match blend.equation {
                    0 => source + dest,
                    1 => source - dest,
                    2 => dest - source,
                    3 => i32::from(color[channel].min(previous[channel])),
                    4 => i32::from(color[channel].max(previous[channel])),
                    _ => (source - dest).abs(),
                }
                .clamp(0, 255) as u8;
            }
        }
        // `back` stores the frame's own alpha byte, blend or no blend.
        color[3] = previous[3];
        bytes.copy_from_slice(&color);
        true
    }

    /// A filtered sprite's row: every column's four texels fetched from the level's two rows and
    /// blended with the row's own fractions, then answered by `direct_pixel`. The caller checked
    /// both texel rows against the columns' reach, so the fetches - the same `fetch` the general
    /// loop's quick answer uses - land inside the store.
    #[allow(clippy::too_many_arguments)]
    fn linear_row(
        texture: &Texture,
        linear: &LinearColumns,
        top: usize,
        bottom: usize,
        down: u32,
        fast: &FastLevel,
        direct: &Direct32,
        row: &mut [u8],
    ) -> u64 {
        let mut written = 0;
        for (entry, bytes) in linear.entries.iter().zip(row.chunks_exact_mut(4)) {
            let (left, right, across) = *entry;
            let texels = [
                fast.fetch(top, left).expect("a texel inside the row's checked reach"),
                fast.fetch(top, right).expect("a texel inside the row's checked reach"),
                fast.fetch(bottom, left).expect("a texel inside the row's checked reach"),
                fast.fetch(bottom, right).expect("a texel inside the row's checked reach"),
            ];
            let texel = bilinear(texels, across, down);
            written += u64::from(Self::direct_pixel(texture, direct, texel, bytes));
        }
        written
    }

    /// Writes a row `shade_row` made, and its staged depth row when the batch staged depth.
    fn apply_row(
        &self,
        memory: &mut Memory,
        y: i32,
        left: i32,
        row: &[u8],
        depth_row: Option<&[u8]>,
    ) -> Result<(), GeError> {
        memory.load(self.frame + ((y as usize * self.stride + left as usize) * self.bpp) as u32, row)?;
        if let Some(depth_row) = depth_row {
            memory.load(self.depth + ((y as usize * self.depth_stride + left as usize) * 2) as u32, depth_row)?;
        }
        Ok(())
    }

    /// A corner behind the eye has no screen coordinates, but clipping an edge
    /// towards it can extend the polygon beyond every projected input vertex.
    /// Stage the same corners the rasterizer will visit, including those new ones.
    fn region(&self, vertices: &[Vertex], primitive: u32) -> Rect {
        // A fully clipped batch must also have a representable width and height.
        let mut rect = Rect {
            left: self.bounds.right,
            top: self.bounds.bottom,
            right: self.bounds.left,
            bottom: self.bounds.top,
        };
        let mut include = |vertex| {
            let Some(vertex) = self.screen(vertex) else {
                return;
            };
            rect.left = rect.left.min(vertex.position[0].floor() as i32);
            rect.top = rect.top.min(vertex.position[1].floor() as i32);
            rect.right = rect.right.max(vertex.position[0].ceil() as i32);
            rect.bottom = rect.bottom.max(vertex.position[1].ceil() as i32);
        };
        if self.through || self.pretransformed || vertices.iter().copied().all(inside_clip) {
            vertices.iter().copied().for_each(include);
        } else {
            for triangle in triangles(vertices, primitive) {
                if triangle.iter().all(|v| v.finite()) {
                    clip_triangle(triangle).vertices().iter().copied().for_each(&mut include);
                }
            }
        }
        Rect {
            left: rect.left.max(self.bounds.left),
            top: rect.top.max(self.bounds.top),
            right: rect.right.min(self.bounds.right),
            bottom: rect.bottom.min(self.bounds.bottom),
        }
    }

    /// How many pixels a sprite or a batch needs to go to several cores: fewer when each costs much.
    fn parallel_pixels(&self) -> usize {
        let dear = self.texture.as_ref().is_some_and(|texture| {
            texture.lod.minify_linear || texture.lod.magnify_linear || matches!(texture.format, 4 | 5)
        });
        if dear { parallel_pixels_dear() } else { parallel_pixels_cheap() }
    }

    /// Whether a triangle batch's rows can go through the bands on each core: what `rows_apply` allows
    /// for a sprite, a region no wider than a row, and no texture level a pixel samples lying in this
    /// framebuffer's VRAM or the depth it writes (a triangle samples every pixel with its own plan, so every
    /// level from 0 to the last is asked; a plan never reaches one past it, even when it blends between
    /// levels, so the registers of a level beyond the last do not matter).
    fn banded_applies(&self) -> bool {
        let width = (self.bounds.right - self.bounds.left).max(0) as usize;
        self.rows_apply(width, None)
            && self.texture.as_ref().is_none_or(|texture| {
                (0..=texture.lod.max_level).all(|level| {
                    !self.texture_may_read_frame(Some(SamplePlan {
                        level,
                        fraction: 0,
                        linear: false,
                    }))
                })
            })
    }

    /// A band's `pixel_planned`: the pixel reads the framebuffer (and the staged depth) from the band's
    /// rows and writes them back, and the texture's texels are read from memory. The states are the ones
    /// `banded_applies` allows: a clear, a plain shade, a depth test.
    fn pixel_banded(
        &self,
        memory: &Memory,
        band: &mut Band,
        x: i32,
        y: i32,
        fragment: Fragment,
    ) -> Result<bool, GeError> {
        let row = (y - band.top) as usize;
        let column = (x - band.left) as usize;
        let at = (row * band.width + column) * self.bpp;
        let raw = if self.bpp == 4 {
            u32::from_le_bytes(band.bytes[at..at + 4].try_into().unwrap())
        } else {
            u32::from(u16::from_le_bytes(band.bytes[at..at + 2].try_into().unwrap()))
        };
        let previous = unpack(raw, self.format);
        let z = (fragment.depth as i32).clamp(0, 65535) as u16;
        let depth_at = (row * band.width + column) * 2;
        if self.clear != 0 {
            if self.clear & 0x400 != 0 {
                band.depth[depth_at..depth_at + 2].copy_from_slice(&z.to_le_bytes());
            }
            let value = pack(self.cleared(fragment.color, previous), self.format);
            band.bytes[at..at + self.bpp].copy_from_slice(&value.to_le_bytes()[..self.bpp]);
            return Ok(true);
        }
        let Some(color) = self.front(memory, &fragment, None)? else {
            return Ok(false);
        };
        let t = &self.tests;
        let stored = if t.depth_test {
            u16::from_le_bytes(band.depth[depth_at..depth_at + 2].try_into().unwrap())
        } else {
            0
        };
        let stored_alpha = match self.stencil_depth(z, stored, previous) {
            Err(Some(value)) => {
                // A failed stencil or depth test still updates the stored stencil.
                let value = pack(value, self.format);
                band.bytes[at..at + self.bpp].copy_from_slice(&value.to_le_bytes()[..self.bpp]);
                return Ok(false);
            }
            Err(None) => return Ok(false),
            Ok(stored_alpha) => stored_alpha,
        };
        if t.depth_write {
            band.depth[depth_at..depth_at + 2].copy_from_slice(&z.to_le_bytes());
        }
        let value = pack(self.back(x, y, color, previous, stored_alpha), self.format);
        band.bytes[at..at + self.bpp].copy_from_slice(&value.to_le_bytes()[..self.bpp]);
        Ok(true)
    }

    /// A triangle batch on the rows `ys`, in the order a direct draw takes them.
    fn triangles_into(
        &self,
        target: &mut Target,
        vertices: &[Vertex],
        primitive: u32,
        ys: std::ops::Range<i32>,
    ) -> Result<u64, GeError> {
        let mut pixels = 0;
        for triangle in triangles(vertices, primitive) {
            pixels += self.triangle_into(target, triangle, ys.clone())?;
        }
        Ok(pixels)
    }

    /// The surface a handed-off draw writes (docs/psp.md, the GPU path). The pipeline's
    /// strides count pixels, the surface's are bytes of a row.
    fn surface(&self) -> Surface {
        Surface {
            frame: self.frame,
            stride: self.stride * self.bpp,
            depth: self.depth,
            depth_stride: self.depth_stride * 2,
        }
    }

    /// What the GPU renderer takes this sprite batch whole, as clear-mode rectangles: each
    /// sprite's screen rectangle clipped to the region, its colour and depth - exactly what
    /// `sprite` draws per pair. None when the batch is not the renderer's: no channels to
    /// write, pixels of another format than 32-bit, or a projective `q` the rows stop on.
    fn clear_handoff(&self, vertices: &[Vertex]) -> Option<Vec<ClearRect>> {
        if self.clear & 0x700 == 0 || self.format != 3 {
            return None;
        }
        let mut rects = Vec::new();
        for pair in vertices.chunks_exact(2) {
            let (Some(a), Some(b)) = (self.screen(pair[0]), self.screen(pair[1])) else {
                continue;
            };
            if a.tex_q != b.tex_q {
                return None;
            }
            let [x0, y0, _, _] = a.position;
            let [x1, y1, z, _] = b.position;
            if x0 == x1 || y0 == y1 {
                continue;
            }
            let left = (x0.min(x1).ceil() as i32).max(self.bounds.left);
            let top = (y0.min(y1).ceil() as i32).max(self.bounds.top);
            let right = (x0.max(x1).ceil() as i32).min(self.bounds.right);
            let bottom = (y0.max(y1).ceil() as i32).min(self.bounds.bottom);
            if left >= right || top >= bottom {
                continue;
            }
            let color = b.color.map(|value| value.clamp(0.0, 255.0) as u8);
            let depth = (z as i32).clamp(0, 65535) as u16;
            rects.push(([left, top, right, bottom], color, depth));
        }
        Some(rects)
    }

    /// What the GPU renderer takes of this textured sprite batch, and its pixels: one
    /// command per pair as `sprite` draws it - the clipped rectangle, the texel each of
    /// its columns and rows samples (the row's own coordinates and floor, so the renderer
    /// only fetches), the decoded texture, the combine and blend registers whose integer
    /// arithmetic the renderer replays, and a blend's destination as memory holds it. The
    /// sprites go to the renderer as they are worked out, so a blend's destination is what
    /// the sprites before it left. None leaves the batch to the rows - some of its sprites
    /// may already be offered, and the flush before the rows pays for them: a state that
    /// reads pixels back (a test, a mask, a fog), filtering that blends four texels, a
    /// mipmap blend, a texture that could read this frame, bytes a whole-level read could
    /// not have.
    /// `PSP_GPU_SPRITE_PX`, or [`set_gpu_sprite_floor`]: the smallest sprite, in pixels,
    /// worth handing to the GPU. A draw's cost at the driver is a board's own, so a
    /// board sets this from what one of its draw calls costs against the rows; nothing
    /// set, every hand-off-able sprite goes.
    fn sprite_floor() -> u64 {
        let chosen = SPRITE_FLOOR.load(std::sync::atomic::Ordering::Relaxed);
        if chosen != u64::MAX {
            return chosen;
        }
        static ENV: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *ENV.get_or_init(|| {
            std::env::var("PSP_GPU_SPRITE_PX")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0)
        })
    }

    fn sprite_handoff(
        &self,
        memory: &mut Memory,
        vertices: &[Vertex],
        scratch: &mut SpriteScratch,
        surface: Surface,
    ) -> Option<u64> {
        let texture = self.texture.as_ref()?;
        if self.clear != 0 || self.format != 3 {
            return None;
        }
        let t = &self.tests;
        if t.stencil
            || t.depth_test
            || t.fog.is_some()
            || t.alpha_test.is_some()
            || t.color_test.is_some()
            || t.logic.is_some()
            || t.dither.is_some()
            || t.write_mask & 0x00ff_ffff != 0
        {
            return None;
        }
        // Only the source-alpha blend's fast path - the one `back` itself takes the short
        // way for - is a shader's two integer multiplies away; the general one reads more
        // of the pixel back than a handed-off draw has.
        let blend = match &self.blend {
            None => None,
            Some(blend) if blend.alpha => Some(*blend),
            Some(_) => return None,
        };
        let wrap = self.ge.registers[0xc7];
        let mut pixels = 0;
        let mut decoded: [Option<Arc<TextureImage>>; 8] = Default::default();
        for pair in vertices.chunks_exact(2) {
            let (Some(mut a), Some(mut b)) = (self.screen(pair[0]), self.screen(pair[1])) else {
                continue;
            };
            if a.tex_q != b.tex_q || b.secondary != [0.0; 3] {
                return None;
            }
            a.uv = a.uv.map(|value| value / a.tex_q);
            b.uv = b.uv.map(|value| value / b.tex_q);
            let [x0, y0, _, _] = a.position;
            let [x1, y1, z, _] = b.position;
            if x0 == x1 || y0 == y1 {
                continue;
            }
            let left = (x0.min(x1).ceil() as i32).max(self.bounds.left);
            let top = (y0.min(y1).ceil() as i32).max(self.bounds.top);
            let right = (x0.max(x1).ceil() as i32).min(self.bounds.right);
            let bottom = (y0.max(y1).ceil() as i32).min(self.bounds.bottom);
            if left >= right || top >= bottom {
                continue;
            }
            // A draw's cost at the driver is a board's own: small sprites are the rows'
            // cheaper work, so a board hands off only the sprites of at least this many
            // pixels (`PSP_GPU_SPRITE_PX`, worked out from its draw call's cost; unset
            // asks nothing of a draw's size).
            if ((right - left) as u64) * ((bottom - top) as u64) < Self::sprite_floor() {
                return None;
            }
            let color = b.color.map(|value| value.clamp(0.0, 255.0) as u8);
            let gradient = ((b.uv[0] - a.uv[0]) / (x1 - x0))
                .abs()
                .max(((b.uv[1] - a.uv[1]) / (y1 - y0)).abs());
            let plan = texture.plan(&Fragment {
                depth: z,
                color,
                secondary: b.secondary,
                uv: [0.0; 2],
                fog: b.fog,
                gradient,
                reciprocal_w: b.position[3].recip(),
            });
            if plan.linear || plan.fraction != 0 || self.texture_may_read_frame(Some(plan)) {
                return None;
            }
            let (_, _, width, height) = texture.level(plan.level).ok()?;
            let (ratio_u, ratio_v) = texture.ratios[plan.level];
            // The texel of each column and row, computed as the `sample_level` of a nearest
            // plan does: u depends only on x and v only on y, so two short lists tell the
            // whole sprite, and the floor, wrap and saturations are the software's own.
            let mut columns = Vec::with_capacity((right - left) as usize);
            for x in left..right {
                let u = a.uv[0] + (b.uv[0] - a.uv[0]) * (x as f32 + 0.5 - x0) / (x1 - x0);
                let u = if u.abs() < 1.0e30 {
                    u * ratio_u
                } else {
                    u * width as f32 / texture.width as f32
                };
                let x = floor_i32(u);
                let x = if wrap & 1 != 0 { x.clamp(0, width - 1) } else { x & (width - 1) };
                columns.push(u16::try_from(x).ok()?);
            }
            let mut rows = Vec::with_capacity((bottom - top) as usize);
            for y in top..bottom {
                let v = a.uv[1] + (b.uv[1] - a.uv[1]) * (y as f32 + 0.5 - y0) / (y1 - y0);
                let v = if v.abs() < 1.0e30 {
                    v * ratio_v
                } else {
                    v * height as f32 / texture.height as f32
                };
                let y = floor_i32(v);
                let y = if wrap & 0x100 != 0 { y.clamp(0, height - 1) } else { y & (height - 1) };
                rows.push(u16::try_from(y).ok()?);
            }
            // Texels come from memory as it will stand when the sprite draws: pixels the
            // renderer holds back are not in it yet, and a texture in VRAM could read them.
            if self.ge.renderer_pending()
                && (0x0400_0000..0x0480_0000).contains(&(texture.levels[plan.level]?.0 & 0x3fff_ffff))
            {
                self.ge.renderer_flush(memory).ok()?;
            }
            let image = match decoded[plan.level].take() {
                Some(image) => image,
                None => texture.decoded(memory, plan.level, scratch)?,
            };
            let texture_image = Arc::clone(&image);
            decoded[plan.level] = Some(image);
            let blend = match blend {
                None => None,
                Some(blend) => {
                    // The pixel a blend reads is the one memory holds - and after the
                    // renderer's pixels are back in it, that is the pixel the GE would
                    // have blended over.
                    if self.ge.renderer_pending() {
                        self.ge.renderer_flush(memory).ok()?;
                    }
                    let (width, height) = (right - left, bottom - top);
                    let mut dest = vec![0u8; (width * height * 4) as usize];
                    for y in top..bottom {
                        for x in left..right {
                            let value = memory
                                .read_u32(
                                    self.frame
                                        + ((y as usize * self.stride + x as usize) * self.bpp) as u32,
                                )
                                .ok()?;
                            let at = ((y - top) * width + (x - left)) as usize * 4;
                            dest[at..at + 4].copy_from_slice(&value.to_le_bytes());
                        }
                    }
                    Some(SpriteBlend {
                        fixed: blend.dest == 10,
                        fixed_rgb: [
                            blend.fixed_dest[0] as u8,
                            blend.fixed_dest[1] as u8,
                            blend.fixed_dest[2] as u8,
                        ],
                        dest,
                    })
                }
            };
            let draw = SpriteDraw {
                rect: [left, top, right, bottom],
                columns,
                rows,
                texture: texture_image,
                color,
                combine: self.ge.registers[0xc9],
                constant: self.ge.registers[0xca].to_le_bytes(),
                blend,
            };
            pixels += ((right - left) * (bottom - top)) as u64;
            if !self.ge.renderer_offer_sprite(memory, surface, &draw).ok()? {
                return None;
            }
        }
        Some(pixels)
    }

    fn sprite(&self, memory: &mut Memory, a: Vertex, b: Vertex, scratch: &mut SpriteScratch) -> Result<u64, GeError> {
        let SpriteScratch { us, row, depth_row, offsets, entries, clut: clut_cache, .. } = scratch;
        let (Some(mut a), Some(mut b)) = (self.screen(a), self.screen(b)) else {
            return Ok(0);
        };
        if a.tex_q != b.tex_q {
            return Err(self
                .ge
                .unsupported("sprites with varying projective texture q"));
        }
        a.uv = a.uv.map(|value| value / a.tex_q);
        b.uv = b.uv.map(|value| value / b.tex_q);
        let [x0, y0, _, _] = a.position;
        let [x1, y1, z, _] = b.position;
        if x0 == x1 || y0 == y1 {
            return Ok(0);
        }
        let left = (x0.min(x1).ceil() as i32).max(self.bounds.left);
        let top = (y0.min(y1).ceil() as i32).max(self.bounds.top);
        let right = (x0.max(x1).ceil() as i32).min(self.bounds.right);
        let bottom = (y0.max(y1).ceil() as i32).min(self.bounds.bottom);
        let color = b.color.map(|value| value.clamp(0.0, 255.0) as u8);
        let gradient = ((b.uv[0] - a.uv[0]) / (x1 - x0))
            .abs()
            .max(((b.uv[1] - a.uv[1]) / (y1 - y0)).abs());
        let mut pixels = 0;
        if left >= right || top >= bottom {
            return Ok(0);
        }
        // An untextured sprite of one color and nothing reading a pixel back: every pixel is the
        // same blend, answered a row at a time. A color that fails the alpha test discards every
        // pixel, and with no texture, stencil or depth in the way - the blend's own guards - the
        // draw touches nothing else and is skipped whole.
        let constant = match self.const_blend(color, b.secondary, (b.position[2] as i32).clamp(0, 65535) as u16) {
            Some(None) => return Ok(0),
            constant => constant.flatten(),
        };
        // u depends only on x and v only on y: the same values as working each out at every pixel.
        us.clear();
        us.extend((left..right).map(|x| a.uv[0] + (b.uv[0] - a.uv[0]) * (x as f32 + 0.5 - x0) / (x1 - x0)));
        let us: &[f32] = us;
        let fragment = |uv| Fragment {
            depth: z,
            color,
            secondary: b.secondary,
            uv,
            fog: b.fog,
            gradient,
            reciprocal_w: b.position[3].recip(),
        };
        let plan = self.texture.as_ref().map(|texture| texture.plan(&fragment([0.0; 2])));
        let columns = plan.and_then(|plan| self.texture.as_ref()?.columns(plan, left, us, offsets));
        let linear = plan.and_then(|plan| self.texture.as_ref()?.linear_columns(memory, plan, left, us, entries));
        // A nearest sprite of one CLUT level and a color the same at every pixel can draw the whole
        // draw from a table by raw texel: the combine and the blend's source, once a texel value.
        let clut = match (plan, columns.as_ref(), linear.as_ref()) {
            (Some(plan), Some(_), None) if b.secondary == [0.0; 3] => {
                self.clut_table(
                    color,
                    plan.level,
                    (right - left) as usize * (bottom - top) as usize,
                    clut_cache,
                )
            }
            _ => None,
        };
        // A nearest 32-bit sprite with nothing per pixel but the combine, an alpha test and the
        // blend draws rows from the texel bytes directly, no table in between. A filtered sprite
        // of a format the fast level decodes draws its rows through the fetches instead.
        let direct = match (plan, columns.as_ref(), linear.as_ref()) {
            (Some(_), Some(_), None) if b.secondary == [0.0; 3] && clut.is_none() => {
                self.direct32(color)
            }
            (Some(_), _, Some(_)) if b.secondary == [0.0; 3] => self.direct_linear(color),
            _ => None,
        };
        let v = |y: i32| a.uv[1] + (b.uv[1] - a.uv[1]) * (y as f32 + 0.5 - y0) / (y1 - y0);
        let width = (right - left) as usize;
        if !self.rows_apply(width, plan) || self.depth_overlaps_frame(Rect { left, top, right, bottom }) {
            for y in top..bottom {
                let v = v(y);
                for (x, &u) in (left..right).zip(us) {
                    pixels += u64::from(self.pixel_planned(memory, x, y, fragment([u, v]), plan)?);
                }
            }
            return Ok(pixels);
        }
        // Every band reads its staged rows whole, so the shade writes over content already there.
        let shade = |memory: &Memory, y: i32, row: &mut [u8], depth_row: Option<&mut [u8]>| {
            let v = v(y);
            self.shade_row(memory, y, left..right, |x| fragment([us[(x - left) as usize], v]), plan, columns.as_ref(), linear.as_ref(), clut, direct.as_ref(), constant.as_ref(), row, true, depth_row)
        };
        let rows = (bottom - top) as usize;
        let threads = self.ge.draw_threads.min(rows);
        let staged_depth = self.depth_staged();
        // A clear of every channel writes the sprite's color over every byte of its rows, and its
        // depth, whatever was there (`shade_row`'s first branch): the frame's bytes, staged or
        // read into the row buffer, would only be written over.
        let fills = self.clear & 0x300 == 0x300;
        let row_bytes = width * self.bpp;
        if threads > 1 && constant.is_none() && rows * width >= self.parallel_pixels() {
            // Rows are independent: worked out on several cores from the framebuffer as it is, then written
            // in order, an error stopping where the rows one at a time would.
            let per = rows.div_ceil(threads);
            let shared: &Memory = memory;
            let region = Rect { left, top, right, bottom };
            let band = |t: usize| -> Band {
                let ys = top + (t * per) as i32..(top + ((t + 1) * per) as i32).min(bottom);
                let mut band = Band::stage(self, shared, region, ys.clone(), staged_depth, !fills);
                let mut pixels = 0;
                for (index, y) in ys.clone().enumerate() {
                    // A fill shades its one staged row again per row: the same bytes every time,
                    // which `apply` then writes per row of the band.
                    let at = if band.filled { 0 } else { index * row_bytes };
                    let row = &mut band.bytes[at..at + row_bytes];
                    let drow = staged_depth
                        .then(|| &mut band.depth[index * width * 2..(index + 1) * width * 2]);
                    match shade(shared, y, row, drow) {
                        Ok(written) => {
                            pixels += written;
                            band.applied = index + 1;
                        }
                        Err(error) => {
                            band.error = Some(error);
                            return band;
                        }
                    }
                }
                band.pixels = pixels;
                band
            };
            // The calling thread works the first band itself while the pool's threads do the others.
            let bands: Vec<Band> = self.ge.pool().map(threads, band);
            for band in &bands {
                band.apply(self, memory)?;
                pixels += band.pixels;
                if let Some(error) = &band.error {
                    return Err(error.clone());
                }
            }
            return Ok(pixels);
        }
        row.clear();
        row.resize(row_bytes, 0);
        // A CLUT sprite's rows can shade in place over the frame's own bytes, one borrow pair a
        // row: the texel row read while the frame row is written, both plainly mapped and apart.
        // The copy below answers the rows that are not, and a staged draw never asks (its
        // depth keeps `clut_blend`'s table away).
        let in_place = match (&clut, &columns, &self.texture) {
            (Some(clut), Some(columns), Some(texture)) if !staged_depth => {
                Some((clut, columns, texture))
            }
            _ => None,
        };
        // The 32-bit sprite borrows the same pair the same way; its row has no table to bring.
        let direct_place = match (&direct, &columns, &self.texture) {
            (Some(direct), Some(columns), Some(texture)) if !staged_depth => {
                Some((direct, columns, texture))
            }
            _ => None,
        };
        let row_at = |y: i32| self.frame + ((y as usize * self.stride + left as usize) * self.bpp) as u32;
        for y in top..bottom {
            if let Some(row_blend) = &constant {
                // The row's own bytes, answered in place: the copy into the row buffer and back is
                // gone with the per-pixel loop. A row that is not plainly mapped goes the staged
                // way below.
                if let Some(bytes) = memory.plain_row(row_at(y), row_bytes) {
                    row_blend.row(bytes);
                    if let Some(z) = row_blend.depth {
                        // The clear's depth, the way the fill below books it, plain first.
                        let at = self.depth + ((y as usize * self.depth_stride + left as usize) * 2) as u32;
                        let value = z.to_le_bytes();
                        match memory.plain_row(at, width * 2) {
                            Some(depth) => {
                                for chunk in depth.chunks_exact_mut(2) {
                                    chunk.copy_from_slice(&value);
                                }
                            }
                            None => {
                                depth_row.clear();
                                depth_row.resize(width * 2, 0);
                                for chunk in depth_row.chunks_exact_mut(2) {
                                    chunk.copy_from_slice(&value);
                                }
                                memory.load(at, depth_row)?;
                            }
                        }
                    }
                    pixels += width as u64;
                    continue;
                }
            }
            if fills {
                // A fill writes its row, and its depth when the batch stages it, from the row's
                // fragment alone: the store's own slice takes both, and the row buffer's copy in
                // and back is gone. A row it cannot borrow plain goes the staged way below.
                let fill = fragment([us[0], v(y)]);
                let value = pack(fill.color, self.format).to_le_bytes();
                let z = (fill.depth as i32).clamp(0, 65535) as u16;
                if let Some(bytes) = memory.plain_row(row_at(y), row_bytes) {
                    for chunk in bytes.chunks_exact_mut(self.bpp) {
                        chunk.copy_from_slice(&value[..self.bpp]);
                    }
                    if staged_depth {
                        let at = self.depth + ((y as usize * self.depth_stride + left as usize) * 2) as u32;
                        match memory.plain_row(at, width * 2) {
                            Some(depth) => {
                                for chunk in depth.chunks_exact_mut(2) {
                                    chunk.copy_from_slice(&z.to_le_bytes());
                                }
                            }
                            None => {
                                depth_row.clear();
                                depth_row.resize(width * 2, 0);
                                for chunk in depth_row.chunks_exact_mut(2) {
                                    chunk.copy_from_slice(&z.to_le_bytes());
                                }
                                memory.load(at, depth_row)?;
                            }
                        }
                    }
                    pixels += width as u64;
                    continue;
                }
            }
            if let Some((clut, columns, texture)) = in_place {
                let texels_at = texture
                    .row_address(v(y), columns.level)
                    .and_then(|address| address.checked_add(columns.first));
                if let Some(address) = texels_at
                    && let Some((frame, texels)) =
                        memory.split_row(row_at(y), row_bytes, address, columns.span)
                {
                    pixels += Self::clut_row(texels, columns, clut, frame);
                    continue;
                }
            }
            if let Some((direct, columns, texture)) = direct_place {
                let texels_at = texture
                    .row_address(v(y), columns.level)
                    .and_then(|address| address.checked_add(columns.first));
                if let Some(address) = texels_at
                    && let Some((frame, texels)) =
                        memory.split_row(row_at(y), row_bytes, address, columns.span)
                {
                    pixels += Self::direct32_row(texture, texels, columns, direct, frame);
                    continue;
                }
            }
            if !fills {
                memory.read_into(row_at(y), row)?;
            }
            if staged_depth {
                depth_row.clear();
                depth_row.resize(width * 2, 0);
                if self.clear == 0 {
                    memory.read_into(self.depth + ((y as usize * self.depth_stride + left as usize) * 2) as u32, depth_row)?;
                }
            }
            let drow = staged_depth.then(|| &mut depth_row[..]);
            let written = shade(memory, y, row, drow)?;
            self.apply_row(memory, y, left, row, staged_depth.then_some(&depth_row[..]))?;
            pixels += written;
        }
        Ok(pixels)
    }

    fn triangle(&self, memory: &mut Memory, vertices: [Vertex; 3]) -> Result<u64, GeError> {
        let bounds = self.bounds;
        let mut target = Target::Direct(memory);
        self.triangle_into(&mut target, vertices, bounds.top..bounds.bottom)
    }

    /// The triangle's pixels, on the rows `ys`, written into `target`.
    fn triangle_into(
        &self,
        target: &mut Target,
        vertices: [Vertex; 3],
        ys: std::ops::Range<i32>,
    ) -> Result<u64, GeError> {
        // The common case needs neither a clipped polygon nor a fan. screen checks
        // finiteness itself, including through and pretransformed vertices.
        if self.through || self.pretransformed || vertices.iter().all(|v| {
            let [x, y, z, w] = v.position;
            x.abs() <= w && y.abs() <= w && z.abs() <= w
        }) {
            let [Some(a), Some(b), Some(c)] = vertices.map(|v| self.screen(v)) else {
                return Ok(0);
            };
            return self.screen_triangle(target, a, b, c, vertices[2], ys);
        }
        if vertices.iter().any(|vertex| !vertex.finite()) {
            return Ok(0);
        }
        let polygon = clip_triangle(vertices);
        // Each corner on the screen once; the fan's triangles share them.
        let mut screen = [None; Polygon::MOST];
        for (slot, &vertex) in screen.iter_mut().zip(polygon.vertices()) {
            *slot = self.screen(vertex);
        }
        let mut pixels = 0;
        for index in 1..polygon.len.saturating_sub(1) {
            let (Some(a), Some(b), Some(c)) = (screen[0], screen[index], screen[index + 1]) else {
                continue;
            };
            pixels += self.screen_triangle(target, a, b, c, vertices[2], ys.clone())?;
        }
        Ok(pixels)
    }

    fn screen_triangle(
        &self,
        target: &mut Target,
        a: Vertex,
        mut b: Vertex,
        mut c: Vertex,
        flat: Vertex,
        ys: std::ops::Range<i32>,
    ) -> Result<u64, GeError> {
        let edge = |a: Vertex, b: Vertex, x: f64, y: f64| {
            (f64::from(b.position[0]) - f64::from(a.position[0])) * (y - f64::from(a.position[1]))
                - (f64::from(b.position[1]) - f64::from(a.position[1]))
                    * (x - f64::from(a.position[0]))
        };
        let mut area = edge(a, b, f64::from(c.position[0]), f64::from(c.position[1]));
        if area == 0.0 {
            return Ok(0);
        }
        if !self.through && self.ge.registers[0x1d] & 1 != 0 {
            // Screen Y increases downwards, so positive area is clockwise.
            // PSPSDK's sceGupFrontFace emits 1 for GU_CW and 0 for GU_CCW.
            let front = (area > 0.0) == (self.ge.registers[0x9b] & 1 != 0);
            if !front {
                return Ok(0);
            }
        }
        if area < 0.0 {
            std::mem::swap(&mut b, &mut c);
            area = -area;
        }
        let top_left = |a: Vertex, b: Vertex| {
            b.position[1] < a.position[1]
                || (b.position[1] == a.position[1] && b.position[0] > a.position[0])
        };
        let include = [top_left(b, c), top_left(c, a), top_left(a, b)];
        let left = (a.position[0].min(b.position[0]).min(c.position[0]).floor() as i32)
            .max(self.bounds.left);
        let right = (a.position[0].max(b.position[0]).max(c.position[0]).ceil() as i32)
            .min(self.bounds.right);
        let top = (a.position[1].min(b.position[1]).min(c.position[1]).floor() as i32)
            .max(self.bounds.top)
            .max(ys.start);
        let bottom = (a.position[1].max(b.position[1]).max(c.position[1]).ceil() as i32)
            .min(self.bounds.bottom)
            .min(ys.end);
        if top >= bottom || left >= right {
            return Ok(0);
        }
        let vertices = [a, b, c];
        let weight_dx = [
            (b.position[1] - c.position[1]) as f64 / area,
            (c.position[1] - a.position[1]) as f64 / area,
            (a.position[1] - b.position[1]) as f64 / area,
        ]
        .map(|value| value as f32);
        let weight_dy = [
            (c.position[0] - b.position[0]) as f64 / area,
            (a.position[0] - c.position[0]) as f64 / area,
            (b.position[0] - a.position[0]) as f64 / area,
        ]
        .map(|value| value as f32);
        let r = &self.ge.registers;
        let gouraud = r[0x50] & 1 != 0;
        let textured = self.texture.is_some();
        // What the pixels use: the clear mode only their color and depth; the fog only when it is on; the
        // texture's level of detail only in its automatic mode. The rest is not worked out.
        let shaded = self.clear == 0;
        let fogged = shaded && !self.through && r[0x1f] & 1 != 0;
        // A secondary color of zeros at every corner adds nothing (front_texel skips it).
        let secondary_used = shaded
            && (!gouraud || vertices.iter().any(|vertex| vertex.secondary != [0.0; 3]));
        // The derivatives of q and of each texture coordinate are the same at every pixel.
        // With no mipmaps and one filter for minifying and magnifying, the plan is the same whatever the
        // slope, so it is not worked out.
        let slope_matters = self
            .texture
            .as_ref()
            .is_some_and(|texture| texture.lod.max_level > 0 || texture.lod.minify_linear != texture.lod.magnify_linear);
        let lod_terms = (textured && r[0xc8] & 3 == 0 && slope_matters).then(|| {
            [weight_dx, weight_dy].map(|derivative| {
                let dq: f32 = (0..3)
                    .map(|i| derivative[i] * vertices[i].tex_q / vertices[i].position[3])
                    .sum();
                let du: [f32; 2] = std::array::from_fn(|channel| {
                    (0..3)
                        .map(|i| derivative[i] * vertices[i].uv[channel] / vertices[i].position[3])
                        .sum()
                });
                (dq, du)
            })
        });
        // The float-to-u8 cast saturates both flat and interpolated channels.
        let flat_color: Option<Color> = (!gouraud).then(|| flat.color.map(|value| value as u8));
        // A projected triangle can have varying w but still use q = 1 throughout.
        let unit_w = vertices.iter().all(|vertex| vertex.position[3] == 1.0);
        let unit_q = vertices.iter().all(|vertex| vertex.tex_q == 1.0);
        let spans = Spans::new([(b, c), (c, a), (a, b)], include);
        // On exact spans each weight is k/n, 0 <= k <= n = 256 * area.
        // A nearby f32 midpoint is m/2^p with m odd, m < 2^25 and p >= 25.
        // For n < 2^25 the integer |k*2^p - m*n| is at least 1: the relative
        // gap to the midpoint is >= 1/(m*n) > 2^-50. Two f64 roundings
        // (reciprocal and multiply) cannot change which f32 we get.
        let inverse = (spans.is_some() && area < 131072.0).then(|| 1.0 / area);
        // Whether a pixel's depth is read or written anywhere downstream: the clear stores it,
        // a test compares it, a write books it. Where none of them is on, no interpolation feeds
        // anything and the pixels keep a stub.
        let depth_used = self.clear != 0 || self.tests.depth_test || self.tests.depth_write;
        // A black fade only scales existing RGB. Stencil is untouched. Keep
        // the original alpha interpolation even for three equal alphas: f32
        // weights may sum to just under one, changing the truncated byte.
        let t = &self.tests;
        let fade = inverse.is_some() && self.format == 3 && shaded && !textured && gouraud
            && !secondary_used && !fogged && !depth_used && !t.stencil && t.alpha_test.is_none()
            && t.color_test.is_none() && t.logic.is_none() && t.write_mask & 0xff_ffff == 0
            && self.blend.is_some_and(|blend| blend.alpha && blend.dest == 3)
            && vertices.iter().all(|v| v.color[..3] == [0.0; 3]);
        let mut pixels = 0;
        for y in top..bottom {
            // The pixels whose centres the triangle covers, worked out exactly; on coordinates too large
            // for that, the whole row is tested.
            let xs = spans.as_ref().map_or(left..right, |spans| spans.row(y, left, right));
            let row_edges = |x| {
                let px = f64::from(x) + 0.5;
                let py = f64::from(y) + 0.5;
                [edge(b, c, px, py), edge(c, a, px, py), edge(a, b, px, py)]
            };
            if fade && !xs.is_empty() {
                let start = xs.start as usize;
                let len = xs.len() * 4;
                let bytes = match target {
                    Target::Source(_) => None,
                    Target::Direct(memory) => {
                        let addr = self.frame + ((y as usize * self.stride + start) * 4) as u32;
                        memory.plain_row(addr, len)
                    }
                    Target::Band { band, .. } => {
                        let at = ((y - band.top) as usize * band.width + start - band.left as usize) * 4;
                        Some(&mut band.bytes[at..at + len])
                    }
                };
                if let Some(bytes) = bytes {
                    let inv = inverse.unwrap();
                    pixels += xs.len() as u64;
                    for (x, pixel) in xs.zip(bytes.chunks_exact_mut(4)) {
                        if pixel[0] | pixel[1] | pixel[2] == 0 {
                            continue;
                        }
                        let weights = row_edges(x).map(|value| (value * inv) as f32);
                        let alpha: f32 = (0..3).map(|i| weights[i] * vertices[i].color[3]).sum();
                        let scale = u16::from(255 - alpha as u8);
                        for channel in &mut pixel[..3] {
                            *channel = (u16::from(*channel) * scale / 255) as u8;
                        }
                    }
                    continue;
                }
            }
            // On a span every edge value is an exact multiple of 1/256 and
            // its x step a multiple of 1/16. Stepping introduces no drift.
            let mut row = row_edges(xs.start);
            for x in xs {
                let edges = if spans.is_some() {
                    let edges = row;
                    row[0] += f64::from(b.position[1] - c.position[1]);
                    row[1] += f64::from(c.position[1] - a.position[1]);
                    row[2] += f64::from(a.position[1] - b.position[1]);
                    edges
                } else {
                    row_edges(x)
                };
                if spans.is_some() {
                    debug_assert_eq!(edges.map(f64::to_bits), row_edges(x).map(f64::to_bits));
                    debug_assert!(
                        !edges
                            .iter()
                            .zip(include)
                            .any(|(&value, included)| value < 0.0 || (value == 0.0 && !included)),
                        "a pixel outside the triangle in its span"
                    );
                } else if edges
                    .iter()
                    .zip(include)
                    .any(|(&value, included)| value < 0.0 || (value == 0.0 && !included))
                {
                    continue;
                }
                // The weights are what the corners' colors, texture coordinates, fog and depth are
                // read with; where nothing reads them, the pixels keep a stub.
                let weights = if gouraud || textured || fogged || depth_used {
                    match inverse {
                        Some(inv) => edges.map(|value| (value * inv) as f32),
                        None => edges.map(|value| (value / area) as f32),
                    }
                } else {
                    [0.0; 3]
                };
                let z: f32 = if depth_used {
                    (0..3).map(|i| weights[i] * vertices[i].position[2]).sum()
                } else {
                    0.0
                };
                let color = flat_color.unwrap_or_else(|| {
                    std::array::from_fn(|channel| {
                        let value: f32 = (0..3)
                            .map(|i| weights[i] * vertices[i].color[channel])
                            .sum();
                        value as u8
                    })
                });
                let (mut uv, mut denominator, mut gradient) = ([0.0; 2], 0.0, 0.0);
                if textured {
                    let reciprocal: [f32; 3] = if unit_w {
                        weights
                    } else {
                        std::array::from_fn(|i| weights[i] / vertices[i].position[3])
                    };
                    denominator = reciprocal.iter().sum();
                    let texture_denominator: f32 = if unit_q {
                        denominator
                    } else {
                        (0..3).map(|i| reciprocal[i] * vertices[i].tex_q).sum()
                    };
                    uv = std::array::from_fn(|channel| {
                        (0..3)
                            .map(|i| reciprocal[i] * vertices[i].uv[channel])
                            .sum::<f32>()
                            / texture_denominator
                    });
                    if let Some(terms) = &lod_terms {
                        // The largest of the four |x / d| is the largest |x| over |d|: a rounded quotient keeps
                        // the order of its dividends, and max leaves NaNs out either way. One division, not four.
                        let mut largest: f32 = 0.0;
                        for (dq, du) in terms {
                            for (channel, &coordinate) in uv.iter().enumerate() {
                                largest = largest.max((du[channel] - coordinate * dq).abs());
                            }
                        }
                        gradient = f32::max(0.0, largest / texture_denominator.abs());
                    }
                }
                let secondary = if !secondary_used {
                    [0.0; 3]
                } else {
                    std::array::from_fn(|channel| {
                        if !gouraud {
                            flat.secondary[channel]
                        } else {
                            (0..3)
                                .map(|i| weights[i] * vertices[i].secondary[channel])
                                .sum()
                        }
                    })
                };
                let fog = if fogged {
                    (0..3).map(|i| weights[i] * vertices[i].fog).sum::<f32>()
                } else {
                    0.0
                };
                let fragment = Fragment {
                    depth: z,
                    color,
                    secondary,
                    uv,
                    fog,
                    gradient,
                    reciprocal_w: denominator,
                };
                pixels += u64::from(match target {
                    Target::Source(out) => {
                        out.push((x, y, fragment.color, fragment.uv));
                        true
                    }
                    Target::Direct(memory) => self.pixel_planned(memory, x, y, fragment, None)?,
                    Target::Band { memory, band } => {
                        self.pixel_banded(memory, band, x, y, fragment)?
                    }
                });
            }
        }
        Ok(pixels)
    }

    fn line(&self, memory: &mut Memory, a: Vertex, b: Vertex) -> Result<u64, GeError> {
        let flat = b;
        let (a, b) = if self.through || self.pretransformed {
            (a, b)
        } else {
            let Some(line) = clip_line(a, b, self.ge.registers[0x1c] & 1 != 0) else {
                return Ok(0);
            };
            line
        };
        let (Some(a), Some(b)) = (self.screen(a), self.screen(b)) else {
            return Ok(0);
        };
        let mut low: f32 = 0.0;
        let mut high: f32 = 1.0;
        let delta = [b.position[0] - a.position[0], b.position[1] - a.position[1]];
        for (p, q) in [
            (-delta[0], a.position[0] - self.bounds.left as f32),
            (delta[0], self.bounds.right as f32 - a.position[0]),
            (-delta[1], a.position[1] - self.bounds.top as f32),
            (delta[1], self.bounds.bottom as f32 - a.position[1]),
        ] {
            if p == 0.0 {
                if q < 0.0 {
                    return Ok(0);
                }
            } else {
                let t = q / p;
                if p < 0.0 {
                    low = low.max(t);
                } else {
                    high = high.min(t);
                }
            }
        }
        if low > high {
            return Ok(0);
        }
        let start = a.lerp(b, low);
        let end = a.lerp(b, high);
        let steps = (end.position[0] - start.position[0])
            .abs()
            .max((end.position[1] - start.position[1]).abs())
            .ceil() as usize;
        // A scissor fits in 1024 pixels. Reject extreme projections where
        // floating point cancellation during clipping exceeds that span.
        if !start.finite() || !end.finite() || steps > 1025 {
            return Ok(0);
        }
        let mut pixels = 0;
        for step in 0..=steps {
            let t = if steps == 0 {
                0.0
            } else {
                step as f32 / steps as f32
            };
            let vertex = start.lerp(end, t);
            let mut fragment = Fragment::from_vertex(vertex);
            fragment.gradient = if steps == 0 {
                0.0
            } else {
                (end.uv[0] / end.tex_q - start.uv[0] / start.tex_q)
                    .abs()
                    .max((end.uv[1] / end.tex_q - start.uv[1] / start.tex_q).abs())
                    / steps as f32
            };
            if self.ge.registers[0x50] & 1 == 0 {
                fragment.color = flat.color.map(|value| value.clamp(0.0, 255.0) as u8);
                fragment.secondary = flat.secondary;
            }
            pixels += u64::from(self.pixel(
                memory,
                vertex.position[0].floor() as i32,
                vertex.position[1].floor() as i32,
                fragment,
            )?);
        }
        Ok(pixels)
    }
}

/// Lists, strips (alternating winding) and fans in draw order.
fn triangles(vertices: &[Vertex], primitive: u32) -> impl Iterator<Item = [Vertex; 3]> + '_ {
    let count = if primitive == 3 { vertices.len() / 3 } else { vertices.len().saturating_sub(2) };
    (0..count).map(move |i| {
        let [a, b, c] = match primitive {
            3 => [3 * i, 3 * i + 1, 3 * i + 2],
            4 if i & 1 == 0 => [i, i + 1, i + 2],
            4 => [i + 1, i, i + 2],
            _ => [0, i + 1, i + 2],
        };
        [vertices[a], vertices[b], vertices[c]]
    })
}

fn inside_clip(vertex: Vertex) -> bool {
    vertex.finite() && (0..3).all(|i| vertex.position[i].abs() <= vertex.position[3])
}

/// Transformed lines use the GE's common-plane reject, then optionally
/// shorten the segment at Z = -W. The viewport and scissor handle the
/// remaining XY extent. See PPSSPP's GPU/Software/Clipper.cpp, ProcessLine.
fn clip_line(a: Vertex, b: Vertex, depth_clip: bool) -> Option<(Vertex, Vertex)> {
    let (aw, bw) = (a.position[3], b.position[3]);
    if !a.finite() || !b.finite() || (aw <= 0.0 && bw <= 0.0) {
        return None;
    }
    for i in 0..3 {
        let (x, y) = (a.position[i], b.position[i]);
        if (x > aw && y > bw) || (x < -aw && y < -bw) {
            return None;
        }
    }
    if !depth_clip {
        return (aw > 0.0 && bw > 0.0).then_some((a, b));
    }

    // Keep interpolation in homogeneous space, including the vertex
    // attributes. A vertex behind the eye may still have a visible edge.
    let da = a.position[2] + aw;
    let db = b.position[2] + bw;
    let intersection = |inside: Vertex, outside: Vertex, d: f32, other: f32| {
        let mut vertex = inside.lerp(outside, d / (d - other));
        vertex.position[2] = -vertex.position[3];
        vertex
    };
    if da < 0.0 {
        Some((intersection(b, a, db, da), b))
    } else if db < 0.0 {
        Some((a, intersection(a, b, da, db)))
    } else {
        Some((a, b))
    }
}

/// A triangle clipped by the six planes, on the stack. Each plane adds at most one corner to a convex
/// polygon (nine at most); rounding could in theory dent one, so there is room for more, and corners
/// past the room are dropped rather than overflowing.
#[derive(Clone, Copy)]
struct Polygon {
    corners: [Vertex; Polygon::MOST],
    len: usize,
}

impl Polygon {
    const MOST: usize = 16;

    fn from(vertices: [Vertex; 3]) -> Self {
        let mut corners = [vertices[0]; Self::MOST];
        corners[..3].copy_from_slice(&vertices);
        Self { corners, len: 3 }
    }

    fn vertices(&self) -> &[Vertex] {
        &self.corners[..self.len]
    }

    fn push(&mut self, vertex: Vertex) {
        debug_assert!(self.len < Self::MOST, "a clipped triangle with more than {} corners", Self::MOST);
        if self.len < Self::MOST {
            self.corners[self.len] = vertex;
            self.len += 1;
        }
    }
}

fn clip_triangle(vertices: [Vertex; 3]) -> Polygon {
    let mut polygon = Polygon::from(vertices);
    // A triangle inside every plane comes out as it went in (the loop below would push its corners back
    // in order), as nearly every one does.
    if vertices.iter().all(|vertex| (0..3).all(|i| {
        vertex.position[3] + vertex.position[i] >= 0.0 && vertex.position[3] + -vertex.position[i] >= 0.0
    })) {
        return polygon;
    }
    for plane in 0..6 {
        let distance = |vertex: Vertex| {
            vertex.position[3]
                + if plane & 1 == 0 {
                    vertex.position[plane / 2]
                } else {
                    -vertex.position[plane / 2]
                }
        };
        if polygon.len == 0 {
            break;
        }
        let mut next = Polygon { len: 0, ..polygon };
        let mut previous = polygon.corners[polygon.len - 1];
        let mut previous_distance = distance(previous);
        for &vertex in polygon.vertices() {
            let current_distance = distance(vertex);
            if (previous_distance >= 0.0) != (current_distance >= 0.0) {
                next.push(previous.lerp(
                    vertex,
                    previous_distance / (previous_distance - current_distance),
                ));
            }
            if current_distance >= 0.0 {
                next.push(vertex);
            }
            previous = vertex;
            previous_distance = current_distance;
        }
        polygon = next;
    }
    polygon
}

fn compare(function: u32, left: u32, right: u32) -> bool {
    match function {
        0 => false,
        1 => true,
        2 => left == right,
        3 => left != right,
        4 => left < right,
        5 => left <= right,
        6 => left > right,
        _ => left >= right,
    }
}

fn log16(value: f32) -> i32 {
    if value.is_nan() || value <= 0.0 {
        -4096
    } else if value.is_infinite() {
        4096
    } else {
        (value.to_bits() >> 19) as i32 - 127 * 16
    }
}

fn stencil_op(action: u32, current: u8, reference: u8, mask: u8) -> u8 {
    let step = if mask == 0x80 {
        0x80
    } else if mask == 0xf0 {
        0x10
    } else {
        1
    };
    match action {
        0 => current,
        1 => 0,
        2 => reference,
        3 => current ^ mask,
        4 => current.saturating_add(step).min(mask),
        5 => current.saturating_sub(step),
        _ => current,
    }
}

fn logic(function: u32, source: u8, dest: u8) -> u8 {
    match function {
        0 => 0,
        1 => source & dest,
        2 => source & !dest,
        3 => source,
        4 => !source & dest,
        5 => dest,
        6 => source ^ dest,
        7 => source | dest,
        8 => !(source | dest),
        9 => !(source ^ dest),
        10 => !dest,
        11 => source | !dest,
        12 => !source,
        13 => !source | dest,
        14 => !(source & dest),
        _ => 255,
    }
}

/// A texture level whose texels can be read and decoded without anything that can fail, for `texel`'s
/// common cases; `texel` gives None for a texel it cannot read that way (past the store's end, or a CLUT
/// entry `decode` refuses), and the caller then asks `Texture::texel`.
struct FastLevel<'m> {
    bytes: &'m [u8],
    start: usize,
    row_bytes: usize,
    /// For a swizzled texture, the bytes of a row of 16-byte by 8-row blocks.
    swizzled_rows: Option<usize>,
    width: i32,
    height: i32,
    clamp: (bool, bool),
    bits: usize,
    format: u32,
    /// CLUT4 and CLUT8 colors by raw texel; None for direct colors.
    palette: Option<&'m [Option<Color>]>,
}

impl FastLevel<'_> {
    /// `Texture::texel`, worked out the same way.
    #[inline(always)]
    fn texel(&self, x: i32, y: i32) -> Option<Color> {
        self.fetch(self.row(y), self.column(x))
    }

    /// The part of a texel's offset its row gives (after wrapping), and the store's start.
    #[inline(always)]
    fn row(&self, y: i32) -> usize {
        let y = if self.clamp.1 { y.clamp(0, self.height - 1) } else { y & (self.height - 1) } as usize;
        self.start
            + match self.swizzled_rows {
                Some(rows) => (y / 8) * rows + (y & 7) * 16,
                None => y * self.row_bytes,
            }
    }

    /// The part its column gives, and the column's parity (which nibble of a 4-bit texel).
    #[inline(always)]
    fn column(&self, x: i32) -> (usize, usize) {
        let x = if self.clamp.0 { x.clamp(0, self.width - 1) } else { x & (self.width - 1) } as usize;
        let byte_x = x * self.bits / 8;
        let part = match self.swizzled_rows {
            Some(_) => (byte_x / 16) * 128 + (byte_x & 15),
            None => byte_x,
        };
        (part, x & 1)
    }

    #[inline(always)]
    fn fetch(&self, row: usize, (column, odd): (usize, usize)) -> Option<Color> {
        let at = row + column;
        let raw = match self.bits {
            4 => u32::from((*self.bytes.get(at)? >> (odd * 4)) & 15),
            8 => u32::from(*self.bytes.get(at)?),
            16 => u32::from(u16::from_le_bytes(self.bytes.get(at..at + 2)?.try_into().unwrap())),
            _ => u32::from_le_bytes(self.bytes.get(at..at + 4)?.try_into().unwrap()),
        };
        match self.palette {
            Some(palette) => *palette.get(raw as usize)?,
            None => Some(unpack(raw, self.format)),
        }
    }
}

struct Texture<'a> {
    ge: &'a Ge,
    width: i32,
    height: i32,
    format: u32,
    swizzled: bool,
    /// Address, stride, width and height of each mipmap level, or None for registers that are invalid.
    levels: [Option<(u32, usize, i32, i32)>; 8],
    /// Each level's first texel in a plainly mapped store (`Memory::plain_start`), for direct reads.
    stores: [Option<(bool, usize)>; 8],
    /// The wrap register: clamp (true) or repeat, in u and in v.
    clamp: (bool, bool),
    /// Bits a texel.
    bits: usize,
    /// CLUT4 and CLUT8 colors by raw texel for each level, decoded the first time a level is sampled
    /// (None where `decode` fails; the CLUT does not change while a primitive draws).
    palettes: [std::sync::OnceLock<Box<[Option<Color>]>>; 8],
    lod: Lod,
    /// Each level's width and height over level 0's, powers of two, as `sample_level` scales by.
    ratios: [(f32, f32); 8],
    /// Each level's bytes a texel row, and for a swizzled texture a row of 16-byte by 8-row blocks.
    layouts: [(usize, Option<usize>); 8],
}

/// The level-of-detail registers, for `Texture::plan`.
#[derive(Clone, Copy)]
struct Lod {
    /// 0 from the texture coordinates' slope at the pixel, 2 from the slope register and the depth, else
    /// the bias alone.
    mode: u32,
    bias: i32,
    /// 16 + log16 of the slope register, for mode 2.
    slope: i32,
    max_level: usize,
    mip_linear: bool,
    minify_linear: bool,
    magnify_linear: bool,
}

/// A sprite's texels by column: each column's byte offset in a texel row (with its nibble's shift in a
/// 4-bit format), the smallest offset and the bytes from it to the end of the last texel. The offsets
/// live in the draw buffers (`SpriteScratch`), which a device keeps warm from one draw to the next.
struct TexelColumns<'a> {
    /// The x of the first column.
    left: i32,
    level: usize,
    bits: usize,
    offsets: &'a [(u32, u8)],
    first: u32,
    span: usize,
}

/// A sprite's draw buffers, handed from one sprite to the next and from one draw to the next: games
/// draw many small sprites in a row, and their columns and rows only change in length between them.
#[derive(Clone, Default)]
pub(super) struct SpriteScratch {
    fans: indexed_fan::Cache,
    us: Vec<f32>,
    row: Vec<u8>,
    depth_row: Vec<u8>,
    /// The texel columns of `TexelColumns`, collected whole per sprite.
    offsets: Vec<(u32, u8)>,
    /// The bilinear columns of `LinearColumns`, collected whole per sprite.
    entries: Vec<LinearColumn>,
    /// The last CLUT tables drawn, most recent last (`ClutCache`): games draw sprites one to a
    /// state change, so tables outlive their pipelines to serve later sprites of the same
    /// color, level and state.
    clut: Vec<ClutCache>,
    /// Textures decoded whole for the GPU renderer (docs/psp.md, the GPU path), by the hash of
    /// everything the decoding read. A game redraws the same texture frame after frame, and only
    /// its bytes' hash says whether the decoded one still answers.
    gpu_textures: Vec<(u64, Arc<TextureImage>)>,
}

/// A sprite's front colors and source-alpha blend parts per raw texel, worked out once for a
/// nearest-sampled CLUT sprite: a sprite's fragment color is the same at every pixel and a CLUT
/// texel is one of only sixteen or 256 colors, so `front_texel`'s combine and `back`'s fast path
/// can be done per texel value instead of per pixel — the same arithmetic, earlier. An alpha test
/// asks the same question of one of those few colors as of every pixel, so it rides along as one
/// pass bit per texel value: a failing pixel keeps its bytes, as the general loop leaves it.
#[derive(Clone)]
enum ClutBlend {
    /// A CLUT4's colors: small enough for the stack, so even a 90-pixel sprite repays the table.
    Four {
        colors: [[u8; 4]; 16],
        /// The blend's per channel `color * alpha / 255` and its destination factor, or None when
        /// there is no blend and the color writes whole.
        parts: Option<[[u8; 6]; 16]>,
        /// Whether each texel value passes the alpha test, or None without one.
        skip: Option<[bool; 16]>,
    },
    /// A CLUT8's colors, only worth building over a few hundred pixels.
    Eight {
        colors: Box<[[u8; 4]]>,
        parts: Option<Box<[[u8; 6]]>>,
        skip: Option<Box<[bool]>>,
    },
}

impl ClutBlend {
    fn colors(&self) -> &[[u8; 4]] {
        match self {
            ClutBlend::Four { colors, .. } => colors,
            ClutBlend::Eight { colors, .. } => colors,
        }
    }

    fn parts(&self) -> Option<&[[u8; 6]]> {
        match self {
            ClutBlend::Four { parts, .. } => parts.as_ref().map(|parts| &parts[..]),
            ClutBlend::Eight { parts, .. } => parts.as_deref(),
        }
    }

    fn skip(&self) -> Option<&[bool]> {
        match self {
            ClutBlend::Four { skip, .. } => skip.as_ref().map(|skip| &skip[..]),
            ClutBlend::Eight { skip, .. } => skip.as_deref(),
        }
    }
}

/// One `ClutBlend` table and everything the building of it read: a cached table answers a draw
/// only when every part still reads as it did, which spares the draw the table's entries and
/// the palette's decode alike. A cache outlives the pipelines, so none of what it holds may be
/// a borrow - the palette rides decoded, which is the part a fresh pipeline decodes again.
#[derive(Clone)]
struct ClutCache {
    color: Color,
    level: usize,
    clear: u32,
    format: u32,
    bits: usize,
    /// The combine's registers, which `Texture::combine` reads per entry.
    combine: [u32; 2],
    tests: Tests,
    blend: Option<Blend>,
    /// The decoded palette the table was built from, entry for entry: equal palettes are equal
    /// entries, whatever registers and CLUT bytes made them.
    palette: Box<[Option<Color>]>,
    table: ClutBlend,
}

impl ClutCache {
    fn answers(&self, pipeline: &Pipeline<'_>, color: Color, level: usize) -> bool {
        self.color == color
            && self.level == level
            && self.clear == pipeline.clear
            && self.format == pipeline.format
            && self.tests == pipeline.tests
            && self.blend == pipeline.blend
            && pipeline.texture.as_ref().is_some_and(|texture| {
                self.bits == texture.bits
                    && [pipeline.ge.registers[0xc9], pipeline.ge.registers[0xca]] == self.combine
                    && texture.palette(level) == &*self.palette
            })
    }

    fn new(pipeline: &Pipeline<'_>, color: Color, level: usize, table: ClutBlend) -> ClutCache {
        let texture = pipeline.texture.as_ref().expect("a CLUT table for no texture");
        ClutCache {
            color,
            level,
            clear: pipeline.clear,
            format: pipeline.format,
            bits: texture.bits,
            combine: [pipeline.ge.registers[0xc9], pipeline.ge.registers[0xca]],
            tests: pipeline.tests,
            blend: pipeline.blend,
            palette: texture.palette(level).to_vec().into_boxed_slice(),
            table,
        }
    }
}

/// One 32-bit (8888) sprite's pixel work, the same `shade_row`'s general loop answers with and
/// for the same states: a nearest-sampled sprite of one level whose only per-pixel work is the
/// decode (its bytes), the combine of the sprite's one color, an alpha test over the result and
/// the blend over the frame. Nothing there varies but the texel, so a row needs no table - only
/// the loop without the general one's unpack, probes and calls.
struct Direct32 {
    /// The fragment's color, the same at every pixel of a sprite.
    color: Color,
    /// The alpha test over the combined color, as `front_texel` applies it.
    test: Option<(u32, u8, u8)>,
    /// The blend over the frame, as `back` answers it, or None without one.
    blend: Option<Blend>,
}

/// Pixels all sharing one fragment color - an untextured sprite's, a flat triangle's - answered from
/// the frame's bytes without reading a pixel back through any test. `Pipeline::const_blend` builds
/// it from the fragment's color; `Pipeline::shade_row` takes it over the per-pixel loop.
struct ConstBlend {
    /// The fragment's color: the blend's source, the stored channels, the clear's.
    color: Color,
    /// How each pixel's word comes from the color and the word the frame holds now.
    mode: ConstMode,
    /// The depth a clear-mode draw stores at every pixel, when its mode writes the depth buffer.
    depth: Option<u16>,
}

/// How each pixel's word comes from the color and the word the frame holds now.
enum ConstMode {
    /// The color's channels with the frame's alpha byte kept - `back` without a blend and a clear
    /// of the color channels only answer the same.
    Store,
    /// `back`'s blend: the equation, the source's term (the color times the source factor, once)
    /// and the destination's factor - constants when neither side reads what a pixel brings.
    Blend(u32, [i32; 3], [i32; 3]),
    /// A clear of the alpha channel only: the frame's own colors with this byte in their fourth.
    Alpha,
    /// A clear of every channel: the color whole, the frame's word gone.
    Full,
}

impl ConstBlend {
    /// One row: the frame's bytes as they are now, answered in place the way the per-pixel path
    /// would - the frame's own alpha byte stored with the color or the blend, the only writer of it
    /// being the stencil, which `const_blend` refuses.
    fn row(&self, bytes: &mut [u8]) {
        match &self.mode {
            ConstMode::Store => for word in bytes.chunks_exact_mut(4) {
                let alpha = word[3];
                word[..3].copy_from_slice(&self.color[..3]);
                word[3] = alpha;
            },
            ConstMode::Alpha => for word in bytes.chunks_exact_mut(4) {
                word[3] = self.color[3];
            },
            ConstMode::Full => {
                let value = self.color;
                for word in bytes.chunks_exact_mut(4) {
                    word.copy_from_slice(&value);
                }
            }
            ConstMode::Blend(equation, source, dest) => for word in bytes.chunks_exact_mut(4) {
                let previous: Color = word.try_into().unwrap();
                let mut out = self.color;
                for channel in 0..3 {
                    let dest = i32::from(previous[channel]) * dest[channel] / 255;
                    out[channel] = match equation {
                        0 => source[channel] + dest,
                        1 => source[channel] - dest,
                        2 => dest - source[channel],
                        3 => i32::from(self.color[channel].min(previous[channel])),
                        4 => i32::from(self.color[channel].max(previous[channel])),
                        _ => (source[channel] - dest).abs(),
                    }
                    .clamp(0, 255) as u8;
                }
                out[3] = previous[3];
                word.copy_from_slice(&out);
            },
        }
    }
}

/// A sprite's bilinear columns: for each column the two columns of texels it blends (each a part of the
/// texel's offset and a nibble parity, as `FastLevel::column` gives them) and the fraction between them.
struct LinearColumns<'a> {
    /// The x of the first column.
    left: i32,
    level: usize,
    entries: &'a [LinearColumn],
    /// The farthest byte a fetch of these columns touches past a row's start: the largest column
    /// offset plus the four bytes a 32-bit texel reads. A row whose two texel rows and this reach
    /// lie inside the level's store fetches without bounds questions.
    reach: usize,
}

/// A column's two texel offsets (each with its nibble parity) and the fraction between them.
type LinearColumn = ((usize, usize), (usize, usize), u32);

/// The four-bit-fraction bilinear blend of four texels, the horizontal pair first and truncated, as the
/// GE does it.
#[inline(always)]
fn bilinear(colors: [Color; 4], fx: u32, fy: u32) -> Color {
    std::array::from_fn(|channel| {
        let top = (u32::from(colors[0][channel]) * (16 - fx) + u32::from(colors[1][channel]) * fx) / 16;
        let bottom = (u32::from(colors[2][channel]) * (16 - fx) + u32::from(colors[3][channel]) * fx) / 16;
        ((top * (16 - fy) + bottom * fy) / 16) as u8
    })
}

/// How a primitive whose level of detail is the same at every pixel (a sprite) samples its texture.
#[derive(Clone, Copy)]
struct SamplePlan {
    level: usize,
    fraction: usize,
    linear: bool,
}

/// The smallest sprite, in pixels, the GE offers the renderer. A draw's cost at the
/// driver is a board's own (docs/psp.md): under a few thousand pixels a sprite costs
/// the renderer more than the rows do, so each board says here what the GPU may still
/// take (`set_gpu_sprite_floor`, or `PSP_GPU_SPRITE_PX` from the shell); nothing said,
/// every hand-off-able sprite goes.
static SPRITE_FLOOR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// See [`SPRITE_FLOOR`].
pub fn set_gpu_sprite_floor(pixels: u64) {
    SPRITE_FLOOR.store(pixels, std::sync::atomic::Ordering::Relaxed);
}

impl<'a> Texture<'a> {
    fn new(ge: &'a Ge, memory: &Memory, _through: bool) -> Result<Self, GeError> {
        let r = &ge.registers;
        let format = r[0xc3] & 15;
        if format > 10 {
            return Err(ge.unsupported("texture format"));
        }
        if r[0xc9] & 7 > 4 {
            return Err(ge.unsupported("texture combine function"));
        }
        let width_exp = r[0xb8] & 15;
        let height_exp = (r[0xb8] >> 8) & 15;
        if width_exp > 9 || height_exp > 9 {
            return Err(GeError::Invalid("texture dimensions exceed 512"));
        }
        let stride = r[0xa8] as usize & 0x7ff;
        if stride == 0 || stride > 1024 {
            return Err(GeError::Invalid("invalid texture stride"));
        }
        let address = (r[0xa0] & 0x00ff_fff0) | ((r[0xa8] & 0x000f_0000) << 8);
        let mut levels = [None; 8];
        levels[0] = Some((address, stride, 1 << width_exp, 1 << height_exp));
        for (level, slot) in levels.iter_mut().enumerate().skip(1) {
            let width_exp = r[0xb8 + level] & 15;
            let height_exp = (r[0xb8 + level] >> 8) & 15;
            let stride = r[0xa8 + level] as usize & 0x7ff;
            if width_exp <= 9 && height_exp <= 9 && stride != 0 && stride <= 1024 {
                *slot = Some((
                    (r[0xa0 + level] & 0x00ff_fff0) | ((r[0xa8 + level] & 0x000f_0000) << 8),
                    stride,
                    1 << width_exp,
                    1 << height_exp,
                ));
            }
        }
        let bits = [16, 16, 16, 32, 4, 8, 16, 32, 0, 0, 0][format as usize];
        Ok(Self {
            ge,
            width: 1 << width_exp,
            height: 1 << height_exp,
            format,
            swizzled: r[0xc2] & 1 != 0,
            levels,
            stores: levels.map(|level| level.and_then(|(address, ..)| memory.plain_start(address))),
            clamp: (r[0xc7] & 1 != 0, r[0xc7] & 0x100 != 0),
            bits,
            ratios: levels.map(|level| {
                level.map_or((1.0, 1.0), |(_, _, w, h)| {
                    (w as f32 / (1 << width_exp) as f32, h as f32 / (1 << height_exp) as f32)
                })
            }),
            layouts: levels.map(|level| {
                let row_bytes = level.map_or(0, |(_, stride, ..)| (stride * bits).div_ceil(8));
                (row_bytes, (r[0xc2] & 1 != 0).then_some(row_bytes.div_ceil(16) * 128))
            }),
            palettes: Default::default(),
            lod: Lod {
                mode: r[0xc8] & 3,
                bias: ((r[0xc8] >> 16) as u8 as i8) as i32,
                slope: 16 + log16(f32::from_bits(r[0xd0] << 8)),
                max_level: if r[0xc6] & 4 != 0 { ((r[0xc2] >> 16) & 7) as usize } else { 0 },
                mip_linear: r[0xc6] & 2 != 0,
                minify_linear: r[0xc6] & 1 != 0,
                magnify_linear: r[0xc6] & 0x100 != 0,
            },
        })
    }

    fn plan(&self, fragment: &Fragment) -> SamplePlan {
        let lod = &self.lod;
        if lod.max_level == 0 && lod.minify_linear == lod.magnify_linear {
            return SamplePlan { level: 0, fraction: 0, linear: lod.minify_linear };
        }
        let detail = match lod.mode {
            0 => lod.bias + log16(fragment.gradient),
            2 => lod.bias + (lod.slope - log16(fragment.reciprocal_w)),
            _ => lod.bias,
        };
        let linear = if detail > 0 { lod.minify_linear } else { lod.magnify_linear };
        let clamped = detail.clamp(0, lod.max_level as i32 * 16) as usize;
        let level = if lod.mip_linear {
            clamped / 16
        } else {
            ((clamped + 8) / 16).min(lod.max_level)
        };
        let fraction = if lod.mip_linear { clamped & 15 } else { 0 };
        SamplePlan { level, fraction, linear }
    }

    fn sample_planned(&self, memory: &Memory, uv: [f32; 2], plan: SamplePlan) -> Result<Color, GeError> {
        let SamplePlan { level, fraction, linear } = plan;
        let first = self.sample_level(memory, uv, level, linear)?;
        if fraction == 0 {
            return Ok(first);
        }
        let second = self.sample_level(memory, uv, level + 1, linear)?;
        Ok(std::array::from_fn(|channel| {
            ((usize::from(first[channel]) * (16 - fraction)
                + usize::from(second[channel]) * fraction)
                / 16) as u8
        }))
    }

    #[inline]
    fn level(&self, level: usize) -> Result<(u32, usize, i32, i32), GeError> {
        self.levels
            .get(level)
            .copied()
            .flatten()
            .ok_or(GeError::Invalid("invalid mipmap dimensions or stride"))
    }

    fn sample_level(
        &self,
        memory: &Memory,
        uv: [f32; 2],
        level: usize,
        linear: bool,
    ) -> Result<Color, GeError> {
        let (_, _, width, height) = self.level(level)?;
        // The sizes are powers of two, so scaling by their ratio is exact, as dividing is, while nothing
        // overflows: the same coordinate without a division.
        let (ratio_u, ratio_v) = self.ratios[level];
        let scale = |c: f32, ratio: f32, size: i32, base: i32| {
            if c.abs() < 1.0e30 { c * ratio } else { c * size as f32 / base as f32 }
        };
        let u = scale(uv[0], ratio_u, width, self.width);
        let v = scale(uv[1], ratio_v, height, self.height);
        let fast = self.fast_level(memory, level);
        if !linear {
            let (x, y) = (floor_i32(u), floor_i32(v));
            if let Some(color) = fast.as_ref().and_then(|fast| fast.texel(x, y)) {
                return Ok(color);
            }
            return self.texel(memory, x, y, level);
        }
        // The GE has four interpolation fraction bits, and truncates the
        // horizontal blend before applying the vertical blend.
        let fixed_u = ((u * 16.0) as i32).saturating_sub(8);
        let fixed_v = ((v * 16.0) as i32).saturating_sub(8);
        let x = fixed_u >> 4;
        let y = fixed_v >> 4;
        let fx = (fixed_u & 15) as u32;
        let fy = (fixed_v & 15) as u32;
        let (x1, y1) = (x.saturating_add(1), y.saturating_add(1));
        let quick = fast.as_ref().and_then(|fast| {
            // Each texel's offset is a part from its row plus a part from its column.
            let (top, bottom) = (fast.row(y), fast.row(y1));
            let (left, right) = (fast.column(x), fast.column(x1));
            Some([fast.fetch(top, left)?, fast.fetch(top, right)?, fast.fetch(bottom, left)?, fast.fetch(bottom, right)?])
        });
        let colors = match quick {
            Some(colors) => colors,
            None => [
                self.texel(memory, x, y, level)?,
                self.texel(memory, x1, y, level)?,
                self.texel(memory, x, y1, level)?,
                self.texel(memory, x1, y1, level)?,
            ],
        };
        Ok(bilinear(colors, fx, fy))
    }

    /// One axis of bilinear filtering: the texel a coordinate falls on (`sample_level`'s `fixed >> 4`) and
    /// its four-bit fraction, for `horizontal` u or else v of `level`.
    fn axis(&self, level: usize, coordinate: f32, horizontal: bool) -> Result<(i32, u32), GeError> {
        let (_, _, width, height) = self.level(level)?;
        let (ratio_u, ratio_v) = self.ratios[level];
        let (ratio, size, base) = if horizontal { (ratio_u, width, self.width) } else { (ratio_v, height, self.height) };
        let scaled = if coordinate.abs() < 1.0e30 { coordinate * ratio } else { coordinate * size as f32 / base as f32 };
        let fixed = ((scaled * 16.0) as i32).saturating_sub(8);
        Ok((fixed >> 4, (fixed & 15) as u32))
    }

    /// For bilinear sampling of one level (a sprite's plan) of a direct-color or CLUT texture, what each
    /// column of the sprite always takes: the two columns of texels, and the horizontal fraction. None for
    /// DXT, nearest or mipmap-blended plans, and for levels `FastLevel` cannot read.
    fn linear_columns<'e>(
        &self,
        memory: &Memory,
        plan: SamplePlan,
        left: i32,
        us: &[f32],
        entries: &'e mut Vec<LinearColumn>,
    ) -> Option<LinearColumns<'e>> {
        if !plan.linear || plan.fraction != 0 || self.format > 5 {
            return None;
        }
        let fast = self.fast_level(memory, plan.level)?;
        entries.clear();
        let mut reach = 0;
        for &u in us {
            let (x, fraction) = self.axis(plan.level, u, true).ok()?;
            let (left, right) = (fast.column(x), fast.column(x.saturating_add(1)));
            reach = reach.max(left.0).max(right.0);
            entries.push((left, right, fraction));
        }
        Some(LinearColumns {
            left,
            level: plan.level,
            entries: entries.as_slice(),
            reach: reach + 4,
        })
    }

    /// A level that `FastLevel::texel` can sample: a direct-color or CLUT4/CLUT8 level in a plainly mapped
    /// store.
    #[inline]
    fn fast_level<'m>(&'m self, memory: &'m Memory, level: usize) -> Option<FastLevel<'m>> {
        if self.format > 5 {
            return None;
        }
        let (_, _, width, height) = self.levels.get(level).copied().flatten()?;
        let (ram, start) = self.stores[level]?;
        let palette = (self.format >= 4).then(|| self.palette(level));
        let (row_bytes, swizzled_rows) = self.layouts[level];
        Some(FastLevel {
            bytes: memory.plain_bytes(ram),
            start,
            row_bytes,
            swizzled_rows,
            width,
            height,
            clamp: self.clamp,
            bits: self.bits,
            format: self.format,
            palette,
        })
    }

    #[inline]
    fn texel(&self, memory: &Memory, x: i32, y: i32, level: usize) -> Result<Color, GeError> {
        let (base, stride, width, height) = self.level(level)?;
        // Sizes are powers of two, so a mask is the Euclidean remainder.
        let x = if self.clamp.0 {
            x.clamp(0, width - 1)
        } else {
            x & (width - 1)
        } as usize;
        let y = if self.clamp.1 {
            y.clamp(0, height - 1)
        } else {
            y & (height - 1)
        } as usize;
        if self.format >= 8 {
            let block_size = if self.format == 8 { 8 } else { 16 };
            let offset = ((y / 4) * stride.div_ceil(4) + x / 4) * block_size;
            let address = base
                .checked_add(offset as u32)
                .ok_or(GeError::Invalid("compressed texture address overflow"))?;
            let mut block = [0; 16];
            memory.read_into(address, &mut block[..block_size])?;
            return Ok(super::dxt::texel(&block, self.format, x & 3, y & 3));
        }
        let bits = self.bits;
        let byte_x = x * bits / 8;
        let row_bytes = (stride * bits).div_ceil(8);
        let offset = if self.swizzled {
            (y / 8) * row_bytes.div_ceil(16) * 128
                + (byte_x / 16) * 128
                + (y & 7) * 16
                + (byte_x & 15)
        } else {
            y * row_bytes + byte_x
        };
        // The level's store holds the texel's bytes where `Memory` would read them, unless the texel lies
        // past the store's end; then (and for a level not plainly mapped) the reads below decide.
        if let Some((ram, start)) = self.stores[level] {
            let bytes = memory.plain_bytes(ram);
            let at = start + offset;
            let raw = match bits {
                4 => bytes.get(at).map(|&byte| u32::from((byte >> ((x & 1) * 4)) & 15)),
                8 => bytes.get(at).map(|&byte| u32::from(byte)),
                16 => bytes.get(at..at + 2).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]]))),
                _ => bytes.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            };
            if let Some(raw) = raw {
                return self.decode(raw, level);
            }
        }
        let address = base
            .checked_add(offset as u32)
            .ok_or(GeError::Invalid("texture address overflow"))?;
        let raw = match bits {
            4 => u32::from((memory.read_u8(address)? >> ((x & 1) * 4)) & 15),
            8 => u32::from(memory.read_u8(address)?),
            16 => u32::from(memory.read_u16(address)?),
            _ => memory.read_u32(address)?,
        };
        self.decode(raw, level)
    }

    /// A texel's color from its raw bits: direct colors, or an index into the CLUT.
    #[inline]
    fn decode(&self, raw: u32, level: usize) -> Result<Color, GeError> {
        if self.format < 4 {
            return Ok(unpack(raw, self.format));
        }
        if self.format <= 5 && level < 8
            && let Some(&Some(color)) = self.palette(level).get(raw as usize)
        {
            return Ok(color);
        }
        self.decode_clut(raw, level)
    }

    /// A CLUT4 or CLUT8 level's colors by raw texel, decoded on first use (None where `decode_clut` fails).
    fn palette(&self, level: usize) -> &[Option<Color>] {
        let palette = if level == 0 && self.format == 5 {
            &self.ge.clut8
        } else {
            &self.palettes[level]
        };
        palette.get_or_init(|| (0..1u32 << self.bits).map(|raw| self.decode_clut(raw, level).ok()).collect())
    }

    /// `decode` of a CLUT format, from the registers and the CLUT.
    fn decode_clut(&self, raw: u32, level: usize) -> Result<Color, GeError> {
        let mode = self.ge.registers[0xc5];
        let format = mode & 3;
        let index = ((raw >> ((mode >> 2) & 31)) & ((mode >> 8) & 255))
            | ((((mode >> 16) & 31) << 4) & if format == 3 { 255 } else { 511 });
        let palette_offset = if self.ge.registers[0xc2] & 0x100 != 0 {
            if self.format == 4 {
                level * 16
            } else if self.format == 5 {
                (level & 1) * 256
            } else {
                0
            }
        } else {
            0
        };
        let bpp = if format == 3 { 4 } else { 2 };
        let offset = (index as usize + palette_offset) * bpp;
        let bytes = self
            .ge
            .clut
            .get(offset..offset + bpp)
            .ok_or(GeError::Invalid("CLUT index exceeds palette storage"))?;
        let value = if bpp == 4 {
            u32::from_le_bytes(bytes.try_into().unwrap())
        } else {
            u32::from(u16::from_le_bytes(bytes.try_into().unwrap()))
        };
        Ok(unpack(value, format))
    }

    /// For nearest sampling of one level (a sprite's plan), where each column's texel lies in a texel
    /// row: `texel` reads the same bytes at `row_address(v) + columns[i]`. None for DXT, filtered or
    /// mipmap-blended plans and invalid levels.
    fn columns<'o>(
        &self,
        plan: SamplePlan,
        left: i32,
        us: &[f32],
        offsets: &'o mut Vec<(u32, u8)>,
    ) -> Option<TexelColumns<'o>> {
        if plan.linear || plan.fraction != 0 || self.format >= 8 {
            return None;
        }
        let (_, _, width, _) = self.levels.get(plan.level).copied().flatten()?;
        let wrap = self.ge.registers[0xc7];
        let bits = [16, 16, 16, 32, 4, 8, 16, 32][self.format as usize];
        offsets.clear();
        offsets.extend(us.iter().map(|&u| {
            let x = floor_i32(u * width as f32 / self.width as f32);
            let x = if wrap & 1 != 0 { x.clamp(0, width - 1) } else { x & (width - 1) } as usize;
            let byte_x = x * bits / 8;
            let offset = if self.swizzled { (byte_x / 16) * 128 + (byte_x & 15) } else { byte_x };
            (offset as u32, ((x & 1) * 4) as u8)
        }));
        let first = offsets.iter().map(|o| o.0).min()?;
        let last = offsets.iter().map(|o| o.0).max()?;
        Some(TexelColumns { left, level: plan.level, bits, offsets: offsets.as_slice(), first, span: (last - first) as usize + bits.div_ceil(8) })
    }

    /// The address of the texel row a sprite row with this v samples, as `texel` finds it.
    fn row_address(&self, v: f32, level: usize) -> Option<u32> {
        let (base, stride, _, height) = self.levels.get(level).copied().flatten()?;
        let wrap = self.ge.registers[0xc7];
        let y = floor_i32(v * height as f32 / self.height as f32);
        let y = if wrap & 0x100 != 0 { y.clamp(0, height - 1) } else { y & (height - 1) } as usize;
        let bits = [16, 16, 16, 32, 4, 8, 16, 32][self.format as usize];
        let row_bytes = (stride * bits).div_ceil(8);
        let offset = if self.swizzled { (y / 8) * row_bytes.div_ceil(16) * 128 + (y & 7) * 16 } else { y * row_bytes };
        base.checked_add(u32::try_from(offset).ok()?)
    }

    /// The bytes a whole-level read touches, and where they lie in a plainly mapped store.
    /// None when the level is invalid or its bytes are not plain, whole ones (the GPU path
    /// decodes only what it can read as a block, in one pass).
    fn store_span<'m>(&self, memory: &'m Memory, level: usize) -> Option<(&'m [u8], usize, usize)> {
        let (_, stride, width, height) = self.level(level).ok()?;
        let (ram, start) = self.stores[level]?;
        let bytes = memory.plain_bytes(ram);
        // Stride separates row starts. Rows can overlap, or the last one may
        // end before its padding. Include through the bottom-right texel,
        // using the same block and tile layout as `texel`.
        let y = height as usize - 1;
        let width = width as usize;
        let span = if self.format >= 8 {
            let block_size = if self.format == 8 { 8 } else { 16 };
            (y / 4 * stride.div_ceil(4) + width.div_ceil(4)) * block_size
        } else if let Some(tile_row) = self.layouts[level].1 {
            let last = (width * self.bits).div_ceil(8) - 1;
            (y / 8) * tile_row + (last / 16) * 128 + (y % 8) * 16 + last % 16 + 1
        } else {
            y * self.layouts[level].0 + (width * self.bits).div_ceil(8)
        };
        bytes.get(start..start + span)?;
        Some((bytes, start, span))
    }

    /// Everything a decoded level answers to, hashed: the level's own bytes, and the CLUT
    /// and registers the decoding reads through. A game that rewrites a texture in place
    /// changes the hash, and the decoded image with it.
    fn gpu_key(&self, memory: &Memory, level: usize) -> Option<u64> {
        let (bytes, start, span) = self.store_span(memory, level)?;
        let (address, stride, width, height) = self.level(level).ok()?;
        let r = &self.ge.registers;
        let mut meta = [0u8; 36];
        for (at, value) in [
            address,
            stride as u32,
            width as u32,
            height as u32,
            level as u32,
            r[0xc2],
            r[0xc3],
            r[0xc5],
            r[0xc7],
        ]
        .into_iter()
        .enumerate()
        {
            meta[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut key = fnv1a(&meta) ^ fnv1a(&self.ge.clut);
        for reg in [0xc6, 0xc8] {
            key ^= fnv1a(&r[reg].to_le_bytes()).rotate_left(32);
        }
        Some(key ^ fnv1a(&bytes[start..start + span]))
    }

    /// A whole level as RGBA8 texels for the GPU renderer (docs/psp.md, the GPU path):
    /// `texel`'s exact read of every texel of it, kept in the draw buffers by the hash of
    /// what the decoding read so the frames that redraw the same bytes pay neither the
    /// decode nor - through the shared image - the renderer's upload again. None when a
    /// texel does not decode: the rows then sample the sprite as they always did.
    fn decoded(
        &self,
        memory: &Memory,
        level: usize,
        scratch: &mut SpriteScratch,
    ) -> Option<Arc<TextureImage>> {
        let key = self.gpu_key(memory, level)?;
        if let Some((_, image)) = scratch.gpu_textures.iter().find(|(held, _)| *held == key) {
            return Some(Arc::clone(image));
        }
        let (_, _, width, height) = self.level(level).ok()?;
        let mut rgba = Vec::with_capacity((width * height) as usize * 4);
        for y in 0..height {
            for x in 0..width {
                    rgba.extend_from_slice(&self.texel(memory, x, y, level).ok()?);
            }
        }
        let image = Arc::new(TextureImage {
            rgba,
            width: width as u16,
            height: height as u16,
        });
        if scratch.gpu_textures.len() == 8 {
            scratch.gpu_textures.remove(0);
        }
        scratch.gpu_textures.push((key, Arc::clone(&image)));
        Some(image)
    }

    fn combine(&self, fragment: Color, texel: Color) -> Color {
        let mode = self.ge.registers[0xc9];
        let alpha = mode & 0x100 != 0;
        if mode & 0x1_0007 == 0 {
            // Modulate, not doubled: the general path below without its tables.
            let modulate = |f: u8, t: u8| (u32::from(f) * u32::from(t) / 255) as u8;
            return [
                modulate(fragment[0], texel[0]),
                modulate(fragment[1], texel[1]),
                modulate(fragment[2], texel[2]),
                if alpha { modulate(fragment[3], texel[3]) } else { fragment[3] },
            ];
        }
        let constant = self.ge.registers[0xca].to_le_bytes();
        let mut result = fragment;
        for channel in 0..3 {
            let f = u32::from(fragment[channel]);
            let t = u32::from(texel[channel]);
            result[channel] = match mode & 7 {
                0 => f * t / 255,
                1 if alpha => (f * (255 - u32::from(texel[3])) + t * u32::from(texel[3])) / 255,
                1 | 3 => t,
                2 => (f * (255 - t) + u32::from(constant[channel]) * t) / 255,
                _ => (f + t).min(255),
            } as u8;
            if mode & 0x1_0000 != 0 {
                result[channel] = result[channel].saturating_mul(2);
            }
        }
        if alpha {
            result[3] = match mode & 7 {
                1 => fragment[3],
                3 => texel[3],
                _ => (u32::from(fragment[3]) * u32::from(texel[3]) / 255) as u8,
            };
        }
        result
    }
}

impl Ge {
    pub(super) fn draw_patch(
        &mut self,
        memory: &mut Memory,
        spline: bool,
        value: u32,
    ) -> Result<(), GeError> {
        // A patch draws in software, over the framebuffer as memory holds it.
        self.renderer_flush(memory)?;
        patch::draw(self, memory, spline, value)
    }

    pub(super) fn bounding_box(&mut self, memory: &Memory, value: u32) -> Result<bool, GeError> {
        let count = value as usize & 0xffff;
        if count == 0 {
            return Ok(false);
        }
        if count > 255 {
            return Err(self.unsupported("bounding box count above 255"));
        }
        let layout = Layout::new(self)?;
        if layout.through {
            return Err(self.unsupported("through-mode bounding boxes"));
        }
        let r = &self.registers;
        let offset_x = (r[0x4c] & 0xffff) as f32 / 16.0;
        let offset_y = (r[0x4d] & 0xffff) as f32 / 16.0;
        let left = offset_x + (r[0x15] & 1023).max(r[0xd4] & 1023) as f32 - 1.0;
        let top = offset_y + ((r[0x15] >> 10) & 1023).max((r[0xd4] >> 10) & 1023) as f32 - 1.0;
        let right = offset_x + (r[0x16] & 1023).min(r[0xd5] & 1023) as f32 + 1.0;
        let bottom = offset_y + ((r[0x16] >> 10) & 1023).min((r[0xd5] >> 10) & 1023) as f32 + 1.0;
        let mut inside = [false; 6];
        for index in 0..count {
            let index = match layout.index_bytes {
                1 => usize::from(memory.read_u8(self.index_address.wrapping_add(index as u32))?),
                2 => {
                    usize::from(memory.read_u16(self.index_address.wrapping_add(index as u32 * 2))?)
                }
                4 => {
                    (memory.read_u32(self.index_address.wrapping_add(index as u32 * 4))? & 0xffff)
                        as usize
                }
                _ => index,
            };
            let vertex = layout.vertex(self, memory, index)?;
            let [x, y, z, w] = vertex.position;
            let screen_x = x * f32::from_bits(r[0x42] << 8) + w * f32::from_bits(r[0x45] << 8);
            let screen_y = y * f32::from_bits(r[0x43] << 8) + w * f32::from_bits(r[0x46] << 8);
            for (out, value) in inside.iter_mut().zip([
                screen_x >= left * w,
                screen_x <= right * w,
                screen_y >= top * w,
                screen_y <= bottom * w,
                z >= -w,
                z <= w,
            ]) {
                *out |= value;
            }
        }
        let depth_clip = r[0x1c] & 1 != 0;
        self.advance_vertices(&layout, count);
        if left < 1.0 || top < 1.0 || right >= 4096.0 || bottom >= 4096.0 {
            return Ok(true);
        }
        Ok(inside[..if depth_clip { 6 } else { 4 }]
            .iter()
            .all(|&value| value))
    }

    fn advance_vertices(&mut self, layout: &Layout, count: usize) {
        if layout.index_bytes == 0 {
            self.vertex_address = self
                .vertex_address
                .wrapping_add((count * layout.stride) as u32);
        } else {
            self.index_address = self
                .index_address
                .wrapping_add((count * layout.index_bytes) as u32);
        }
    }

    pub(super) fn immediate_vertex(
        &mut self,
        memory: &mut Memory,
        value: u32,
    ) -> Result<(), GeError> {
        // What the renderer held goes back before the immediate draws read the frame.
        self.renderer_flush(memory)?;
        let primitive = (value >> 8) & 7;
        if primitive != 7 {
            self.immediate_vertices.clear();
            self.immediate_primitive = Some(primitive);
            self.immediate_flags = value & 0x00ff_f800;
            self.immediate_count = 0;
        }
        let primitive = self
            .immediate_primitive
            .ok_or_else(|| self.unsupported("immediate continuation without a primitive"))?;
        if self.immediate_flags & 0x0003_f000 != 0 {
            return Err(self.unsupported("immediate vertex clip flags"));
        }
        let r = &self.registers;
        if primitive == 0 && value & 255 == 0 && r[0xf0..=0xf6].iter().all(|&value| value == 0) {
            return Ok(()); // Zero-point emitted by GE register reset lists.
        }
        let through = r[0x12] & (1 << 23) != 0;
        let x_offset = if through {
            0x8000
        } else {
            (r[0x4c] & 0xffff) as i32
        };
        let y_offset = if through {
            0x8000
        } else {
            (r[0x4d] & 0xffff) as i32
        };
        let color = ((r[0xf6] & 0x00ff_ffff) | ((value & 255) << 24))
            .to_le_bytes()
            .map(f32::from);
        let secondary = if !through && r[0x5e] & 1 != 0 {
            let color = r[0xf9].to_le_bytes();
            [
                f32::from(color[0]),
                f32::from(color[1]),
                f32::from(color[2]),
            ]
        } else {
            [0.0; 3]
        };
        self.immediate_vertices.push(Vertex {
            position: [
                ((r[0xf0] & 0xffff) as i32 - x_offset) as f32 / 16.0,
                ((r[0xf1] & 0xffff) as i32 - y_offset) as f32 / 16.0,
                (r[0xf2] & 0xffff) as f32,
                1.0,
            ],
            color,
            secondary,
            uv: [
                f32::from_bits(r[0xf3] << 8) * (1u32 << (r[0xb8] & 15)) as f32,
                f32::from_bits(r[0xf4] << 8) * (1u32 << ((r[0xb8] >> 8) & 15)) as f32,
            ],
            tex_q: f32::from_bits(r[0xf5] << 8),
            fog: (r[0xf8] & 255) as f32 / 255.0,
        });
        let needed = match primitive {
            0 => 1,
            1 | 2 | 6 => 2,
            _ => 3,
        };
        if self.immediate_vertices.len() < needed {
            return Ok(());
        }
        let mut vertices = self.immediate_vertices.clone();
        if primitive == 4 && self.immediate_count & 1 != 0 {
            vertices.swap(0, 1);
        }
        let flags = self.immediate_flags;
        let overrides = [
            (0x25, u32::from(flags & 0x0000_0800 != 0)),
            (0x50, u32::from(flags & 0x0004_0000 != 0)),
            (0x1d, u32::from(flags & 0x0008_0000 != 0)),
            (0x9b, u32::from(flags & 0x0010_0000 != 0)),
            (0x1e, u32::from(flags & 0x0020_0000 != 0)),
            (0x1f, u32::from(flags & 0x0040_0000 != 0)),
            (0x20, u32::from(flags & 0x0080_0000 != 0)),
        ];
        let previous: Vec<u32> = overrides
            .iter()
            .map(|&(command, _)| self.registers[command])
            .collect();
        for &(command, value) in &overrides {
            self.registers[command] = value;
        }
        let mut scratch = std::mem::take(&mut self.sprite_scratch);
        let result = (|| {
            let mut pipeline = Pipeline::new(self, memory, through)?;
            pipeline.pretransformed = true;
            match primitive {
                0 => Ok(u64::from(pipeline.pixel(
                    memory,
                    vertices[0].position[0].floor() as i32,
                    vertices[0].position[1].floor() as i32,
                    Fragment::from_vertex(vertices[0]),
                )?)),
                1 | 2 => pipeline.line(memory, vertices[0], vertices[1]),
                6 => pipeline.sprite(memory, vertices[0], vertices[1], &mut scratch),
                _ => pipeline.triangle(memory, [vertices[0], vertices[1], vertices[2]]),
            }
        })();
        self.sprite_scratch = scratch;
        for ((command, _), value) in overrides.into_iter().zip(previous) {
            self.registers[command] = value;
        }
        let pixels = result?;
        match primitive {
            2 => {
                let last = *self.immediate_vertices.last().unwrap();
                self.immediate_vertices.clear();
                self.immediate_vertices.push(last);
            }
            4 => {
                self.immediate_vertices.remove(0);
            }
            5 => {
                self.immediate_vertices.remove(1);
            }
            _ => self.immediate_vertices.clear(),
        }
        self.immediate_count += 1;
        self.stats.draw_calls += 1;
        self.stats.primitives += 1;
        self.stats.pixels += pixels;
        Ok(())
    }

    pub(super) fn draw_primitive(
        &mut self,
        memory: &mut Memory,
        value: u32,
        recorder: Option<&mut scene::Recorder>,
    ) -> Result<(), GeError> {
        let count = value as usize & 0xffff;
        let primitive = (value >> 16) & 7;
        if count == 0 {
            return Ok(());
        }
        if primitive > 6 {
            return Err(self.unsupported("primitive type"));
        }
        let layout = Layout::new(self)?;
        if let Some(scene) = recorder
            && matches!(primitive, 3..=6)
            && self.registers[0xd2] & 3 <= 1
            && scene.record(self, memory, &layout, primitive, count)?
        {
            self.advance_vertices(&layout, count);
            self.stats.draw_calls += 1;
            self.stats.primitives += match primitive {
                3 => count / 3,
                6 => count / 2,
                _ => count.saturating_sub(2),
            } as u64;
            return Ok(());
        }
        let mut vertices = Vec::with_capacity(count);
        for index in 0..count {
            let vertex_index = match layout.index_bytes {
                1 => usize::from(memory.read_u8(self.index_address.wrapping_add(index as u32))?),
                2 => {
                    usize::from(memory.read_u16(self.index_address.wrapping_add(index as u32 * 2))?)
                }
                4 => {
                    (memory.read_u32(self.index_address.wrapping_add(index as u32 * 4))? & 0xffff)
                        as usize
                }
                _ => index,
            };
            vertices.push(layout.vertex(self, memory, vertex_index)?);
        }
        // A submitted but incomplete primitive still consumes its vertices (or
        // indices). It cannot rasterize, so texture/framebuffer state is unused.
        // PSP hardware examples: gpu/primitives/triangles.cpp and continue.cpp
        // https://github.com/hrydgard/pspautotests/tree/master/tests/gpu/primitives
        let needed = match primitive {
            0 => 1,
            1 | 2 | 6 => 2,
            _ => 3,
        };
        if count < needed {
            self.advance_vertices(&layout, count);
            self.stats.draw_calls += 1;
            return Ok(());
        }
        // The sprite draw buffers leave the device for the draw (the pipeline holds the device
        // borrowed); they come back warmed for the next one.
        let mut scratch = std::mem::take(&mut self.sprite_scratch);
        let pipeline = Pipeline::new(self, memory, layout.through)?;
        let states = !cfg!(target_arch = "wasm32") && std::env::var_os("PSP_GE_STATES").is_some();
        let started = states.then(std::time::Instant::now);
        let mut signature = states.then(|| pipeline.signature(primitive));
        let mut pixels = 0;
        let mut primitives = 0;
        // The GPU renderer, once attached, takes a clear-mode sprite batch whole: every
        // sprite's rectangle with the clear's channels, colour and depth. Its pixels live
        // in the renderer until memory reads or writes them again (docs/psp.md, the GPU
        // path).
        if primitive > 5 && pipeline.clear != 0 && self.renderer_attached()
            && let Some(rects) = pipeline.clear_handoff(&vertices)
        {
            let surface = pipeline.surface();
            let channels = pipeline.clear;
            let mut offered = true;
            for (rect, color, depth) in &rects {
                pixels += ((rect[2] - rect[0]) * (rect[3] - rect[1])) as u64;
                offered &=
                    self.renderer_offer(memory, surface, *rect, *color, channels, *depth)?;
                if !offered {
                    break;
                }
            }
            if offered {
                primitives = (count / 2) as u64;
                if let Some(signature) = &mut signature {
                    signature.push_str(" [gpu]");
                }
                self.sprite_scratch = scratch;
                self.advance_vertices(&layout, count);
                self.stats.draw_calls += 1;
                self.stats.primitives += primitives;
                self.stats.pixels += pixels;
                if let (Some(signature), Some(started)) = (signature, started) {
                    let entry = self.state_stats.entry(signature).or_default();
                    *entry = (entry.0 + 1, entry.1 + pixels, entry.2 + started.elapsed().as_nanos() as u64);
                }
                return Ok(());
            }
            // The renderer let the batch go half way: its rectangles go back to memory
            // before the rows draw the batch again.
            pixels = 0;
            self.renderer_flush(memory)?;
        }
        // A textured sprite batch whose pixels the shader makes the same as the rows would
        // is the renderer's too (docs/psp.md, the GPU path). Its sprites go one by one, so
        // the pixels before a blend are in memory when that blend reads its destination.
        if primitive > 5 && pipeline.clear == 0 && pipeline.texture.is_some() && self.renderer_attached() {
            let surface = pipeline.surface();
            if let Some(taken) = pipeline.sprite_handoff(memory, &vertices, &mut scratch, surface) {
                pixels += taken;
                primitives = (count / 2) as u64;
                if let Some(signature) = &mut signature {
                    signature.push_str(" [gpu]");
                }
                self.sprite_scratch = scratch;
                self.advance_vertices(&layout, count);
                self.stats.draw_calls += 1;
                self.stats.primitives += primitives;
                self.stats.pixels += pixels;
                if let (Some(signature), Some(started)) = (signature, started) {
                    let entry = self.state_stats.entry(signature).or_default();
                    *entry = (entry.0 + 1, entry.1 + pixels, entry.2 + started.elapsed().as_nanos() as u64);
                }
                return Ok(());
            }
            // Some sprites may have gone through before the batch was let go: their
            // pixels go back to memory before the rows draw the batch again.
            pixels = 0;
            self.renderer_flush(memory)?;
        }
        // Every software path reads the framebuffer from memory: what the renderer held
        // back goes back first.
        if self.renderer_pending() {
            self.renderer_flush(memory)?;
        }
        let fast = match primitive {
            4 if pipeline.clear != 0 => pipeline.clear_strip(memory, &vertices)?,
            5 if count == 4 => scratch.fans.draw(&pipeline, memory, &vertices)?,
            _ => None,
        };
        if let Some(written) = fast {
            self.sprite_scratch = scratch;
            self.advance_vertices(&layout, count);
            self.stats.draw_calls += 1;
            self.stats.primitives += (count - 2) as u64;
            self.stats.pixels += written;
            if let (Some(signature), Some(started)) = (signature, started) {
                let kind = if primitive == 4 { "fill" } else { "indexed fan" };
                let entry = self.state_stats.entry(format!("{kind} {signature}")).or_default();
                *entry = (entry.0 + 1, entry.1 + written, entry.2 + started.elapsed().as_nanos() as u64);
            }
            return Ok(());
        }
        // A triangle batch over a region with enough pixels for the cores: its rows staged on the
        // bands, worked out on each on its own, and written back in order, the same pixels.
        if self.draw_threads > 1 && matches!(primitive, 3..=5) && pipeline.banded_applies() {
            let region = pipeline.region(&vertices, primitive);
            let rows = (region.bottom - region.top).max(0);
            let width = (region.right - region.left).max(0);
            if rows >= 2
                && width > 0
                && rows as usize * width as usize >= pipeline.parallel_pixels()
                && !pipeline.depth_overlaps_frame(region)
            {
                let pixels = self.draw_banded(&pipeline, memory, &vertices, primitive, region)?;
                self.sprite_scratch = scratch;
                self.advance_vertices(&layout, count);
                self.stats.draw_calls += 1;
                self.stats.primitives += if primitive == 3 { count / 3 } else { count - 2 } as u64;
                self.stats.pixels += pixels;
                self.stats.banded_draws += 1;
                if let (Some(signature), Some(started)) = (signature, started) {
                    let entry = self.state_stats.entry(format!("banded {signature}")).or_default();
                    *entry = (entry.0 + 1, entry.1 + pixels, entry.2 + started.elapsed().as_nanos() as u64);
                }
                return Ok(());
            }
            if let Some(signature) = &mut signature {
                let why = if rows < 2 || width == 0 {
                    "empty"
                } else if (rows as usize * width as usize) < pipeline.parallel_pixels() {
                    "small"
                } else {
                    "depth over the frame"
                };
                signature.push_str(&format!(" [unbanded: {why}]"));
            }
        } else if matches!(primitive, 3..=5)
            && let Some(signature) = &mut signature
        {
            let width = (pipeline.bounds.right - pipeline.bounds.left).max(0) as usize;
            let why = if self.draw_threads <= 1 {
                "one core"
            } else if !pipeline.rows_apply(width, None) {
                "state"
            } else {
                "texture over the frame or depth"
            };
            signature.push_str(&format!(" [unbanded: {why}]"));
        }
        match primitive {
            0 => {
                for vertex in vertices.iter().copied() {
                    if !layout.through && !inside_clip(vertex) {
                        continue;
                    }
                    if let Some(vertex) = pipeline.screen(vertex) {
                        pixels += u64::from(pipeline.pixel(
                            memory,
                            vertex.position[0].floor() as i32,
                            vertex.position[1].floor() as i32,
                            Fragment::from_vertex(vertex),
                        )?);
                    }
                    primitives += 1;
                }
            }
            1 => {
                for pair in vertices.chunks_exact(2) {
                    pixels += pipeline.line(memory, pair[0], pair[1])?;
                    primitives += 1;
                }
            }
            2 => {
                for pair in vertices.windows(2) {
                    pixels += pipeline.line(memory, pair[0], pair[1])?;
                    primitives += 1;
                }
            }
            3..=5 => {
                for triangle in triangles(&vertices, primitive) {
                    pixels += pipeline.triangle(memory, triangle)?;
                    primitives += 1;
                }
            }
            _ => {
                for pair in vertices.chunks_exact(2) {
                    pixels += pipeline.sprite(memory, pair[0], pair[1], &mut scratch)?;
                    primitives += 1;
                }
            }
        }
        self.sprite_scratch = scratch;
        self.advance_vertices(&layout, count);
        self.stats.draw_calls += 1;
        self.stats.primitives += primitives;
        self.stats.pixels += pixels;
        if let (Some(signature), Some(started)) = (signature, started) {
            let entry = self.state_stats.entry(signature).or_default();
            *entry = (entry.0 + 1, entry.1 + pixels, entry.2 + started.elapsed().as_nanos() as u64);
        }
        Ok(())
    }

    /// Draws a triangle batch on the cores' row bands: the region's rows staged on each band, worked
    /// out there in the order a direct draw takes them, and written back in order, an error stopping
    /// where row by row would.
    fn draw_banded(
        &self,
        pipeline: &Pipeline,
        memory: &mut Memory,
        vertices: &[Vertex],
        primitive: u32,
        region: Rect,
    ) -> Result<u64, GeError> {
        let rows = (region.bottom - region.top) as usize;
        let threads = self.draw_threads.min(rows);
        let per = rows.div_ceil(threads);
        let band = |t: usize| -> Band {
            let ys = region.top + (t * per) as i32
                ..(region.top + ((t + 1) * per) as i32).min(region.bottom);
            let mut band =
                // A triangle blends over what is there, so its band always reads the rows it shades.
            Band::stage(pipeline, &*memory, region, ys.clone(), pipeline.depth_staged(), true);
            let outcome = {
                let mut target = Target::Band {
                    memory: &*memory,
                    band: &mut band,
                };
                pipeline.triangles_into(&mut target, vertices, primitive, ys)
            };
            match outcome {
                Ok(pixels) => band.pixels = pixels,
                Err(error) => band.error = Some(error),
            }
            band
        };
        // The calling thread works the first band itself while the pool's threads do the others.
        let bands: Vec<Band> = self.pool().map(threads, band);
        let mut pixels = 0;
        for band in &bands {
            band.apply(pipeline, memory)?;
            pixels += band.pixels;
            if let Some(error) = &band.error {
                return Err(error.clone());
            }
        }
        Ok(pixels)
    }

    /// Gives memory back the pixels the GPU renderer held: the draws it took, in the order
    /// it took them, each writing over the framebuffer and the depth only the channels its
    /// clear had (docs/psp.md, the GPU path).
    pub(super) fn renderer_flush(&self, memory: &mut Memory) -> Result<(), GeError> {
        let mut slot = self.renderer.lock().unwrap();
        if slot.draws.is_empty() {
            return Ok(());
        }
        let Some(surface) = slot.surface.take() else {
            slot.draws.clear();
            return Ok(());
        };
        let draws = std::mem::take(&mut slot.draws);
        let Some(renderer) = slot.renderer.as_mut() else {
            return Ok(());
        };
        let [mut left, mut top, mut right, mut bottom] = match draws[0] {
            HandedOff::Clear { rect, .. } | HandedOff::Sprite { rect } => rect,
        };
        for draw in &draws {
            let rect = match *draw {
                HandedOff::Clear { rect, .. } | HandedOff::Sprite { rect } => rect,
            };
            left = left.min(rect[0]);
            top = top.min(rect[1]);
            right = right.max(rect[2]);
            bottom = bottom.max(rect[3]);
        }
        let width = (right - left) as usize;
        let height = (bottom - top) as usize;
        let mut pixels = vec![0u8; width * height * 4];
        let mut depths = draws
            .iter()
            .any(|draw| matches!(draw, HandedOff::Clear { depth: true, .. }))
            .then(|| vec![0u16; width * height]);
        renderer.take(
            surface,
            [left, top, right, bottom],
            &mut pixels,
            depths.as_deref_mut(),
        );
        drop(slot);
        let depths = depths.unwrap_or_default();
        for draw in &draws {
            let (rect, channels, depth) = match *draw {
                HandedOff::Clear { rect, channels, depth } => (rect, channels & 0x300, depth),
                // A textured sprite writes its renderer's red, green and blue over the
                // frame and leaves its alpha alone - the GE's own rule without a stencil,
                // which none of these draws has - so the alpha byte comes from memory.
                HandedOff::Sprite { rect } => {
                    let [x0, y0, x1, y1] = rect;
                    for y in y0..y1 {
                        let row = (y - top) as usize * width;
                        let line = memory.plain_row(
                            surface.frame + y as u32 * surface.stride as u32 + x0 as u32 * 4,
                            (x1 - x0) as usize * 4,
                        );
                        match line {
                            Some(line) => {
                                for (column, pixel) in line.chunks_exact_mut(4).enumerate() {
                                    let index = row + (x0 - left) as usize + column;
                                    pixel[..3].copy_from_slice(&pixels[index * 4..index * 4 + 3]);
                                }
                            }
                            None => {
                                for x in x0..x1 {
                                    let index = row + (x - left) as usize;
                                    let address = surface.frame
                                        + y as u32 * surface.stride as u32
                                        + x as u32 * 4;
                                    let previous = memory.read_u32(address)?;
                                    let rgb = u32::from_le_bytes([
                                        pixels[index * 4],
                                        pixels[index * 4 + 1],
                                        pixels[index * 4 + 2],
                                        0,
                                    ]);
                                    memory.write_u32(address, rgb | (previous & 0xff00_0000))?;
                                }
                            }
                        }
                    }
                    continue;
                }
            };
            let [x0, y0, x1, y1] = rect;
            for y in y0..y1 {
                let row = (y - top) as usize * width;
                for x in x0..x1 {
                    let index = row + (x - left) as usize;
                    if channels != 0 {
                        let address =
                            surface.frame + y as u32 * surface.stride as u32 + x as u32 * 4;
                        let packed = pack(
                            [
                                pixels[index * 4],
                                pixels[index * 4 + 1],
                                pixels[index * 4 + 2],
                                pixels[index * 4 + 3],
                            ],
                            3,
                        );
                        // The channels the clear keeps read back what is stored: the
                        // renderer's buffer knows nothing about them.
                        let value = if channels == 0x300 {
                            packed
                        } else {
                            let previous = memory.read_u32(address)?;
                            if channels & 0x100 != 0 {
                                (packed & 0x00ff_ffff) | (previous & 0xff00_0000)
                            } else {
                                (packed & 0xff00_0000) | (previous & 0x00ff_ffff)
                            }
                        };
                        memory.write_u32(address, value)?;
                    }
                    if depth {
                        let address =
                            surface.depth + y as u32 * surface.depth_stride as u32 + x as u32 * 2;
                        memory.write_u16(address, depths[index])?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn transfer(&self, memory: &mut Memory, value: u32) -> Result<(), GeError> {
        // A block transfer reads and writes VRAM as memory holds it.
        self.renderer_flush(memory)?;
        let r = &self.registers;
        let source = (r[0xb2] & 0x00ff_fff0) | ((r[0xb3] & 0x000f_0000) << 8);
        let dest = (r[0xb4] & 0x00ff_fff0) | ((r[0xb5] & 0x000f_0000) << 8);
        let source_stride = r[0xb3] as usize & 0x7ff;
        let dest_stride = r[0xb5] as usize & 0x7ff;
        if source_stride == 0 || dest_stride == 0 {
            return Err(GeError::Invalid("zero image transfer stride"));
        }
        let sx = (r[0xeb] & 1023) as usize;
        let sy = ((r[0xeb] >> 10) & 1023) as usize;
        let dx = (r[0xec] & 1023) as usize;
        let dy = ((r[0xec] >> 10) & 1023) as usize;
        let width = (r[0xee] as usize & 1023) + 1;
        let height = ((r[0xee] >> 10) as usize & 1023) + 1;
        let bpp = if value & 1 == 0 { 2 } else { 4 };
        let mut rows = Vec::with_capacity(height);
        for row in 0..height {
            let source = source
                .checked_add((((sy + row) * source_stride + sx) * bpp) as u32)
                .ok_or(GeError::Invalid("image transfer address overflow"))?;
            let dest = dest
                .checked_add((((dy + row) * dest_stride + dx) * bpp) as u32)
                .ok_or(GeError::Invalid("image transfer address overflow"))?;
            memory.check_range(dest, width * bpp)?;
            rows.push((dest, memory.read_copy(source, width * bpp)?));
        }
        for (address, bytes) in rows {
            memory.load(address, &bytes)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corner(x: f32, y: f32) -> Vertex {
        Vertex {
            position: [x, y, 0.0, 1.0],
            color: [0.0; 4],
            secondary: [0.0; 3],
            uv: [0.0; 2],
            tex_q: 1.0,
            fog: 0.0,
        }
    }

    fn rgba_screen() -> Ge {
        let mut ge = Ge::new();
        ge.registers[0x50] = 1;
        ge.registers[0xd2] = 3;
        ge.registers[0x9d] = 96;
        ge.registers[0x9e] = 0x10_0000;
        ge.registers[0x9f] = 96;
        ge.registers[0xd4] = 5 | (7 << 10);
        ge.registers[0x16] = 76 | (54 << 10);
        ge.registers[0xd5] = ge.registers[0x16];
        ge
    }

    #[test]
    fn indexed_fan_matches_triangles_after_texture_palette_and_framebuffer_changes() {
        use crate::memory::USER_BASE;

        let mut ge = rgba_screen();
        let mut memory = Memory::new();
        let mut cache = indexed_fan::Cache::default();
        for (reg, value) in [
            (0x21, 1), (0xdf, 0x32), (0x1e, 1), (0xa0, 0x800000), (0xa8, 0x80020),
            (0xb8, 0x505), (0xc2, 1), (0xc3, 5), (0xc5, 0xff03), (0xc6, 0x101),
            (0xc7, 0x101), (0xc9, 0x100),
        ] {
            ge.registers[reg] = value;
        }
        let indices: Vec<_> = (0..1024).map(|i| (i * 13) as u8).collect();
        memory.load(USER_BASE, &indices).unwrap();
        for (i, entry) in ge.clut[..1024].chunks_exact_mut(4).enumerate() {
            entry.copy_from_slice(&[i as u8, 255 - i as u8, 72, 179]);
        }
        // Fractional edges, clipped on two sides, spanning swizzled tile boundaries.
        let mut fan = [
            (3.5, 19.25, 2.0, 17.0), (21.5625, 19.25, 20.0, 17.0),
            (21.5625, 6.5, 20.0, 6.0), (3.5, 6.5, 2.0, 6.0),
        ].map(|(x, y, u, v)| Vertex {
            uv: [u, v], color: [221.0, 147.0, 255.0, 213.0], ..corner(x, y)
        });
        let mut compare = |ge: &Ge, memory: &mut Memory, vertices: &[Vertex], seed: u8| {
            let pipeline = Pipeline::new(ge, memory, true).unwrap();
            let bg: Vec<_> = (0..96 * 64 * 4).map(|i| (i as u8).wrapping_add(seed)).collect();
            memory.load(VRAM_BASE, &bg).unwrap();
            let count = pipeline.triangles_into(&mut Target::Direct(memory), vertices, 5, 0..64).unwrap();
            let expected = memory.read_copy(VRAM_BASE, bg.len()).unwrap();
            assert_ne!(expected, bg);
            memory.load(VRAM_BASE, &bg).unwrap();
            assert_eq!(cache.draw(&pipeline, memory, vertices).unwrap(), Some(count));
            assert!(memory.read_copy(VRAM_BASE, bg.len()).unwrap() == expected);
        };
        compare(&ge, &mut memory, &fan, 0);
        compare(&ge, &mut memory, &fan, 53);
        memory.load(USER_BASE, &[7; 1024]).unwrap();
        compare(&ge, &mut memory, &fan, 53);
        ge.clut[28..32].copy_from_slice(&[255, 0, 8, 255]);
        ge.clut8.take();
        compare(&ge, &mut memory, &fan, 53);
        fan[2].color[3] = 0.0;
        compare(&ge, &mut memory, &fan, 53);
        // The last texel contributes through wrapping at the top-left seam.
        ge.registers[0xc7] = 0;
        for v in &mut fan {
            v.uv = [0.0, 0.0];
        }
        compare(&ge, &mut memory, &fan, 73);
        memory.write_u8(USER_BASE + 1023, 5).unwrap();
        compare(&ge, &mut memory, &fan, 73);
        ge.registers[0xc7] = 0x101;
        compare(&ge, &mut memory, &fan, 73);

        // These states must fall back without touching the destination.
        let generation = memory.write_generation();
        for reg in [0x22, 0x23, 0x24, 0x27, 0x28, 0xe8] {
            ge.registers[reg] = 1;
            let pipeline = Pipeline::new(&ge, &memory, true).unwrap();
            assert_eq!(cache.draw(&pipeline, &mut memory, &fan).unwrap(), None);
            ge.registers[reg] = 0;
        }
        assert_eq!(memory.write_generation(), generation);
    }

    #[test]
    fn strip_fill_matches_triangles_with_scissor_stencil_and_translated_depth() {
        let mut ge = rgba_screen();
        let mut memory = Memory::new();
        let mut reference = Memory::new();
        let mut strip = Vec::new();
        for x in [0, 16, 48, 80] {
            for y in [0, 64] {
                let mut v = corner(x as f32, y as f32);
                v.position[2] = 65535.0;
                v.color = [12.0, 73.0, 255.0, 101.0];
                strip.push(v);
            }
        }
        for (clear, translation) in [(0x501, 0), (0x701, 512), (0x301, 1024), (0x501, 4096)] {
            ge.registers[0xd3] = clear;
            let p = Pipeline::new(&ge, &memory, true).unwrap();
            for m in [&mut memory, &mut reference] {
                m.set_edram_translation_width(translation).unwrap();
                m.fill(p.frame, 96 * 64 * 4, 33).unwrap();
                m.fill(p.depth, 96 * 64 * 2, 1).unwrap();
            }
            let pixels = p.triangles_into(&mut Target::Direct(&mut reference), &strip, 4, 0..64).unwrap();
            assert_eq!(pixels, 72 * 48);
            assert_eq!(p.clear_strip(&mut memory, &strip).unwrap(), Some(pixels));
            for (addr, len) in [(p.frame, 96 * 64 * 4), (p.depth, 96 * 64 * 2)] {
                assert_eq!(memory.read_copy(addr, len).unwrap(), reference.read_copy(addr, len).unwrap());
            }
        }
        let p = Pipeline::new(&ge, &memory, true).unwrap();
        let before = memory.write_generation();
        strip[7].position[0] -= 0.5;
        assert_eq!(p.clear_strip(&mut memory, &strip).unwrap(), None);
        strip[7].position[0] += 0.5;
        strip[7].color[2] -= 1.0;
        assert_eq!(p.clear_strip(&mut memory, &strip).unwrap(), None);
        strip[7].color[2] += 1.0;
        ge.registers[0x9e] = 0;
        let overlap = Pipeline::new(&ge, &memory, true).unwrap();
        assert_eq!(overlap.clear_strip(&mut memory, &strip).unwrap(), None);
        assert_eq!(memory.write_generation(), before);
    }

    #[test]
    fn black_fades_match_per_pixel_alpha_rounding_in_direct_and_banded_draws() {
        let mut ge = rgba_screen();
        ge.set_draw_threads(3);
        ge.registers[0x21] = 1;
        ge.registers[0xdf] = 0x32;
        let mut memory = Memory::new();
        let mut vertices = [corner(1.0, 58.0), corner(79.9375, 58.0), corner(79.9375, 2.0), corner(1.0, 2.0)];
        let input: Vec<u8> = (0..96 * 64).flat_map(|i| [255, i as u8, 217, (i >> 2) as u8]).collect();
        for alphas in [[255.0; 4], [3.0, 200.0, 255.0, 9.0]] {
            for (v, alpha) in vertices.iter_mut().zip(alphas) {
                v.color[3] = alpha;
            }
            let mut draw = |reference: bool, banded: bool| {
                memory.load(VRAM_BASE, &input).unwrap();
                // An always-passing alpha test forces the general pixel pipeline.
                ge.registers[0x22] = u32::from(reference);
                ge.registers[0xdb] = 1;
                let p = Pipeline::new(&ge, &memory, true).unwrap();
                let pixels = if banded {
                    ge.draw_banded(&p, &mut memory, &vertices, 5, p.bounds).unwrap()
                } else {
                    p.triangles_into(&mut Target::Direct(&mut memory), &vertices, 5, 0..64).unwrap()
                };
                assert_eq!(pixels, 72 * 48);
                memory.read_copy(VRAM_BASE, input.len()).unwrap()
            };
            let expected = draw(true, false);
            assert_eq!(draw(false, false), expected);
            assert_eq!(draw(false, true), expected);
        }
    }

    /// `Spans` gives exactly the pixels the per-pixel edge test takes, for triangles of every size and
    /// slope with corners on sixteenths of a pixel, edges through pixel centres included.
    #[test]
    fn spans_match_the_edge_test_at_every_pixel() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |range: i64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % range as u64) as i64
        };
        let edge = |a: Vertex, b: Vertex, x: f64, y: f64| {
            (f64::from(b.position[0]) - f64::from(a.position[0])) * (y - f64::from(a.position[1]))
                - (f64::from(b.position[1]) - f64::from(a.position[1])) * (x - f64::from(a.position[0]))
        };
        let top_left = |a: Vertex, b: Vertex| {
            b.position[1] < a.position[1] || (b.position[1] == a.position[1] && b.position[0] > a.position[0])
        };
        for round in 0..4000 {
            // Small triangles near the window, large ones, and corners on whole and half pixels.
            let (reach, unit) = match round % 4 {
                0 => (64 * 16, 1),
                1 => (4000 * 16, 1),
                2 => (40, 8),
                _ => (300, 16),
            };
            let mut point = || corner((next(reach) - reach / 4) as f32 * unit as f32 / 16.0, (next(reach) - reach / 4) as f32 * unit as f32 / 16.0);
            let (a, mut b, mut c) = (point(), point(), point());
            let mut area = edge(a, b, f64::from(c.position[0]), f64::from(c.position[1]));
            if area == 0.0 {
                continue;
            }
            if area < 0.0 {
                std::mem::swap(&mut b, &mut c);
                area = -area;
            }
            assert!(area > 0.0);
            let include = [top_left(b, c), top_left(c, a), top_left(a, b)];
            let spans = Spans::new([(b, c), (c, a), (a, b)], include).unwrap();
            for y in -2..70 {
                let row = spans.row(y, -2, 70);
                let mut stepped = [0.0f64; 3];
                for x in -2..70 {
                    let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                    let edges = [edge(b, c, px, py), edge(c, a, px, py), edge(a, b, px, py)];
                    let inside = edges.iter().zip(include).all(|(&value, included)| value > 0.0 || (value == 0.0 && included));
                    assert_eq!(row.contains(&x), inside, "round {round}, pixel ({x}, {y})");
                    if inside {
                        if x == row.start {
                            stepped = edges;
                        }
                        assert_eq!(stepped.map(f64::to_bits), edges.map(f64::to_bits));
                        stepped[0] += f64::from(b.position[1] - c.position[1]);
                        stepped[1] += f64::from(c.position[1] - a.position[1]);
                        stepped[2] += f64::from(a.position[1] - b.position[1]);
                    }
                    if inside && area < 131072.0 {
                        let inverse = 1.0 / area;
                        assert_eq!(
                            edges.map(|v| ((v * inverse) as f32).to_bits()),
                            edges.map(|v| ((v / area) as f32).to_bits()),
                            "round {round}, pixel ({x}, {y}), area {area}"
                        );
                    }
                }
            }
        }
    }

    /// The level of detail's gradient with one division gives the four divisions' result, special values too.
    #[test]
    fn the_gradient_with_one_division_equals_the_largest_of_four() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            match state % 16 {
                0 => 0.0,
                1 => -0.0,
                2 => f32::INFINITY,
                3 => f32::NAN,
                4 => f32::MIN_POSITIVE / 8.0,
                _ => f32::from_bits((state >> 20) as u32 & 0xbfff_ffff) * if state & 1 == 0 { 1.0 } else { -1.0 },
            }
        };
        for _ in 0..200_000 {
            let (x, d) = ([next(), next(), next(), next()], next());
            let four = x.iter().fold(0.0f32, |g, &x| f32::max(g, (x / d).abs()));
            let largest = x.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
            let one = f32::max(0.0, largest / d.abs());
            assert_eq!(four.to_bits(), one.to_bits(), "{x:?} / {d}");
        }
    }

    #[test]
    fn spans_leave_coordinates_too_large_to_be_exact_to_the_edge_test() {
        let (a, b, c) = (corner(0.0, 0.0), corner(40000.0, 0.0), corner(0.0, 10.0));
        assert!(Spans::new([(b, c), (c, a), (a, b)], [true; 3]).is_none());
    }
}
