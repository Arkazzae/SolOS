//! GX drawn by OpenGL ES 3.1: a `gamecube::gx::Renderer` for boards with such a GPU (the Pi 5's V3D 7.1).
//! The EFB is a framebuffer here; the machine keeps its own copy only of what a copy reads back.
//! Each draw's triangles arrive transformed and clipped: they go into a persistently mapped vertex
//! buffer, as one upload for every draw costs 0.7 ms on V3D, and are drawn with a program made for
//! their TEV configuration. The picture is close to the software rasterizer's, not the same: that
//! stays the reference.

pub mod headless;
mod shader;

use gamecube::gx::{BlendOp, Draw, EfbRect, HEIGHT, PrecomputedTexture, RenderContext, Renderer, TextureCopy, WIDTH, XfbCopy};
use glow::HasContext;
use shader::ShaderKey;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Floats a vertex takes: position, two colours, eight texture coordinates of three.
const FLOATS: usize = 4 + 4 + 4 + 3 * 8;
const STREAM_BYTES: usize = 64 * 1024 * 1024;
const STREAM_VERTICES: usize = STREAM_BYTES / (FLOATS * 4);
/// The texture unit new textures are uploaded through.
const UPLOAD_UNIT: u32 = 8;

#[derive(Clone, PartialEq, Default)]
struct Uniforms {
    regs: [[i32; 4]; 4],
    k: [[i32; 4]; 16],
    coord: [[f32; 2]; 8],
    size: [[f32; 2]; 8],
    bias: [f32; 8],
    alpha_ref: [i32; 2],
    const_alpha: i32,
    ind_e: [[i32; 2]; 9],
    ind_scale: [i32; 3],
    fog: [f32; 2],
    fog_z: [i32; 2],
    fog_color: [i32; 3],
    fog_range: [f32; 3],
    fog_k: [f32; 10],
    z_bias: i32,
    isize: [[i32; 2]; 8],
    wrap: [[i32; 2]; 8],
    linear: [i32; 8],
}

struct Locations {
    regs: Option<glow::UniformLocation>,
    k: Option<glow::UniformLocation>,
    coord: Option<glow::UniformLocation>,
    size: Option<glow::UniformLocation>,
    bias: Option<glow::UniformLocation>,
    alpha_ref: Option<glow::UniformLocation>,
    const_alpha: Option<glow::UniformLocation>,
    ind_e: Option<glow::UniformLocation>,
    ind_scale: Option<glow::UniformLocation>,
    fog: Option<glow::UniformLocation>,
    fog_z: Option<glow::UniformLocation>,
    fog_color: Option<glow::UniformLocation>,
    fog_range: Option<glow::UniformLocation>,
    fog_k: Option<glow::UniformLocation>,
    z_bias: Option<glow::UniformLocation>,
    isize: Option<glow::UniformLocation>,
    wrap: Option<glow::UniformLocation>,
    linear: Option<glow::UniformLocation>,
}

struct Program {
    program: glow::Program,
    locations: Locations,
    uniforms: Option<Uniforms>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TextureKey {
    base: usize,
    format: u32,
    width: usize,
    height: usize,
    levels: usize,
    tlut: u32,
    hash: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SamplerKey {
    wrap_s: u32,
    wrap_t: u32,
    min_filter: u32,
    mag_filter: u32,
    min_lod: i32,
    max_lod: i32,
}

/// The fixed-function state last set, so that only changes reach the driver.
#[derive(Default)]
struct Shadow {
    program: Option<usize>,
    depth: Option<(bool, u32, bool)>,
    blend: Option<(bool, u32, u32, u32)>,
    mask: Option<(bool, bool)>,
    scissor: Option<(i32, i32, i32, i32)>,
    textures: [Option<glow::Texture>; 8],
    samplers: [Option<glow::Sampler>; 8],
}

/// A multiplicative hash for the caches' keys, looked up at every draw (SipHash was 5% of the
/// GX thread).
#[derive(Default)]
struct KeyHasher(u64);

impl KeyHasher {
    fn add(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(word));
        }
    }
    fn write_u8(&mut self, value: u8) {
        self.add(value.into());
    }
    fn write_u16(&mut self, value: u16) {
        self.add(value.into());
    }
    fn write_u32(&mut self, value: u32) {
        self.add(value.into());
    }
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<KeyHasher>>;

/// An EFB copy held as a texture: its size, the texture format that reads it, and a few of the
/// bytes RAM held at its address when it was made (new ones mean RAM has something else there now).
#[derive(Clone, Copy)]
struct EfbTexture {
    texture: glow::Texture,
    width: usize,
    height: usize,
    format: u32,
    probe: u64,
    /// Which copy this is, for what was derived from it.
    made: u64,
}

/// An EFB copy read through a palette: which copy, which palette, and the result.
#[derive(Clone, Copy)]
struct PalettedCopy {
    made: u64,
    palette: u64,
    texture: glow::Texture,
    size: (usize, usize),
}

/// The EFB copy pass: its program and uniforms.
struct CopyPass {
    program: glow::Program,
    target: glow::Framebuffer,
    origin: Option<glow::UniformLocation>,
    efb_size: Option<glow::UniformLocation>,
    span: Option<glow::UniformLocation>,
    format: Option<glow::UniformLocation>,
    intensity: Option<glow::UniformLocation>,
    depth: Option<glow::UniformLocation>,
    rgba6: Option<glow::UniformLocation>,
    /// Encoding an XFB copy: the program, its uniforms, and the target it reads back.
    xfb: glow::Program,
    xfb_uniforms: [Option<glow::UniformLocation>; 6],
    xfb_target: Option<(glow::Texture, usize, usize)>,
    /// Reading a copy through a palette: the program, its one uniform, the palette (256x1).
    paletted: glow::Program,
    step: Option<glow::UniformLocation>,
    palette: glow::Texture,
}

/// A texture as last seen: its object, the copy count then, and a few of its bytes.
#[derive(Clone, Copy)]
struct SeenTexture {
    texture: glow::Texture,
    copies: u64,
    probe: u64,
}

pub struct GlRenderer {
    framebuffer_fetch: bool,
    gl: glow::Context,
    efb: glow::Framebuffer,
    color: glow::Texture,
    depth: glow::Texture,
    vertex_shader: glow::Shader,
    programs: Vec<Program>,
    keys: FastMap<ShaderKey, usize>,
    textures: FastMap<TextureKey, glow::Texture>,
    samplers: FastMap<SamplerKey, glow::Sampler>,
    /// EFB copies kept on the GPU, by the address they were made for.
    efb_textures: FastMap<usize, EfbTexture>,
    /// The copies read through palettes, by address.
    paletted: FastMap<usize, PalettedCopy>,
    copy_pass: CopyPass,
    /// What each texture unit's image was last time: drawing again before anything can have
    /// rewritten it needs no hash of its bytes.
    seen: FastMap<(usize, u32, usize, usize, usize), SeenTexture>,
    /// The EFB's reads back so far (a copy can write to a texture).
    copies: u64,
    /// EFB copies made on the GPU so far.
    pub gpu_copies: u64,
    /// The last draw's context and program.
    last_context: u64,
    last_program: usize,
    /// Vertices of draws in that context not yet drawn: (first, count). Most draws change nothing
    /// a draw call would need told again, so they become one.
    pending: (usize, usize),
    decoded: Vec<u8>,
    stream: *mut f32,
    cursor: usize,
    shadow: Shadow,
    readback: Vec<u8>,
    /// What reads the depth back: a framebuffer with a colour target, and the program that writes the depth into it.
    depth_target: glow::Framebuffer,
    depth_color: glow::Texture,
    depth_program: glow::Program,
    depth_vao: glow::VertexArray,
    stream_vao: glow::VertexArray,
    t: [f64; 5],
    /// The host's viewport, put back when it is the host's turn to draw.
    host_viewport: [i32; 4],
    pub draws: u64,
    pub programs_built: u64,
    pub textures_decoded: u64,
}

// Only ever used on the machine's thread, which owns the context.
unsafe impl Send for GlRenderer {}

fn factor(function: u32, source: bool, dual: bool) -> u32 {
    match function {
        4 if dual => glow::SRC1_ALPHA,
        5 if dual => glow::ONE_MINUS_SRC1_ALPHA,
        0 => glow::ZERO,
        1 => glow::ONE,
        2 => {
            if source {
                glow::DST_COLOR
            } else {
                glow::SRC_COLOR
            }
        }
        3 => {
            if source {
                glow::ONE_MINUS_DST_COLOR
            } else {
                glow::ONE_MINUS_SRC_COLOR
            }
        }
        4 => glow::SRC_ALPHA,
        5 => glow::ONE_MINUS_SRC_ALPHA,
        6 => glow::DST_ALPHA,
        _ => glow::ONE_MINUS_DST_ALPHA,
    }
}

fn depth_function(function: u32) -> u32 {
    match function {
        0 => glow::NEVER,
        1 => glow::LESS,
        2 => glow::EQUAL,
        3 => glow::LEQUAL,
        4 => glow::GREATER,
        5 => glow::NOTEQUAL,
        6 => glow::GEQUAL,
        _ => glow::ALWAYS,
    }
}

/// A draw's vertices as the vertex stream holds them, at `out`.
///
/// # Safety
/// `out` has room for three vertices of `FLOATS` floats for each item.
unsafe fn write_vertices(mut out: *mut f32, items: &[gamecube::gx::Item]) {
    unsafe {
        for item in items {
            for v in &item.vertices {
                let w = 1.0 / v.reciprocal_w;
                // Screen coordinates to normalized ones, as the rasterizer's vertices stand:
                // the coverage test sits 1/16 of a pixel from a pixel's centre.
                let x = (v.x - 1.0 / 16.0) / (WIDTH as f32 / 2.0) - 1.0;
                let y = (v.y - 1.0 / 16.0) / (HEIGHT as f32 / 2.0) - 1.0;
                let z = match item.frozen_depth {
                    Some([a, b, c]) => a * v.x + b * v.y + c,
                    None => v.z,
                } / 16_777_215.0 * 2.0
                    - 1.0;
                *out = x * w;
                *out.add(1) = y * w;
                *out.add(2) = z * w;
                *out.add(3) = w;
                std::ptr::copy_nonoverlapping(v.color[0].as_ptr(), out.add(4), 4);
                std::ptr::copy_nonoverlapping(v.color[1].as_ptr(), out.add(8), 4);
                for t in 0..8 {
                    std::ptr::copy_nonoverlapping(v.tex[t].as_ptr(), out.add(12 + t * 3), 3);
                }
                out = out.add(FLOATS);
            }
        }
    }
}

fn wrap_mode(mode: u32) -> u32 {
    match mode {
        1 => glow::REPEAT,
        2 => glow::MIRRORED_REPEAT,
        _ => glow::CLAMP_TO_EDGE,
    }
}

impl GlRenderer {
    /// Whether a context can run the renderer: OpenGL ES 3.1 with the extensions it uses.
    pub fn supported(gl: &glow::Context) -> bool {
        let version = gl.version();
        let extensions = gl.supported_extensions();
        version.is_embedded
            && (version.major, version.minor) >= (3, 1)
            && ["GL_EXT_buffer_storage", "GL_EXT_blend_func_extended"].iter().all(|name| extensions.contains(*name))
    }

    /// A renderer on a context of its own with no window (see `headless`), for the GX thread.
    pub fn headless() -> Result<GlRenderer, String> {
        // Safety: the context stays current on this thread, which draws nothing else.
        unsafe { GlRenderer::new(headless::context()?) }
    }

    /// # Safety
    /// `gl`'s context must be current on this thread, and remain so whenever the renderer is used.
    pub unsafe fn new(gl: glow::Context) -> Result<GlRenderer, String> {
        if !Self::supported(&gl) {
            return Err("GX requires OpenGL ES 3.1 with buffer storage and extended blending".into());
        }
        unsafe {
            let mut host_viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut host_viewport);
            let (w, h) = (WIDTH as i32, HEIGHT as i32);
            let color = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(color));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w, h);
            let depth = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(depth));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::DEPTH24_STENCIL8, w, h);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            let efb = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(efb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(color), 0);
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::DEPTH_STENCIL_ATTACHMENT, glow::TEXTURE_2D, Some(depth), 0);
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(format!("the EFB framebuffer is incomplete: {status:#x}"));
            }

            let compile = |kind: u32, source: &str| -> Result<glow::Shader, String> {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(format!("{}\n{source}", gl.get_shader_info_log(shader)));
                }
                Ok(shader)
            };
            let vertex_shader = compile(glow::VERTEX_SHADER, shader::VERTEX)?;

            // Reading the depth: a full-screen triangle writing the 24 bits of each pixel as colour.
            let depth_vs = compile(
                glow::VERTEX_SHADER,
                "#version 310 es\nvoid main() { vec2 p = vec2(float((gl_VertexID & 1) * 4) - 1.0, float((gl_VertexID & 2) * 2) - 1.0); gl_Position = vec4(p, 0.0, 1.0); }\n",
            )?;
            let depth_fs = compile(
                glow::FRAGMENT_SHADER,
                "#version 310 es\nprecision highp float;\nprecision highp int;\nlayout(binding = 0) uniform highp sampler2D u_depth;\nlayout(location = 0) out vec4 o;\nvoid main() { int z = min(int(texelFetch(u_depth, ivec2(gl_FragCoord.xy), 0).r * 16777215.0 + 0.5), 16777215); o = vec4(float((z >> 16) & 255), float((z >> 8) & 255), float(z & 255), 255.0) / 255.0; }\n",
            )?;
            let depth_program = gl.create_program()?;
            gl.attach_shader(depth_program, depth_vs);
            gl.attach_shader(depth_program, depth_fs);
            gl.link_program(depth_program);
            if !gl.get_program_link_status(depth_program) {
                return Err(gl.get_program_info_log(depth_program));
            }
            let depth_color = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(depth_color));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w, h);
            let depth_target = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(depth_target));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(depth_color), 0);
            let depth_vao = gl.create_vertex_array()?;
            let copy_fs = compile(glow::FRAGMENT_SHADER, shader::EFB_COPY)?;
            let copy_program = gl.create_program()?;
            gl.attach_shader(copy_program, depth_vs);
            gl.attach_shader(copy_program, copy_fs);
            gl.link_program(copy_program);
            if !gl.get_program_link_status(copy_program) {
                return Err(gl.get_program_info_log(copy_program));
            }
            let paletted_fs = compile(glow::FRAGMENT_SHADER, shader::PALETTED_COPY)?;
            let paletted = gl.create_program()?;
            gl.attach_shader(paletted, depth_vs);
            gl.attach_shader(paletted, paletted_fs);
            gl.link_program(paletted);
            if !gl.get_program_link_status(paletted) {
                return Err(gl.get_program_info_log(paletted));
            }
            let palette = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(palette));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, 256, 1);
            let xfb_fs = compile(glow::FRAGMENT_SHADER, shader::XFB_COPY)?;
            let xfb = gl.create_program()?;
            gl.attach_shader(xfb, depth_vs);
            gl.attach_shader(xfb, xfb_fs);
            gl.link_program(xfb);
            if !gl.get_program_link_status(xfb) {
                return Err(gl.get_program_info_log(xfb));
            }
            let xfb_uniforms = ["u_origin", "u_size", "u_output_height", "u_lines", "u_weights", "u_gamma"].map(|name| gl.get_uniform_location(xfb, name));
            let copy_pass = CopyPass {
                xfb,
                xfb_uniforms,
                xfb_target: None,
                paletted,
                step: gl.get_uniform_location(paletted, "u_step"),
                palette,
                program: copy_program,
                target: gl.create_framebuffer()?,
                origin: gl.get_uniform_location(copy_program, "u_origin"),
                efb_size: gl.get_uniform_location(copy_program, "u_efb_size"),
                span: gl.get_uniform_location(copy_program, "u_span"),
                format: gl.get_uniform_location(copy_program, "u_format"),
                intensity: gl.get_uniform_location(copy_program, "u_intensity"),
                depth: gl.get_uniform_location(copy_program, "u_depth"),
                rgba6: gl.get_uniform_location(copy_program, "u_rgba6"),
            };

            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(efb));
            gl.viewport(0, 0, w, h);
            gl.enable(glow::SCISSOR_TEST);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear_depth_f32(1.0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);

            // The vertex stream, written straight into mapped memory.
            let stream_vao = gl.create_vertex_array()?;
            gl.bind_vertex_array(Some(stream_vao));
            let buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            let flags = glow::MAP_WRITE_BIT | glow::MAP_PERSISTENT_BIT | glow::MAP_COHERENT_BIT;
            gl.buffer_storage(glow::ARRAY_BUFFER, STREAM_BYTES as i32, None, flags);
            let stream = gl.map_buffer_range(glow::ARRAY_BUFFER, 0, STREAM_BYTES as i32, flags) as *mut f32;
            if stream.is_null() {
                return Err("the vertex stream could not be mapped".into());
            }
            let stride = (FLOATS * 4) as i32;
            let mut offset = 0;
            for (index, size) in [4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3].into_iter().enumerate() {
                gl.enable_vertex_attrib_array(index as u32);
                gl.vertex_attrib_pointer_f32(index as u32, size, glow::FLOAT, false, stride, offset);
                offset += size * 4;
            }
            Ok(GlRenderer {
                framebuffer_fetch: gl.supported_extensions().contains("GL_EXT_shader_framebuffer_fetch"),
                gl,
                efb,
                color,
                depth,
                vertex_shader,
                programs: Vec::new(),
                keys: FastMap::default(),
                textures: FastMap::default(),
                samplers: FastMap::default(),
                efb_textures: FastMap::default(),
                paletted: FastMap::default(),
                copy_pass,
                seen: FastMap::default(),
                copies: 0,
                gpu_copies: 0,
                last_context: u64::MAX,
                last_program: 0,
                pending: (0, 0),
                decoded: Vec::new(),
                stream,
                cursor: 0,
                shadow: Shadow::default(),
                readback: vec![0; WIDTH * HEIGHT * 4],
                depth_target,
                depth_color,
                depth_program,
                depth_vao,
                stream_vao,
                t: [0.0; 5],
                host_viewport,
                draws: 0,
                programs_built: 0,
                textures_decoded: 0,
            })
        }
    }

    /// The program for a TEV configuration, made the first time it is seen (4 to 15 ms on the Pi 5).
    fn program(&mut self, key: ShaderKey) -> Result<usize, String> {
        if let Some(&index) = self.keys.get(&key) {
            return Ok(index);
        }
        let gl = &self.gl;
        unsafe {
            let source = shader::fragment(&key);
            let fragment = gl.create_shader(glow::FRAGMENT_SHADER)?;
            gl.shader_source(fragment, &source);
            gl.compile_shader(fragment);
            if !gl.get_shader_compile_status(fragment) {
                return Err(format!("{}\n{source}", gl.get_shader_info_log(fragment)));
            }
            let program = gl.create_program()?;
            gl.attach_shader(program, self.vertex_shader);
            gl.attach_shader(program, fragment);
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            gl.delete_shader(fragment);
            let at = |name: &str| gl.get_uniform_location(program, name);
            let locations = Locations {
                regs: at("u_regs[0]"),
                k: at("u_k[0]"),
                coord: at("u_coord[0]"),
                size: at("u_size[0]"),
                bias: at("u_bias[0]"),
                alpha_ref: at("u_alpha_ref"),
                const_alpha: at("u_const_alpha"),
                ind_e: at("u_ind_e[0]"),
                ind_scale: at("u_ind_scale[0]"),
                fog: at("u_fog"),
                fog_z: at("u_fog_z"),
                fog_color: at("u_fog_color"),
                fog_range: at("u_fog_range"),
                fog_k: at("u_fog_k[0]"),
                z_bias: at("u_z_bias"),
                isize: at("u_isize[0]"),
                wrap: at("u_wrap[0]"),
                linear: at("u_linear[0]"),
            };
            self.programs.push(Program { program, locations, uniforms: None });
            self.programs_built += 1;
            let index = self.programs.len() - 1;
            self.keys.insert(key, index);
            Ok(index)
        }
    }

    /// An EFB copy in an intensity format as a texture unit reads it through a palette.
    fn paletted_copy(&mut self, draw: &Draw<'_>, copy: EfbTexture, base: usize, format: u32, tlut: u32) -> glow::Texture {
        let entries = if format == 8 { 16 } else { 256 };
        let mut colors = [0u8; 256 * 4];
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for index in 0..entries {
            let entry = draw.gx.palette_entry(tlut, index);
            for channel in 0..4 {
                colors[index * 4 + channel] = entry[channel] as u8;
                hash = (hash ^ entry[channel] as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        let size = (copy.width, copy.height);
        let old = self.paletted.get(&base).copied();
        if let Some(old) = old
            && old.made == copy.made
            && old.palette == hash
            && old.size == size
        {
            return old.texture;
        }
        self.flush_draws();
        self.last_context = u64::MAX;
        let gl = &self.gl;
        unsafe {
            let texture = match old {
                Some(old) if old.size == size => old.texture,
                old => {
                    if let Some(old) = old {
                        gl.delete_texture(old.texture);
                    }
                    let texture = gl.create_texture().expect("texture");
                    gl.active_texture(glow::TEXTURE0 + UPLOAD_UNIT);
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, size.0 as i32, size.1 as i32);
                    texture
                }
            };
            self.paletted.insert(base, PalettedCopy { made: copy.made, palette: hash, texture, size });
            let pass = &self.copy_pass;
            gl.active_texture(glow::TEXTURE1);
            gl.bind_sampler(1, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(pass.palette));
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, entries as i32, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&colors[..entries * 4])));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(copy.texture));
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(pass.target));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            gl.bind_vertex_array(Some(self.depth_vao));
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.color_mask(true, true, true, true);
            gl.viewport(0, 0, size.0 as i32, size.1 as i32);
            gl.scissor(0, 0, size.0 as i32, size.1 as i32);
            gl.use_program(Some(pass.paletted));
            gl.uniform_1_i32(pass.step.as_ref(), if format == 8 { 17 } else { 1 });
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            self.rebind();
            texture
        }
    }

    /// An XFB copy encoded on the GPU, read back and written to RAM.
    fn copy_xfb(&mut self, copy: &XfbCopy, ram: &mut [u8]) -> bool {
        let pairs = copy.width.div_ceil(2);
        let lines = copy.output_height;
        let size = pairs * lines * 4;
        if self.readback.len() < size {
            self.readback.resize(size, 0);
        }
        let gl = &self.gl;
        unsafe {
            let target = match self.copy_pass.xfb_target {
                Some((texture, w, h)) if w == pairs && h == lines => texture,
                old => {
                    if let Some((texture, ..)) = old {
                        gl.delete_texture(texture);
                    }
                    let texture = gl.create_texture().expect("texture");
                    gl.active_texture(glow::TEXTURE0 + UPLOAD_UNIT);
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, pairs as i32, lines as i32);
                    self.copy_pass.xfb_target = Some((texture, pairs, lines));
                    texture
                }
            };
            let pass = &self.copy_pass;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(pass.target));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(target), 0);
            gl.bind_vertex_array(Some(self.depth_vao));
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.color_mask(true, true, true, true);
            gl.viewport(0, 0, pairs as i32, lines as i32);
            gl.scissor(0, 0, pairs as i32, lines as i32);
            gl.use_program(Some(pass.xfb));
            let [origin, source_size, output_height, read_lines, weights, gamma] = &pass.xfb_uniforms;
            gl.uniform_2_i32(origin.as_ref(), copy.x as i32, copy.y as i32);
            gl.uniform_2_i32(source_size.as_ref(), copy.width as i32, copy.height as i32);
            gl.uniform_1_i32(output_height.as_ref(), lines as i32);
            gl.uniform_2_i32(read_lines.as_ref(), copy.lines.0 as i32, copy.lines.1 as i32);
            gl.uniform_3_i32(weights.as_ref(), copy.weights.0 as i32, copy.weights.1 as i32, copy.weights.2 as i32);
            gl.uniform_1_f32(gamma.as_ref(), copy.gamma);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.read_pixels(0, 0, pairs as i32, lines as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut self.readback[..size])));
            self.rebind();
        }
        for row in 0..lines {
            let from = row * pairs * 4;
            let to = copy.start + row * copy.stride;
            ram[to..to + pairs * 4].copy_from_slice(&self.readback[from..from + pairs * 4]);
        }
        true
    }

    /// An EFB copy to a texture, made on the GPU.
    fn copy_efb(&mut self, copy: &TextureCopy, ram: &[u8]) -> bool {
        // The texture format that reads what each copy format writes.
        let format = match copy.format {
            0..=6 => copy.format,
            7..=10 => 1,
            11 | 12 => 3,
            _ => return false,
        };
        let probe = Self::probe(ram, copy.address, copy.width * copy.height);
        let gl = &self.gl;
        unsafe {
            let texture = match self.efb_textures.get(&copy.address) {
                Some(old) if old.width == copy.width && old.height == copy.height => old.texture,
                old => {
                    if let Some(old) = old {
                        gl.delete_texture(old.texture);
                        self.shadow.textures = [None; 8];
                    }
                    if self.efb_textures.len() >= 512 {
                        for (_, old) in self.efb_textures.drain() {
                            gl.delete_texture(old.texture);
                        }
                        self.shadow.textures = [None; 8];
                    }
                    let texture = gl.create_texture().expect("texture");
                    gl.active_texture(glow::TEXTURE0 + UPLOAD_UNIT);
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, copy.width as i32, copy.height as i32);
                    texture
                }
            };
            self.gpu_copies += 1;
            self.efb_textures.insert(copy.address, EfbTexture { texture, width: copy.width, height: copy.height, format, probe, made: self.gpu_copies });
            let pass = &self.copy_pass;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(pass.target));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            gl.bind_vertex_array(Some(self.depth_vao));
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.color_mask(true, true, true, true);
            gl.viewport(0, 0, copy.width as i32, copy.height as i32);
            gl.scissor(0, 0, copy.width as i32, copy.height as i32);
            gl.use_program(Some(pass.program));
            gl.uniform_2_i32(pass.origin.as_ref(), copy.x as i32, copy.y as i32);
            gl.uniform_2_i32(pass.efb_size.as_ref(), WIDTH as i32, HEIGHT as i32);
            gl.uniform_1_i32(pass.span.as_ref(), if copy.half { 2 } else { 1 });
            gl.uniform_1_i32(pass.format.as_ref(), copy.format as i32);
            gl.uniform_1_i32(pass.intensity.as_ref(), copy.intensity as i32);
            gl.uniform_1_i32(pass.depth.as_ref(), copy.depth as i32);
            gl.uniform_1_i32(pass.rgba6.as_ref(), copy.rgba6 as i32);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(if copy.depth { self.depth } else { self.color }));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            self.rebind();
        }
        true
    }

    /// Draws what has been gathered in the last context.
    fn flush_draws(&mut self) {
        let (first, count) = std::mem::take(&mut self.pending);
        if count != 0 {
            // Safety: the context is current on this thread, and the program and stream are set up.
            unsafe { self.gl.draw_arrays(glow::TRIANGLES, first as i32, count as i32) };
        }
    }

    /// A few words spread over `size` bytes (at least) at `base`.
    fn probe(ram: &[u8], base: usize, size: usize) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let step = (size / 8).max(8) & !7;
        for n in 0..8 {
            let at = base + n * step;
            if let Some(word) = ram.get(at..at + 8) {
                hash = (hash ^ u64::from_be_bytes(word.try_into().unwrap())).wrapping_mul(0x100_0000_01b3);
            }
        }
        hash
    }

    /// The GL texture for a texture unit's image, decoded the first time its bytes are seen.
    fn texture(&mut self, draw: &Draw<'_>, tex: &PrecomputedTexture) -> glow::Texture {
        let level = &tex.levels[0];
        let view = &level.view;
        let (width, height) = (level.width, level.height);
        // How many levels the sampler can reach: those with the mipmap filter on, within the limits.
        let reach = if tex.filter != 0 { (tex.max_lod >> 4).max(0) as usize + 1 } else { 1 };
        let levels = (0..reach.min(11)).take_while(|&l| tex.levels[l].level as usize == l).count().max(1);
        let palette_entries = match view.format {
            8 => 16,
            9 => 256,
            10 => 16384,
            _ => 0,
        };
        // Seen since the last copy, with the same few bytes: nothing has rewritten it. (A palette's
        // contents are not among those few.)
        // An EFB copy made for this address and read in the format it was made for.
        if let Some(copy) = self.efb_textures.get(&view.base).copied() {
            if Self::probe(draw.ram, view.base, copy.width * copy.height) != copy.probe {
                self.efb_textures.remove(&view.base);
                // Safety: the context is current on this thread.
                unsafe { self.gl.delete_texture(copy.texture) };
                self.shadow.textures = [None; 8];
            } else if copy.width == width && copy.height == height {
                if copy.format == view.format {
                    return copy.texture;
                }
                // An intensity copy read as the indices of a palette (THPS3's shadows).
                if matches!((copy.format, view.format), (0, 8) | (1, 9)) {
                    return self.paletted_copy(draw, copy, view.base, view.format, view.tlut);
                }
            }
        }
        let fast = (view.base, view.format, width, height, levels);
        let probe = if palette_entries == 0 { Self::probe(draw.ram, view.base, width * height) } else { 0 };
        if palette_entries == 0
            && let Some(seen) = self.seen.get(&fast)
            && seen.copies == self.copies
            && seen.probe == probe
        {
            return seen.texture;
        }
        // The bytes are hashed in samples: all of them at every draw would cost more than drawing.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |value: u64| hash = (hash ^ value).wrapping_mul(0x100_0000_01b3);
        let blocks_w = (width + (1 << view.bw_shift) - 1) >> view.bw_shift;
        let blocks_h = (height + (1 << view.bh_shift) - 1) >> view.bh_shift;
        let size = blocks_w * blocks_h * view.block;
        let ram = draw.ram;
        let end = (view.base + size).min(ram.len());
        let step = (size / 256).max(1) & !7;
        let step = step.max(8);
        let mut at = view.base;
        while at + 8 <= end {
            mix(u64::from_be_bytes(ram[at..at + 8].try_into().unwrap()));
            at += step;
        }
        if palette_entries != 0 {
            let offset = ((view.tlut & 1023) as usize) * 512;
            let tlut = draw.gx.tlut();
            for entry in tlut[offset.min(tlut.len())..(offset + palette_entries * 2).min(tlut.len())].chunks_exact(2) {
                mix(u64::from(u16::from_be_bytes([entry[0], entry[1]])));
            }
        }
        let key = TextureKey { base: view.base, format: view.format, width, height, levels, tlut: if palette_entries != 0 { view.tlut } else { 0 }, hash };
        if let Some(&texture) = self.textures.get(&key) {
            self.seen.insert(fast, SeenTexture { texture, copies: self.copies, probe });
            return texture;
        }
        let gl = &self.gl;
        unsafe {
            if self.textures.len() >= 4096 {
                for (_, old) in self.textures.drain() {
                    gl.delete_texture(old);
                }
                self.seen.clear();
                self.shadow.textures = [None; 8];
            }
            let texture = gl.create_texture().expect("texture");
            // A unit of its own, as units 0 to 7 hold the draw's other textures.
            gl.active_texture(glow::TEXTURE0 + UPLOAD_UNIT);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_storage_2d(glow::TEXTURE_2D, levels as i32, glow::RGBA8, width as i32, height as i32);
            for l in 0..levels {
                let level = &tex.levels[l];
                let (w, h) = (level.width, level.height);
                self.decoded.resize(w * h * 4, 0);
                draw.gx.decode_level(&level.view, w, h, ram, &mut self.decoded);
                gl.tex_sub_image_2d(glow::TEXTURE_2D, l as i32, 0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&self.decoded)));
            }
            self.textures_decoded += 1;
            self.textures.insert(key, texture);
            self.seen.insert(fast, SeenTexture { texture, copies: self.copies, probe });
            texture
        }
    }

    fn sampler(&mut self, tex: &PrecomputedTexture, has_mips: bool) -> glow::Sampler {
        let min_filter = match (has_mips && tex.filter != 0, tex.filter, tex.linear_min) {
            (false, _, false) => glow::NEAREST,
            (false, _, true) => glow::LINEAR,
            (true, 1, false) => glow::NEAREST_MIPMAP_NEAREST,
            (true, 1, true) => glow::LINEAR_MIPMAP_NEAREST,
            (true, _, false) => glow::NEAREST_MIPMAP_LINEAR,
            (true, _, true) => glow::LINEAR_MIPMAP_LINEAR,
        };
        let key = SamplerKey {
            wrap_s: wrap_mode(tex.wrap_s),
            wrap_t: wrap_mode(tex.wrap_t),
            min_filter,
            mag_filter: if tex.linear_mag { glow::LINEAR } else { glow::NEAREST },
            min_lod: tex.min_lod,
            max_lod: tex.max_lod,
        };
        let gl = &self.gl;
        *self.samplers.entry(key).or_insert_with(|| unsafe {
            let sampler = gl.create_sampler().expect("sampler");
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_S, key.wrap_s as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_WRAP_T, key.wrap_t as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_MIN_FILTER, key.min_filter as i32);
            gl.sampler_parameter_i32(sampler, glow::TEXTURE_MAG_FILTER, key.mag_filter as i32);
            gl.sampler_parameter_f32(sampler, glow::TEXTURE_MIN_LOD, key.min_lod as f32 / 16.0);
            gl.sampler_parameter_f32(sampler, glow::TEXTURE_MAX_LOD, key.max_lod as f32 / 16.0);
            sampler
        })
    }

    fn uniforms(ctx: &RenderContext, draw: &Draw<'_>, sizes: &[[f32; 2]; 8]) -> Uniforms {
        let gx = draw.gx;
        let bp = &gx.bp;
        let (regs, _) = gx.tev_registers();
        let mut k = [[0; 4]; 16];
        for (i, stage) in ctx.stages[..=ctx.num_stages].iter().enumerate() {
            k[i] = [stage.kc[0], stage.kc[1], stage.kc[2], stage.ka];
        }
        let mut ind_e = [[0; 2]; 9];
        let mut ind_scale = [0; 3];
        for matrix in 1..=3usize {
            let words = [bp[3 + matrix * 3], bp[4 + matrix * 3], bp[5 + matrix * 3]];
            for column in 0..3 {
                let element = |row: u32| ((words[column] >> (row * 11)) as i32) << 21 >> 21;
                ind_e[(matrix - 1) * 3 + column] = [element(0), element(1)];
            }
            ind_scale[matrix - 1] = (((words[0] >> 22) & 3) | ((words[1] >> 22) & 3) << 2 | ((words[2] >> 22) & 1) << 4) as i32;
        }
        let float = |word: u32| f32::from_bits((word >> 19 & 1) << 31 | (word >> 11 & 255) << 23 | (word & 0x7ff) << 12);
        let control = bp[0xf1];
        let (mut a, mut c) = (float(bp[0xee]), float(control));
        if (bp[0xee] >> 11) & 255 == 255 && (control >> 11) & 255 == 255 {
            a = 0.0;
            c = if (bp[0xee] >> 19) & 1 == 0 && (control >> 19) & 1 == 0 { f32::NEG_INFINITY } else { f32::INFINITY };
        }
        let range = bp[0xe8];
        let mut fog_k = [0.0; 10];
        for (i, value) in fog_k.iter_mut().enumerate() {
            let word = bp[0xe9 + i / 2];
            *value = (if i % 2 == 1 { word & 0xfff } else { (word >> 12) & 0xfff }) as f32 / 256.0 * 4.0;
        }
        Uniforms {
            regs: *regs,
            k,
            coord: ctx.coord_sizes,
            size: *sizes,
            bias: std::array::from_fn(|unit| ctx.textures[unit].bias as f32 / 16.0),
            alpha_ref: [ctx.alpha_ref0 as i32, ctx.alpha_ref1 as i32],
            const_alpha: ctx.const_alpha.unwrap_or(0) as i32,
            ind_e,
            ind_scale,
            fog: [a, c],
            fog_z: [bp[0xef] as i32, (bp[0xf0] & 31) as i32],
            fog_color: [(bp[0xf2] >> 16 & 255) as i32, (bp[0xf2] >> 8 & 255) as i32, (bp[0xf2] & 255) as i32],
            fog_range: [(range & 1023) as f32 - 342.0, f32::from_bits(gx.xf[0x101a]), 0.0],
            fog_k,
            z_bias: (bp[0xf4] & 0xff_ffff) as i32,
            isize: std::array::from_fn(|u| [ctx.textures[u].levels[0].width as i32, ctx.textures[u].levels[0].height as i32]),
            wrap: std::array::from_fn(|u| [ctx.textures[u].wrap_s as i32, ctx.textures[u].wrap_t as i32]),
            linear: std::array::from_fn(|u| i32::from(ctx.textures[u].linear_mag)),
        }
    }

    unsafe fn upload_uniforms(gl: &glow::Context, program: &mut Program, new: Uniforms) {
        let old = program.uniforms.as_ref();
        let l = &program.locations;
        unsafe {
            macro_rules! changed {
                ($field:ident) => {
                    old.is_none_or(|old| old.$field != new.$field)
                };
            }
            if changed!(regs) {
                gl.uniform_4_i32_slice(l.regs.as_ref(), new.regs.as_flattened());
            }
            if changed!(k) {
                gl.uniform_4_i32_slice(l.k.as_ref(), new.k.as_flattened());
            }
            if changed!(coord) {
                gl.uniform_2_f32_slice(l.coord.as_ref(), new.coord.as_flattened());
            }
            if changed!(size) {
                gl.uniform_2_f32_slice(l.size.as_ref(), new.size.as_flattened());
            }
            if changed!(bias) {
                gl.uniform_1_f32_slice(l.bias.as_ref(), &new.bias);
            }
            if changed!(alpha_ref) {
                gl.uniform_2_i32(l.alpha_ref.as_ref(), new.alpha_ref[0], new.alpha_ref[1]);
            }
            if changed!(const_alpha) {
                gl.uniform_1_i32(l.const_alpha.as_ref(), new.const_alpha);
            }
            if changed!(ind_e) {
                gl.uniform_2_i32_slice(l.ind_e.as_ref(), new.ind_e.as_flattened());
            }
            if changed!(ind_scale) {
                gl.uniform_1_i32_slice(l.ind_scale.as_ref(), &new.ind_scale);
            }
            if changed!(fog) {
                gl.uniform_2_f32(l.fog.as_ref(), new.fog[0], new.fog[1]);
            }
            if changed!(fog_z) {
                gl.uniform_2_i32(l.fog_z.as_ref(), new.fog_z[0], new.fog_z[1]);
            }
            if changed!(fog_color) {
                gl.uniform_3_i32(l.fog_color.as_ref(), new.fog_color[0], new.fog_color[1], new.fog_color[2]);
            }
            if changed!(fog_range) {
                gl.uniform_3_f32(l.fog_range.as_ref(), new.fog_range[0], new.fog_range[1], new.fog_range[2]);
            }
            if changed!(fog_k) {
                gl.uniform_1_f32_slice(l.fog_k.as_ref(), &new.fog_k);
            }
            if changed!(z_bias) {
                gl.uniform_1_i32(l.z_bias.as_ref(), new.z_bias);
            }
            if changed!(isize) {
                gl.uniform_2_i32_slice(l.isize.as_ref(), new.isize.as_flattened());
            }
            if changed!(wrap) {
                gl.uniform_2_i32_slice(l.wrap.as_ref(), new.wrap.as_flattened());
            }
            if changed!(linear) {
                gl.uniform_1_i32_slice(l.linear.as_ref(), &new.linear);
            }
        }
        program.uniforms = Some(new);
    }

    /// Sets the fixed-function state a draw needs (what is not in the shader).
    unsafe fn fixed_state(&mut self, ctx: &RenderContext) {
        let gl = &self.gl;
        let shadow = &mut self.shadow;
        unsafe {
            let depth_on = ctx.early_depth_test || ctx.late_depth_test;
            let depth = (depth_on, depth_function(ctx.depth_func), ctx.early_depth_update || ctx.late_depth_update);
            if shadow.depth != Some(depth) {
                if depth.0 {
                    gl.enable(glow::DEPTH_TEST);
                } else {
                    gl.disable(glow::DEPTH_TEST);
                }
                gl.depth_func(depth.1);
                gl.depth_mask(depth.2);
                shadow.depth = Some(depth);
            }
            let blend = match ctx.blend_op {
                BlendOp::Blend { subtract: true, .. } => (true, glow::ONE, glow::ONE, glow::FUNC_REVERSE_SUBTRACT),
                BlendOp::Blend { src_fn, dst_fn, .. } => {
                    let dual = shader::dual_source(ctx);
                    (true, factor(src_fn, true, dual), factor(dst_fn, false, dual), glow::FUNC_ADD)
                }
                _ => (false, glow::ONE, glow::ZERO, glow::FUNC_ADD),
            };
            if shadow.blend != Some(blend) {
                if blend.0 {
                    gl.enable(glow::BLEND);
                } else {
                    gl.disable(glow::BLEND);
                }
                gl.blend_func_separate(blend.1, blend.2, blend.1, blend.2);
                gl.blend_equation(blend.3);
                shadow.blend = Some(blend);
            }
            let mask = (ctx.write_color, ctx.write_alpha);
            if shadow.mask != Some(mask) {
                gl.color_mask(mask.0, mask.0, mask.0, mask.1);
                shadow.mask = Some(mask);
            }
            let (left, top, right, bottom) = ctx.scissor;
            let (left, top) = (left.max(0), top.max(0));
            let scissor = (left, top, (right + 1 - left).max(0), (bottom + 1 - top).max(0));
            if shadow.scissor != Some(scissor) {
                gl.scissor(scissor.0, scissor.1, scissor.2, scissor.3);
                shadow.scissor = Some(scissor);
            }
        }
    }

    /// Back to drawing into the EFB with the stream, after something else used the context.
    unsafe fn rebind(&mut self) {
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.efb));
            gl.bind_vertex_array(Some(self.stream_vao));
            gl.viewport(0, 0, WIDTH as i32, HEIGHT as i32);
        }
        self.shadow = Shadow::default();
    }

    /// Every piece of fixed-function state back to what a full-EFB operation expects.
    unsafe fn unmasked(&mut self, rect: EfbRect) {
        let gl = &self.gl;
        unsafe {
            gl.scissor(rect.x as i32, rect.y as i32, rect.width as i32, rect.height as i32);
            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
        }
        self.shadow.scissor = None;
        self.shadow.mask = None;
        self.shadow.depth = None;
    }

    fn read_depth(&mut self, rect: EfbRect, out: &mut dyn FnMut(usize, usize, u32)) {
        let started = std::time::Instant::now();
        self.read_depth_inner(rect, out);
        self.t[3] += started.elapsed().as_secs_f64();
    }

    fn read_depth_inner(&mut self, rect: EfbRect, out: &mut dyn FnMut(usize, usize, u32)) {
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.depth_target));
            gl.bind_vertex_array(Some(self.depth_vao));
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.color_mask(true, true, true, true);
            gl.scissor(rect.x as i32, rect.y as i32, rect.width as i32, rect.height as i32);
            gl.use_program(Some(self.depth_program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_sampler(0, None);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.depth));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.read_pixels(rect.x as i32, rect.y as i32, rect.width as i32, rect.height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut self.readback)));
        }
        for row in 0..rect.height {
            for column in 0..rect.width {
                let at = (row * rect.width + column) * 4;
                let p = &self.readback[at..at + 4];
                out(rect.x + column, rect.y + row, u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2]));
            }
        }
        unsafe { self.rebind() };
    }
}

impl Drop for GlRenderer {
    fn drop(&mut self) {
        if std::env::var_os("GL_STATS").is_some() {
            eprintln!("gl.stats draws={} programs={} textures={} time draw {:.2}s tex {:.2}s read {:.2}s depth {:.2}s clear {:.2}s", self.draws, self.programs_built, self.textures_decoded, self.t[0], self.t[1], self.t[2], self.t[3], self.t[4]);
        }
    }
}

impl Renderer for GlRenderer {
    fn framebuffer_fetch(&self) -> bool { self.framebuffer_fetch }

    fn draw(&mut self, draw: &Draw<'_>) {
        let started = std::time::Instant::now();
        self.draw_inner(draw);
        self.t[0] += started.elapsed().as_secs_f64();
    }

    fn clear(&mut self, rect: EfbRect, color: u32, alpha: u8, depth: u32) {
        self.flush_draws();
        self.last_context = u64::MAX;
        let started = std::time::Instant::now();
        self.clear_inner(rect, color, alpha, depth);
        self.t[4] += started.elapsed().as_secs_f64();
    }

    fn copy_to_xfb(&mut self, copy: &XfbCopy, ram: &mut [u8]) -> bool {
        self.flush_draws();
        self.last_context = u64::MAX;
        self.copies += 1;
        let started = std::time::Instant::now();
        let made = self.copy_xfb(copy, ram);
        self.t[2] += started.elapsed().as_secs_f64();
        made
    }

    fn copy_to_texture(&mut self, copy: &TextureCopy, ram: &[u8]) -> bool {
        // CPU logic draws must be able to sample every texture from RAM.
        if !self.framebuffer_fetch {
            return false;
        }
        self.flush_draws();
        self.last_context = u64::MAX;
        self.copies += 1;
        let started = std::time::Instant::now();
        let made = self.copy_efb(copy, ram);
        self.t[2] += started.elapsed().as_secs_f64();
        made
    }

    fn read_efb(&mut self, rect: EfbRect, pixels: &mut [u32], alpha: &mut [u8], depth: Option<&mut [u32]>) {
        self.flush_draws();
        self.last_context = u64::MAX;
        self.copies += 1;
        let started = std::time::Instant::now();
        self.read_efb_inner(rect, pixels, alpha, depth);
        self.t[2] += started.elapsed().as_secs_f64();
    }

    fn write_efb(&mut self, pixels: &[u32], alpha: &[u8], depth: &[u32]) {
        self.flush_draws();
        self.last_context = u64::MAX;
        // Loading a different timeline invalidates every address-based shortcut.
        self.seen.clear();
        self.shadow.textures = [None; 8];
        for (_, copy) in self.efb_textures.drain() {
            unsafe { self.gl.delete_texture(copy.texture) };
        }
        for (_, copy) in self.paletted.drain() {
            unsafe { self.gl.delete_texture(copy.texture) };
        }
        self.write_efb_inner(pixels, alpha, depth);
    }

    fn peek(&mut self, x: usize, y: usize, depth: bool) -> u32 {
        self.flush_draws();
        self.last_context = u64::MAX;
        self.peek_inner(x, y, depth)
    }

    fn poke(&mut self, x: usize, y: usize, depth: bool, value: u32) {
        self.flush_draws();
        self.last_context = u64::MAX;
        self.poke_inner(x, y, depth, value);
    }

    fn begin_frame(&mut self) {
        self.flush_draws();
        self.last_context = u64::MAX;
        unsafe {
            self.gl.get_parameter_i32_slice(glow::VIEWPORT, &mut self.host_viewport);
            self.rebind();
            self.gl.enable(glow::SCISSOR_TEST);
        }
    }

    fn end_frame(&mut self) {
        self.flush_draws();
        self.last_context = u64::MAX;
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            let [x, y, width, height] = self.host_viewport;
            gl.viewport(x, y, width, height);
            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.use_program(None);
            for unit in 0..=UPLOAD_UNIT {
                gl.active_texture(glow::TEXTURE0 + unit);
                gl.bind_texture(glow::TEXTURE_2D, None);
                gl.bind_sampler(unit, None);
            }
            gl.active_texture(glow::TEXTURE0);
            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
            gl.blend_equation(glow::FUNC_ADD);
        }
    }
}

impl GlRenderer {
    fn draw_inner(&mut self, draw: &Draw<'_>) {
        let ctx = draw.context;
        // The texture maps the stages and the indirect stages read. First of all, as making one can
        // take a pass of its own (a copy read through a palette).
        let mut maps = [false; 8];
        for stage in &ctx.stages[..=ctx.num_stages] {
            if stage.tex_enabled {
                maps[stage.map & 7] = true;
            }
        }
        for desc in &ctx.indirect_descs[..ctx.indirect_count] {
            maps[desc.1 & 7] = true;
        }
        let mut textures = [None; 8];
        let started = std::time::Instant::now();
        for unit in 0..8 {
            if maps[unit] && ctx.textures[unit].enabled {
                textures[unit] = Some(self.texture(draw, &ctx.textures[unit]));
            }
        }
        self.t[1] += started.elapsed().as_secs_f64();
        let same_context = draw.context_id == self.last_context;
        if !same_context {
            self.flush_draws();
        }
        let index = if same_context {
            self.last_program
        } else {
            let key = ShaderKey::new(ctx, draw.gx);
            match self.program(key) {
                Ok(index) => index,
                Err(error) => panic!("GX shader: {error}"),
            }
        };
        self.last_context = draw.context_id;
        self.last_program = index;
        unsafe {
            if self.shadow.program != Some(index) {
                self.gl.use_program(Some(self.programs[index].program));
                self.shadow.program = Some(index);
            }
            let mut sizes = [[1.0f32; 2]; 8];
            for unit in 0..8 {
                let Some(texture) = textures[unit] else { continue };
                let tex = &ctx.textures[unit];
                sizes[unit] = [tex.levels[0].width as f32, tex.levels[0].height as f32];
                if self.shadow.textures[unit] != Some(texture) {
                    self.flush_draws();
                    self.gl.active_texture(glow::TEXTURE0 + unit as u32);
                    self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    self.shadow.textures[unit] = Some(texture);
                }
                let has_mips = tex.filter != 0 && tex.levels[1].level == 1 && tex.max_lod >= 16;
                let sampler = self.sampler(tex, has_mips);
                if self.shadow.samplers[unit] != Some(sampler) {
                    self.flush_draws();
                    self.gl.bind_sampler(unit as u32, Some(sampler));
                    self.shadow.samplers[unit] = Some(sampler);
                }
            }
            if !same_context {
                let uniforms = Self::uniforms(ctx, draw, &sizes);
                let program = &mut self.programs[index];
                if program.uniforms.as_ref() != Some(&uniforms) {
                    Self::upload_uniforms(&self.gl, program, uniforms);
                }
                self.fixed_state(ctx);
            }

            // The vertices, straight into the stream.
            let vertices = draw.triangles.len() * 3;
            if vertices == 0 {
                return;
            }
            if self.cursor + vertices > STREAM_VERTICES {
                self.flush_draws();
                self.gl.finish();
                self.cursor = 0;
            }
            let first = self.cursor;
            write_vertices(self.stream.add(first * FLOATS), draw.triangles);
            if self.pending.1 != 0 && self.pending.0 + self.pending.1 == first {
                self.pending.1 += vertices;
            } else {
                self.flush_draws();
                self.pending = (first, vertices);
            }
            self.cursor += vertices;
            self.draws += 1;
        }
    }

    fn clear_inner(&mut self, rect: EfbRect, color: u32, alpha: u8, depth: u32) {
        unsafe {
            self.unmasked(rect);
            let gl = &self.gl;
            gl.clear_color(
                (color >> 16 & 255) as f32 / 255.0,
                (color >> 8 & 255) as f32 / 255.0,
                (color & 255) as f32 / 255.0,
                f32::from(alpha) / 255.0,
            );
            gl.clear_depth_f32(depth as f32 / 16_777_215.0);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
        }
    }

    fn read_efb_inner(&mut self, rect: EfbRect, pixels: &mut [u32], alpha: &mut [u8], depth: Option<&mut [u32]>) {
        unsafe {
            self.gl.read_pixels(
                rect.x as i32,
                rect.y as i32,
                rect.width as i32,
                rect.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut self.readback)),
            );
        }
        for row in 0..rect.height {
            let start = (rect.y + row) * WIDTH + rect.x;
            for column in 0..rect.width {
                let at = (row * rect.width + column) * 4;
                let p = &self.readback[at..at + 4];
                pixels[start + column] = u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2]);
                alpha[start + column] = p[3];
            }
        }
        if let Some(depth) = depth {
            self.read_depth(rect, &mut |x, y, z| depth[y * WIDTH + x] = z);
        }
    }

    fn write_efb_inner(&mut self, pixels: &[u32], alpha: &[u8], depth: &[u32]) {
        let mut rgba = Vec::with_capacity(WIDTH * HEIGHT * 4);
        for (p, a) in pixels.iter().zip(alpha) {
            rgba.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, *a]);
        }
        let mut depths = Vec::with_capacity(WIDTH * HEIGHT * 4);
        for z in depth {
            depths.extend_from_slice(&[(z >> 16) as u8, (z >> 8) as u8, *z as u8, 255]);
        }
        unsafe {
            let gl = &self.gl;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color));
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, WIDTH as i32, HEIGHT as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&rgba)));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.depth_color));
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, WIDTH as i32, HEIGHT as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&depths)));
            // The depth, written by a full-screen triangle from those bytes.
            let vs = gl.create_shader(glow::VERTEX_SHADER).unwrap();
            gl.shader_source(vs, "#version 310 es\nvoid main() { vec2 p = vec2(float((gl_VertexID & 1) * 4) - 1.0, float((gl_VertexID & 2) * 2) - 1.0); gl_Position = vec4(p, 0.0, 1.0); }\n");
            gl.compile_shader(vs);
            let fs = gl.create_shader(glow::FRAGMENT_SHADER).unwrap();
            gl.shader_source(fs, "#version 310 es\nprecision highp float;\nlayout(binding = 0) uniform highp sampler2D u;\nlayout(location = 0) out vec4 o;\nvoid main() { vec4 t = texelFetch(u, ivec2(gl_FragCoord.xy), 0); gl_FragDepth = dot(t.rgb, vec3(65536.0, 256.0, 1.0)) * 255.0 / 16777215.0; o = vec4(0.0); }\n");
            gl.compile_shader(fs);
            let program = gl.create_program().unwrap();
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.link_program(program);
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(self.depth_vao));
            gl.disable(glow::BLEND);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::ALWAYS);
            gl.depth_mask(true);
            gl.color_mask(false, false, false, false);
            gl.scissor(0, 0, WIDTH as i32, HEIGHT as i32);
            gl.bind_sampler(0, None);
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.delete_program(program);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            self.rebind();
        }
    }

    fn peek_inner(&mut self, x: usize, y: usize, depth: bool) -> u32 {
        if depth {
            let mut value = 0;
            self.read_depth(EfbRect { x, y, width: 1, height: 1 }, &mut |_, _, z| value = z);
            return value;
        }
        let mut p = [0u8; 4];
        unsafe {
            self.gl.read_pixels(x as i32, y as i32, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut p)));
        }
        u32::from(p[3]) << 24 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2])
    }

    fn poke_inner(&mut self, x: usize, y: usize, depth: bool, value: u32) {
        let rect = EfbRect { x, y, width: 1, height: 1 };
        unsafe {
            self.unmasked(rect);
            let gl = &self.gl;
            if depth {
                gl.clear_depth_f32(value as f32 / 16_777_215.0);
                gl.clear(glow::DEPTH_BUFFER_BIT);
            } else {
                gl.clear_color((value >> 16 & 255) as f32 / 255.0, (value >> 8 & 255) as f32 / 255.0, (value & 255) as f32 / 255.0, (value >> 24) as f32 / 255.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
        }
    }
}
