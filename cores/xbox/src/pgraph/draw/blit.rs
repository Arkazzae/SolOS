//! A whole swizzled color surface replaced by a filtered linear texture.
//! The CPU retains ownership of RAM, including on an accelerator failure.

use super::{Error, Memory, Pipeline, Vertex};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RendererStats {
    /// Completed accelerated draws and pixels, including any rounding fixups.
    pub draws: u64,
    pub pixels: u64,
    /// Draws sent to software while an accelerator was requested.
    pub fallbacks: u64,
    /// Fallbacks due to a device error. The first one disables submission.
    pub failures: u64,
}

pub trait Renderer: Send {
    /// Return the job with every output pixel filled, or an error to have
    /// PGRAPH replay this draw and all subsequent draws in software.
    fn blit(&mut self, job: Blit) -> Result<Blit, String>;
}

/// A square ARGB8888 destination in Morton order, x first. Sample coordinates
/// identify the upper left texel in a 2x2 filter footprint and its fraction,
/// in units of 1/1024 texel. The entire footprint is inside the source.
pub struct Blit {
    geometry: Geometry,
    source: Vec<u8>,
    output: Vec<u8>,
    retry: Vec<u8>,
}

impl Blit {
    pub fn side(&self) -> u32 {
        self.geometry.side
    }

    pub fn pitch_words(&self) -> u32 {
        self.geometry.pitch / 4
    }

    pub fn origin(&self) -> [u32; 2] {
        self.geometry.origin
    }

    pub fn step(&self) -> [u32; 2] {
        self.geometry.step
    }

    /// Pitched rows of little-endian ARGB8888 pixels.
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// Little-endian ARGB8888 pixels in Morton order.
    pub fn output(&mut self) -> &mut [u8] {
        &mut self.output
    }

    /// Set bit y * side + x (low bit first) to ask PGRAPH to resolve an
    /// ambiguous rounding case with the reference texture sampler.
    pub fn retry_mask(&mut self) -> &mut [u8] {
        &mut self.retry
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Geometry {
    side: u32,
    pitch: u32,
    origin: [u32; 2],
    step: [u32; 2],
}

impl Geometry {
    fn recognize(p: &Pipeline, primitive: u32, v: &[Vertex]) -> Option<(Self, u32, u32)> {
        if primitive != 6 || v.len() != 4 || p.color_format != 8 || p.keep != 0
            || p.alpha_test.is_some() || p.zeta.is_some() || p.cull.is_some()
            || p.texture_modes != [1, 0, 0, 0] || !p.combiner.texture_rgb()
        {
            return None;
        }
        // Constant-alpha blending with alpha one replaces every channel.
        match p.blend {
            None => (),
            Some((0x8003, 0x8004, 0x8006 | 0xf006, c)) if c[3] == 1.0 => (),
            _ => return None,
        }
        let (columns, rows) = p.color.swizzle.as_ref()?;
        let side = columns.len() as u32;
        if !(128..=512).contains(&side) || rows.len() != columns.len()
            || p.bounds.right != side as i32 || p.bounds.bottom != side as i32
            || p.color.pitch != side * 4 || !p.color.base.is_multiple_of(4)
        {
            return None;
        }
        let (base, pitch, size) = p.stages[0].as_ref()?.linear_argb()?;
        let bytes = pitch * size[1];
        if !base.is_multiple_of(4) || !pitch.is_multiple_of(4) || pitch < size[0] * 4
            || bytes > 8 << 20 || size.iter().any(|&n| !(2..=1024).contains(&n))
            || (base < p.color.base + side * side * 4 && p.color.base < base + bytes)
        {
            return None;
        }

        // Axis-aligned triangle strip, full texture, w=q=1. Restrict the
        // origin to a 1/32-pixel grid. The barycentric denominator is then
        // 32*side, a power of two. Even the largest weighted texel numerator
        // fits in 24 bits, so both triangles interpolate exactly in f32.
        for (i, vertex) in v.iter().enumerate() {
            if vertex.diffuse[3] != 1.0 || vertex.position[3] != 1.0 || vertex.textures[0][3] != 1.0 {
                return None;
            }
            for (axis, extent) in size.into_iter().enumerate() {
                let far = i & (1 << axis) != 0;
                let origin = v[0].position[axis];
                let pos = if far { origin + side as f32 } else { origin };
                let tex = if far { extent as f32 } else { 0.0 };
                if vertex.position[axis] != pos || vertex.textures[0][axis] != tex {
                    return None;
                }
            }
        }
        let mut g = Self { side, pitch, origin: [0; 2], step: [0; 2] };
        for (axis, extent) in size.into_iter().enumerate() {
            let bias = v[0].position[axis] * 32.0;
            if !(-16.0..16.0).contains(&bias) || bias.fract() != 0.0 {
                return None;
            }
            // Sample at pixel centres, then subtract half a texel for linear
            // filtering. Decline wrapping, border and inexact coordinates.
            let start = (16 - bias as i32) as u32 * extent * 32;
            if !start.is_multiple_of(side) {
                return None;
            }
            g.origin[axis] = (start / side).checked_sub(512)?;
            g.step[axis] = extent * 1024 / side;
            if g.origin[axis] + (side - 1) * g.step[axis] >= (extent - 1) * 1024 {
                return None;
            }
        }
        Some((g, base, bytes))
    }
}

#[derive(Default)]
pub(in crate::pgraph) struct Device {
    renderer: Option<Box<dyn Renderer>>,
    scratch: Option<Blit>,
    pub(in crate::pgraph) stats: RendererStats,
}

impl Device {
    pub(in crate::pgraph) fn new(renderer: Box<dyn Renderer>) -> Self {
        Self { renderer: Some(renderer), ..Self::default() }
    }

    pub(super) fn fallback(&mut self) {
        if self.renderer.is_some() || self.stats.failures != 0 {
            self.stats.fallbacks += 1;
        }
    }

    pub(super) fn draw(
        &mut self,
        p: &Pipeline,
        memory: &mut Memory,
        primitive: u32,
        vertices: &[Vertex],
    ) -> Result<Option<u64>, Error> {
        if self.renderer.is_some()
            && let Some((geometry, base, bytes)) = Geometry::recognize(p, primitive, vertices)
            && self.submit(p, memory, geometry, base, bytes)?
        {
            let pixels = u64::from(geometry.side * geometry.side);
            self.stats.draws += 1;
            self.stats.pixels += pixels;
            return Ok(Some(pixels));
        }
        self.fallback();
        Ok(None)
    }

    fn submit(
        &mut self,
        p: &Pipeline,
        memory: &mut Memory,
        geometry: Geometry,
        base: u32,
        bytes: u32,
    ) -> Result<bool, Error> {
        let side = geometry.side;
        let pixels = (side * side) as usize;
        let mut job = self.scratch.take().unwrap_or_else(|| Blit {
            geometry, source: Vec::new(), output: Vec::new(), retry: Vec::new(),
        });
        job.geometry = geometry;
        job.source.resize(bytes as usize, 0);
        // DMA validation above bounded both ranges to physical RAM. Check
        // all pages before submitting. Let the usual scan order report any
        // actual fault, including partial draws on sparsely mapped surfaces.
        if memory.check_write(0x8000_0000 | p.color.base, pixels * 4).is_err()
            || memory.read_bytes(0x8000_0000 | base, &mut job.source).is_err()
        {
            self.scratch = Some(job);
            return Ok(false);
        }
        job.output.resize(pixels * 4, 0);
        job.retry.resize(pixels / 8, 0);
        job.retry.fill(0);
        let mut job = match self.renderer.as_mut().unwrap().blit(job) {
            Ok(job) if job.geometry == geometry => job,
            _ => {
                self.stats.failures += 1;
                self.renderer = None;
                return Ok(false);
            }
        };
        let stage = p.stages[0].as_ref().unwrap();
        for (i, mask) in job.retry.chunks_exact(4).enumerate() {
            let mut bits = u32::from_le_bytes(mask.try_into().unwrap());
            while bits != 0 {
                let pixel = i as u32 * 32 + bits.trailing_zeros();
                bits &= bits - 1;
                let (x, y) = (pixel % side, pixel / side);
                let coord = |a: usize, n: u32| {
                    (geometry.origin[a] + geometry.step[a] * n + 512) as f32 / 1024.0
                };
                let texel = stage.sample(memory, coord(0, x), coord(1, y))?;
                let at = (p.color.address(x, y) - p.color.base) as usize;
                job.output[at..at + 4].copy_from_slice(&p.pack(texel).to_le_bytes());
            }
        }

        // Physical writes preserve the CPU's spin detector just as individual
        // Surface::write calls do. Each span must fit within a single page.
        let mut at = p.color.base;
        let mut data = job.output.as_slice();
        while !data.is_empty() {
            let count = data.len().min(4096 - (at as usize & 4095));
            memory.write_physical(at, &data[..count])?;
            data = &data[count..];
            at += count as u32;
        }
        self.scratch = Some(job);
        Ok(true)
    }
}
