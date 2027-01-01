//! Optional high-throughput display path for games with GPU-owned 16-bit surfaces.
//! Copy the bytes a draw reads before the guest can reuse them. The worker transforms
//! the vertices with the software GE's decoder, while the guest builds the next list.
use super::{Ge, GeError, Layout, Memory, Texture, TextureImage, Vertex};
pub use crate::devices::DeviceFramebuffer as Screen;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub trait SceneRenderer: Send {
    /// Exchange the batch for an empty one and return the most recent completed LCD.
    fn present(&mut self, scene: &mut Scene, screen: Screen) -> Result<Option<Vec<u8>>, GeError>;
}

#[derive(Default)]
pub struct Scene {
    groups: Vec<Group>,
    primitives: Vec<(u32, usize)>,
    bytes: Vec<u8>,
    decoded_bytes: usize,
    vertices: usize,
}

struct Group {
    regs: [u32; 256],
    world: [f32; 12],
    view: [f32; 12],
    projection: [f32; 16],
    texture_matrix: [f32; 12],
    bones: [f32; 96],
    texture: Option<Arc<TextureImage>>,
    end: usize,
}

struct Cached {
    data: Vec<u8>,
    palette: Vec<u8>,
    image: Arc<TextureImage>,
}

pub(crate) struct Recorder {
    renderer: Box<dyn SceneRenderer>,
    scene: Scene,
    cache: HashMap<[u32; 6], Cached>,
    size: usize,
    last_palette: u64,
    last_generation: u64,
}

impl Ge {
    pub fn set_scene_renderer(&mut self, renderer: Box<dyn SceneRenderer>) {
        self.scene = Some(Arc::new(Mutex::new(Recorder {
            renderer,
            scene: Scene::default(),
            cache: HashMap::new(),
            size: 0,
            last_palette: 0,
            last_generation: 0,
        })));
    }

    pub(crate) fn detach_scene_renderer(&mut self) -> bool {
        self.scene.take().is_some()
    }

    pub(crate) fn scene_frame(&mut self, screen: &Screen) -> Result<Option<Vec<u8>>, GeError> {
        let frame = self.try_scene_frame(screen);
        if frame.is_err() {
            // Let the host report this frame's error and continue in software.
            self.scene = None;
        }
        frame
    }

    fn try_scene_frame(&self, screen: &Screen) -> Result<Option<Vec<u8>>, GeError> {
        let Some(recorder) = &self.scene else {
            return Ok(None);
        };
        let mut guard = recorder.lock().unwrap();
        let Recorder {
            renderer, scene, ..
        } = &mut *guard;
        if screen.format > 1 {
            scene.reset();
            return Ok(None);
        }
        let out = renderer.present(scene, *screen)?;
        if out
            .as_ref()
            .is_some_and(|rgba| rgba.len() != screen.width as usize * screen.height as usize * 4)
        {
            return Err(GeError::Invalid("incorrect GPU output size"));
        }
        Ok(out)
    }
}

impl Recorder {
    fn texture(
        &mut self,
        ge: &Ge,
        memory: &Memory,
        through: bool,
    ) -> Result<Option<Arc<TextureImage>>, GeError> {
        let r = &ge.registers;
        if r[0xd3] & 1 != 0 || r[0x1e] & 1 == 0 {
            return Ok(None);
        }
        let tex = Texture::new(ge, memory, through)?;
        let (_, _, w, h) = tex.level(0)?;
        let key = [r[0xa0], r[0xa8], r[0xb8], r[0xc2], r[0xc3], r[0xc5]];
        let palette = if (4..=7).contains(&tex.format) {
            // The game loads short palettes over a previous, longer CLUT.
            // Compare only the range addressable by a level-zero index. Otherwise
            // unrelated changes to the tail trigger repeated decoding and uploads.
            let mode = r[0xc5];
            let bytes = if mode & 3 == 3 { 4 } else { 2 };
            let base = (((mode as usize >> 16) & 31) * 16) & (1024 / bytes - 1);
            let max_index = (u32::MAX >> (32 - tex.bits)) >> ((mode >> 2) & 31);
            let last = base | (max_index & (mode >> 8) & 255) as usize;
            &ge.clut[base * bytes..(last + 1) * bytes]
        } else {
            &[]
        };
        let raw = tex
            .store_span(memory, 0)
            .map(|(bytes, start, len)| &bytes[start..start + len]);
        if let Some(saved) = self.cache.get(&key)
            && raw == Some(saved.data.as_slice())
            && palette == saved.palette
        {
            return Ok(Some(saved.image.clone()));
        }
        self.scene.decoded_bytes += (w * h * 4) as usize;
        if self.scene.decoded_bytes > 64 * 1024 * 1024 {
            return Err(GeError::Invalid("too much texture data in a GPU scene"));
        }
        let fast = tex.fast_level(memory, 0);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let color = match fast.as_ref().and_then(|f| f.texel(x, y)) {
                    Some(c) => c,
                    None => tex.texel(memory, x, y, 0)?,
                };
                rgba.extend_from_slice(&color);
            }
        }
        let image = Arc::new(TextureImage {
            rgba,
            width: w as u16,
            height: h as u16,
        });
        if let Some(raw) = raw {
            if self.size > 32 * 1024 * 1024 || self.cache.len() >= 1024 {
                self.cache.clear();
                self.size = 0;
            }
            self.size += raw.len() + palette.len() + image.rgba.len();
            if let Some(old) = self.cache.insert(
                key,
                Cached {
                    data: raw.to_vec(),
                    palette: palette.to_vec(),
                    image: image.clone(),
                },
            ) {
                self.size -= old.data.len() + old.palette.len() + old.image.rgba.len();
            }
        }
        Ok(Some(image))
    }

    pub(super) fn record(
        &mut self,
        ge: &Ge,
        memory: &Memory,
        layout: &Layout,
        prim: u32,
        count: usize,
    ) -> Result<bool, GeError> {
        let r = &ge.registers;
        if r[0x9d] & 0x7fc == 0 || r[0x9d] & 0x7fc > 1024 {
            return Ok(false);
        }
        self.scene.vertices += if prim == 6 { 2 * count } else { count };
        if self.scene.bytes.len() + layout.stride * count > 32 * 1024 * 1024
            || self.scene.vertices > 1_048_576
            || self.scene.groups.len() >= 32768
            || self.scene.primitives.len() >= 262144
        {
            return Err(GeError::Invalid(
                "GPU scene not drained before next display",
            ));
        }
        let generation = memory.write_generation();
        if !self.scene.groups.last().is_some_and(|g| {
            self.last_generation == generation
                && self.last_palette == ge.palette_version
                && (self.scene.primitives.last().is_some_and(|p| p.0 == 6) == (prim == 6))
                && g.regs[0x12..] == r[0x12..]
                && g.world == ge.world
                && g.view == ge.view
                && g.projection == ge.projection
                && g.texture_matrix == ge.texture_matrix
                && g.bones == ge.bones
        }) {
            let texture = self.texture(ge, memory, layout.through)?;
            self.scene.groups.push(Group {
                regs: *r,
                world: ge.world,
                view: ge.view,
                projection: ge.projection,
                texture_matrix: ge.texture_matrix,
                bones: ge.bones,
                texture,
                end: 0,
            });
            self.last_palette = ge.palette_version;
            self.last_generation = generation;
        }
        let data = &mut self.scene.bytes;
        let start = data.len();
        let len = layout.stride * count;
        if layout.index_bytes == 0 {
            match memory.read(ge.vertex_address, len) {
                Ok(bytes) => data.extend_from_slice(bytes),
                Err(crate::MemoryError::NonContiguous { .. }) => {
                    data.resize(start + len, 0);
                    memory.read_into(ge.vertex_address, &mut data[start..])?;
                }
                Err(e) => return Err(e.into()),
            }
        } else {
            data.resize(start + len, 0);
            for (i, dst) in data[start..].chunks_exact_mut(layout.stride).enumerate() {
                let at = ge
                    .index_address
                    .wrapping_add((layout.index_bytes * i) as u32);
                let idx = match layout.index_bytes {
                    1 => memory.read_u8(at)? as u32,
                    2 => memory.read_u16(at)? as u32,
                    _ => memory.read_u32(at)? & 0xffff,
                };
                let addr = ge
                    .vertex_address
                    .checked_add(idx * layout.stride as u32)
                    .ok_or(GeError::Invalid("vertex address overflow"))?;
                memory.read_into(addr, dst)?;
            }
        }
        self.scene.primitives.push((prim, count));
        self.scene.groups.last_mut().unwrap().end = self.scene.primitives.len();
        Ok(true)
    }
}

/// One range of triangle indices sharing a render state. Matrix changes do not
/// split the GPU call because positions and lighting have already been transformed.
pub struct Draw {
    pub registers: [u32; 256],
    pub texture: Option<Arc<TextureImage>>,
    pub first: usize,
    pub count: usize,
}

#[derive(Default)]
pub struct Geometry {
    pub vertices: Vec<[f32; 16]>,
    pub indices: Vec<u32>,
    pub draws: Vec<Draw>,
}

impl Scene {
    pub fn reset(&mut self) {
        self.bytes.clear();
        self.decoded_bytes = 0;
        self.vertices = 0;
        self.groups.clear();
        self.primitives.clear();
    }
    pub fn prepare(&self, ge: &mut Ge, out: &mut Geometry) -> Result<(), GeError> {
        out.vertices.clear();
        out.indices.clear();
        out.draws.clear();
        let mut first = 0;
        let mut offset = 0;
        for g in &self.groups {
            ge.registers = g.regs;
            ge.world = g.world;
            ge.view = g.view;
            ge.projection = g.projection;
            ge.texture_matrix = g.texture_matrix;
            ge.bones = g.bones;
            let layout = Layout::new(ge)?;
            let r = &g.regs;
            let scale: [f32; 3] = std::array::from_fn(|i| f32::from_bits(r[0x42 + i] << 8));
            let center: [f32; 3] = std::array::from_fn(|i| {
                f32::from_bits(r[0x45 + i] << 8)
                    - if i < 2 {
                        (r[0x4c + i] & 0xffff) as f32 / 16.0
                    } else {
                        0.0
                    }
            });
            let submit = |mut v: Vertex, out: &mut Geometry| {
                let w = v.position[3];
                if !layout.through {
                    for i in 0..3 {
                        v.position[i] = v.position[i] * scale[i] + center[i] * w;
                    }
                }
                let [x, y, z, _] = v.position;
                let [red, green, blue, a] = v.color;
                out.vertices.push([
                    x,
                    y,
                    z,
                    w,
                    v.uv[0],
                    v.uv[1],
                    v.tex_q,
                    v.fog,
                    red,
                    green,
                    blue,
                    a,
                    v.secondary[0],
                    v.secondary[1],
                    v.secondary[2],
                    0.0,
                ]);
            };
            let begin = out.indices.len();
            for &(primitive, count) in &self.primitives[first..g.end] {
                let base = out.vertices.len() as u32;
                let end = offset + count * layout.stride;
                let mut vertices = self.bytes[offset..end]
                    .chunks_exact(layout.stride)
                    .map(|bytes| layout.transform(ge, layout.decode_bytes(ge, bytes)?));
                offset = end;
                if primitive == 6 {
                    while let (Some(a), Some(b)) = (vertices.next(), vertices.next()) {
                        let (a, b) = (a?, b?);
                        let mut tl = b;
                        tl.position[0] = a.position[0];
                        tl.position[1] = a.position[1];
                        tl.uv = a.uv;
                        let mut tr = tl;
                        tr.position[0] = b.position[0];
                        tr.uv[0] = b.uv[0];
                        let mut bl = tl;
                        bl.position[1] = b.position[1];
                        bl.uv[1] = b.uv[1];
                        let i = out.vertices.len() as u32;
                        for v in [tl, tr, bl, b] {
                            submit(v, out);
                        }
                        out.indices
                            .extend_from_slice(&[i, i + 1, i + 2, i + 1, i + 3, i + 2]);
                    }
                } else {
                    for v in vertices {
                        submit(v?, out);
                    }
                    for i in 0..count.saturating_sub(2) as u32 {
                        let j = base + i;
                        match primitive {
                            3 if i % 3 != 0 => continue,
                            4 if i & 1 != 0 => out.indices.extend_from_slice(&[j + 1, j, j + 2]),
                            5 => out.indices.extend_from_slice(&[base, j + 1, j + 2]),
                            _ => out.indices.extend_from_slice(&[j, j + 1, j + 2]),
                        }
                    }
                }
            }
            first = g.end;
            let count = out.indices.len() - begin;
            if count == 0 {
                continue;
            }
            // Keep the GE's order, even for transparent draws.
            let mut regs = *r;
            if layout.through || self.primitives[g.end - 1].0 == 6 {
                regs[0x1d] = 0;
            }
            if layout.through {
                regs[0x1f] = 0;
            }
            if let Some(prev) = out.draws.last_mut()
                && prev.registers[0x1d..0x29] == regs[0x1d..0x29]
                && prev.registers[0x9b..0xea] == regs[0x9b..0xea]
                && prev.registers[0x15..0x17] == regs[0x15..0x17]
                && prev.texture.as_ref().map(Arc::as_ptr) == g.texture.as_ref().map(Arc::as_ptr)
            {
                prev.count += count;
            } else {
                out.draws.push(Draw {
                    registers: regs,
                    texture: g.texture.clone(),
                    first: begin,
                    count,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Sink;
    impl SceneRenderer for Sink {
        fn present(&mut self, _: &mut Scene, _: Screen) -> Result<Option<Vec<u8>>, GeError> {
            unreachable!()
        }
    }

    fn setup() -> (Ge, Memory) {
        let mut ge = Ge::new();
        ge.set_scene_renderer(Box::new(Sink));
        ge.vertex_address = 0x0880_0000;
        ge.registers[0x12] = (1 << 23) | (2 << 7);
        ge.registers[0x9d] = 512;
        (ge, Memory::new())
    }

    #[test]
    fn strip_and_sprite_snapshot_the_vertices_before_the_guest_reuses_them() {
        let (mut ge, mut ram) = setup();
        for (i, v) in [
            10, 20, 1, 30, 20, 2, 10, 40, 3, 30, 40, 4, 50, 60, 5, 70, 80, 6,
        ]
        .into_iter()
        .enumerate()
        {
            ram.write_u16(ge.vertex_address + i as u32 * 2, v).unwrap();
        }
        let base = ge.vertex_address;
        let list = 0x0881_0000;
        ram.write_u32(list, 0x0404_0004).unwrap();
        ram.write_u32(list + 4, 0x0406_0002).unwrap();
        ge.enqueue(list, 0).unwrap();
        ge.run(&mut ram, 2).unwrap();
        assert_eq!(ge.vertex_address, base + 36);
        ram.write_u16(base, 999).unwrap();
        let recorder = ge.scene.as_ref().unwrap().lock().unwrap();
        let mut out = Geometry::default();
        recorder.scene.prepare(&mut Ge::new(), &mut out).unwrap();
        assert_eq!(out.draws.len(), 1);
        assert_eq!(out.indices, [0, 1, 2, 2, 1, 3, 4, 5, 6, 5, 7, 6]);
        assert_eq!(out.vertices[0][0], 10.);
        assert_eq!(&out.vertices[5][..3], &[70., 60., 6.]);
        assert_eq!(&out.vertices[6][..3], &[50., 80., 6.]);
    }

    #[test]
    fn texture_cache_tracks_texels_beyond_the_last_stride() {
        // An 8x8 level with a stride of four pixels has overlapping rows.
        // Change just the last texel's red channel (or its palette index or DXT endpoint).
        for (format, swizzled, offset, value, red) in [
            (3, 0, 35 * 4, 255, 255),     // 8888
            (3, 1, 128 + 7 * 16 + 12, 255, 255),
            (4, 0, 7 * 2 + 3, 0x10, 255), // CLUT4, high nibble
            (8, 0, 2 * 8 + 5, 0xf8, 248), // DXT1
            (10, 0, 2 * 16 + 5, 0xf8, 248), // DXT5
        ] {
            let (mut ge, mut ram) = setup();
            ge.registers[0x1e] = 1;
            ge.registers[0xa0] = 0x801000;
            ge.registers[0xa8] = 0x80004;
            ge.registers[0xb8] = 0x0303;
            ge.registers[0xc2] = swizzled;
            ge.registers[0xc3] = format;
            ge.registers[0xc5] = 0xff03;
            ge.clut[4] = 255;
            let mut recorder = ge.scene.as_ref().unwrap().lock().unwrap();
            let mut image = |ram: &Memory| recorder.texture(&ge, ram, true).unwrap().unwrap();
            let first = image(&ram);
            ram.write_u8(0x0880_1000 + offset, value).unwrap();
            let changed = image(&ram);
            assert_eq!(first.rgba[63 * 4], 0);
            assert_eq!(changed.rgba[63 * 4], red, "format {format}, swizzled {swizzled}");
            assert!(Arc::ptr_eq(&changed, &image(&ram)));
        }
    }

    #[test]
    fn texture_cache_ignores_padding_after_the_last_row() {
        let (mut ge, mut ram) = setup();
        ge.registers[0x1e] = 1;
        ge.registers[0xa0] = 0x801000;
        ge.registers[0xa8] = 0x80010;
        ge.registers[0xb8] = 0x0102; // 4x2 RGBA pixels, stride 16
        ge.registers[0xc3] = 3;
        let mut recorder = ge.scene.as_ref().unwrap().lock().unwrap();
        let mut image = |ram: &Memory| recorder.texture(&ge, ram, true).unwrap().unwrap();
        let first = image(&ram);
        ram.write_u8(0x0880_1000 + (16 + 4) * 4, 255).unwrap();
        assert!(Arc::ptr_eq(&first, &image(&ram)));
    }

    #[test]
    fn palette_cache_tracks_only_addressable_entries_and_rechecks_texture_memory() {
        let (mut ge, mut ram) = setup();
        ge.registers[0x1e] = 1;
        ge.registers[0xa0] = 0x801000;
        ge.registers[0xa8] = 0x80010;
        ge.registers[0xc3] = 4;
        ge.registers[0xc5] = 0xff03;
        let renderer = ge.scene.clone().unwrap();
        let mut recorder = renderer.lock().unwrap();
        let mut image = |ge: &Ge, ram: &Memory| recorder.texture(ge, ram, true).unwrap().unwrap();
        let a = image(&ge, &ram);
        ge.clut[64] = 1;
        assert!(Arc::ptr_eq(&a, &image(&ge, &ram)));
        ge.clut[0] = 255;
        let b = image(&ge, &ram);
        assert_eq!(b.rgba, [255, 0, 0, 0]);
        assert_eq!(a.rgba, [0; 4]);
        ram.write_u8(0x0880_1000, 1).unwrap();
        assert_eq!(image(&ge, &ram).rgba, [0; 4]);
    }
}
