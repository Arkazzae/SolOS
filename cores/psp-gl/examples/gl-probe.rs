//! What a board's GPU costs for a renderer of the PSP's GE:
//!
//!     gl-probe [--fbdev | --gbm | --surfaceless]
//!
//! `--fbdev` is the TrimUI Smart Pro's PowerVR (NullWS, it takes the display: stop solui first), `--gbm` the
//! Pi 5's render node, `--surfaceless` Mesa on a PC or a server. It prints the version and the extensions a
//! renderer would use, then times the things the design depends on, each ending in `glFinish`:
//! fill rate of 480x272 layers (textured and blended, as the PSP draws), the price of a draw call (with
//! a uniform change, a texture switch, a vertex upload to fresh and to the same bytes of a buffer), texture
//! upload, framebuffer readback, and the round trip of a flush.

use glow::HasContext;
use psp_gl::context::{self, Kind};
use std::time::Instant;

const VERTEX: &str = "#version 300 es
layout(location = 0) in vec2 pos;
layout(location = 1) in vec2 uv;
layout(location = 2) in vec4 color;
out vec2 v_uv;
out vec4 v_color;
uniform vec4 offset;
uniform vec2 size;
void main() {
    v_uv = uv;
    v_color = color;
    gl_Position = vec4(pos * vec2(2.0 / size.x, 2.0 / size.y) - vec2(1.0, 1.0) + offset.xy, 0.0, 1.0);
}
";

const FRAGMENT: &str = "#version 300 es
precision mediump float;
in vec2 v_uv;
in vec4 v_color;
uniform sampler2D tex;
out vec4 o;
void main() {
    o = texture(tex, v_uv) * v_color;
}
";

/// A quad of two triangles from (x0, y0) to (x1, y1) pixels, one texel of the 512x512 textures to a pixel
/// (a quad that maps a whole texture onto a few pixels makes the sampler read all over it), white at half
/// alpha: 6 vertices of 20 bytes.
fn quad(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(120);
    let (w, h) = ((x1 - x0) / 512.0, (y1 - y0) / 512.0);
    for (x, y, u, v) in [(x0, y0, 0.0, 0.0), (x1, y0, w, 0.0), (x0, y1, 0.0, h), (x1, y0, w, 0.0), (x1, y1, w, h), (x0, y1, 0.0, h)] {
        for value in [x, y, u, v] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend([255, 255, 255, 128]);
    }
    bytes
}

fn pattern(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

/// Runs `work`, then `glFinish`, and returns the seconds it took.
unsafe fn timed(gl: &glow::Context, work: impl FnOnce()) -> f64 {
    unsafe {
        gl.finish();
        let start = Instant::now();
        work();
        gl.finish();
        start.elapsed().as_secs_f64()
    }
}

unsafe fn target(gl: &glow::Context, width: i32, height: i32) -> (glow::Framebuffer, glow::Texture) {
    unsafe {
        let texture = gl.create_texture().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, width, height, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
        let framebuffer = gl.create_framebuffer().unwrap();
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        println!("framebuffer {width}x{height} RGBA8: {}", if status == glow::FRAMEBUFFER_COMPLETE { "complete".into() } else { format!("status {status:#x}") });
        (framebuffer, texture)
    }
}

unsafe fn source_texture(gl: &glow::Context, size: i32, linear: bool) -> glow::Texture {
    unsafe {
        let texture = gl.create_texture().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        let data = pattern(size as usize * size as usize * 4);
        gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA8 as i32, size, size, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&data)));
        let filter = if linear { glow::LINEAR } else { glow::NEAREST } as i32;
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter);
        texture
    }
}

unsafe fn run(gl: &glow::Context, description: &str) {
    unsafe {
        println!("{description}");
        for (name, parameter) in [("GL_VERSION", glow::VERSION), ("GL_RENDERER", glow::RENDERER), ("GL_VENDOR", glow::VENDOR), ("GLSL", glow::SHADING_LANGUAGE_VERSION)] {
            println!("{name}: {}", gl.get_parameter_string(parameter));
        }
        let extensions = gl.supported_extensions();
        let mut names: Vec<&String> = extensions.iter().collect();
        names.sort();
        println!("{} extensions: {}", names.len(), names.iter().map(|name| name.as_str()).collect::<Vec<_>>().join(" "));
        for wanted in [
            "GL_EXT_buffer_storage", "GL_EXT_map_buffer_range", "GL_OES_mapbuffer", "GL_EXT_shader_framebuffer_fetch",
            "GL_ARM_shader_framebuffer_fetch", "GL_EXT_blend_func_extended", "GL_EXT_texture_format_BGRA8888",
            "GL_EXT_texture_storage", "GL_OES_texture_float", "GL_EXT_color_buffer_half_float", "GL_EXT_disjoint_timer_query",
            "GL_KHR_debug", "GL_IMG_texture_compression_pvrtc", "GL_EXT_texture_filter_anisotropic",
        ] {
            println!("  {wanted}: {}", if extensions.contains(wanted) { "yes" } else { "no" });
        }
        println!("GL_MAX_TEXTURE_SIZE {}", gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE));
        println!("read format/type {:#x}/{:#x}", gl.get_parameter_i32(0x8B9B), gl.get_parameter_i32(0x8B9A));
        if !gl.get_parameter_string(glow::VERSION).contains("ES 3") {
            println!("not OpenGL ES 3: stopping");
            return;
        }

        let program = gl.create_program().unwrap();
        for (kind, source) in [(glow::VERTEX_SHADER, VERTEX), (glow::FRAGMENT_SHADER, FRAGMENT)] {
            let shader = gl.create_shader(kind).unwrap();
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                println!("shader: {}", gl.get_shader_info_log(shader));
                return;
            }
            gl.attach_shader(program, shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            println!("link: {}", gl.get_program_info_log(program));
            return;
        }
        gl.use_program(Some(program));
        let offset = gl.get_uniform_location(program, "offset");
        let size_uniform = gl.get_uniform_location(program, "size");
        gl.uniform_4_f32(offset.as_ref(), 0.0, 0.0, 0.0, 0.0);

        let vao = gl.create_vertex_array().unwrap();
        gl.bind_vertex_array(Some(vao));
        let vbo = gl.create_buffer().unwrap();
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_data_size(glow::ARRAY_BUFFER, 120 * 20_000, glow::DYNAMIC_DRAW);
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 20, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 8);
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, true, 20, 16);
        gl.active_texture(glow::TEXTURE0);
        gl.disable(glow::DEPTH_TEST);
        gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);

        let linear = source_texture(gl, 512, true);
        let other = source_texture(gl, 512, true);

        // Fill rate: full-screen layers of one quad, textured with bilinear sampling, blended or not.
        for (width, height) in [(480, 272), (960, 544)] {
            let (framebuffer, render) = target(gl, width, height);
            gl.viewport(0, 0, width, height);
            gl.uniform_2_f32(size_uniform.as_ref(), width as f32, height as f32);
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, &quad(0.0, 0.0, width as f32, height as f32));
            gl.bind_texture(glow::TEXTURE_2D, Some(linear));
            let layers = 100;
            for blend in [true, false] {
                if blend { gl.enable(glow::BLEND) } else { gl.disable(glow::BLEND) }
                let _warm = timed(gl, || (0..10).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6)));
                let seconds = timed(gl, || (0..layers).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6)));
                println!(
                    "fill {width}x{height} textured bilinear {}: {:.2} ms a layer, {:.0} Mpixel/s",
                    if blend { "blended" } else { "opaque" },
                    seconds * 1000.0 / layers as f64,
                    (width * height * layers) as f64 / seconds / 1e6,
                );
            }
            gl.delete_framebuffer(framebuffer);
            gl.delete_texture(render);
        }

        // Draw calls: 8x8 quads on a 480x272 target, 20,000 of them.
        let (framebuffer, render) = target(gl, 480, 272);
        gl.viewport(0, 0, 480, 272);
        gl.uniform_2_f32(size_uniform.as_ref(), 480.0, 272.0);
        gl.enable(glow::BLEND);
        let small = quad(100.0, 100.0, 108.0, 108.0);
        let calls = 20_000usize;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, &small);
        gl.bind_texture(glow::TEXTURE_2D, Some(linear));
        let per_call = |seconds: f64| seconds * 1e6 / calls as f64;
        let _warm = timed(gl, || (0..2000).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6)));
        println!("draw call, same state: {:.2} us", per_call(timed(gl, || (0..calls).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6)))));
        println!("  + a uniform change each: {:.2} us", per_call(timed(gl, || (0..calls).for_each(|i| {
            gl.uniform_4_f32(offset.as_ref(), (i & 15) as f32 * 0.001, 0.0, 0.0, 0.0);
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
        }))));
        gl.uniform_4_f32(offset.as_ref(), 0.0, 0.0, 0.0, 0.0);
        println!("  + a texture switch each: {:.2} us", per_call(timed(gl, || (0..calls).for_each(|i| {
            gl.bind_texture(glow::TEXTURE_2D, Some(if i & 1 == 0 { linear } else { other }));
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
        }))));
        // Vertices through a buffer mapped for good (EXT_buffer_storage), written by the CPU at a fresh place for
        // each draw: what a renderer would do instead of glBufferSubData.
        if extensions.contains("GL_EXT_buffer_storage") {
            let stream = gl.create_buffer().unwrap();
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(stream));
            let flags = glow::MAP_WRITE_BIT | glow::MAP_PERSISTENT_BIT | glow::MAP_COHERENT_BIT;
            gl.buffer_storage(glow::ARRAY_BUFFER, 120 * 20_000, None, flags);
            let mapped = gl.map_buffer_range(glow::ARRAY_BUFFER, 0, 120 * 20_000, flags);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 20, 0);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 8);
            gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, true, 20, 16);
            if mapped.is_null() {
                println!("  + 120 bytes to a mapped-for-good buffer each: map failed");
            } else {
                println!("  + 120 bytes to a mapped-for-good buffer each: {:.2} us", per_call(timed(gl, || (0..calls).for_each(|i| {
                    std::ptr::copy_nonoverlapping(small.as_ptr(), mapped.add(i * 120), 120);
                    gl.draw_arrays(glow::TRIANGLES, (i * 6) as i32, 6);
                }))));
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 20, 0);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 8);
            gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, true, 20, 16);
        }
        // Many triangles in one call: what batching buys.
        let mut many = Vec::new();
        for i in 0..1000 {
            many.extend(quad((i % 60) as f32 * 8.0, (i / 60) as f32 * 8.0, (i % 60) as f32 * 8.0 + 8.0, (i / 60) as f32 * 8.0 + 8.0));
        }
        // Once into the streaming buffer (a first draw after the upload), then into a buffer of its own.
        gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, &many);
        let first = timed(gl, || gl.draw_arrays(glow::TRIANGLES, 0, 6000));
        let seconds = timed(gl, || (0..20).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6000)));
        println!(
            "one call of 2000 triangles (1000 quads of 8x8), streaming buffer: first {:.0} us, then {:.0} us ({:.3} us a quad)",
            first * 1e6, seconds * 1e6 / 20.0, seconds * 1e6 / 20_000.0
        );
        let own = gl.create_buffer().unwrap();
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(own));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &many, glow::STATIC_DRAW);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 20, 0);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 8);
        gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, true, 20, 16);
        let first = timed(gl, || gl.draw_arrays(glow::TRIANGLES, 0, 6000));
        let seconds = timed(gl, || (0..20).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6000)));
        println!(
            "  from a buffer of its own: first {:.0} us, then {:.0} us ({:.3} us a quad)",
            first * 1e6, seconds * 1e6 / 20.0, seconds * 1e6 / 20_000.0
        );
        // What the per-quad cost depends on: blending, the filter, and quads that overlap earlier layers.
        for (blend, filter, label) in [(true, glow::LINEAR, "blended, bilinear"), (false, glow::LINEAR, "opaque, bilinear"), (false, glow::NEAREST, "opaque, nearest")] {
            if blend { gl.enable(glow::BLEND) } else { gl.disable(glow::BLEND) }
            gl.bind_texture(glow::TEXTURE_2D, Some(linear));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
            let one = timed(gl, || gl.draw_arrays(glow::TRIANGLES, 0, 6000));
            let seconds = timed(gl, || (0..20).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 6000)));
            println!("  {label}: first layer {:.0} us, then {:.0} us a layer of 1000 quads ({:.3} us a quad)", one * 1e6, seconds * 1e6 / 20.0, seconds * 1e6 / 20_000.0);
        }
        gl.enable(glow::BLEND);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        // The same quads one call each, to see what a call adds.
        let seconds = timed(gl, || (0..20).for_each(|_| for q in 0..1000 { gl.draw_arrays(glow::TRIANGLES, q * 6, 6) }));
        println!("  the same 1000 quads one call each: {:.0} us, {:.3} us a quad", seconds * 1e6 / 20.0, seconds * 1e6 / 20_000.0);
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 20, 0);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 8);
        gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, true, 20, 16);

        // Texture upload (after the CPU decoded a CLUT or swizzled texture to RGBA8).
        for size in [512usize, 256, 64] {
            let data = pattern(size * size * 4);
            gl.bind_texture(glow::TEXTURE_2D, Some(linear));
            let runs = 4_000_000 / (size * size).max(1) + 10;
            let _warm = timed(gl, || gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, size as i32, size as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&data))));
            let seconds = timed(gl, || (0..runs).for_each(|_| gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, size as i32, size as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(Some(&data)))));
            println!("texture upload {size}x{size} RGBA8: {:.1} us, {:.0} MB/s", seconds * 1e6 / runs as f64, (data.len() * runs) as f64 / seconds / 1e6);
        }

        // Readback of the target, after drawing into it.
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        for (name, width, height, runs) in [("480x272", 480usize, 272usize, 40), ("480x16 strip", 480, 16, 200), ("64x64", 64, 64, 400)] {
            let mut buffer = vec![0u8; width * height * 4];
            let seconds = timed(gl, || {
                for _ in 0..runs {
                    gl.draw_arrays(glow::TRIANGLES, 0, 6);
                    gl.read_pixels(0, 0, width as i32, height as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut buffer)));
                }
            });
            println!("draw + readback {name} RGBA8: {:.1} us", seconds * 1e6 / runs as f64);
        }

        // The round trip of a tiny draw and a finish.
        let runs = 2_000;
        let seconds = timed(gl, || {
            for _ in 0..runs {
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.finish();
            }
        });
        println!("draw + glFinish round trip: {:.1} us", seconds * 1e6 / runs as f64);
        // glBufferSubData for each draw, last and few: a driver that ghosts the buffer for each draw can be very slow
        // or run out of memory here.
        println!("glBufferSubData per draw (500 calls; the process may not survive this on a driver that ghosts):");
        let few = 500usize;
        let per_few = |seconds: f64| seconds * 1e6 / few as f64;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
        println!("  120 bytes to a fresh place of the buffer each: {:.2} us", per_few(timed(gl, || (0..few).for_each(|i| {
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, (i * 120) as i32, &small);
            gl.draw_arrays(glow::TRIANGLES, (i * 6) as i32, 6);
        }))));
        println!("  120 bytes to the same place each: {:.2} us", per_few(timed(gl, || (0..few).for_each(|_| {
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, &small);
            gl.draw_arrays(glow::TRIANGLES, 0, 6);
        }))));
        gl.delete_framebuffer(framebuffer);
        gl.delete_texture(render);
        println!("done");
    }
}

fn main() {
    let kind = match std::env::args().nth(1).as_deref() {
        Some("--fbdev") => Kind::Fbdev,
        Some("--gbm") => Kind::Gbm,
        _ => Kind::Surfaceless,
    };
    // Safety: nothing else uses a context on this thread.
    let context = match unsafe { context::open(kind) } {
        Ok(context) => context,
        Err(error) => {
            eprintln!("no OpenGL ES context ({kind:?}): {error}");
            std::process::exit(2);
        }
    };
    // Safety: the context is current on this thread.
    unsafe { run(&context.gl, &context.description) };
}
