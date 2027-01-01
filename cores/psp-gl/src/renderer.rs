//! The GE's clear-mode sprite fills drawn by the board's GPU (docs/psp.md, the GPU path).
//!
//! The framebuffer is the GE's own, sized from its registers: RGBA8 colours and 16-bit
//! depths on textures of an off-screen framebuffer, every clear-mode sprite one solid
//! rectangle at the depth whose 16 bits the clear would have stored. The pixels join
//! memory through `Renderer::take`, when the machine reads what was drawn again.

use crate::context::{self, Kind};
use glow::HasContext;
use psp::ge::{Renderer, SpriteDraw, Surface, TextureImage};
use std::sync::Arc;
use std::error::Error;

/// The rows a surface can have: the GE's region counts 10-bit rows, so no draw leaves
/// them, and one height serves every surface.
const HEIGHT: i32 = 1024;

/// The staging textures for the index lists: one unsigned short per pixel of the draw.
const INDICES: (u32, u32, u32) = (glow::R16UI, glow::RED_INTEGER, glow::UNSIGNED_SHORT);

/// The staging textures for pixels: the blend's destination, one RGBA byte four per
/// pixel of the draw.
const PIXELS: (u32, u32, u32) = (glow::RGBA8UI, glow::RGBA_INTEGER, glow::UNSIGNED_BYTE);

/// The rectangle's four corners, one per vertex of a strip, and the depth to store.
const VERTEX: &str = "#version 300 es
layout(location = 0) in vec4 rect;
uniform float u_depth;
void main() {
    vec2 corner[4] = vec2[4](vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 1.0));
    gl_Position = vec4(mix(rect.xy, rect.zw, corner[gl_VertexID]), u_depth * 2.0 - 1.0, 1.0);
}
";

/// The clear's one colour: which channels of it land is the write masks' choice, not
/// the shader's.
const FRAGMENT: &str = "#version 300 es
precision mediump float;
uniform vec4 u_color;
out vec4 o;
void main() {
    o = u_color;
}
";

/// The textured sprite, the GE's arithmetic in unsigned integers: the texel is fetched
/// by the very index the rows worked out (columns and rows of the draw, told as small
/// textures), the combine runs over the vertex colour exactly as `Texture::combine`,
/// and a blend reads its destination from the memory the device handed over - none of
/// it is left to the sampler's filtering or blending, so no rounding can drift.
const SPRITE_FRAGMENT: &str = "#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;
uniform usampler2D u_tex;
uniform usampler2D u_cols;
uniform usampler2D u_rows;
uniform usampler2D u_dest;
uniform ivec4 u_rect;
uniform uvec4 u_color;
uniform uint u_mode;
uniform uvec4 u_constant;
uniform uint u_blend;
uniform uvec3 u_fixed;
out vec4 o;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    int x = p.x;
    int y = 1024 - 1 - p.y;
    uint ix = texelFetch(u_cols, ivec2(x - u_rect.x, 0), 0).r;
    uint iy = texelFetch(u_rows, ivec2(y - u_rect.y, 0), 0).r;
    uvec4 t = texelFetch(u_tex, ivec2(int(ix), int(iy)), 0);
    uvec4 f = u_color;
    uint fn = u_mode & 7u;
    bool alpha = (u_mode & 0x100u) != 0u;
    uvec3 m;
    if (fn == 0u) {
        m = f.rgb * t.rgb / 255u;
    } else if (fn == 1u && alpha) {
        m = (f.rgb * (255u - t.a) + t.rgb * t.a) / 255u;
    } else if (fn == 1u || fn == 3u) {
        m = t.rgb;
    } else if (fn == 2u) {
        m = (f.rgb * (255u - t.rgb) + u_constant.rgb * t.rgb) / 255u;
    } else {
        m = min(f.rgb + t.rgb, uvec3(255u));
    }
    if ((u_mode & 0x10000u) != 0u) {
        m = min(m * 2u, uvec3(255u));
    }
    uint a = f.a;
    if (alpha) {
        a = fn == 1u ? f.a : (fn == 3u ? t.a : f.a * t.a / 255u);
    }
    if (u_blend != 0u) {
        uvec4 d = texelFetch(u_dest, ivec2(x - u_rect.x, y - u_rect.y), 0);
        uvec3 df = u_blend == 1u ? uvec3(255u - a) : u_fixed;
        m = min((m * a) / 255u + (d.rgb * df) / 255u, uvec3(255u));
    }
    o = vec4(float(m.r), float(m.g), float(m.b), 1.0) / 255.0;
}
";

/// Rows read bottom-up into top-down, in place.
fn flip_rows(rows: &mut [u8], row: usize, height: usize) {
    for y in 0..height / 2 {
        let (head, tail) = rows.split_at_mut((height - 1 - y) * row);
        tail[..row].swap_with_slice(&mut head[y * row..][..row]);
    }
}

pub(crate) unsafe fn link(gl: &glow::Context, vertex: &str, fragment: &str) -> Result<glow::Program, Box<dyn Error>> {
    unsafe {
        let program = gl.create_program().map_err(|error| format!("{error:?}"))?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(kind).map_err(|error| format!("{error:?}"))?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader).into());
            }
            gl.attach_shader(program, shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program).into());
        }
        Ok(program)
    }
}

/// The texture of the draws' texels, indices and destinations, kept between them: the
/// decoded one is re-uploaded only when the device hands a new one over, and the index
/// textures keep the biggest size any draw has asked for.
struct Staging {
    texture: glow::Texture,
    /// The decoded image uploaded into it, kept so its address stays unique and its
    /// bytes live until the next upload.
    image: Option<Arc<TextureImage>>,
    columns: glow::Texture,
    rows: glow::Texture,
    dest: glow::Texture,
    /// Columns and rows the two index textures hold room for, and the room the
    /// destination texture holds for a blend's rectangle.
    wide: i32,
    tall: i32,
    dest_wide: i32,
    dest_tall: i32,
}

pub struct GlRenderer {
    gl: glow::Context,
    clear_program: glow::Program,
    sprite_program: glow::Program,
    color: Option<glow::UniformLocation>,
    depth: Option<glow::UniformLocation>,
    rect: Option<glow::UniformLocation>,
    sprite_color: Option<glow::UniformLocation>,
    mode: Option<glow::UniformLocation>,
    constant: Option<glow::UniformLocation>,
    blend: Option<glow::UniformLocation>,
    fixed: Option<glow::UniformLocation>,
    /// The sprite program's own `u_depth`: uniform locations belong to one program, and
    /// the sprite draws keep the depths where the clears left them.
    sprite_depth: Option<glow::UniformLocation>,
    framebuffer: glow::Framebuffer,
    color_texture: glow::Texture,
    depth_texture: glow::Texture,
    staging: Staging,
    /// The surface the framebuffer holds, and its width in pixels: the GE's frame
    /// buffer's stride as a row of 32-bit pixels.
    surface: Option<Surface>,
    width: i32,
}

// Only ever used on the machine's thread, which owns the context.
unsafe impl Send for GlRenderer {}

impl Staging {
    /// The four staging textures. Integer textures must be sampled by nearest, and the
    /// default filters are not: completeness asks it of them explicitly.
    fn new(gl: &glow::Context) -> Result<Staging, Box<dyn Error>> {
        unsafe {
            let texture = gl.create_texture().map_err(|error| format!("{error:?}"))?;
            let columns = gl.create_texture().map_err(|error| format!("{error:?}"))?;
            let rows = gl.create_texture().map_err(|error| format!("{error:?}"))?;
            let dest = gl.create_texture().map_err(|error| format!("{error:?}"))?;
            for (object, internal, format, kind) in [
                (texture, glow::RGBA8UI, glow::RGBA_INTEGER, glow::UNSIGNED_BYTE),
                (columns, glow::R16UI, glow::RED_INTEGER, glow::UNSIGNED_SHORT),
                (rows, glow::R16UI, glow::RED_INTEGER, glow::UNSIGNED_SHORT),
                (dest, glow::RGBA8UI, glow::RGBA_INTEGER, glow::UNSIGNED_BYTE),
            ] {
                gl.bind_texture(glow::TEXTURE_2D, Some(object));
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    internal as i32,
                    1,
                    1,
                    0,
                    format,
                    kind,
                    glow::PixelUnpackData::Slice(None),
                );
            }
            Ok(Staging {
                texture,
                image: None,
                columns,
                rows,
                dest,
                wide: 1,
                tall: 1,
                dest_wide: 1,
                dest_tall: 1,
            })
        }
    }

    /// The index textures of a draw of `columns` columns and `rows` rows, reallocated
    /// when a wider or taller one comes along.
    fn indices(&mut self, gl: &glow::Context, columns: &[u16], rows: &[u16]) {
        unsafe {
            if self.wide < columns.len() as i32 {
                self.wide = columns.len() as i32;
                gl.bind_texture(glow::TEXTURE_2D, Some(self.columns));
                self.upload(gl, INDICES, self.wide, 1, None);
            }
            if self.tall < rows.len() as i32 {
                self.tall = rows.len() as i32;
                gl.bind_texture(glow::TEXTURE_2D, Some(self.rows));
                self.upload(gl, INDICES, self.tall, 1, None);
            }
            gl.bind_texture(glow::TEXTURE_2D, Some(self.columns));
            let bytes = bytemuck(columns);
            self.upload(gl, INDICES, columns.len() as i32, 1, Some(&bytes));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.rows));
            let bytes = bytemuck(rows);
            self.upload(gl, INDICES, rows.len() as i32, 1, Some(&bytes));
        }
    }

    /// One `glTex[Sub]Image2D`: a whole reallocation when the data is None, a fill of
    /// the room already there when it is Some.
    unsafe fn upload(
        &self,
        gl: &glow::Context,
        types: (u32, u32, u32),
        width: i32,
        height: i32,
        data: Option<&[u8]>,
    ) {
        let (internal, format, kind) = types;
        unsafe {
            match data {
                None => gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    internal as i32,
                    width,
                    height,
                    0,
                    format,
                    kind,
                    glow::PixelUnpackData::Slice(None),
                ),
                Some(bytes) => gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    width,
                    height,
                    format,
                    kind,
                    glow::PixelUnpackData::Slice(Some(bytes)),
                ),
            }
        }
    }

    /// A decoded texture, uploaded when it is not the one already in the staging.
    fn image(&mut self, gl: &glow::Context, image: &Arc<TextureImage>) {
        if self
            .image
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(held, image))
        {
            return;
        }
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8UI as i32,
                image.width as i32,
                image.height as i32,
                0,
                glow::RGBA_INTEGER,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&image.rgba)),
            );
            self.image = Some(Arc::clone(image));
        }
    }

    /// The destination of a blend, as a texture of its own rows. Like the index ones it
    /// keeps the biggest room any draw asked for and is only filled again: a blend every
    /// sprite does would otherwise reallocate the texture every draw, and that - not the
    /// draw - is what a driver charges for it.
    fn destination(&mut self, gl: &glow::Context, width: i32, height: i32, bytes: &[u8]) {
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(self.dest));
            if self.dest_wide < width || self.dest_tall < height {
                self.dest_wide = self.dest_wide.max(width);
                self.dest_tall = self.dest_tall.max(height);
                self.upload(gl, PIXELS, self.dest_wide, self.dest_tall, None);
            }
            self.upload(gl, PIXELS, width, height, Some(bytes));
        }
    }
}

/// The bytes of 16-bit indices, in the little-endian order both the board and the GE use.
fn bytemuck(indices: &[u16]) -> Vec<u8> {
    let mut bytes = vec![0u8; indices.len() * 2];
    for (pair, value) in bytes.chunks_exact_mut(2).zip(indices) {
        pair.copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

impl GlRenderer {
    /// A renderer on the board's GPU, its context opened as `Kind` says. From here the
    /// context is current on this thread for good, as `context` promises - which is how
    /// the GE uses its renderer too.
    pub fn open(kind: Kind) -> Result<Self, Box<dyn Error>> {
        // Safety: as `context::open` requires, no other context owns this thread.
        let context = unsafe { context::open(kind)? };
        let gl = context.gl;
        unsafe {
            let clear_program = link(&gl, VERTEX, FRAGMENT)?;
            let sprite_program = link(&gl, VERTEX, SPRITE_FRAGMENT)?;
            // An empty vertex array: the rectangle reaches the shader as attribute 0's
            // own value, its corners told from the vertex's index.
            let vertex_array = gl.create_vertex_array().map_err(|error| format!("{error:?}"))?;
            gl.bind_vertex_array(Some(vertex_array));
            // Depth writes on a passing test that always passes: some drivers leave the
            // depth buffer alone while DEPTH_TEST is off.
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::ALWAYS);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::CULL_FACE);
            gl.disable(glow::DITHER);
            // Read rows are pixel-packed as they come, odd widths included.
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let staging = Staging::new(&gl)?;
            gl.use_program(Some(sprite_program));
            let uniform = |name: &str| gl.get_uniform_location(sprite_program, name);
            // The samplers see one texture unit each, for the life of the program.
            for (name, unit) in [("u_tex", 0), ("u_cols", 1), ("u_rows", 2), ("u_dest", 3)] {
                if let Some(location) = uniform(name) {
                    gl.uniform_1_i32(Some(&location), unit);
                }
            }
            let (rect, sprite_color, mode, constant, blend, fixed, sprite_depth) = (
                uniform("u_rect"),
                uniform("u_color"),
                uniform("u_mode"),
                uniform("u_constant"),
                uniform("u_blend"),
                uniform("u_fixed"),
                uniform("u_depth"),
            );
            gl.use_program(Some(clear_program));
            Ok(GlRenderer {
                color: gl.get_uniform_location(clear_program, "u_color"),
                depth: gl.get_uniform_location(clear_program, "u_depth"),
                rect,
                sprite_color,
                mode,
                constant,
                blend,
                fixed,
                sprite_depth,
                framebuffer: gl.create_framebuffer().map_err(|error| format!("{error:?}"))?,
                color_texture: gl.create_texture().map_err(|error| format!("{error:?}"))?,
                depth_texture: gl.create_texture().map_err(|error| format!("{error:?}"))?,
                staging,
                gl,
                clear_program,
                sprite_program,
                surface: None,
                width: 1,
            })
        }
    }

    /// The framebuffer of this surface, bound for the draw or read that follows, and
    /// (re)allocated when the GE moved the surface somewhere of another size.
    fn use_surface(&mut self, surface: Surface) {
        let width = (surface.stride / 4).max(1) as i32;
        let gl = &self.gl;
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.framebuffer));
            if self.surface == Some(surface) && width == self.width {
                return;
            }
            gl.viewport(0, 0, width, HEIGHT);
            self.surface = Some(surface);
            self.width = width;
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color_texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                width,
                HEIGHT,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.color_texture),
                0,
            );
            gl.bind_texture(glow::TEXTURE_2D, Some(self.depth_texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::DEPTH_COMPONENT16 as i32,
                width,
                HEIGHT,
                0,
                glow::DEPTH_COMPONENT,
                glow::UNSIGNED_SHORT,
                glow::PixelUnpackData::Slice(None),
            );
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::DEPTH_ATTACHMENT,
                glow::TEXTURE_2D,
                Some(self.depth_texture),
                0,
            );
            assert_eq!(
                gl.check_framebuffer_status(glow::FRAMEBUFFER),
                glow::FRAMEBUFFER_COMPLETE,
                "the GE's framebuffer of {width}x{HEIGHT} is not complete"
            );
        }
    }
}

impl Renderer for GlRenderer {
    fn clear(
        &mut self,
        surface: Surface,
        rect: [i32; 4],
        color: [u8; 4],
        channels: u32,
        depth: u16,
    ) {
        self.use_surface(surface);
        let [left, top, right, bottom] = rect;
        let gl = &self.gl;
        unsafe {
            gl.use_program(Some(self.clear_program));
            // Normalized device coordinates with GL's rows from below; the rectangle's
            // edges fall on pixel borders, and a sample is a pixel's centre, so every
            // pixel of the rectangle is covered whole and none outside it is.
            let x = |x: i32| x as f32 * 2.0 / self.width as f32 - 1.0;
            let y = |y: i32| 1.0 - y as f32 * 2.0 / HEIGHT as f32;
            gl.vertex_attrib_4_f32(0, x(left), y(bottom), x(right), y(top));
            gl.uniform_4_f32(
                self.color.as_ref(),
                f32::from(color[0]) / 255.0,
                f32::from(color[1]) / 255.0,
                f32::from(color[2]) / 255.0,
                f32::from(color[3]) / 255.0,
            );
            // GL's depth range is [0, 1], the stored depth 16-bit: the value lands on
            // the multiple of 1/65535 the fixed-point store rounds back to exactly.
            gl.uniform_1_f32(self.depth.as_ref(), f32::from(depth) / 65_535.0);
            gl.color_mask(
                channels & 0x100 != 0,
                channels & 0x100 != 0,
                channels & 0x100 != 0,
                channels & 0x200 != 0,
            );
            gl.depth_mask(channels & 0x400 != 0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    fn sprite(&mut self, surface: Surface, draw: &SpriteDraw) {
        self.use_surface(surface);
        let [left, top, right, bottom] = draw.rect;
        let gl = &self.gl;
        unsafe {
            gl.use_program(Some(self.sprite_program));
            self.staging.image(gl, &draw.texture);
            self.staging.indices(gl, &draw.columns, &draw.rows);
            let blend = match &draw.blend {
                None => 0u32,
                Some(blend) if !blend.fixed => 1,
                Some(_) => 2,
            };
            if let Some(blend_bytes) = draw.blend.as_ref() {
                self.staging.destination(
                    gl,
                    right - left,
                    bottom - top,
                    &blend_bytes.dest,
                );
                gl.uniform_3_u32(
                    self.fixed.as_ref(),
                    blend_bytes.fixed_rgb[0] as u32,
                    blend_bytes.fixed_rgb[1] as u32,
                    blend_bytes.fixed_rgb[2] as u32,
                );
            }
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.staging.texture));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.staging.columns));
            gl.active_texture(glow::TEXTURE2);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.staging.rows));
            gl.active_texture(glow::TEXTURE3);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.staging.dest));
            gl.active_texture(glow::TEXTURE0);
            let x = |x: i32| x as f32 * 2.0 / self.width as f32 - 1.0;
            let y = |y: i32| 1.0 - y as f32 * 2.0 / HEIGHT as f32;
            gl.vertex_attrib_4_f32(0, x(left), y(bottom), x(right), y(top));
            gl.uniform_4_i32(self.rect.as_ref(), left, top, right, bottom);
            gl.uniform_4_u32(
                self.sprite_color.as_ref(),
                u32::from(draw.color[0]),
                u32::from(draw.color[1]),
                u32::from(draw.color[2]),
                u32::from(draw.color[3]),
            );
            gl.uniform_1_u32(self.mode.as_ref(), draw.combine);
            gl.uniform_4_u32(
                self.constant.as_ref(),
                u32::from(draw.constant[0]),
                u32::from(draw.constant[1]),
                u32::from(draw.constant[2]),
                0,
            );
            gl.uniform_1_u32(self.blend.as_ref(), blend);
            // The alpha is the frame's own, so the renderer's buffer keeps whatever the
            // last clear wrote there - and the depths stay where the clears left them.
            gl.color_mask(true, true, true, false);
            gl.depth_mask(false);
            gl.uniform_1_f32(self.sprite_depth.as_ref(), 1.0);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    fn take(
        &mut self,
        surface: Surface,
        rect: [i32; 4],
        pixels: &mut [u8],
        depth: Option<&mut [u16]>,
    ) {
        self.use_surface(surface);
        let [left, top, right, bottom] = rect;
        let (width, height) = (right - left, bottom - top);
        let gl = &self.gl;
        unsafe {
            gl.read_pixels(
                left,
                HEIGHT - bottom,
                width,
                height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(pixels)),
            );
            flip_rows(pixels, width as usize * 4, height as usize);
            if let Some(depths) = depth {
                let mut bytes = vec![0u8; (width * height * 2) as usize];
                gl.read_pixels(
                    left,
                    HEIGHT - bottom,
                    width,
                    height,
                    glow::DEPTH_COMPONENT,
                    glow::UNSIGNED_SHORT,
                    glow::PixelPackData::Slice(Some(&mut bytes)),
                );
                // Little-endian depths, as the board and the PSP both store them.
                for y in 0..height as usize {
                    let row = (height as usize - 1 - y) * width as usize * 2;
                    for (x, pair) in bytes[row..row + width as usize * 2].chunks_exact(2).enumerate() {
                        depths[y * width as usize + x] = u16::from_le_bytes([pair[0], pair[1]]);
                    }
                }
            }
        }
    }
}
