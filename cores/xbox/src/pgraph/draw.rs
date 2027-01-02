//! Drawing: a finished begin/end's vertices through the vertex program, primitive assembly,
//! the rasteriser and the pixel pipeline into the color and depth surfaces.
//!
//! Per fragment the pipeline is: attributes interpolated (perspective-correct by the vertex
//! programs' w), the texture stages sampled, the register combiners, the alpha, stencil and
//! depth tests, the blend and the color mask. Logic ops, dithering, antialiasing and
//! mipmapping are not modelled: a draw that turns one on is an error, so a title that needs them
//! stops the run instead of drawing it wrong. Surfaces are addressed in physical RAM through the
//! DMA objects the title bound.

use super::combiner::{Combiner, Inputs};
use super::texture::Stage;
use super::{BYTE_TO_UNIT, Error, State, dma_address, swizzle, swizzle_masks};
use std::sync::Arc;
use crate::memory::Memory;
use crate::raster::{self, Bounds};
use crate::xvs::{self, Vec4, output};
use std::collections::BTreeMap;

pub(super) mod blit;
mod fixed;
mod fog;
mod stencil;

#[cfg(test)]
mod transparent;

/// A vertex after its program has run.
#[derive(Clone, Copy, Debug)]
struct Vertex {
    position: Vec4,
    point_size: f32,
    diffuse: Vec4,
    specular: Vec4,
    fog: f32,
    textures: [Vec4; 4],
}

/// The color surface the state describes, its pixel format number and its size.
fn color_surface(state: &State, memory: &Memory) -> Result<(Surface, u32, u32, u32), Error> {
    let format = state.format.ok_or(Error::MissingState("surface format"))?;
    let pitch = state.pitch.ok_or(Error::MissingState("surface pitch"))?;
    let (clip_x, width) = state.clip_horizontal.ok_or(Error::MissingState("horizontal surface clip"))?;
    let (clip_y, height) = state.clip_vertical.ok_or(Error::MissingState("vertical surface clip"))?;
    if clip_x != 0 || clip_y != 0 {
        return Err(Error::UnsupportedClipOrigin { x: clip_x, y: clip_y });
    }
    let swizzle = super::swizzle_size(format).map(|(w, h)| (w, h, swizzle_masks(w, h)));
    if let Some((log2_width, log2_height, _)) = swizzle
        && (width > 1 << log2_width || height > 1 << log2_height)
    {
        return Err(Error::InvalidGeometry("surface clip is larger than the swizzled surface"));
    }
    let swizzle = swizzle.map(|(_, _, (mask_x, mask_y))| (swizzle::offsets(mask_x), swizzle::offsets(mask_y)));
    let color_format = format & 0xf;
    let bytes = match color_format {
        3 => 2,
        4 | 5 | 8 => 4,
        _ => return Err(Error::UnsupportedFormat { format }),
    };
    let instance = state.dma[4].ok_or(Error::MissingState("color DMA object"))?;
    let size = u64::from(pitch & 0xffff) * u64::from(height);
    let surface = Surface {
        base: dma_address(memory, instance, state.color_offset, size.max(4), true)?,
        pitch: pitch & 0xffff,
        bytes,
        swizzle,
    };
    Ok((surface, color_format, width, height))
}

/// The color surface as `P6` bytes (red, green, blue per pixel) with its size.
pub(super) fn read_color(state: &State, memory: &Memory) -> Result<(u32, u32, Vec<u8>), Error> {
    let (surface, format, width, height) = color_surface(state, memory)?;
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let word = surface.read(memory, x, y)?;
            if surface.bytes == 2 {
                rgb.extend([
                    ((word >> 11) << 3) as u8,
                    (((word >> 5) & 0x3f) << 2) as u8,
                    ((word & 0x1f) << 3) as u8,
                ]);
            } else {
                let _ = format;
                rgb.extend([(word >> 16) as u8, (word >> 8) as u8, word as u8]);
            }
        }
    }
    Ok((width, height, rgb))
}

/// A pixel surface in RAM.
#[derive(Clone, Debug)]
struct Surface {
    base: u32,
    pitch: u32,
    bytes: u32,
    /// For a swizzled surface, the offset in pixels each column and each row adds.
    swizzle: Option<(Arc<[u32]>, Arc<[u32]>)>,
}

impl Surface {
    fn address(&self, x: u32, y: u32) -> u32 {
        match &self.swizzle {
            Some((columns, rows)) => self.base + (columns[x as usize] | rows[y as usize]) * self.bytes,
            None => self.base + y * self.pitch + x * self.bytes,
        }
    }

    fn read(&self, memory: &Memory, x: u32, y: u32) -> Result<u32, Error> {
        let address = self.address(x, y);
        let word = memory.read_physical32(address & !3)?;
        Ok(if self.bytes == 2 { (word >> ((address & 2) * 8)) & 0xffff } else { word })
    }

    fn write(&self, memory: &mut Memory, x: u32, y: u32, value: u32) -> Result<(), Error> {
        let address = self.address(x, y);
        if self.bytes == 2 {
            memory.write_physical(address, &(value as u16).to_le_bytes())?;
        } else {
            memory.write_physical(address, &value.to_le_bytes())?;
        }
        Ok(())
    }
}

/// The GL comparison enums the depth, alpha and stencil functions use (0x200 to 0x207).
fn compare<T: PartialOrd>(function: u32, value: T, reference: T) -> Result<bool, Error> {
    Ok(match function {
        0x200 => false,
        0x201 => value < reference,
        0x202 => value == reference,
        0x203 => value <= reference,
        0x204 => value > reference,
        0x205 => value != reference,
        0x206 => value >= reference,
        0x207 => true,
        _ => return Err(Error::Unsupported("comparison function")),
    })
}

/// Keep the half-step bit when converting to an integer, then round up
/// when it is set. Doubling the scale is exact in binary, even at values
/// just below a tie where adding 0.5 in floating point could round twice.
/// The lower bound also maps NaNs to zero.
fn unorm(v: f32, max: u8) -> u32 {
    let halves = (v.max(0.0).min(1.0) * (2.0 * f32::from(max))) as i32;
    ((halves + 1) >> 1) as u32
}

/// The blend factor for GL enum `factor` (per channel, the alpha last).
fn blend_factor(factor: u32, src: Vec4, dst: Vec4, constant: Vec4) -> Result<Vec4, Error> {
    let one_minus = |v: Vec4| v.map(|c| 1.0 - c);
    Ok(match factor {
        0x0000 => [0.0; 4],
        0x0001 => [1.0; 4],
        0x0300 => src,
        0x0301 => one_minus(src),
        0x0302 => [src[3]; 4],
        0x0303 => [1.0 - src[3]; 4],
        0x0304 => [dst[3]; 4],
        0x0305 => [1.0 - dst[3]; 4],
        0x0306 => dst,
        0x0307 => one_minus(dst),
        0x0308 => {
            let f = src[3].min(1.0 - dst[3]);
            [f, f, f, 1.0]
        }
        0x8001 => constant,
        0x8002 => one_minus(constant),
        0x8003 => [constant[3]; 4],
        0x8004 => [1.0 - constant[3]; 4],
        _ => return Err(Error::Unsupported("blend factor")),
    })
}

struct Registers<'a>(&'a BTreeMap<u16, u32>);

impl Registers<'_> {
    fn get(&self, method: u16) -> u32 {
        self.0.get(&method).copied().unwrap_or(0)
    }
    fn float(&self, method: u16) -> f32 {
        f32::from_bits(self.get(method))
    }
}

/// Everything a draw needs from the Kelvin state, resolved once.
struct Pipeline {
    color: Surface,
    color_format: u32,
    zeta: Option<(Surface, u32)>,
    bounds: Bounds,
    stencil: Option<stencil::Stencil>,
    early_z: bool,
    depth_write: bool,
    depth_function: Option<u32>,
    clip: (f32, f32),
    alpha_test: Option<(u32, u32)>,
    blend: Option<(u32, u32, u32, Vec4)>,
    keep: u32,
    /// The faces to cull (GL enum) and whether the front face is the clockwise one.
    cull: Option<(u32, bool)>,
    stages: [Option<Stage>; 4],
    texture_modes: [u32; 4],
    shadow_function: u32,
    combiner: Combiner,
    fog_enabled: bool,
    fog: Vec4,
}

impl Pipeline {
    /// With zero source alpha, both supported equations preserve all four
    /// destination bytes (including alpha). Retain coverage accounting and
    /// fall back to normal scan order if a texture or surface access can fault.
    fn transparent_strip(&self, memory: &Memory, primitive: u32, vertices: &[Vertex]) -> bool {
        primitive == 6 && vertices.len() == 4
            && matches!(self.blend, Some((0x302, 1 | 0x303, 0x8006 | 0xf006, _)))
            && self.alpha_test.is_none() && self.zeta.is_none() && self.cull.is_none()
            && self.keep == 0 && self.color_format == 8 && self.color.swizzle.is_none()
            && self.color.base.is_multiple_of(4) && self.color.pitch.is_multiple_of(4)
            && self.color.pitch >= self.bounds.right as u32 * 4
            && self.texture_modes == [1, 0, 0, 0] && self.combiner.modulates_texture()
            && vertices.iter().all(|v| {
                v.diffuse[3] == 0.0 && v.position[3] == 1.0 && v.textures[0][3] == 1.0
                    && v.position.iter().chain(&v.diffuse).chain(&v.textures[0]).all(|n| n.is_finite())
            })
            && self.stages[0].as_ref().is_some_and(|s| s.byte_texture_mapped(memory))
            && memory.check_write(
                0x8000_0000 | self.color.base,
                self.color.pitch as usize * self.bounds.bottom as usize,
            ).is_ok()
    }

    fn new(state: &State, memory: &Memory) -> Result<Self, Error> {
        let r = Registers(&state.latch);
        let (color, color_format, width, height) = color_surface(state, memory)?;
        let format = state.format.ok_or(Error::MissingState("surface format"))?;
        let pitch = state.pitch.ok_or(Error::MissingState("surface pitch"))?;
        let swizzle = color.swizzle.clone();
        let depth_test = r.get(0x030c) != 0;
        let depth_write = depth_test && r.get(0x035c) != 0;
        let zeta_format = (format >> 4) & 0xf;
        let stencil = stencil::Stencil::new(&r, zeta_format)?;
        let clip = (r.float(0x0394), r.float(0x0398));
        if depth_test && (clip.0.is_nan() || clip.1.is_nan() || clip.0 > clip.1) {
            return Err(Error::InvalidGeometry("depth clip range"));
        }
        let zeta = if depth_test || stencil.is_some() {
            let bytes = match zeta_format {
                1 => 2,
                2 => 4,
                _ => return Err(Error::UnsupportedFormat { format }),
            };
            let instance = state.dma[5].ok_or(Error::MissingState("zeta DMA object"))?;
            let size = u64::from(pitch >> 16) * u64::from(height);
            Some((
                Surface {
                    base: dma_address(memory, instance, state.zeta_offset, size.max(4), true)?,
                    pitch: pitch >> 16,
                    bytes,
                    swizzle,
                },
                zeta_format,
            ))
        } else {
            None
        };
        if r.get(0x17bc) != 0 {
            return Err(Error::Unsupported("logic op"));
        }
        let combiner = Combiner::new(&state.latch);
        let mut stages = [None, None, None, None];
        let mut texture_modes = [0; 4];
        let program = r.get(0x1e70);
        for (index, (stage, mode)) in stages.iter_mut().zip(&mut texture_modes).enumerate() {
            *mode = (program >> (5 * index)) & 0x1f;
            if !matches!(*mode, 0 | 1 | 2 | 4) {
                return Err(Error::Unsupported("shader stage program"));
            }
            if *mode != 0 {
                *stage = Stage::new(&state.latch, &state.dma, memory, index as u16)?;
            }
        }
        let fog_color = r.get(0x02a8);
        let blend = (r.get(0x0304) != 0).then(|| {
            let constant = r.get(0x034c);
            (
                r.get(0x0344),
                r.get(0x0348),
                r.get(0x0350),
                [
                    ((constant >> 16) & 0xff) as f32 / 255.0,
                    ((constant >> 8) & 0xff) as f32 / 255.0,
                    (constant & 0xff) as f32 / 255.0,
                    (constant >> 24) as f32 / 255.0,
                ],
            )
        });
        let mask = r.get(0x0358);
        Ok(Self {
            color,
            color_format,
            bounds: Bounds { left: 0, top: 0, right: width as i32, bottom: height as i32 },
            stencil,
            early_z: zeta.is_some() && r.get(0x0300) == 0
                && stages.iter().flatten().all(|stage| stage.blocks_mapped(memory)),
            zeta,
            depth_write,
            depth_function: depth_test.then(|| r.get(0x0354)),
            clip,
            alpha_test: (r.get(0x0300) != 0).then(|| (r.get(0x033c), r.get(0x0340) & 0xff)),
            blend,
            // Each enable is bit 0 of its byte. Convert it to a mask in
            // the destination's layout. A 565 target has no alpha bits.
            keep: if color_format == 3 {
                !(((mask >> 16) & 1) * 0xf800
                    | ((mask >> 8) & 1) * 0x07e0
                    | (mask & 1) * 0x001f)
            } else {
                !((mask & 0x0101_0101) * 0xff)
            },
            cull: if r.get(0x0308) != 0 {
                // 0x404 culls the front faces, 0x405 the back ones, 0x408 both; the front face is
                // the clockwise one (as drawn on the screen) when 0x03a0 says 0x900.
                Some((r.get(0x039c), r.get(0x03a0) == 0x900))
            } else {
                None
            },
            stages,
            texture_modes,
            shadow_function: 0x200 | (r.get(0x1e6c) & 7),
            combiner,
            fog_enabled: r.get(0x02a4) != 0,
            fog: [
                (fog_color & 0xff) as f32 / 255.0,
                ((fog_color >> 8) & 0xff) as f32 / 255.0,
                ((fog_color >> 16) & 0xff) as f32 / 255.0,
                1.0,
            ],
        })
    }

    /// Unpacks a surface word into red, green, blue, alpha in 0..1.
    fn unpack(&self, word: u32) -> Vec4 {
        if self.color.bytes == 2 {
            let c5 = |v: u32| ((v & 31) as f32) / 31.0;
            [c5(word >> 11), ((word >> 5) & 63) as f32 / 63.0, c5(word), 1.0]
        } else {
            let byte = |shift: u32| BYTE_TO_UNIT[((word >> shift) & 0xff) as usize];
            [byte(16), byte(8), byte(0), if self.color_format == 8 { byte(24) } else { 1.0 }]
        }
    }

    fn pack(&self, color: Vec4) -> u32 {
        if self.color.bytes == 2 {
            unorm(color[0], 31) << 11 | unorm(color[1], 63) << 5 | unorm(color[2], 31)
        } else {
            let alpha = if self.color_format == 8 { unorm(color[3], 255) } else { 0xff };
            alpha << 24 | unorm(color[0], 255) << 16 | unorm(color[1], 255) << 8 | unorm(color[2], 255)
        }
    }
}

/// Runs the vertex program on each vertex.
fn transform(state: &State, attributes: &[[Vec4; 16]]) -> Result<Vec<Vertex>, Error> {
    let fog = fog::Fog::new(state)?;
    let start = state.latch.get(&0x1ea0).copied().unwrap_or(0) as usize;
    let constants: Vec<Vec4> = state
        .constants
        .iter()
        .map(|words| words.map(f32::from_bits))
        .collect();
    attributes
        .iter()
        .map(|inputs| {
            let out = xvs::run(&state.program, start, &constants, inputs).map_err(Error::Program)?;
            Ok(Vertex {
                position: out[output::POSITION],
                point_size: out[output::POINT_SIZE][0],
                diffuse: out[output::DIFFUSE],
                specular: out[output::SPECULAR],
                fog: fog.factor(out[output::FOG][0]),
                textures: std::array::from_fn(|i| out[output::TEXCOORD0 + i]),
            })
        })
        .collect()
}

/// The triangles (as vertex indices) a primitive of `count` vertices makes.
fn assemble(primitive: u32, count: usize) -> Result<Vec<[usize; 3]>, Error> {
    let mut triangles = Vec::new();
    match primitive {
        // TRIANGLES
        5 => {
            for first in (0..count / 3).map(|i| 3 * i) {
                triangles.push([first, first + 1, first + 2]);
            }
        }
        // TRIANGLE_STRIP: every other triangle is flipped so they all face the same way.
        6 => {
            for i in 0..count.saturating_sub(2) {
                triangles.push(if i % 2 == 0 { [i, i + 1, i + 2] } else { [i + 1, i, i + 2] });
            }
        }
        // TRIANGLE_FAN and POLYGON
        7 | 10 => {
            for i in 1..count.saturating_sub(1) {
                triangles.push([0, i, i + 1]);
            }
        }
        // QUADS: (0 1 2 3) is the triangles 0 1 2 and 0 2 3.
        8 => {
            for first in (0..count / 4).map(|i| 4 * i) {
                triangles.push([first, first + 1, first + 2]);
                triangles.push([first, first + 2, first + 3]);
            }
        }
        // QUAD_STRIP: each pair of vertices after the first pair closes a quad (2k, 2k+1, 2k+3, 2k+2).
        9 => {
            for k in 0..count.saturating_sub(2) / 2 {
                let i = 2 * k;
                triangles.push([i, i + 1, i + 2]);
                triangles.push([i + 1, i + 3, i + 2]);
            }
        }
        _ => return Err(Error::Unsupported("line primitives")),
    }
    Ok(triangles)
}

/// Draws `primitive` over `attributes` (the sixteen attributes of each vertex, in order); returns
/// how many pixels it wrote.
pub(super) fn draw(
    state: &State,
    memory: &mut Memory,
    primitive: u32,
    attributes: &[[Vec4; 16]],
    device: &mut blit::Device,
) -> Result<u64, Error> {
    if attributes.is_empty() {
        device.fallback();
        return Ok(0);
    }
    let pipeline = Pipeline::new(state, memory)?;
    let (primitive, vertices) = match Registers(&state.latch).get(0x1e94) & 3 {
        0 => fixed::transform(state, primitive, attributes)?,
        2 => (primitive, transform(state, attributes)?),
        _ => return Err(Error::Unsupported("transform execution mode")),
    };
    if let Some(pixels) = device.draw(&pipeline, memory, primitive, &vertices)? {
        return Ok(pixels);
    }
    if primitive == 1 {
        return points(&Registers(&state.latch), &pipeline, memory, &vertices);
    }
    let transparent = pipeline.transparent_strip(memory, primitive, &vertices);
    let mut written = 0;
    for triangle in assemble(primitive, vertices.len())? {
        let v = triangle.map(|i| &vertices[i]);
        let screen = v.map(|v| [v.position[0], v.position[1]]);
        let area = raster::area(screen[0], screen[1], screen[2]);
        if let Some((faces, front_is_clockwise)) = pipeline.cull {
            // Positive area is clockwise on the screen.
            let front = (area > 0.0) == front_is_clockwise;
            if match faces {
                0x404 => front,
                0x405 => !front,
                _ => true,
            } {
                continue;
            }
        }
        if transparent {
            raster::triangle(screen, pipeline.bounds, |_, _, _| written += 1);
            continue;
        }
        raster::try_triangle(screen, pipeline.bounds, |x, y, weights| {
            written += u64::from(fragment(&pipeline, memory, &v, x, y, weights)?);
            Ok::<_, Error>(())
        })?;
    }
    Ok(written)
}

/// A point covers a screen-aligned square independent of polygon culling.
/// With point sprites, only T3 gets coordinates local to the square.
fn points(
    r: &Registers, p: &Pipeline, memory: &mut Memory, vertices: &[Vertex],
) -> Result<u64, Error> {
    let variable = r.get(0x0318) != 0;
    let sprite = r.get(0x031c) != 0;
    let uniform = (r.get(0x043c) & 0x1ff) as f32 / 8.0;
    let mut written = 0;
    for mut v in vertices.iter().copied() {
        let [cx, cy, _, w] = v.position;
        if w == 0.0 || !v.position.iter().all(|n| n.is_finite()) {
            continue;
        }
        let size = if variable { v.point_size } else { uniform };
        let size = size.max(1.0).min(63.875);
        let left = cx - size * 0.5;
        let top = cy - size * 0.5;
        // Include pixel centres on the top and left edges only. Clip the
        // loop bounds, but keep the original origin for sprite coordinates.
        let edge = |coord: f32| (coord - 0.5).ceil() as i32;
        let x0 = edge(left).max(p.bounds.left);
        let y0 = edge(top).max(p.bounds.top);
        let x1 = edge(left + size).min(p.bounds.right);
        let y1 = edge(top + size).min(p.bounds.bottom);
        for y in y0..y1 {
            for x in x0..x1 {
                if sprite {
                    let s = (x as f32 + 0.5 - left) / size;
                    let t = (y as f32 + 0.5 - top) / size;
                    v.textures[3] = [s, t, 1.0, 1.0];
                }
                written += u64::from(fragment(p, memory, &[&v; 3], x, y, [1.0, 0.0, 0.0])?);
            }
        }
    }
    Ok(written)
}

/// One fragment through the pixel pipeline; whether it was written.
fn fragment(
    p: &Pipeline,
    memory: &mut Memory,
    v: &[&Vertex; 3],
    x: i32,
    y: i32,
    weights: [f32; 3],
) -> Result<bool, Error> {
    // With no alpha test and no possible sampler fault, a rejected
    // fragment can skip interpolation, sampling and the combiners. Commit
    // passing writes only after sampling: Z and texture memory can alias.
    let test = |memory: &Memory, zeta: &Surface, format: &u32| -> Result<_, Error> {
        let prior = zeta.read(memory, x as u32, y as u32)?;
        let mut word = prior;
        let stencil_ok = match &p.stencil {
            Some(s) => s.test(prior as u8)?,
            None => true,
        };
        let mut depth_ok = true;
        if stencil_ok && let Some(function) = p.depth_function {
            let z = weights[0] * v[0].position[2] + weights[1] * v[1].position[2] + weights[2] * v[2].position[2];
            let depth = z.clamp(p.clip.0, p.clip.1).floor() as u32;
            let stored = if *format == 2 { prior >> 8 } else { prior & 0xffff };
            depth_ok = compare(function, depth, stored)?;
            if depth_ok && p.depth_write {
                word = if *format == 2 { depth << 8 | (prior & 0xff) } else { depth & 0xffff };
            }
        }
        if let Some(s) = &p.stencil {
            let byte = s.update(prior as u8, stencil_ok, depth_ok);
            word = (word & !0xff) | u32::from(byte);
        }
        Ok((stencil_ok && depth_ok, (word != prior).then_some(word)))
    };
    let pending = if p.early_z && let Some((zeta, format)) = &p.zeta {
        let result = test(memory, zeta, format)?;
        if !result.0 {
            if let Some(word) = result.1 {
                zeta.write(memory, x as u32, y as u32, word)?;
            }
            return Ok(false);
        }
        Some(result)
    } else {
        None
    };
    let w = [v[0].position[3], v[1].position[3], v[2].position[3]];
    let correct = raster::perspective(weights, w);
    let mix = |attribute: &dyn Fn(&Vertex) -> Vec4, weights: [f32; 3]| -> Vec4 {
        let a = [attribute(v[0]), attribute(v[1]), attribute(v[2])];
        std::array::from_fn(|c| weights[0] * a[0][c] + weights[1] * a[1][c] + weights[2] * a[2][c])
    };
    let diffuse = mix(&|v| v.diffuse, correct);
    let specular = mix(&|v| v.specular, correct);
    let mut fog = p.fog;
    if p.fog_enabled {
        fog[3] = (correct[0] * v[0].fog + correct[1] * v[1].fog + correct[2] * v[2].fog)
            .clamp(0.0, 1.0);
    }
    let mut inputs = Inputs {
        diffuse,
        specular,
        fog,
        textures: [[0.0; 4]; 4],
        texture0: p.stages[0].is_some(),
    };
    for (index, stage) in p.stages.iter().enumerate() {
        let Some(stage) = stage else { continue };
        let coordinates = mix(&|v| v.textures[index], correct);
        let mode = p.texture_modes[index];
        if mode == 4 {
            inputs.textures[index] = coordinates;
            continue;
        }
        let [s, t, z, q] = coordinates;
        let q = if q == 0.0 { 1.0 } else { q };
        let texel = stage.sample(memory, s / q, t / q)?;
        inputs.textures[index] = if let Some(max) = stage.depth_max() {
            // PROJECT3D compares the filtered depth against Z/Q. PROJECT2D
            // uses zero. The result feeds every channel of the combiner.
            let reference = if mode == 2 { (z / q).clamp(0.0, max) } else { 0.0 };
            [if compare(p.shadow_function, texel[0], reference)? { 1.0 } else { 0.0 }; 4]
        } else {
            texel
        };
    }
    let color = p.combiner.run(&inputs);
    let (x, y) = (x as u32, y as u32);
    if let Some((function, reference)) = p.alpha_test {
        let alpha = unorm(color[3], 255);
        if !compare(function, alpha, reference)? {
            return Ok(false);
        }
    }
    if let Some((zeta, format)) = &p.zeta {
        let (pass, update) = match pending {
            Some(result) => result,
            None => test(memory, zeta, format)?,
        };
        if let Some(word) = update {
            zeta.write(memory, x, y, word)?;
        }
        if !pass {
            return Ok(false);
        }
    }
    // A depth-only pass may bind a color DMA range with no backing
    // pages. Coverage and Z/stencil updates still count for this draw.
    if p.keep == u32::MAX {
        return Ok(true);
    }
    let previous = p.color.read(memory, x, y)?;
    let destination = p.unpack(previous);
    let alpha = match p.blend {
        Some((0x302, 0x303, 0x8006 | 0xf006, _)) => Some(color[3]),
        Some((0x8003, 0x8004, 0x8006 | 0xf006, constant)) => Some(constant[3]),
        _ => None,
    };
    let result = if let Some(alpha) = alpha {
        // Source or constant alpha. Preserve the two separate
        // multiplications and the add used by the general blend equation.
        std::array::from_fn(|i| color[i] * alpha + destination[i] * (1.0 - alpha))
    } else if let Some((sfactor, dfactor, equation, constant)) = p.blend {
        let sf = blend_factor(sfactor, color, destination, constant)?;
        let df = blend_factor(dfactor, color, destination, constant)?;
        let channel = |i: usize| {
            let (s, d) = (color[i] * sf[i], destination[i] * df[i]);
            match equation {
                0x8006 | 0xf006 => s + d,
                0x800a => s - d,
                0x800b | 0xf005 => d - s,
                0x8007 => color[i].min(destination[i]),
                0x8008 => color[i].max(destination[i]),
                _ => f32::NAN,
            }
        };
        std::array::from_fn(channel)
    } else {
        color
    };
    if p.blend.is_some() && result.iter().any(|c| c.is_nan()) {
        return Err(Error::Unsupported("blend equation"));
    }
    let new = p.pack(result);
    // Channels the color mask turns off keep their bits.
    let word = (new & !p.keep) | (previous & p.keep);
    p.color.write(memory, x, y, word)?;
    Ok(true)
}

#[test]
fn unorm_agrees_with_round_for_rgb565_argb8888_and_alpha_tests() {
    for max in [31u8, 63, 255] {
        let scale = f32::from(max);
        let check = |v: f32| assert_eq!(unorm(v, max), (v.clamp(0.0, 1.0) * scale).round() as u32);
        for i in 0..max {
            let edge = (f32::from(i) + 0.5) / scale;
            [edge.next_down(), edge, edge.next_up()].into_iter().for_each(check);
        }
        for i in 0..=max {
            assert_eq!(unorm(f32::from(i) / scale, max), u32::from(i));
        }
        [f32::NEG_INFINITY, -0.5, 0.0, 1.0, 1.5, f32::INFINITY, f32::NAN].into_iter().for_each(check);
    }
}
