//! Asynchronous GLES 3 renderer for games which keep their 16-bit surfaces on
//! the GPU. Only the LCD is read back. The normal GE remains the VRAM reference.
use crate::context;
use glow::{self as gl, HasContext};
use psp::ge::{Draw, Ge, GeError, Geometry, Scene, SceneRenderer, Screen, TextureImage};
use std::collections::HashMap;
use std::sync::{
    Arc,
    mpsc::{Receiver, SyncSender, sync_channel},
};

type Output = (Scene, Result<Option<Vec<u8>>, GeError>);

pub struct FastRenderer {
    submit: Option<SyncSender<(Scene, Screen)>>,
    worker: Option<std::thread::JoinHandle<()>>,
    completed: Receiver<Output>,
    pending: bool,
}

impl FastRenderer {
    pub fn new() -> Result<Self, String> {
        let (submit, jobs) = sync_channel::<(Scene, Screen)>(1);
        let (results, completed) = sync_channel(1);
        let (init, ready) = sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("psp-ge".into())
            .spawn(move || {
                // The context never leaves this thread, even when the host uses EGL too.
                let mut gpu = match unsafe { Gpu::new() } {
                    Err(e) => {
                        let _ = init.send(Err(e));
                        return;
                    }
                    Ok(gpu) => gpu,
                };
                if init.send(Ok(())).is_err() {
                    return;
                }
                let mut ge = Ge::new();
                let mut geometry = Geometry::default();
                while let Ok((mut scene, screen)) = jobs.recv() {
                    let frame = scene
                        .prepare(&mut ge, &mut geometry)
                        .and_then(|_| unsafe { gpu.render(&geometry, screen) });
                    scene.reset();
                    if results.send((scene, frame)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        ready.recv().map_err(|e| e.to_string())??;
        Ok(Self {
            submit: Some(submit),
            worker: Some(worker),
            completed,
            pending: false,
        })
    }
}

impl Drop for FastRenderer {
    fn drop(&mut self) {
        // With only one frame outstanding, it can finish in the single reply slot.
        drop(self.submit.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl SceneRenderer for FastRenderer {
    fn present(&mut self, scene: &mut Scene, screen: Screen) -> Result<Option<Vec<u8>>, GeError> {
        const STOPPED: GeError = GeError::Invalid("GLES worker stopped");
        self.submit
            .as_ref()
            .unwrap()
            .send((std::mem::take(scene), screen))
            .map_err(|_| STOPPED)?;
        // At most one frame of latency. Back pressure, never discard a list.
        if !self.pending {
            self.pending = true;
            return Ok(None);
        }
        let (empty, result) = self.completed.recv().map_err(|_| STOPPED)?;
        *scene = empty;
        result
    }
}

const VERTEX: &str = r#"#version 300 es
layout(location=0) in vec4 pos;
layout(location=1) in vec4 uvqf;
layout(location=2) in vec4 primary;
layout(location=3) in vec4 secondary;
uniform vec2 size;
out vec4 color, tc;
out vec3 spec;
void main(){
    gl_Position=vec4(pos.xy*2.0/size-pos.w,pos.z*2.0/65535.0-pos.w,pos.w);
    tc=uvqf;
    color=primary/255.0;
    spec=secondary.rgb/255.0;
}
"#;

const FRAGMENT: &str = r#"#version 300 es
precision highp float;
precision highp int;
in vec4 color, tc;
in vec3 spec;
uniform sampler2D image;
uniform ivec3 mode;
uniform vec3 fog, env;
out vec4 pixel;
bool pass(int a, int b, int op) {
    if(op<2) return op==1;
    if(op<4) return op==2 ? a==b : a!=b;
    if(op<6) return op==4 ? a<b : a<=b;
    return op==6 ? a>b : a>=b;
}
void main() {
    vec4 c=color;
    if(mode.x>=0) {
        vec4 t=texture(image,tc.xy/(tc.z*vec2(textureSize(image,0))));
        int fn=mode.x & 7;
        bool alpha=(mode.x & 256)!=0;
        if(fn==0) c.rgb*=t.rgb;
        else if(fn==1) c.rgb=alpha ? mix(c.rgb,t.rgb,t.a):t.rgb;
        else if(fn==2) c.rgb=mix(c.rgb,env,t.rgb);
        else if(fn==3) c.rgb=t.rgb;
        else c.rgb+=t.rgb;
        if(alpha && fn!=1) c.a=fn==3 ? t.a : c.a*t.a;
    }
    if(mode.y>=0) {
        int mask=mode.y>>16;
        if(!pass(int(c.a*255.0+0.5)&mask,(mode.y>>8)&mask,mode.y&7)) discard;
    }
    c.rgb+=spec;
    if(mode.x>=0 && (mode.x&65536)!=0) c.rgb*=2.0;
    if(mode.z!=0) c.rgb=mix(fog,clamp(c.rgb,0.0,1.0),clamp(tc.w,0.0,1.0));
    pixel=c;
}
"#;

#[derive(Clone, Copy)]
struct Target {
    fbo: gl::Framebuffer,
    depth: gl::Renderbuffer,
    color: gl::Texture,
    width: i32,
}

// The worker owns this context. Surface creation changes the write masks
// and framebuffer behind the draw loop, so it invalidates these bindings.
#[derive(Default)]
struct DrawState {
    framebuffer: Option<gl::Framebuffer>,
    width: Option<i32>,
    scissor: Option<[i32; 4]>,
    culling: Option<(bool, u32)>,
    depth: Option<(bool, u32, bool)>,
    channels: Option<[bool; 4]>,
    stencil: Option<(bool, bool, u32, u32)>,
    blend: Option<(bool, u32, u32, u32)>,
    mode: Option<[i32; 3]>,
    fog: Option<u32>,
    env: Option<u32>,
    sampler: Option<usize>,
}

// Minification, magnification and both wrap axes have two settings each.
// Keep sampler objects independent of the textures and render targets.
fn sampler_index(filter: u32, wrap: u32) -> usize {
    let pair = |r: u32| (r & 1) | ((r >> 7) & 2);
    (pair(filter) | (pair(wrap) << 2)) as usize
}

struct Gpu {
    state: DrawState,
    samplers: [Option<gl::Sampler>; 16],
    gl: gl::Context,
    size: gl::UniformLocation,
    mode: gl::UniformLocation,
    fog: gl::UniformLocation,
    env: gl::UniformLocation,
    targets: HashMap<(u32, u32), Target>,
    textures: HashMap<usize, (Arc<TextureImage>, gl::Texture)>,
    texture_bytes: usize,
    _guard: context::WorkerGuard,
}

fn rgb(n: u32) -> [f32; 3] {
    std::array::from_fn(|i| ((n >> (i * 8)) & 255) as f32 / 255.)
}
fn compare(op: u32) -> u32 {
    [
        gl::NEVER,
        gl::ALWAYS,
        gl::EQUAL,
        gl::NOTEQUAL,
        gl::LESS,
        gl::LEQUAL,
        gl::GREATER,
        gl::GEQUAL,
    ][(op & 7) as usize]
}
fn stencil(op: u32) -> u32 {
    [
        gl::KEEP,
        gl::ZERO,
        gl::REPLACE,
        gl::INVERT,
        gl::INCR,
        gl::DECR,
        gl::KEEP,
        gl::KEEP,
    ][(op & 7) as usize]
}
fn factor(code: u32, src: bool, fixed: u32) -> u32 {
    match code & 15 {
        0 => {
            if src {
                gl::DST_COLOR
            } else {
                gl::SRC_COLOR
            }
        }
        1 => {
            if src {
                gl::ONE_MINUS_DST_COLOR
            } else {
                gl::ONE_MINUS_SRC_COLOR
            }
        }
        2 | 6 => gl::SRC_ALPHA,
        3 | 7 => gl::ONE_MINUS_SRC_ALPHA,
        4 | 8 => gl::DST_ALPHA,
        5 | 9 => gl::ONE_MINUS_DST_ALPHA,
        _ if fixed == 0 => gl::ZERO,
        _ if fixed == 0xffffff => gl::ONE,
        _ => gl::CONSTANT_COLOR,
    }
}

impl Gpu {
    unsafe fn new() -> Result<Self, String> {
        unsafe {
            let (gl, guard) = context::open_worker()?;
            let name = gl.get_parameter_string(gl::RENDERER);
            if gl.version().major < 3 || name.contains("llvmpipe") || name.contains("softpipe") {
                return Err(format!("need hardware GLES 3, found {name}"));
            }
            eprintln!("PSP GE on {name}");
            Self::with_context(gl, guard)
        }
    }

    unsafe fn with_context(gl: gl::Context, guard: context::WorkerGuard) -> Result<Self, String> {
        unsafe {
            let program =
                crate::renderer::link(&gl, VERTEX, FRAGMENT).map_err(|e| e.to_string())?;
            gl.use_program(Some(program));
            gl.bind_vertex_array(Some(gl.create_vertex_array()?));
            gl.bind_buffer(gl::ARRAY_BUFFER, Some(gl.create_buffer()?));
            gl.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, Some(gl.create_buffer()?));
            for i in 0..4 {
                gl.enable_vertex_attrib_array(i);
                gl.vertex_attrib_pointer_f32(i, 4, gl::FLOAT, false, 64, i as i32 * 16);
            }
            gl.disable(gl::DITHER);
            let uniform = |key| {
                gl.get_uniform_location(program, key)
                    .ok_or_else(|| format!("missing uniform {key}"))
            };
            Ok(Self {
                state: DrawState::default(),
                samplers: [None; 16],
                size: uniform("size")?,
                mode: uniform("mode")?,
                fog: uniform("fog")?,
                env: uniform("env")?,
                gl,
                _guard: guard,
                targets: HashMap::new(),
                textures: HashMap::new(),
                texture_bytes: 0,
            })
        }
    }

    unsafe fn target(&mut self, key: (u32, u32), width: i32) -> Result<Target, GeError> {
        let gl = &self.gl;
        unsafe {
            if let Some(&t) = self.targets.get(&key) {
                if t.width == width {
                    return Ok(t);
                }
                gl.delete_texture(t.color);
                gl.delete_renderbuffer(t.depth);
                gl.delete_framebuffer(t.fbo);
                self.targets.remove(&key);
            }
            if self.targets.len() >= 16 {
                return Err(GeError::Invalid("too many GPU surfaces"));
            }
            let failed = |_: String| GeError::Invalid("failed to allocate GPU surface");
            let color = gl.create_texture().map_err(failed)?;
            gl.bind_texture(gl::TEXTURE_2D, Some(color));
            gl.tex_storage_2d(gl::TEXTURE_2D, 1, gl::RGBA8, width, 512);
            let depth = gl.create_renderbuffer().map_err(failed)?;
            gl.bind_renderbuffer(gl::RENDERBUFFER, Some(depth));
            gl.renderbuffer_storage(gl::RENDERBUFFER, gl::DEPTH24_STENCIL8, width, 512);
            let fbo = gl.create_framebuffer().map_err(failed)?;
            gl.bind_framebuffer(gl::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                gl::FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                Some(color),
                0,
            );
            gl.framebuffer_renderbuffer(
                gl::FRAMEBUFFER,
                gl::DEPTH_STENCIL_ATTACHMENT,
                gl::RENDERBUFFER,
                Some(depth),
            );
            if gl.check_framebuffer_status(gl::FRAMEBUFFER) != gl::FRAMEBUFFER_COMPLETE {
                return Err(failed(String::new()));
            }
            self.state = DrawState::default();
            gl.disable(gl::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.depth_mask(true);
            gl.clear_depth_f32(0.);
            gl.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
            gl.enable(gl::SCISSOR_TEST);
            let t = Target {
                fbo,
                depth,
                color,
                width,
            };
            self.targets.insert(key, t);
            Ok(t)
        }
    }
    unsafe fn texture(&mut self, d: &Draw, target: Target) -> Result<(), GeError> {
        let r = &d.registers;
        let gl = &self.gl;
        unsafe {
            let Some(img) = d.texture.as_ref() else {
                gl.bind_texture(gl::TEXTURE_2D, None);
                return Ok(());
            };
            // A downsample of the scene and the subsequent composite must see
            // earlier commands from this same list, not the guest's stale RAM.
            let surface = self
                .targets
                .get(&(r[0xa0] & 0x1ffff0, r[0xc3] & 15))
                .filter(|t| r[0xa8] >> 16 == 4 && t.color != target.color);
            if let Some(t) = surface {
                gl.bind_texture(gl::TEXTURE_2D, Some(t.color));
            } else {
                let key = Arc::as_ptr(img) as usize;
                if let Some((_, tex)) = self.textures.get(&key) {
                    gl.bind_texture(gl::TEXTURE_2D, Some(*tex));
                } else {
                    if self.texture_bytes > 48 * 1024 * 1024 || self.textures.len() > 2048 {
                        for (_, (_, tex)) in self.textures.drain() {
                            gl.delete_texture(tex);
                        }
                        self.texture_bytes = 0;
                    }
                    let tex = gl
                        .create_texture()
                        .map_err(|_| GeError::Invalid("failed to allocate GPU texture"))?;
                    gl.bind_texture(gl::TEXTURE_2D, Some(tex));
                    gl.tex_image_2d(
                        gl::TEXTURE_2D,
                        0,
                        gl::RGBA8 as i32,
                        img.width.into(),
                        img.height.into(),
                        0,
                        gl::RGBA,
                        gl::UNSIGNED_BYTE,
                        gl::PixelUnpackData::Slice(Some(&img.rgba)),
                    );
                    self.texture_bytes += img.rgba.len();
                    self.textures.insert(key, (img.clone(), tex));
                }
            }
            let index = sampler_index(r[0xc6], r[0xc7]);
            if self.state.sampler.replace(index) != Some(index) {
                let slot = &mut self.samplers[index];
                if slot.is_none() {
                    let sampler = gl
                        .create_sampler()
                        .map_err(|_| GeError::Invalid("failed to allocate GPU sampler"))?;
                    let filter = |mask: usize| {
                        if index & mask != 0 {
                            gl::LINEAR
                        } else {
                            gl::NEAREST
                        }
                    };
                    let wrap = |mask: usize| {
                        if index & mask != 0 {
                            gl::CLAMP_TO_EDGE
                        } else {
                            gl::REPEAT
                        }
                    };
                    gl.sampler_parameter_i32(sampler, gl::TEXTURE_MIN_FILTER, filter(1) as i32);
                    gl.sampler_parameter_i32(sampler, gl::TEXTURE_MAG_FILTER, filter(2) as i32);
                    gl.sampler_parameter_i32(sampler, gl::TEXTURE_WRAP_S, wrap(4) as i32);
                    gl.sampler_parameter_i32(sampler, gl::TEXTURE_WRAP_T, wrap(8) as i32);
                    *slot = Some(sampler);
                }
                gl.bind_sampler(0, *slot);
            }
        }
        Ok(())
    }

    unsafe fn draw(&mut self, d: &Draw) -> Result<(), GeError> {
        let r = &d.registers;
        let target =
            unsafe { self.target((r[0x9c] & 0x1ffff0, r[0xd2] & 3), (r[0x9d] & 0x7fc) as i32)? };
        unsafe { self.texture(d, target)? };
        let gl = &self.gl;
        unsafe {
            let state = &mut self.state;
            if state.framebuffer.replace(target.fbo) != Some(target.fbo) {
                gl.bind_framebuffer(gl::DRAW_FRAMEBUFFER, Some(target.fbo));
            }
            if state.width.replace(target.width) != Some(target.width) {
                gl.viewport(0, 0, target.width, 512);
                gl.uniform_2_f32(Some(&self.size), target.width as f32, 512.);
            }
            let coord = |i: usize, shift: u32| ((r[i] >> shift) & 1023) as i32;
            let x = coord(0x15, 0).max(coord(0xd4, 0));
            let y = coord(0x15, 10).max(coord(0xd4, 10));
            let w = coord(0x16, 0).min(coord(0xd5, 0)) + 1 - x;
            let h = coord(0x16, 10).min(coord(0xd5, 10)) + 1 - y;
            if w <= 0 || h <= 0 {
                return Ok(());
            }
            let rect = [x, y, w, h];
            if state.scissor.replace(rect) != Some(rect) {
                gl.scissor(x, y, w, h);
            }
            let clear = r[0xd3] & 1 != 0;
            let on = |i: usize| !clear && r[i] & 1 != 0;
            let flag = |cap, enabled: bool| {
                if enabled {
                    gl.enable(cap)
                } else {
                    gl.disable(cap)
                }
            };
            let culling = (on(0x1d), if r[0x9b] & 1 != 0 { gl::CCW } else { gl::CW });
            if state.culling.replace(culling) != Some(culling) {
                flag(gl::CULL_FACE, culling.0);
                gl.front_face(culling.1);
            }
            let write = if clear {
                r[0xd3] & 1024 != 0
            } else {
                r[0xe7] & 1 == 0
            };
            let depth = (
                write || on(0x23),
                if on(0x23) {
                    compare(r[0xde])
                } else {
                    gl::ALWAYS
                },
                write,
            );
            if state.depth.replace(depth) != Some(depth) {
                flag(gl::DEPTH_TEST, depth.0);
                gl.depth_func(depth.1);
                gl.depth_mask(write);
            }
            let color = |shift: u32| {
                if clear {
                    r[0xd3] & 256 != 0
                } else {
                    (r[0xe8] >> shift) & 255 != 255
                }
            };
            let reset = clear && r[0xd3] & 512 != 0;
            let channels = [color(0), color(8), color(16), reset];
            if state.channels.replace(channels) != Some(channels) {
                gl.color_mask(channels[0], channels[1], channels[2], channels[3]);
            }
            let test = (reset, on(0x24), r[0xdc], r[0xdd]);
            if state.stencil.replace(test) != Some(test) {
                flag(gl::STENCIL_TEST, on(0x24) || reset);
                if reset {
                    gl.stencil_func(gl::ALWAYS, 0, 255);
                    gl.stencil_op(gl::ZERO, gl::ZERO, gl::ZERO);
                } else if on(0x24) {
                    gl.stencil_func(
                        compare(r[0xdc]),
                        ((r[0xdc] >> 8) & 255) as i32,
                        r[0xdc] >> 16,
                    );
                    gl.stencil_op(
                        stencil(r[0xdd]),
                        stencil(r[0xdd] >> 8),
                        stencil(r[0xdd] >> 16),
                    );
                }
            }
            let blend = (on(0x21), r[0xdf], r[0xe0], r[0xe1]);
            if state.blend.replace(blend) != Some(blend) {
                flag(gl::BLEND, on(0x21));
                if on(0x21) {
                    let b = r[0xdf];
                    gl.blend_equation(match (b >> 8) & 7 {
                        1 => gl::FUNC_SUBTRACT,
                        2 => gl::FUNC_REVERSE_SUBTRACT,
                        3 => gl::MIN,
                        4 => gl::MAX,
                        _ => gl::FUNC_ADD,
                    });
                    let src = factor(b, true, r[0xe0]);
                    let dst = factor(b >> 4, false, r[0xe1]);
                    if src == gl::CONSTANT_COLOR || dst == gl::CONSTANT_COLOR {
                        let [x, y, z] = rgb(if src == gl::CONSTANT_COLOR {
                            r[0xe0]
                        } else {
                            r[0xe1]
                        });
                        gl.blend_color(x, y, z, 1.);
                    }
                    gl.blend_func(src, dst);
                }
            }
            let mode = [
                if d.texture.is_some() {
                    r[0xc9] as i32
                } else {
                    -1
                },
                if on(0x22) { r[0xdb] as i32 } else { -1 },
                on(0x1f) as i32,
            ];
            if state.mode.replace(mode) != Some(mode) {
                gl.uniform_3_i32(Some(&self.mode), mode[0], mode[1], mode[2]);
            }
            if state.fog.replace(r[0xcf]) != Some(r[0xcf]) {
                gl.uniform_3_f32_slice(Some(&self.fog), &rgb(r[0xcf]));
            }
            if state.env.replace(r[0xca]) != Some(r[0xca]) {
                gl.uniform_3_f32_slice(Some(&self.env), &rgb(r[0xca]));
            }
            gl.draw_elements(
                gl::TRIANGLES,
                d.count as i32,
                gl::UNSIGNED_INT,
                (d.first * 4) as i32,
            );
        }
        Ok(())
    }

    unsafe fn render(&mut self, g: &Geometry, screen: Screen) -> Result<Option<Vec<u8>>, GeError> {
        unsafe {
            if !g.indices.is_empty() {
                // Both element types consist only of fully initialized 32-bit words.
                self.gl.buffer_data_u8_slice(
                    gl::ARRAY_BUFFER,
                    g.vertices.align_to::<u8>().1,
                    gl::STREAM_DRAW,
                );
                self.gl.buffer_data_u8_slice(
                    gl::ELEMENT_ARRAY_BUFFER,
                    g.indices.align_to::<u8>().1,
                    gl::STREAM_DRAW,
                );
                for d in &g.draws {
                    self.draw(d)?;
                }
            }
            let Some(t) = self
                .targets
                .get(&(screen.address & 0x1ffff0, screen.format))
            else {
                return Ok(None);
            };
            if screen.width > t.width as u32 || screen.height > 512 {
                return Ok(None);
            }
            let mut out = vec![0; (screen.width * screen.height * 4) as usize];
            // LCD scanout may select a different surface from the next draw.
            self.gl.bind_framebuffer(gl::READ_FRAMEBUFFER, Some(t.fbo));
            self.gl.read_pixels(
                0,
                0,
                screen.width as i32,
                screen.height as i32,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                gl::PixelPackData::Slice(Some(&mut out)),
            );
            if self.gl.get_error() != gl::NO_ERROR {
                return Err(GeError::Invalid("GLES render failed"));
            }
            for pixel in out.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
            Ok(Some(out))
        }
    }
}

#[test]
fn sampling_uses_only_the_base_level_filter_and_wrap_bits() {
    for index in 0..16 {
        let filter = (index & 1) | ((index & 2) << 7);
        let wrap = ((index & 4) >> 2) | ((index & 8) << 5);
        assert_eq!(sampler_index(filter, wrap), index as usize);
        assert_eq!(sampler_index(filter | 6, wrap), index as usize);
    }
}

#[test]
#[ignore = "requires a hardware GLES 3 render node"]
fn two_overlapping_triangles_respect_depth_texture_and_lcd_orientation() {
    // Safety: the test thread owns this context until Gpu drops.
    check_draws(unsafe { Gpu::new() }.unwrap());
}

#[test]
fn cached_draw_state_survives_surface_switches_and_different_samplers() {
    let _display = context::TEST_DISPLAY.lock().unwrap();
    // Safety: the test thread owns this context until Gpu drops.
    let Ok((ctx, guard)) = (unsafe { context::open_scoped(context::Kind::Surfaceless) }) else {
        return;
    };
    if ctx.gl.version().major >= 3 {
        check_draws(unsafe { Gpu::with_context(ctx.gl, guard) }.unwrap());
    }
}

#[cfg(test)]
fn check_draws(mut gpu: Gpu) {
    let mut geometry = Geometry::default();
    for (z, rgba) in [(500., [21, 212, 80, 255]), (200., [255, 0, 0, 255])] {
        let base = geometry.vertices.len() as u32;
        for (x, y) in [(0., 0.), (8., 0.), (0., 8.)] {
            geometry.vertices.push([
                x, y, z, 1., 0., 0., 1., 1., 255., 255., 255., 255., 0., 0., 0., 0.,
            ]);
        }
        let mut r = [0; 256];
        r[0x16] = 7 | (7 << 10);
        r[0xd5] = r[0x16];
        r[0x9d] = 8;
        r[0x23] = 1;
        r[0xde] = 6;
        geometry.draws.push(Draw {
            registers: r,
            texture: Some(Arc::new(TextureImage {
                rgba: rgba.to_vec(),
                width: 1,
                height: 1,
            })),
            first: geometry.indices.len(),
            count: 3,
        });
        geometry.indices.extend([base, base + 1, base + 2]);
    }
    let screen = Screen {
        address: 0x04000000,
        stride: 8,
        format: 0,
        width: 8,
        height: 8,
    };
    let frame = unsafe { gpu.render(&geometry, screen) }.unwrap().unwrap();
    assert_eq!(&frame[..4], &[21, 212, 80, 255]);
    assert_eq!(&frame[244..248], &[0, 0, 0, 255]);

    // Reuse the same image and geometry with UVs beyond the right edge.
    // The first texel repeats, the last clamps. Read the other LCD between
    // draws to catch state caches which conflate draw and read framebuffers.
    let other = Screen {
        address: 0x0401_0000,
        ..screen
    };
    geometry.draws.truncate(1);
    let draw = &mut geometry.draws[0];
    draw.texture = Some(Arc::new(TextureImage {
        rgba: vec![255, 0, 0, 255, 0, 0, 255, 255],
        width: 2,
        height: 1,
    }));
    draw.registers[0x9c] = other.address;
    draw.registers[0x23] = 0;
    for vertex in &mut geometry.vertices {
        vertex[4] = 2.5;
    }
    let render = |gpu: &mut Gpu, geometry: &Geometry, screen: Screen| {
        unsafe { gpu.render(geometry, screen) }.unwrap().unwrap()
    };
    assert_eq!(&render(&mut gpu, &geometry, other)[..4], &[255, 0, 0, 255]);
    assert_eq!(
        &render(&mut gpu, &Geometry::default(), screen)[..4],
        &[21, 212, 80, 255]
    );
    geometry.draws[0].registers[0xc7] = 1;
    assert_eq!(&render(&mut gpu, &geometry, other)[..4], &[0, 0, 255, 255]);
    geometry.draws[0].registers[0xc7] = 0;
    assert_eq!(&render(&mut gpu, &geometry, other)[..4], &[255, 0, 0, 255]);
    assert_eq!(gpu.samplers.iter().flatten().count(), 2);

    // Creating a target temporarily enables all color channels for its clear.
    // A masked draw on a new surface must re-apply the previous mask.
    geometry.draws[0].registers[0xe8] = 255;
    render(&mut gpu, &geometry, other);
    let third = Screen {
        address: 0x0402_0000,
        ..screen
    };
    geometry.draws[0].registers[0x9c] = third.address;
    assert_eq!(&render(&mut gpu, &geometry, third)[..4], &[0, 0, 0, 255]);
}
