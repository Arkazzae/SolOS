//! Incremental GX command stream and a reference software EFB renderer.
//!
//! Command/register layouts are documented by libogc's gx.c and the CP/XF/BP
//! register declarations in Dolphin. This implementation is independent Rust.
//! It currently implements vertex assembly, matrix/projection transforms,
//! clipping, interpolated colors, depth/alpha/blend tests and display copies.
//! Texture sampling supports the GameCube tiled formats and palette loads.
//! TEV arithmetic stages and both XF lighting channels run in software.
//! Indirect texturing follows Dolphin's software TEV: the indirect stages sample their textures,
//! and each TEV stage's IND_CMD turns them into offsets of its texel coordinates.
//! Missing normal attributes currently use a default normal; retaining the XF
//! cached normal across vertices and draws is still to be implemented.

use savestate::{BadState, State, take};
use std::fmt;
use crate::pool::Pool;

pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 528;
const XF_WORDS: usize = 0x1100;
const MAX_PENDING: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GxStats {
    pub commands: u64,
    pub draw_calls: u64,
    pub vertices: u64,
    pub primitives: u64,
    pub pixels: u64,
    pub copies: u64,
    pub display_lists: u64,
    /// Draws made without a feature the rasterizer lacks: a diagnostic, not part of save states
    /// (none since indirect texturing and the emboss shift are drawn).
    pub approximated: u64,
}

savestate::state!(GxStats {
    commands,
    draw_calls,
    vertices,
    primitives,
    pixels,
    copies,
    display_lists
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GxError {
    UnknownCommand(u8),
    InvalidCommand(&'static str),
    UnsupportedFeature(&'static str),
    Memory { address: u32, size: usize },
    DisplayListRecursion,
    IncompleteDisplayList,
    FifoTooLarge,
}

impl fmt::Display for GxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(command) => write!(f, "unknown GX FIFO command {command:#04x}"),
            Self::InvalidCommand(reason) => write!(f, "invalid GX command: {reason}"),
            Self::UnsupportedFeature(feature) => write!(f, "unsupported GX feature: {feature}"),
            Self::Memory { address, size } => {
                write!(f, "GX RAM access {address:#010x}, {size} bytes")
            }
            Self::DisplayListRecursion => write!(f, "GX display-list nesting exceeds eight levels"),
            Self::IncompleteDisplayList => write!(f, "GX display list ends inside a command"),
            Self::FifoTooLarge => write!(f, "GX pending command exceeds {MAX_PENDING} bytes"),
        }
    }
}
impl std::error::Error for GxError {}

/// A rectangle of the EFB, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EfbRect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// What a renderer gets of one draw: its triangles in screen coordinates, in order, and the state
/// they are drawn with. `gx` is for the registers and for decoding textures; `ram` is the guest's.
pub struct Draw<'a> {
    pub triangles: &'a [Item],
    pub context: &'a RenderContext,
    /// Changes when `context` does, for a renderer to keep what it derived from it.
    pub context_id: u64,
    pub gx: &'a Gx,
    pub ram: &'a [u8],
}

/// An EFB copy to a texture, for a renderer that can keep it as a texture of its own.
pub struct TextureCopy {
    /// The source rectangle and whether 2x2 of it make a texel (`width` and `height` are the copy's).
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub half: bool,
    /// The copy format (see `copy_to_texture`), and whether the red formats take the luma.
    pub format: u32,
    pub intensity: bool,
    /// The EFB's depth is the source, or it holds six bits a channel.
    pub depth: bool,
    pub rgba6: bool,
    pub address: usize,
}

/// An EFB copy to the external frame buffer in RAM, as the code at the end of `Gx::copy` makes it.
pub struct XfbCopy {
    /// The source rectangle, and the lines of the frame it becomes.
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub output_height: usize,
    /// The lines the copy filter may read, from `lines.0` up to `lines.1`.
    pub lines: (usize, usize),
    /// The filter's weights in 64ths of the line above, the line and the line below, and the gamma.
    pub weights: (u32, u32, u32),
    pub gamma: f32,
    pub start: usize,
    pub stride: usize,
}

/// A GPU filling the EFB instead of the software rasterizer (`Gx::set_renderer`). The EFB then
/// lives in the renderer; `Gx` keeps its own copy only of what it has asked for back. It runs on
/// the machine's thread, or on the GX thread (`Gx::set_renderer_thread`). Its pictures are close to
/// the rasterizer's, not the same: the software rasterizer stays the reference (tools/gamecube-gate.py).
pub trait Renderer: Send {
    fn draw(&mut self, draw: &Draw<'_>);
    /// Whether a logic operation can read the previous colour in the fragment shader.
    fn framebuffer_fetch(&self) -> bool { true }
    /// Fills a rectangle of the colour, alpha and depth.
    fn clear(&mut self, rect: EfbRect, color: u32, alpha: u8, depth: u32);
    /// Reads a rectangle of the EFB back into arrays of WIDTH by HEIGHT (colour as 0xRRGGBB).
    fn read_efb(&mut self, rect: EfbRect, pixels: &mut [u32], alpha: &mut [u8], depth: Option<&mut [u32]>);
    /// Encodes an XFB copy on the GPU and leaves it in RAM: true if it did.
    fn copy_to_xfb(&mut self, _copy: &XfbCopy, _ram: &mut [u8]) -> bool {
        false
    }
    /// Makes the copy on the GPU, leaving RAM as it is: true if it did, which then serves textures
    /// read back from that address.
    fn copy_to_texture(&mut self, _copy: &TextureCopy, _ram: &[u8]) -> bool {
        false
    }
    /// Replaces the whole EFB, as the machine does when it loads a state.
    fn write_efb(&mut self, pixels: &[u32], alpha: &[u8], depth: &[u32]);
    /// One pixel for the CPU: 0xAARRGGBB, or the depth.
    fn peek(&mut self, x: usize, y: usize, depth: bool) -> u32;
    /// One pixel from the CPU: 0xAARRGGBB, or the depth.
    fn poke(&mut self, x: usize, y: usize, depth: bool, value: u32);
    /// The renderer's context is the host's too: it takes its state before running a frame,
    /// and leaves the context as the host expects after.
    fn begin_frame(&mut self) {}
    fn end_frame(&mut self) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gx {
    pub cp: [u32; 256],
    pub bp: [u32; 256],
    pub xf: Vec<u32>,
    pub stats: GxStats,
    pub draw_done: bool,
    pub token: u16,
    pub token_interrupt: bool,
    /// The clocks the commands run since the devices last took them, at Dolphin's costs (12 a
    /// register load, 18 and 6 a word for XF, 6 and 12 a vertex for a primitive): the devices
    /// spend them from the graphics processor's time.
    pub cycles: u64,
    /// Fragments the draw in progress rasterized, for its cost.
    fragments: u64,
    pending: Vec<u8>,
    pixels: Vec<u32>,
    alpha: Vec<u8>,
    depth: Vec<u32>,
    bp_mask: u32,
    tev: [[i32; 4]; 4],
    konst: [[u8; 4]; 4],
    tlut: Vec<u8>,
    fill: Fill,
}

impl Default for Gx {
    fn default() -> Self {
        Self {
            cp: [0; 256],
            bp: [0; 256],
            xf: vec![0; XF_WORDS],
            stats: GxStats::default(),
            draw_done: false,
            token: 0,
            token_interrupt: false,
            cycles: 0,
            fragments: 0,
            pending: Vec::new(),
            pixels: vec![0; WIDTH * HEIGHT],
            alpha: vec![0; WIDTH * HEIGHT],
            depth: vec![0xff_ffff; WIDTH * HEIGHT],
            bp_mask: 0xff_ffff,
            tev: [[0; 4]; 4],
            konst: [[0; 4]; 4],
            tlut: vec![0; 512 * 1024],
            fill: Fill::default(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Vertex {
    position: [f32; 3],
    normal: [[f32; 3]; 3],
    color: [[f32; 4]; 2],
    tex: [[f32; 2]; 8],
    tex_matrix: [u8; 8],
    matrix: u8,
    valid: bool,
}

#[derive(Clone, Copy, Default)]
struct ClipVertex {
    position: [f32; 4],
    color: [[f32; 4]; 2],
    /// Texture coordinates s, t and q, divided per pixel.
    tex: [[f32; 3]; 8],
    clip_code: u32,
}

#[inline(always)]
fn clip_code(p: [f32; 4]) -> u32 {
    let mut code = 0;
    if p[0] + p[3] < 0.0 { code |= 1 << 0; }
    if p[3] - p[0] < 0.0 { code |= 1 << 1; }
    if p[1] + p[3] < 0.0 { code |= 1 << 2; }
    if p[3] - p[1] < 0.0 { code |= 1 << 3; }
    if p[2] + p[3] < 0.0 { code |= 1 << 4; }
    if p[2] > 0.0 { code |= 1 << 5; }
    code
}

#[derive(Clone, Copy, Default)]
pub struct ScreenVertex {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub fx: i64,
    pub fy: i64,
    pub reciprocal_w: f32,
    pub color: [[f32; 4]; 2],
    /// Texture coordinates s, t and q, divided per pixel.
    pub tex: [[f32; 3]; 8],
}

#[derive(Clone, Copy, Default)]
struct VertexPair {
    clip: ClipVertex,
    screen: ScreenVertex,
    /// Whether the vertex has a position at all: a draw's vertices are written in place, in vectors it reuses.
    valid: bool,
}

#[derive(Clone, Copy, Default)]
struct ActiveLight {
    color: [f32; 4],
    position: [f32; 3],
    direction: [f32; 3],
    cosine: [f32; 3],
    attenuation: [f32; 3],
    norm_attenuation: [f32; 3],
    light_idx: u8,
}

#[derive(Clone, Copy, Default)]
struct LightChannel {
    material: [u8; 4],
    ambient: [u8; 4],
    control_rgb: u32,
    control_a: u32,
    mask_rgb: u8,
    mask_a: u8,
    same_control: bool,
    lights: [ActiveLight; 8],
    num_lights: usize,
}

#[derive(Clone, Copy, Default)]
struct MatrixCache {
    matrix: u8,
    pos_mtx: [f32; 12],
    norm_mtx: [f32; 9],
}

/// See `Gx::draw_setup`.
struct DrawSetup {
    projection: [f32; 6],
    is_perspective: bool,
    num_texgens: usize,
    channels: u32,
    need_normal: bool,
    need_norm_mtx: bool,
    light_channel0: Option<LightChannel>,
    light_channel1: Option<LightChannel>,
    texgens: [TexGenConfig; 8],
    vp: Viewport,
}

#[derive(Clone, Copy, Default)]
struct TexGenConfig {
    info: u32,
    gen_type: u32,
    source: u32,
    has_post: bool,
    post_matrix: usize,
    post_normalize: bool,
    emboss_light_pos: [f32; 3],
}

#[derive(Clone, Copy)]
struct Viewport {
    scale_x: f32,
    offset_x: f32,
    scale_y: f32,
    offset_y: f32,
    scale_z: f32,
    offset_z: f32,
}

impl Viewport {
    #[inline(always)]
    fn screen(&self, v: ClipVertex) -> ScreenVertex {
        let mut screen = ScreenVertex::default();
        self.screen_into(&v, &mut screen);
        screen
    }

    #[inline(always)]
    fn screen_into(&self, v: &ClipVertex, out: &mut ScreenVertex) {
        let inv = 1.0 / v.position[3];
        let x = v.position[0] * inv * self.scale_x + self.offset_x - 342.0;
        let y = v.position[1] * inv * self.scale_y + self.offset_y - 342.0;
        let z = v.position[2] * inv * self.scale_z + self.offset_z;
        let rx = 16.0 * x;
        let ry = 16.0 * y;
        let wx = rx as i64;
        let wy = ry as i64;
        let fx = (wx + i64::from(rx - wx as f32 >= 0.5)) - 9;
        let fy = (wy + i64::from(ry - wy as f32 >= 0.5)) - 9;
        out.x = x;
        out.y = y;
        out.z = z;
        out.fx = fx;
        out.fy = fy;
        out.reciprocal_w = inv;
        out.color = v.color;
        out.tex = v.tex;
    }
}

#[derive(Clone, Copy, Default)]
pub struct TextureView {
    pub format: u32,
    pub base: usize,
    /// Blocks in a row of the image.
    pub row_blocks: usize,
    pub bw_shift: u32,
    pub bh_shift: u32,
    pub bw_mask: usize,
    pub bh_mask: usize,
    pub block: usize,
    /// The TLUT register (0x98).
    pub tlut: u32,
}

#[derive(Clone, Copy, Default)]
pub struct TexLevel {
    pub view: TextureView,
    pub width: usize,
    pub height: usize,
    pub level: u32,
    pub size_mask_s: Option<i32>,
    pub size_mask_t: Option<i32>,
}

#[derive(Clone, Copy, Default)]
pub struct PrecomputedTexture {
    pub enabled: bool,
    pub filter: u32,
    pub bias: i32,
    pub diagonal: bool,
    pub linear_min: bool,
    pub linear_mag: bool,
    pub min_lod: i32,
    pub max_lod: i32,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub levels: [TexLevel; 11],
}

#[derive(Clone, Copy)]
pub struct TevArith {
    pub left: u32,
    pub subtract: bool,
    pub rounding: i32,
    pub bias_shifted: i32,
    pub right_shift: u32,
    pub clamp_0_255: bool,
    pub compare_mode: bool,
    pub compare_submode: u32,
    pub compare_equal: bool,
}

#[inline(always)]
fn eval_tev_rgb(arith: &TevArith, a: [i32; 3], b: [i32; 3], c: [i32; 3], d: [i32; 3]) -> [i32; 3] {
    let left = arith.left;
    let rounding = arith.rounding;
    let subtract = arith.subtract;
    let bias_shifted = arith.bias_shifted;
    let right_shift = arith.right_shift;
    let clamp_0_255 = arith.clamp_0_255;

    let mut rgb = [0; 3];
    for ch in 0..3 {
        let ach = a[ch] & 255;
        let bch = b[ch] & 255;
        let c_raw = c[ch] & 255;
        let cch = c_raw + (c_raw >> 7);
        let temp = ((ach * (256 - cch) + bch * cch) << left) + rounding;
        let temp = if subtract { -(temp >> 8) } else { temp >> 8 };
        let value = (((d[ch] << left) + bias_shifted) + temp) >> right_shift;
        rgb[ch] = if clamp_0_255 {
            value.clamp(0, 255)
        } else {
            value.clamp(-1024, 1023)
        };
    }
    rgb
}

#[inline(always)]
fn eval_tev_alpha(arith: &TevArith, a: i32, b: i32, c: i32, d: i32) -> i32 {
    let (a, b, c) = (a & 255, b & 255, c & 255);
    let c = c + (c >> 7);
    let temp = ((a * (256 - c) + b * c) << arith.left) + arith.rounding;
    let temp = if arith.subtract { (-temp) >> 8 } else { temp >> 8 };
    let value = (((d << arith.left) + arith.bias_shifted) + temp) >> arith.right_shift;
    if arith.clamp_0_255 {
        value.clamp(0, 255)
    } else {
        value.clamp(-1024, 1023)
    }
}

fn make_tev_arith(env: u32, _is_color: bool) -> TevArith {
    let scale = (env >> 20) & 3;
    let left = [0, 1, 2, 0][scale as usize];
    let subtract = env & (1 << 18) != 0;
    let rounding = if scale == 3 {
        0
    } else if subtract {
        127
    } else {
        128
    };
    let bias = match (env >> 16) & 3 {
        1 => 128,
        2 => -128,
        _ => 0,
    };
    let bias_shifted = bias << left;
    let right_shift = if scale == 3 { 1 } else { 0 };
    let clamp_0_255 = env & (1 << 19) != 0;
    let compare_mode = (env >> 16) & 3 == 3;
    let compare_submode = (env >> 20) & 3;
    let compare_equal = env & (1 << 18) != 0;
    TevArith {
        left,
        subtract,
        rounding,
        bias_shifted,
        right_shift,
        clamp_0_255,
        compare_mode,
        compare_submode,
        compare_equal,
    }
}

#[derive(Clone, Copy)]
pub struct TevStageDesc {
    pub command: u32,
    pub coord: usize,
    pub map: usize,
    pub ras_mode: u32,
    pub tex_enabled: bool,
    pub kc: [i32; 3],
    pub ka: i32,
    pub c_sel: [u8; 4],
    pub a_sel: [u8; 4],
    pub arith_c: TevArith,
    pub arith_a: TevArith,
    pub ras_swap: [usize; 4],
    pub tex_swap: [usize; 4],
    pub dest_c: usize,
    pub dest_a: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendOp {
    Opaque,
    Blend { src_fn: u32, dst_fn: u32, subtract: bool },
    Logic(u32),
}

#[derive(Clone, Copy)]
pub struct RenderContext {
    pub num_stages: usize,
    pub texgens: usize,
    pub texgens_clamp: usize,
    pub indirect_count: usize,
    pub coord_sizes: [[f32; 2]; 8],
    pub tex_scales: [[f32; 2]; 8],
    pub indirect_descs: [(usize, usize, u32, u32); 4],
    pub stages: [TevStageDesc; 16],
    pub textures: [PrecomputedTexture; 8],
    pub z_texture: u32,
    pub depth_func: u32,
    pub early_depth_test: bool,
    pub early_depth_update: bool,
    pub late_depth_test: bool,
    pub late_depth_update: bool,
    pub alpha_func0: u32,
    pub alpha_ref0: u32,
    pub alpha_func1: u32,
    pub alpha_ref1: u32,
    pub alpha_op: u32,
    pub alpha_always_pass: bool,
    pub blend: u32,
    pub blend_op: BlendOp,
    pub write_color: bool,
    pub write_alpha: bool,
    pub rgba6: bool,
    pub fog_active: bool,
    pub const_alpha: Option<u32>,
    pub needs_lod: bool,
    pub cull_mode: u32,
    pub scissor: (i32, i32, i32, i32),
    pub need_color0: bool,
    pub need_color1: bool,
}

#[derive(Clone, Copy)]
struct Attribute {
    kind: u32,
    format: u32,
    components: usize,
    fraction: u32,
    array: usize,
    color: bool,
    indices: usize,
}

impl Attribute {
    fn element_size(self) -> Result<usize, GxError> {
        if self.color {
            return match self.format {
                0 | 3 => Ok(2),
                1 | 4 => Ok(3),
                2 | 5 => Ok(4),
                _ => Err(GxError::InvalidCommand("vertex color format")),
            };
        }
        let size = match self.format {
            0 | 1 => 1,
            2 | 3 => 2,
            4..=7 => 4,
            _ => unreachable!(),
        };
        Ok(size * self.components)
    }
    fn stream_size(self) -> Result<usize, GxError> {
        Ok(match self.kind {
            0 => 0,
            1 => self.element_size()?,
            2 => self.indices,
            3 => 2 * self.indices,
            _ => unreachable!(),
        })
    }
}

#[derive(Clone, Copy, Default)]
struct ActiveAttr {
    scale: f32,
    cp_base: u32,
    cp_stride: u16,
    kind: u8,
    array: u8,
    format: u8,
    indices: u8,
    direct_size: u8,
    index_width: u8,
    part_element_size: u8,
    components: u8,
}

#[derive(Clone, Copy)]
struct CachedVat {
    size: usize,
    has_pos_matrix: bool,
    tex_matrix_mask: u8,
    active_count: u8,
    active_attrs: [ActiveAttr; 12],
}

impl Gx {
    /// RGB pixels (`0x00rrggbb`), row-major at WIDTH × HEIGHT.
    /// The CPU's direct access to the EFB (GXPeekARGB, GXPokeARGB, GXPeekZ, GXPokeZ, at 0xc8000000):
    /// x in bits 2 to 11 of the offset, y in 12 to 21, the depth when bit 22 is set. A colour reads
    /// as ARGB. Outside the EFB a read gives 0 and a write is lost.
    pub fn efb_peek(&self, offset: u32) -> u32 {
        let (x, y) = ((offset >> 2 & 0x3ff) as usize, (offset >> 12 & 0x3ff) as usize);
        if x >= WIDTH || y >= HEIGHT {
            return 0;
        }
        if let Some(thread) = &self.fill.thread {
            return thread.peek(offset);
        }
        let index = y * WIDTH + x;
        if self.fill.gpu && self.fill.efb_on_gpu {
            let value = self.fill.renderer.lock().unwrap().as_mut().map_or(0, |gpu| gpu.peek(x, y, offset & 0x40_0000 != 0));
            if offset & 0x40_0000 != 0 {
                return value;
            }
            return if self.bp[0x43] & 7 == 1 {
                [value >> 24, value >> 16 & 255, value >> 8 & 255, value & 255].into_iter().fold(0, |word, channel| word << 8 | six_bits(channel))
            } else {
                0xff00_0000 | (value & 0xff_ffff)
            };
        }
        if offset & 0x40_0000 != 0 {
            return self.depth[index];
        }
        // As Dolphin reads the EFB for the CPU: six bits a channel in RGBA6_Z24, alpha 255 in
        // the formats without it.
        let color = self.pixels[index];
        if self.bp[0x43] & 7 == 1 {
            [u32::from(self.alpha[index]), color >> 16 & 255, color >> 8 & 255, color & 255]
                .into_iter()
                .fold(0, |word, channel| word << 8 | six_bits(channel))
        } else {
            0xff00_0000 | color
        }
    }

    pub fn efb_poke(&mut self, offset: u32, value: u32) {
        let (x, y) = ((offset >> 2 & 0x3ff) as usize, (offset >> 12 & 0x3ff) as usize);
        if x >= WIDTH || y >= HEIGHT {
            return;
        }
        if let Some(thread) = &self.fill.thread {
            thread.poke(offset, value);
            return;
        }
        if self.fill.gpu && self.fill.efb_on_gpu {
            if let Some(gpu) = self.fill.renderer.get_mut().unwrap().as_mut() {
                gpu.poke(x, y, offset & 0x40_0000 != 0, if offset & 0x40_0000 != 0 { value & 0xff_ffff } else { value });
            }
            return;
        }
        let index = y * WIDTH + x;
        if offset & 0x40_0000 != 0 {
            self.depth[index] = value & 0xff_ffff;
        } else {
            self.pixels[index] = value & 0xff_ffff;
            self.alpha[index] = (value >> 24) as u8;
        }
    }

    /// Threads a large draw is filled on, the machine's included (1 fills every draw on the
    /// machine's thread). The picture is the same whatever the number.
    pub fn set_fill_threads(&mut self, threads: usize) {
        self.fill.threads = threads.max(1);
    }

    /// Gives the EFB to a GPU, or back to the rasterizer with None. The EFB as `Gx` has it goes
    /// to the renderer before it next draws.
    pub fn set_renderer(&mut self, renderer: Option<Box<dyn Renderer>>) {
        self.fill.gpu = renderer.is_some();
        self.fill.efb_on_gpu = false;
        self.fill.upload_efb = self.fill.gpu;
        *self.fill.renderer.get_mut().unwrap() = renderer;
    }

    /// Tells the renderer a host frame begins (its GL state is set up again).
    pub fn renderer_begin_frame(&mut self) {
        if let Some(gpu) = self.fill.renderer.get_mut().unwrap().as_mut() {
            gpu.begin_frame();
        }
    }

    /// Tells the renderer a host frame ended (the host draws with the context next).
    pub fn renderer_end_frame(&mut self) {
        if let Some(gpu) = self.fill.renderer.get_mut().unwrap().as_mut() {
            gpu.end_frame();
        }
    }

    /// Runs GX's commands, and the renderer `make` returns there (where its context is current),
    /// on a thread of their own. This thread goes on through the FIFO, working out only how long
    /// each command takes, and does not wait for the other but where the CPU asks it for something:
    /// a peek at the EFB, a saved state. The picture on show waits for its copy (`wait_for_copy`).
    /// So the registers the machine sees do not depend on how far behind that thread is. Copies
    /// reach RAM late, and a game that reads one with the CPU (or changes RAM a queued draw is
    /// still to read) sees that: `set_thread_syncs` makes every copy and token wait instead, at
    /// about twice the time. The fill's own time is not counted, as the machine must not wait for it.
    /// False when `make` could give no renderer: then nothing changes.
    pub fn set_renderer_thread(&mut self, make: RendererMaker) -> bool {
        let mut back = Box::new(self.clone());
        back.pending.clear();
        let thread = GxThread::start(back, make);
        self.fill.thread = thread.map(Box::new);
        self.fill.thread.is_some()
    }

    /// Whether every copy and token waits for the GX thread (see `set_renderer_thread`), and
    /// copies to textures reach RAM rather than staying on the GPU.
    pub fn set_thread_syncs(&mut self, syncs: bool) {
        self.fill.thread_syncs = syncs;
        if let Some(thread) = &self.fill.thread {
            thread.set_gpu_copies(!syncs);
        }
    }

    /// Waits for the GX thread to have made the latest copy into `size` bytes at `address`.
    pub fn wait_for_copy(&self, address: u32, size: usize) {
        if let Some(thread) = &self.fill.thread {
            thread.wait_for_copy(address, size);
        }
    }

    /// A snapshot or a replacement of RAM must wait for *all* queued GX
    /// writes, including copies that the VI has not displayed yet.
    pub fn wait_for_ram(&self) {
        if let Some(thread) = &self.fill.thread {
            thread.ask(Job::Barrier);
        }
    }

    /// Ends the GX thread, once it has run everything sent to it.
    pub(crate) fn stop_thread(&mut self) {
        self.fill.thread = None;
    }

    /// The seconds the GX thread worked and the machine's thread waited for it.
    pub fn thread_seconds(&self) -> Option<(f64, f64)> {
        self.fill.thread.as_ref().map(|thread| thread.seconds())
    }

    /// Takes what draws for the machine, to go on with a machine loaded from a state.
    pub(crate) fn take_gpu(&mut self) -> TakenGpu {
        if let Some(thread) = self.fill.thread.take() {
            return TakenGpu::Thread(thread);
        }
        self.fill.gpu = false;
        match self.fill.renderer.get_mut().unwrap().take() {
            Some(renderer) => TakenGpu::Renderer(renderer),
            None => TakenGpu::None,
        }
    }

    /// Gives this `Gx` what draws for the machine; the thread's state becomes this one's.
    pub(crate) fn put_gpu(&mut self, gpu: TakenGpu) {
        match gpu {
            TakenGpu::None => self.set_renderer(None),
            TakenGpu::Renderer(renderer) => self.set_renderer(Some(renderer)),
            TakenGpu::Thread(thread) => {
                let mut back = Box::new(self.clone());
                back.pending.clear();
                thread.replace(back);
                self.fill.thread = Some(thread);
            }
        }
    }

    /// The texture lookup table's bytes, for a renderer's textures.
    pub fn tlut(&self) -> &[u8] {
        &self.tlut
    }

    /// The TEV's colour registers and constant colours, for a renderer's shaders.
    pub fn tev_registers(&self) -> (&[[i32; 4]; 4], &[[u8; 4]; 4]) {
        (&self.tev, &self.konst)
    }

    /// Fetches what a copy reads of the EFB from the renderer, if it holds the EFB.
    fn fetch_efb(&mut self, rect: EfbRect, depth: bool) {
        if !self.fill.gpu || !self.fill.efb_on_gpu {
            return;
        }
        let Self { pixels, alpha, depth: depths, fill, .. } = self;
        if let Some(gpu) = fill.renderer.get_mut().unwrap().as_mut() {
            gpu.read_efb(rect, pixels, alpha, depth.then_some(&mut depths[..]));
        }
    }

    // A clear may be the first write after loading a state. Upload the
    // retained pixels first, so the first draw cannot undo the clear.
    fn upload_efb(&mut self) {
        if std::mem::take(&mut self.fill.upload_efb) {
            let Self { pixels, alpha, depth, fill, .. } = self;
            if let Some(gpu) = fill.renderer.get_mut().unwrap().as_mut() {
                gpu.write_efb(pixels, alpha, depth);
            }
        }
    }

    /// Hands a draw to the renderer, whose cost is the triangles' area.
    fn draw_on_gpu(&mut self, items: &[Item], ctx: &RenderContext, ram: &[u8]) {
        self.upload_efb();
        if let Some(gpu) = self.fill.renderer.lock().unwrap().as_mut() {
            gpu.draw(&Draw { triangles: items, context: ctx, context_id: self.fill.context_id, gx: self, ram });
        }
        self.fill.efb_on_gpu = true;
        let area = items.iter().map(|item| u64::from((item.edge_area.abs() * 0.5) as u32)).sum::<u64>();
        self.fragments += area;
        self.stats.pixels = self.stats.pixels.saturating_add(area);
    }

    pub fn frame(&self) -> &[u32] {
        &self.pixels
    }
    pub fn dimensions(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }
    pub fn pending_bytes(&self) -> usize {
        self.pending.len()
    }
    pub fn read_cp_status(&self) -> u16 {
        if self.pending.is_empty() { 0x0c } else { 0 }
    }

    /// Accepts arbitrary FIFO fragments. Complete commands execute in order;
    /// incomplete commands remain buffered. An error leaves the failing command
    /// pending, and earlier successfully completed commands stay committed.
    pub fn write_fifo(&mut self, bytes: &[u8], ram: &mut [u8]) -> Result<(), GxError> {
        if self.pending.is_empty() {
            let mut offset = 0;
            while offset < bytes.len() {
                match self.command(&bytes[offset..], ram, 0) {
                    Ok(Some(size)) => {
                        offset += size;
                        self.stats.commands = self.stats.commands.saturating_add(1);
                    }
                    Ok(None) => {
                        let remainder = &bytes[offset..];
                        if remainder.len() > MAX_PENDING {
                            return Err(GxError::FifoTooLarge);
                        }
                        self.pending.extend_from_slice(remainder);
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            }
            return Ok(());
        }

        if self
            .pending
            .len()
            .checked_add(bytes.len())
            .is_none_or(|n| n > MAX_PENDING)
        {
            return Err(GxError::FifoTooLarge);
        }
        let mut pending = std::mem::take(&mut self.pending);
        pending.extend_from_slice(bytes);
        let mut offset = 0;
        let result = loop {
            if offset == pending.len() {
                break Ok(());
            }
            match self.command(&pending[offset..], ram, 0) {
                Ok(Some(size)) => {
                    offset += size;
                    self.stats.commands = self.stats.commands.saturating_add(1);
                }
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        if offset == pending.len() {
            pending.clear();
        } else {
            pending.drain(..offset);
        }
        self.pending = pending;
        result
    }

    fn command(
        &mut self,
        data: &[u8],
        ram: &mut [u8],
        nesting: usize,
    ) -> Result<Option<usize>, GxError> {
        let command = data[0];
        // 0x01 and 0x44 are one-byte commands with no known effect
        // (Dolphin's GX_UNKNOWN_RESET and GX_CMD_UNKNOWN_METRICS).
        let need = match command {
            0x00 | 0x01 | 0x44 | 0x48 => 1,
            0x08 => 6,
            0x10 => {
                if data.len() < 5 {
                    return Ok(None);
                }
                5 + (usize::from(u16::from_be_bytes([data[1], data[2]])) + 1) * 4
            }
            0x20 | 0x28 | 0x30 | 0x38 | 0x61 => 5,
            0x40 => 9,
            COMMAND_DECODED if self.fill.back_thread => 4,
            0x80..=0xbf => {
                if data.len() < 3 {
                    return Ok(None);
                }
                let vat = (command & 7) as usize;
                3 + self.get_vat_size(vat)?
                    * usize::from(u16::from_be_bytes([data[1], data[2]]))
            }
            _ => return Err(GxError::UnknownCommand(command)),
        };
        if need > MAX_PENDING {
            return Err(GxError::FifoTooLarge);
        }
        if data.len() < need {
            return Ok(None);
        }
        let data = &data[..need];
        self.cycles += match command {
            0x08 | 0x61 => 12,
            0x10 => 18 + 6 * ((need - 5) / 4) as u64,
            0x80..=0xbf => 6 + 12 * u64::from(u16::from_be_bytes([data[1], data[2]])),
            _ => 6,
        };
        if self.fill.thread.is_some() {
            self.forward(command, data, ram, nesting)?;
            return Ok(Some(need));
        }
        match command {
            0x00 | 0x01 | 0x44 | 0x48 => {}
            0x08 => {
                let register = data[1] as usize;
                let register = if (0x30..0x70).contains(&register) {
                    register & 0xf0
                } else {
                    register
                };
                self.cp[register] = be32(&data[2..]);
                self.fill.vat_cache = [None; 8];
            }
            0x10 => {
                let address = usize::from(u16::from_be_bytes([data[3], data[4]]));
                let count = (need - 5) / 4;
                if address
                    .checked_add(count)
                    .is_none_or(|end| end > self.xf.len())
                {
                    return Err(GxError::InvalidCommand("XF register range"));
                }
                for index in 0..count {
                    self.xf[address + index] = be32(&data[5 + index * 4..]);
                }
            }
            0x20 | 0x28 | 0x30 | 0x38 => {
                let word = be32(&data[1..]);
                let index = word >> 16;
                let count = ((word >> 12) & 15) as usize + 1;
                let address = (word & 0xfff) as usize;
                let array = 12 + ((command - 0x20) / 8) as usize;
                let source = self.cp[0xa0 + array]
                    .wrapping_add(index.wrapping_mul(self.cp[0xb0 + array] & 255));
                if address + count > self.xf.len() {
                    return Err(GxError::InvalidCommand("indexed XF range"));
                }
                let input = ram_slice(ram, source, count * 4)?;
                for i in 0..count {
                    self.xf[address + i] = be32(&input[i * 4..]);
                }
            }
            0x40 => {
                if nesting >= 8 {
                    return Err(GxError::DisplayListRecursion);
                }
                let address = be32(&data[1..]);
                let size = be32(&data[5..]) as usize;
                if size > MAX_PENDING {
                    return Err(GxError::FifoTooLarge);
                }
                let slice = ram_slice(ram, address, size)?;
                let mut list = std::mem::take(&mut self.fill.lists[nesting]);
                list.clear();
                list.extend_from_slice(slice);
                let mut offset = 0;
                while offset < list.len() {
                    let cmd_size = self
                        .command(&list[offset..], ram, nesting + 1)?
                        .ok_or(GxError::IncompleteDisplayList)?;
                    offset += cmd_size;
                    self.stats.commands = self.stats.commands.saturating_add(1);
                }
                self.fill.lists[nesting] = list;
                self.stats.display_lists = self.stats.display_lists.saturating_add(1);
            }
            0x61 => self.load_bp(be32(&data[1..]), ram)?,
            COMMAND_DECODED if self.fill.back_thread => {
                let count = usize::from(u16::from_be_bytes([data[2], data[3]]));
                let vertices = std::mem::take(&mut self.fill.decoded);
                let at = self.fill.decoded_at;
                let result = self.draw_vertices(data[1], count, ram, |_, i| Ok(&vertices[at + i] as *const Vertex));
                self.fill.decoded = vertices;
                self.fill.decoded_at = at + count;
                result?;
            }
            _ => self.draw(
                command,
                &data[3..],
                u16::from_be_bytes([data[1], data[2]]) as usize,
                ram,
            )?,
        }
        Ok(Some(need))
    }

    /// A command for the GX thread: what this thread needs of it stays here (the registers that
    /// give the commands' sizes and what the CPU can read), what reads RAM is read now where that is
    /// no more work (indexed XF loads, display lists). See `set_renderer_thread`.
    fn forward(&mut self, command: u8, data: &[u8], ram: &mut [u8], nesting: usize) -> Result<(), GxError> {
        let view = RamView(ram.as_mut_ptr(), ram.len());
        match command {
            0x00 | 0x01 | 0x44 | 0x48 => {}
            0x08 => {
                let register = data[1] as usize;
                let register = if (0x30..0x70).contains(&register) { register & 0xf0 } else { register };
                self.cp[register] = be32(&data[2..]);
                self.fill.vat_cache = [None; 8];
                self.queue(data, view);
            }
            0x10 => self.queue(data, view),
            0x20 | 0x28 | 0x30 | 0x38 => {
                let word = be32(&data[1..]);
                let index = word >> 16;
                let count = ((word >> 12) & 15) as usize + 1;
                let address = word & 0xfff;
                let array = 12 + ((command - 0x20) / 8) as usize;
                let source = self.cp[0xa0 + array].wrapping_add(index.wrapping_mul(self.cp[0xb0 + array] & 255));
                let input = ram_slice(ram, source, count * 4)?;
                self.queue(&[0x10, 0, (count - 1) as u8, (address >> 8) as u8, address as u8], view);
                self.queue(input, view);
            }
            0x40 => {
                if nesting >= 8 {
                    return Err(GxError::DisplayListRecursion);
                }
                let address = be32(&data[1..]);
                let size = be32(&data[5..]) as usize;
                if size > MAX_PENDING {
                    return Err(GxError::FifoTooLarge);
                }
                let slice = ram_slice(ram, address, size)?;
                let mut list = std::mem::take(&mut self.fill.lists[nesting]);
                list.clear();
                list.extend_from_slice(slice);
                let mut offset = 0;
                while offset < list.len() {
                    let cmd_size = self.command(&list[offset..], ram, nesting + 1)?.ok_or(GxError::IncompleteDisplayList)?;
                    offset += cmd_size;
                    self.stats.commands = self.stats.commands.saturating_add(1);
                }
                self.fill.lists[nesting] = list;
                self.stats.display_lists = self.stats.display_lists.saturating_add(1);
            }
            0x61 => {
                self.queue(data, view);
                self.forward_bp(be32(&data[1..]))?;
            }
            _ => {
                // Decoded here, so that the thread reads no vertex arrays the game may change next.
                let count = usize::from(u16::from_be_bytes([data[1], data[2]]));
                self.stats.draw_calls = self.stats.draw_calls.saturating_add(1);
                if count != 0 {
                    let mut vertices = std::mem::take(&mut self.fill.vertices);
                    vertices.clear();
                    self.decode_vertices(command, &data[3..], count, ram, &mut vertices)?;
                    self.stats.vertices = self.stats.vertices.saturating_add(count as u64);
                    if let Some(thread) = &mut self.fill.thread {
                        thread.queue_draw(command, data[1], data[2], &vertices, view);
                    }
                    self.fill.vertices = vertices;
                }
            }
        }
        Ok(())
    }

    /// The part of a BP load the machine can see, once the GX thread has got as far.
    fn forward_bp(&mut self, word: u32) -> Result<(), GxError> {
        let register = (word >> 24) as usize;
        let value = word & 0xff_ffff;
        if register == 0xfe {
            self.bp_mask = value;
            self.bp[register] = value;
            return Ok(());
        }
        let value = (self.bp[register] & !self.bp_mask) | (value & self.bp_mask);
        self.bp[register] = value;
        self.bp_mask = 0xff_ffff;
        match register {
            0x52 => {
                let pixels = (u64::from(self.bp[0x4a] & 1023) + 1) * (u64::from((self.bp[0x4a] >> 10) & 1023) + 1);
                self.cycles += pixels * 3 / 4;
                self.stats.copies = self.stats.copies.saturating_add(1);
                if self.fill.thread_syncs {
                    self.sync_thread()?;
                } else if value & (1 << 14) != 0
                    && let Some(thread) = &self.fill.thread
                {
                    // The picture a copy makes waits for it (`Gx::wait_for_copy`).
                    thread.mark_copy(self.bp[0x4b] << 5);
                }
            }
            0x45 if value & 255 == 2 => {
                self.sync_if_asked()?;
                self.draw_done = true;
            }
            0x47 => {
                self.sync_if_asked()?;
                self.token = value as u16;
            }
            0x48 => {
                self.sync_if_asked()?;
                self.token = value as u16;
                self.token_interrupt = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn sync_if_asked(&mut self) -> Result<(), GxError> {
        if self.fill.thread_syncs {
            self.sync_thread()?;
        }
        Ok(())
    }

    fn queue(&mut self, bytes: &[u8], ram: RamView) {
        if let Some(thread) = &mut self.fill.thread {
            thread.queue(bytes, ram);
        }
    }

    /// Waits for the GX thread to have run everything so far.
    fn sync_thread(&mut self) -> Result<(), GxError> {
        self.fill.thread.as_ref().map_or(Ok(()), |thread| thread.sync())
    }

    fn attributes(&self, vat: usize) -> [Attribute; 12] {
        let lo = self.cp[0x50];
        let hi = self.cp[0x60];
        let aa = self.cp[0x70 + vat];
        let bb = self.cp[0x80 + vat];
        let cc = self.cp[0x90 + vat];
        let mut attrs = [Attribute {
            kind: 0,
            format: 0,
            components: 0,
            fraction: 0,
            array: 0,
            color: false,
            indices: 1,
        }; 12];
        attrs[0] = Attribute {
            kind: (lo >> 9) & 3,
            format: (aa >> 1) & 7,
            components: 2 + (aa & 1) as usize,
            fraction: (aa >> 4) & 31,
            array: 0,
            color: false,
            indices: 1,
        };
        let nbt = aa & (1 << 9) != 0;
        attrs[1] = Attribute {
            kind: (lo >> 11) & 3,
            format: (aa >> 10) & 7,
            components: if nbt { 9 } else { 3 },
            fraction: if (aa >> 10) & 7 == 1 { 6 } else { 14 },
            array: 1,
            color: false,
            indices: if nbt && aa >> 31 != 0 { 3 } else { 1 },
        };
        for (index, attr) in attrs[2..4].iter_mut().enumerate() {
            *attr = Attribute {
                kind: (lo >> (13 + index * 2)) & 3,
                format: (aa >> (14 + index * 4)) & 7,
                components: 4,
                fraction: 0,
                array: 2 + index,
                color: true,
                indices: 1,
            };
        }
        for (index, attr) in attrs[4..].iter_mut().enumerate() {
            let (word, shift, frac) = match index {
                0 => (aa, 21, (aa >> 25) & 31),
                1..=3 => (bb, (index - 1) * 9, (bb >> ((index - 1) * 9 + 4)) & 31),
                4 => (bb, 27, cc & 31),
                _ => (cc, 5 + (index - 5) * 9, (cc >> (9 + (index - 5) * 9)) & 31),
            };
            *attr = Attribute {
                kind: (hi >> (index * 2)) & 3,
                format: (word >> (shift + 1)) & 7,
                components: 1 + ((word >> shift) & 1) as usize,
                fraction: frac,
                array: 4 + index,
                color: false,
                indices: 1,
            };
        }
        // VAT ByteDequant controls whether integer bytes use fractional shifts.
        if aa & (1 << 30) == 0 {
            for attr in &mut attrs {
                if !attr.color && attr.array != 1 && attr.format <= 1 {
                    attr.fraction = 0;
                }
            }
        }
        attrs
    }

    fn vertex_size(&self, vat: usize) -> Result<usize, GxError> {
        let matrix_bytes = (self.cp[0x50] & 0x1ff).count_ones() as usize;
        self.attributes(vat)
            .into_iter()
            .try_fold(matrix_bytes, |size, attr| Ok(size + attr.stream_size()?))
    }

    #[inline(always)]
    fn decode_vertex(
        &self,
        data: &[u8],
        vat: &CachedVat,
        default_tex_matrix: &[u8; 8],
        default_matrix: u8,
        ram: &[u8],
    ) -> Result<Vertex, GxError> {
        let mut offset = 0;
        let mut vertex = Vertex {
            position: [0.0; 3],
            normal: [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            color: [[1.0; 4]; 2],
            tex: [[0.0; 2]; 8],
            tex_matrix: *default_tex_matrix,
            matrix: default_matrix,
            valid: true,
        };
        if vat.has_pos_matrix {
            vertex.matrix = (data[offset] & 63) as u8;
            offset += 1;
        }
        let mut mask = vat.tex_matrix_mask;
        while mask != 0 {
            let tex = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            vertex.tex_matrix[tex] = (data[offset] & 63) as u8;
            offset += 1;
        }
        for attr in &vat.active_attrs[..vat.active_count as usize] {
            if attr.kind == 1 {
                let direct_size = attr.direct_size as usize;
                let input = &data[offset..offset + direct_size];
                offset += direct_size;
                let components = attr.components as usize;
                match attr.array {
                    0 => decode_components(input, attr.format, components, attr.scale, &mut vertex.position[..components]),
                    1 => {
                        if components == 9 {
                            let mut value = [0.0f32; 9];
                            decode_components(input, attr.format, 9, attr.scale, &mut value);
                            vertex.normal[0].copy_from_slice(&value[..3]);
                            vertex.normal[1].copy_from_slice(&value[3..6]);
                            vertex.normal[2].copy_from_slice(&value[6..9]);
                        } else {
                            decode_components(input, attr.format, 3, attr.scale, &mut vertex.normal[0]);
                        }
                    }
                    2 | 3 => vertex.color[(attr.array - 2) as usize] = decode_color_f32(input, attr.format as u32),
                    4..=11 => decode_components(input, attr.format, components, attr.scale, &mut vertex.tex[(attr.array - 4) as usize][..components]),
                    _ => {}
                }
            } else {
                let width = attr.index_width as usize;
                let indices = attr.indices as usize;
                let part_element_size = attr.part_element_size as usize;
                let cp_stride = attr.cp_stride as u32;
                let components = attr.components as usize;
                for part in 0..indices {
                    let index = if width == 1 {
                        data[offset] as u32
                    } else {
                        u16::from_be_bytes([data[offset], data[offset + 1]]) as u32
                    };
                    offset += width;
                    if attr.array == 0 && index == if width == 1 { 255 } else { 65535 } {
                        vertex.valid = false;
                        continue;
                    }
                    let source = attr.cp_base.wrapping_add(index.wrapping_mul(cp_stride));
                    let input = ram_slice(ram, source, part_element_size)?;
                    match attr.array {
                        0 => decode_components(input, attr.format, components, attr.scale, &mut vertex.position[..components]),
                        1 => {
                            if indices == 3 {
                                decode_components(input, attr.format, 3, attr.scale, &mut vertex.normal[part]);
                            } else if components == 9 {
                                let mut value = [0.0f32; 9];
                                decode_components(input, attr.format, 9, attr.scale, &mut value);
                                vertex.normal[0].copy_from_slice(&value[..3]);
                                vertex.normal[1].copy_from_slice(&value[3..6]);
                                vertex.normal[2].copy_from_slice(&value[6..9]);
                            } else {
                                decode_components(input, attr.format, 3, attr.scale, &mut vertex.normal[0]);
                            }
                        }
                        2 | 3 => vertex.color[(attr.array - 2) as usize] = decode_color_f32(input, attr.format as u32),
                        4..=11 => decode_components(input, attr.format, components, attr.scale, &mut vertex.tex[(attr.array - 4) as usize][..components]),
                        _ => {}
                    }
                }
            }
        }
        // The color input slots are packed: a sole COLOR1 attribute feeds
        // lighting channel 0, while two attributes feed their own channels.
        if (self.cp[0x50] >> 13) & 3 == 0 && (self.cp[0x50] >> 15) & 3 != 0 {
            vertex.color[0] = vertex.color[1];
            vertex.color[1] = [1.0; 4];
        }
        Ok(vertex)
    }

    #[inline(always)]
    fn get_vat_size(&mut self, vat: usize) -> Result<usize, GxError> {
        if let Some(ref info) = self.fill.vat_cache[vat] {
            return Ok(info.size);
        }
        self.compute_cached_vat(vat)?;
        Ok(self.fill.vat_cache[vat].as_ref().unwrap().size)
    }

    #[inline(always)]
    fn get_cached_vat(&mut self, vat: usize) -> Result<CachedVat, GxError> {
        if let Some(info) = self.fill.vat_cache[vat] {
            return Ok(info);
        }
        self.compute_cached_vat(vat)
    }

    fn compute_cached_vat(&mut self, vat: usize) -> Result<CachedVat, GxError> {
        let size = self.vertex_size(vat)?;
        let attrs = self.attributes(vat);
        let mut active_attrs = [ActiveAttr::default(); 12];
        let mut active_count = 0;
        for &attr in &attrs {
            if attr.kind != 0 {
                let part_attr = if attr.indices == 3 {
                    Attribute {
                        components: 3,
                        ..attr
                    }
                } else {
                    attr
                };
                let part_element_size = part_attr.element_size()?;
                let direct_size = if attr.kind == 1 { attr.element_size()? } else { 0 };
                let index_width = if attr.kind == 2 { 1 } else if attr.kind == 3 { 2 } else { 0 };
                let scale = if attr.format < 4 {
                    2.0f32.powi(-(attr.fraction as i32))
                } else {
                    1.0
                };
                let cp_base = self.cp[0xa0 + attr.array];
                let cp_stride = self.cp[0xb0 + attr.array] & 255;
                active_attrs[active_count] = ActiveAttr {
                    kind: attr.kind as u8,
                    array: attr.array as u8,
                    format: attr.format as u8,
                    indices: attr.indices as u8,
                    direct_size: direct_size as u8,
                    index_width: index_width as u8,
                    part_element_size: part_element_size as u8,
                    components: attr.components as u8,
                    scale,
                    cp_base,
                    cp_stride: cp_stride as u16,
                };
                active_count += 1;
            }
        }
        let has_pos_matrix = self.cp[0x50] & 1 != 0;
        let tex_matrix_mask = ((self.cp[0x50] >> 1) & 0xff) as u8;
        let info = CachedVat { size, has_pos_matrix, tex_matrix_mask, active_count: active_count as u8, active_attrs };
        self.fill.vat_cache[vat] = Some(info);
        Ok(info)
    }

    fn draw(&mut self, command: u8, data: &[u8], count: usize, ram: &[u8]) -> Result<(), GxError> {
        if count == 0 {
            self.stats.draw_calls = self.stats.draw_calls.saturating_add(1);
            return Ok(());
        }
        if (self.cp[0x50] >> 9) & 3 == 0 {
            return Err(GxError::InvalidCommand(
                "primitive without position attribute",
            ));
        }
        let vat = (command & 7) as usize;
        let vat_info = self.get_cached_vat(vat)?;
        let size = vat_info.size;
        let default_tex_matrix = self.default_tex_matrices();
        let default_matrix = (self.cp[0x30] & 63) as u8;
        let mut decoded = Vertex::default();
        self.draw_vertices(command, count, ram, |gx, i| {
            decoded = gx.decode_vertex(&data[i * size..(i + 1) * size], &vat_info, &default_tex_matrix, default_matrix, ram)?;
            Ok(&decoded)
        })
    }

    /// The vertices of a draw from the FIFO, into `out`, as `draw` reads them (for the GX thread).
    fn decode_vertices(&mut self, command: u8, data: &[u8], count: usize, ram: &[u8], out: &mut Vec<Vertex>) -> Result<(), GxError> {
        if (self.cp[0x50] >> 9) & 3 == 0 {
            return Err(GxError::InvalidCommand("primitive without position attribute"));
        }
        let vat_info = self.get_cached_vat((command & 7) as usize)?;
        let size = vat_info.size;
        let default_tex_matrix = self.default_tex_matrices();
        let default_matrix = (self.cp[0x30] & 63) as u8;
        out.reserve(count);
        for i in 0..count {
            out.push(self.decode_vertex(&data[i * size..(i + 1) * size], &vat_info, &default_tex_matrix, default_matrix, ram)?);
        }
        Ok(())
    }

    fn default_tex_matrices(&self) -> [u8; 8] {
        std::array::from_fn(|index| {
            if index < 4 {
                ((self.cp[0x30] >> (6 + index * 6)) & 63) as u8
            } else {
                ((self.cp[0x40] >> ((index - 4) * 6)) & 63) as u8
            }
        })
    }

    /// What a draw's transforms depend on besides the matrices, which is the same from draw to
    /// draw until an XF register or a light changes.
    fn draw_setup(&self) -> DrawSetup {
        let projection: [f32; 6] = std::array::from_fn(|i| f32::from_bits(self.xf[0x1020 + i]));
        let is_perspective = self.xf[0x1026] == 0;
        let num_texgens = (self.xf[0x103f] & 15).min(8) as usize;
        let channels = self.xf[0x1009] & 3;
        let need_color0 = channels >= 1 || (0..num_texgens).any(|i| (self.xf[0x1040 + i] >> 4) & 7 == 2);
        let need_color1 = channels >= 2 || (0..num_texgens).any(|i| (self.xf[0x1040 + i] >> 4) & 7 == 3);
        let need_normal = (need_color0 && (self.xf[0x100e] & 2 != 0 || self.xf[0x1010] & 2 != 0))
            || (need_color1 && (self.xf[0x100f] & 2 != 0 || self.xf[0x1011] & 2 != 0));
        let need_norm_mtx = need_normal || (0..num_texgens).any(|i| (self.xf[0x1040 + i] >> 4) & 7 == 1);
        let light_channel0 = if need_color0 {
            Some(self.prepare_light_channel(0))
        } else {
            None
        };
        let light_channel1 = if need_color1 {
            Some(self.prepare_light_channel(1))
        } else {
            None
        };
        let has_dual_transform = self.xf[0x1012] & 1 != 0;
        let mut texgens = [TexGenConfig::default(); 8];
        for index in 0..num_texgens {
            let info = self.xf[0x1040 + index];
            let gen_type = (info >> 4) & 7;
            let source = (info >> 7) & 31;
            let post = self.xf[0x1050 + index];
            let emboss_light_pos = if gen_type == 1 {
                let light = 0x600 + (((info >> 15) & 7) as usize) * 16;
                [
                    f32::from_bits(self.xf[light + 10]),
                    f32::from_bits(self.xf[light + 11]),
                    f32::from_bits(self.xf[light + 12]),
                ]
            } else {
                [0.0; 3]
            };
            texgens[index] = TexGenConfig {
                info,
                gen_type,
                source,
                has_post: has_dual_transform,
                post_matrix: (post & 63) as usize,
                post_normalize: (post & 256) != 0,
                emboss_light_pos,
            };
        }
        let vp = self.viewport();
        DrawSetup { projection, is_perspective, num_texgens, channels, need_normal, need_norm_mtx, light_channel0, light_channel1, texgens, vp }
    }

    /// Transforms, lights and draws `count` vertices, each from `vertex`, of the primitive `command`.
    fn draw_vertices<V>(&mut self, command: u8, count: usize, ram: &[u8], mut vertex: V) -> Result<(), GxError>
    where
        V: FnMut(&Gx, usize) -> Result<*const Vertex, GxError>,
    {
        if self.fill.textures_dirty {
            self.validate_textures(ram)?;
            self.fill.textures_dirty = false;
        }
        if self.fill.setup.is_none() || self.fill.setup_lights[..] != self.xf[0x600..0x680] || self.fill.setup_registers[..] != self.xf[0x1000..0x1058] {
            self.fill.setup = Some(Box::new(self.draw_setup()));
            self.fill.setup_lights.copy_from_slice(&self.xf[0x600..0x680]);
            self.fill.setup_registers.copy_from_slice(&self.xf[0x1000..0x1058]);
        }
        let setup = self.fill.setup.take().unwrap();
        let DrawSetup { ref projection, is_perspective, num_texgens, channels, need_normal, need_norm_mtx, ref light_channel0, ref light_channel1, ref texgens, ref vp } = *setup;
        let mut mtx_cache = MatrixCache {
            matrix: 255,
            pos_mtx: [0.0; 12],
            norm_mtx: [0.0; 9],
        };
        // Each vertex transformed and lit once, though strips and fans share it among triangles
        // (in vectors the draws reuse).
        let mut transformed = std::mem::take(&mut self.fill.transformed);
        if transformed.len() < count {
            transformed.resize(count, VertexPair::default());
        }
        for i in 0..count {
            // Safety: the pointer is to a vertex `vertex` keeps until it is next called.
            let vertex = unsafe { &*vertex(self, i)? };
            let pair = &mut transformed[i];
            pair.valid = vertex.valid;
            if vertex.valid {
                self.update_matrix_cache(&mut mtx_cache, vertex.matrix, need_norm_mtx);
                self.transform(
                    vertex,
                    &mtx_cache,
                    projection,
                    is_perspective,
                    num_texgens,
                    texgens,
                    light_channel0.as_ref(),
                    light_channel1.as_ref(),
                    channels,
                    need_normal,
                    &mut pair.clip,
                );
                vp.screen_into(&pair.clip, &mut pair.screen);
            }
        }
        let mut triangle = |i0: usize, i1: usize, i2: usize| {
            let (a, b, c) = (&transformed[i0], &transformed[i1], &transformed[i2]);
            if a.valid && b.valid && c.valid {
                self.clip_triangle([a, b, c], vp);
            }
            self.stats.primitives = self.stats.primitives.saturating_add(1);
        };
        match command & 0xf8 {
            0x80 | 0x88 => {
                for i in (0..count.saturating_sub(3)).step_by(4) {
                    triangle(i, i + 1, i + 2);
                    triangle(i, i + 2, i + 3);
                }
            }
            0x90 => {
                for i in (0..count.saturating_sub(2)).step_by(3) {
                    triangle(i, i + 1, i + 2);
                }
            }
            0x98 => {
                for i in 2..count {
                    if i & 1 == 0 {
                        triangle(i - 2, i - 1, i);
                    } else {
                        triangle(i - 1, i - 2, i);
                    }
                }
            }
            0xa0 => {
                for i in 2..count {
                    triangle(0, i - 1, i);
                }
            }
            0xa8 | 0xb0 => {
                let step = if command & 0xf8 == 0xa8 { 2 } else { 1 };
                for i in (0..count.saturating_sub(1)).step_by(step) {
                    let (aa, bb) = (&transformed[i], &transformed[i + 1]);
                    if aa.valid && bb.valid {
                        self.line(aa.clip, bb.clip, vp);
                    }
                    self.stats.primitives = self.stats.primitives.saturating_add(1);
                }
            }
            0xb8 => {
                for vertex in transformed[..count].iter().filter(|vertex| vertex.valid) {
                    self.point(vertex.clip, vp);
                    self.stats.primitives = self.stats.primitives.saturating_add(1);
                }
            }
            _ => return Err(GxError::UnknownCommand(command)),
        }
        self.fill.transformed = transformed;
        self.fill.setup = Some(setup);
        self.rasterize(ram);
        self.stats.draw_calls = self.stats.draw_calls.saturating_add(1);
        self.stats.vertices = self.stats.vertices.saturating_add(count as u64);
        // The fill: four pixel pipelines at 162 MHz, a clock a TEV stage, are three quarters of a
        // CPU clock a fragment for each stage.
        let stages = u64::from((self.bp[0] >> 10) & 15) + 1;
        self.cycles += std::mem::take(&mut self.fragments) * stages * 3 / 4;
        Ok(())
    }

    #[inline(always)]
    fn update_matrix_cache(&self, cache: &mut MatrixCache, matrix: u8, need_normal: bool) {
        if cache.matrix == matrix {
            return;
        }
        cache.matrix = matrix;
        let base = (matrix as usize) * 4;
        if base + 11 < 0x100 {
            cache.pos_mtx = [
                f32::from_bits(self.xf[base]),
                f32::from_bits(self.xf[base + 1]),
                f32::from_bits(self.xf[base + 2]),
                f32::from_bits(self.xf[base + 3]),
                f32::from_bits(self.xf[base + 4]),
                f32::from_bits(self.xf[base + 5]),
                f32::from_bits(self.xf[base + 6]),
                f32::from_bits(self.xf[base + 7]),
                f32::from_bits(self.xf[base + 8]),
                f32::from_bits(self.xf[base + 9]),
                f32::from_bits(self.xf[base + 10]),
                f32::from_bits(self.xf[base + 11]),
            ];
        } else {
            cache.pos_mtx = [0.0; 12];
        }
        if need_normal {
            let base = 0x400 + ((matrix & 31) as usize) * 3;
            cache.norm_mtx = [
                f32::from_bits(self.xf[base]),
                f32::from_bits(self.xf[base + 1]),
                f32::from_bits(self.xf[base + 2]),
                f32::from_bits(self.xf[base + 3]),
                f32::from_bits(self.xf[base + 4]),
                f32::from_bits(self.xf[base + 5]),
                f32::from_bits(self.xf[base + 6]),
                f32::from_bits(self.xf[base + 7]),
                f32::from_bits(self.xf[base + 8]),
            ];
        }
    }

    fn prepare_light_channel(&self, channel: usize) -> LightChannel {
        let material = self.xf[0x100c + channel].to_be_bytes();
        let ambient = self.xf[0x100a + channel].to_be_bytes();
        let control_rgb = self.xf[0x100e + channel];
        let control_a = self.xf[0x1010 + channel];
        let mask_rgb = if control_rgb & 2 != 0 {
            (((control_rgb >> 2) & 15) | ((control_rgb >> 7) & 0xf0)) as u8
        } else {
            0
        };
        let mask_a = if control_a & 2 != 0 {
            (((control_a >> 2) & 15) | ((control_a >> 7) & 0xf0)) as u8
        } else {
            0
        };
        let active_mask = mask_rgb | mask_a;
        let same_control = control_rgb == control_a;
        let mut lights = [ActiveLight::default(); 8];
        let mut num_lights = 0;
        if active_mask != 0 {
            for light in 0..8 {
                if (active_mask & (1 << light)) != 0 {
                    let base = 0x600 + light * 16;
                    let c = self.xf[base + 3].to_be_bytes();
                    let atten = [
                        f32::from_bits(self.xf[base + 7]),
                        f32::from_bits(self.xf[base + 8]),
                        f32::from_bits(self.xf[base + 9]),
                    ];
                    lights[num_lights] = ActiveLight {
                        color: [c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32],
                        position: [
                            f32::from_bits(self.xf[base + 10]),
                            f32::from_bits(self.xf[base + 11]),
                            f32::from_bits(self.xf[base + 12]),
                        ],
                        direction: [
                            f32::from_bits(self.xf[base + 13]),
                            f32::from_bits(self.xf[base + 14]),
                            f32::from_bits(self.xf[base + 15]),
                        ],
                        cosine: [
                            f32::from_bits(self.xf[base + 4]),
                            f32::from_bits(self.xf[base + 5]),
                            f32::from_bits(self.xf[base + 6]),
                        ],
                        attenuation: atten,
                        norm_attenuation: normalize(atten),
                        light_idx: light as u8,
                    };
                    num_lights += 1;
                }
            }
        }
        LightChannel {
            material,
            ambient,
            control_rgb,
            control_a,
            mask_rgb,
            mask_a,
            same_control,
            lights,
            num_lights,
        }
    }

    #[inline(always)]
    fn eval_light_channel(
        &self,
        lc: &LightChannel,
        vertex: &Vertex,
        position: [f32; 3],
        normal: [f32; 3],
        channel: usize,
    ) -> [f32; 4] {
        let mut out = [0.0f32; 4];
        let v_col = &vertex.color[channel];

        let mat_r = if lc.control_rgb & 1 != 0 { round(v_col[0] * 255.0) as u32 } else { lc.material[0] as u32 };
        let mat_g = if lc.control_rgb & 1 != 0 { round(v_col[1] * 255.0) as u32 } else { lc.material[1] as u32 };
        let mat_b = if lc.control_rgb & 1 != 0 { round(v_col[2] * 255.0) as u32 } else { lc.material[2] as u32 };
        let mat_a = if lc.control_a & 1 != 0 { round(v_col[3] * 255.0) as u32 } else { lc.material[3] as u32 };

        let mut illum_a = if lc.control_a & 64 != 0 { v_col[3] * 255.0 } else { lc.ambient[3] as f32 };

        if lc.control_rgb & 2 == 0 {
            out[0] = mat_r as f32 / 255.0;
            out[1] = mat_g as f32 / 255.0;
            out[2] = mat_b as f32 / 255.0;
        } else {
            let mut illum_r = if lc.control_rgb & 64 != 0 { v_col[0] * 255.0 } else { lc.ambient[0] as f32 };
            let mut illum_g = if lc.control_rgb & 64 != 0 { v_col[1] * 255.0 } else { lc.ambient[1] as f32 };
            let mut illum_b = if lc.control_rgb & 64 != 0 { v_col[2] * 255.0 } else { lc.ambient[2] as f32 };

            let attn_fn = (lc.control_rgb >> 9) & 3;
            let diff_fn = (lc.control_rgb >> 7) & 3;
            let norm_attn = (lc.control_rgb >> 7) & 3 != 0;

            for light in &lc.lights[..lc.num_lights] {
                if (lc.mask_rgb & (1 << light.light_idx)) == 0 {
                    continue;
                }
                let delta = [
                    light.position[0] - position[0],
                    light.position[1] - position[1],
                    light.position[2] - position[2],
                ];
                let distance2 = dot(delta, delta);
                let distance = distance2.sqrt();
                let mut direction = normalize(delta);
                let factor = match attn_fn {
                    0 | 2 => {
                        if direction == [0.0; 3] {
                            direction = normal;
                        }
                        1.0
                    }
                    1 => {
                        let angle = if dot(direction, normal) >= 0.0 {
                            dot(light.direction, normal).max(0.0)
                        } else {
                            0.0
                        };
                        let attenuation = if norm_attn {
                            light.norm_attenuation
                        } else {
                            light.attenuation
                        };
                        safe_divide(
                            polynomial(light.cosine, angle).max(0.0),
                            polynomial(attenuation, angle),
                        )
                    }
                    _ => {
                        let angle = dot(direction, light.direction).max(0.0);
                        safe_divide(
                            polynomial(light.cosine, angle).max(0.0),
                            light.attenuation[0] + light.attenuation[1] * distance + light.attenuation[2] * distance2,
                        )
                    }
                };
                let diffuse = match diff_fn {
                    0 => 1.0,
                    1 => dot(direction, normal),
                    _ => dot(direction, normal).max(0.0),
                };
                illum_r += (light.color[0] * factor) * diffuse;
                illum_g += (light.color[1] * factor) * diffuse;
                illum_b += (light.color[2] * factor) * diffuse;
                if lc.same_control {
                    illum_a += (light.color[3] * factor) * diffuse;
                }
            }

            let ir = illum_r.clamp(0.0, 255.0) as u32;
            let ig = illum_g.clamp(0.0, 255.0) as u32;
            let ib = illum_b.clamp(0.0, 255.0) as u32;

            let lit_r = (mat_r * (ir + (ir >> 7))) >> 8;
            let lit_g = (mat_g * (ig + (ig >> 7))) >> 8;
            let lit_b = (mat_b * (ib + (ib >> 7))) >> 8;

            out[0] = lit_r as f32 / 255.0;
            out[1] = lit_g as f32 / 255.0;
            out[2] = lit_b as f32 / 255.0;
        }

        if lc.control_a & 2 == 0 {
            out[3] = mat_a as f32 / 255.0;
        } else if lc.same_control {
            let ia = illum_a.clamp(0.0, 255.0) as u32;
            let lit_a = (mat_a * (ia + (ia >> 7))) >> 8;
            out[3] = lit_a as f32 / 255.0;
        } else {
            let attn_fn = (lc.control_a >> 9) & 3;
            let diff_fn = (lc.control_a >> 7) & 3;
            let norm_attn = (lc.control_a >> 7) & 3 != 0;
            for light in &lc.lights[..lc.num_lights] {
                if (lc.mask_a & (1 << light.light_idx)) == 0 {
                    continue;
                }
                let delta = [
                    light.position[0] - position[0],
                    light.position[1] - position[1],
                    light.position[2] - position[2],
                ];
                let distance2 = dot(delta, delta);
                let distance = distance2.sqrt();
                let mut direction = normalize(delta);
                let factor = match attn_fn {
                    0 | 2 => {
                        if direction == [0.0; 3] {
                            direction = normal;
                        }
                        1.0
                    }
                    1 => {
                        let angle = if dot(direction, normal) >= 0.0 {
                            dot(light.direction, normal).max(0.0)
                        } else {
                            0.0
                        };
                        let attenuation = if norm_attn {
                            light.norm_attenuation
                        } else {
                            light.attenuation
                        };
                        safe_divide(
                            polynomial(light.cosine, angle).max(0.0),
                            polynomial(attenuation, angle),
                        )
                    }
                    _ => {
                        let angle = dot(direction, light.direction).max(0.0);
                        safe_divide(
                            polynomial(light.cosine, angle).max(0.0),
                            light.attenuation[0] + light.attenuation[1] * distance + light.attenuation[2] * distance2,
                        )
                    }
                };
                let diffuse = match diff_fn {
                    0 => 1.0,
                    1 => dot(direction, normal),
                    _ => dot(direction, normal).max(0.0),
                };
                illum_a += (light.color[3] * factor) * diffuse;
            }
            let ia = illum_a.clamp(0.0, 255.0) as u32;
            let lit_a = (mat_a * (ia + (ia >> 7))) >> 8;
            out[3] = lit_a as f32 / 255.0;
        }

        out
    }

    #[inline(always)]
    fn transform(
        &self,
        vertex: &Vertex,
        mtx_cache: &MatrixCache,
        projection: &[f32; 6],
        is_perspective: bool,
        num_texgens: usize,
        texgens: &[TexGenConfig; 8],
        light_channel0: Option<&LightChannel>,
        light_channel1: Option<&LightChannel>,
        channels: u32,
        need_normal: bool,
        out: &mut ClipVertex,
    ) {
        let px = vertex.position[0];
        let py = vertex.position[1];
        let pz = vertex.position[2];
        let eye = [
            mtx_cache.pos_mtx[0] * px + mtx_cache.pos_mtx[1] * py + mtx_cache.pos_mtx[2] * pz + mtx_cache.pos_mtx[3],
            mtx_cache.pos_mtx[4] * px + mtx_cache.pos_mtx[5] * py + mtx_cache.pos_mtx[6] * pz + mtx_cache.pos_mtx[7],
            mtx_cache.pos_mtx[8] * px + mtx_cache.pos_mtx[9] * py + mtx_cache.pos_mtx[10] * pz + mtx_cache.pos_mtx[11],
        ];

        let position = if is_perspective {
            [
                projection[0] * eye[0] + projection[1] * eye[2],
                projection[2] * eye[1] + projection[3] * eye[2],
                projection[4] * eye[2] + projection[5],
                -eye[2],
            ]
        } else {
            [
                projection[0] * eye[0] + projection[1],
                projection[2] * eye[1] + projection[3],
                projection[4] * eye[2] + projection[5],
                1.0,
            ]
        };

        let normal = if need_normal {
            let nx = vertex.normal[0][0];
            let ny = vertex.normal[0][1];
            let nz = vertex.normal[0][2];
            normalize([
                mtx_cache.norm_mtx[0] * nx + mtx_cache.norm_mtx[1] * ny + mtx_cache.norm_mtx[2] * nz,
                mtx_cache.norm_mtx[3] * nx + mtx_cache.norm_mtx[4] * ny + mtx_cache.norm_mtx[5] * nz,
                mtx_cache.norm_mtx[6] * nx + mtx_cache.norm_mtx[7] * ny + mtx_cache.norm_mtx[8] * nz,
            ])
        } else {
            [0.0, 0.0, 1.0]
        };

        let color0 = if let Some(lc) = light_channel0 {
            self.eval_light_channel(lc, vertex, eye, normal, 0)
        } else {
            [0.0; 4]
        };
        let color1 = if let Some(lc) = light_channel1 {
            self.eval_light_channel(lc, vertex, eye, normal, 1)
        } else {
            [0.0; 4]
        };
        let mut color = [color0, color1];

        // Coordinates past the generated ones keep the vertex's, with q 1.
        let tex = &mut out.tex;
        for (coordinate, &[s, t]) in tex.iter_mut().zip(&vertex.tex) {
            *coordinate = [s, t, 1.0];
        }
        for index in 0..num_texgens {
            let tg = &texgens[index];
            if tg.gen_type == 1 {
                let direction = normalize([
                    tg.emboss_light_pos[0] - eye[0],
                    tg.emboss_light_pos[1] - eye[1],
                    tg.emboss_light_pos[2] - eye[2],
                ]);
                let binormal = |which: usize| -> [f32; 3] {
                    [
                        mtx_cache.norm_mtx[0] * vertex.normal[which][0]
                            + mtx_cache.norm_mtx[1] * vertex.normal[which][1]
                            + mtx_cache.norm_mtx[2] * vertex.normal[which][2],
                        mtx_cache.norm_mtx[3] * vertex.normal[which][0]
                            + mtx_cache.norm_mtx[4] * vertex.normal[which][1]
                            + mtx_cache.norm_mtx[5] * vertex.normal[which][2],
                        mtx_cache.norm_mtx[6] * vertex.normal[which][0]
                            + mtx_cache.norm_mtx[7] * vertex.normal[which][1]
                            + mtx_cache.norm_mtx[8] * vertex.normal[which][2],
                    ]
                };
                let source = tex[((tg.info >> 12) & 7) as usize];
                tex[index] = [source[0] + dot(direction, binormal(1)), source[1] + dot(direction, binormal(2)), source[2]];
                continue;
            }
            if matches!(tg.gen_type, 2 | 3) {
                let channel = color[tg.gen_type as usize - 2];
                tex[index] = [channel[0], channel[1], 1.0];
                continue;
            }
            let output = &mut tex[index];
            let input = if tg.source == 0 {
                vertex.position
            } else if matches!(tg.source, 1 | 3 | 4) {
                vertex.normal[match tg.source {
                    1 => 0,
                    3 => 1,
                    _ => 2,
                }]
            } else if (5..=12).contains(&tg.source) {
                [
                    vertex.tex[(tg.source - 5) as usize][0],
                    vertex.tex[(tg.source - 5) as usize][1],
                    1.0,
                ]
            } else {
                [0.0, 0.0, 1.0]
            };
            let mut input = input.map(|value| if value.is_nan() { 1.0 } else { value });
            if tg.info & 4 == 0 {
                input[2] = 1.0;
            }
            let matrix = vertex.tex_matrix[index] as usize;
            let mut transformed = if matrix == 60 {
                [input[0], input[1], 1.0]
            } else {
                [0.0; 3]
            };
            if matrix != 60 {
                for (row, value) in transformed.iter_mut().enumerate() {
                    let base = matrix * 4 + row * 4;
                    if base + 3 < 0x100 {
                        *value = f32::from_bits(self.xf[base]) * input[0]
                            + f32::from_bits(self.xf[base + 1]) * input[1]
                            + f32::from_bits(self.xf[base + 2]) * input[2]
                            + f32::from_bits(self.xf[base + 3]);
                    }
                }
            }
            if tg.has_post {
                if tg.post_normalize {
                    let length = (transformed[0] * transformed[0] + transformed[1] * transformed[1] + transformed[2] * transformed[2]).sqrt();
                    if length != 0.0 {
                        for value in &mut transformed {
                            *value /= length;
                        }
                    }
                }
                let original = transformed;
                let base = 0x500 + tg.post_matrix * 4;
                for (row, value) in transformed.iter_mut().enumerate() {
                    let rbase = base + row * 4;
                    if rbase + 3 < 0x600 {
                        *value = f32::from_bits(self.xf[rbase]) * original[0]
                            + f32::from_bits(self.xf[rbase + 1]) * original[1]
                            + f32::from_bits(self.xf[rbase + 2]) * original[2]
                            + f32::from_bits(self.xf[rbase + 3]);
                    }
                }
            }
            let q = if tg.info & 2 != 0 { transformed[2] } else { 1.0 };
            *output = if q == 0.0 {
                [(transformed[0] / 2.0).clamp(-1.0, 1.0), (transformed[1] / 2.0).clamp(-1.0, 1.0), 0.0]
            } else {
                [transformed[0], transformed[1], q]
            };
        }
        if channels == 0 {
            color[0] = [0.0; 4];
        }
        if channels <= 1 {
            color[1] = [0.0; 4];
        }
        out.position = position;
        out.color = color;
        out.clip_code = clip_code(position);
    }

    #[inline(always)]
    fn viewport(&self) -> Viewport {
        Viewport {
            scale_x: f32::from_bits(self.xf[0x101a]),
            offset_x: f32::from_bits(self.xf[0x101d]),
            scale_y: f32::from_bits(self.xf[0x101b]),
            offset_y: f32::from_bits(self.xf[0x101e]),
            scale_z: f32::from_bits(self.xf[0x101c]),
            offset_z: f32::from_bits(self.xf[0x101f]),
        }
    }

    fn clip_triangle(&mut self, triangle: [&VertexPair; 3], vp: &Viewport) {
        let m0 = triangle[0].clip.clip_code;
        let m1 = triangle[1].clip.clip_code;
        let m2 = triangle[2].clip.clip_code;

        // Wholly inside every plane (most triangles): clipping would give the triangle back.
        if (m0 | m1 | m2) == 0 {
            self.push_triangle([&triangle[0].screen, &triangle[1].screen, &triangle[2].screen], true);
            return;
        }

        // Trivial reject: all 3 vertices are outside the same plane.
        if (m0 & m1 & m2) != 0 {
            return;
        }

        let clip_tri = [triangle[0].clip, triangle[1].clip, triangle[2].clip];
        // Sutherland-Hodgman against each plane that is crossed.
        let active_planes = m0 | m1 | m2;
        const CORNERS: usize = 16;
        let mut polygon = [clip_tri[0]; CORNERS];
        let mut input = [clip_tri[0]; CORNERS];
        polygon[..3].copy_from_slice(&clip_tri);
        let mut count = 3;
        for plane in 0..6 {
            if (active_planes & (1 << plane)) == 0 {
                continue;
            }
            if count == 0 {
                return;
            }
            let corners = count;
            input[..corners].copy_from_slice(&polygon[..corners]);
            count = 0;
            let mut previous = input[corners - 1];
            let mut prev_distance = distance(previous, plane);
            for &current in &input[..corners] {
                let current_distance = distance(current, plane);
                let crossing = (prev_distance >= 0.0) != (current_distance >= 0.0);
                if count + usize::from(crossing) + usize::from(current_distance >= 0.0) > CORNERS {
                    return self.clip_polygon(clip_tri, vp);
                }
                if crossing {
                    polygon[count] = interpolate(previous, current, prev_distance / (prev_distance - current_distance));
                    count += 1;
                }
                if current_distance >= 0.0 {
                    polygon[count] = current;
                    count += 1;
                }
                previous = current;
                prev_distance = current_distance;
            }
        }
        if count < 3 {
            return;
        }
        let polygon = &polygon[..count];
        let first = vp.screen(polygon[0]);
        for i in 2..polygon.len() {
            self.push_triangle([&first, &vp.screen(polygon[i - 1]), &vp.screen(polygon[i])], true);
        }
    }

    /// `clip_triangle`'s clipping in vectors, for a polygon rounding grew past its arrays.
    #[cold]
    fn clip_polygon(&mut self, triangle: [ClipVertex; 3], vp: &Viewport) {
        let mut polygon = triangle.to_vec();
        for plane in 0..6 {
            if polygon.is_empty() {
                return;
            }
            let input = std::mem::take(&mut polygon);
            let mut previous = input[input.len() - 1];
            let mut prev_distance = distance(previous, plane);
            for current in input {
                let current_distance = distance(current, plane);
                if (prev_distance >= 0.0) != (current_distance >= 0.0) {
                    polygon.push(interpolate(previous, current, prev_distance / (prev_distance - current_distance)));
                }
                if current_distance >= 0.0 {
                    polygon.push(current);
                }
                previous = current;
                prev_distance = current_distance;
            }
        }
        if polygon.len() < 3 {
            return;
        }
        let first = vp.screen(polygon[0]);
        for i in 2..polygon.len() {
            self.push_triangle([&first, &vp.screen(polygon[i - 1]), &vp.screen(polygon[i])], true);
        }
    }

    fn precompute_texture(&self, unit: usize, ram: &[u8]) -> PrecomputedTexture {
        let mode = self.bp[texture_register(unit, 0x80)];
        let limits = self.bp[texture_register(unit, 0x84)];
        let image = self.bp[texture_register(unit, 0x88)];
        let format = image >> 20;
        let Ok((bw, bh, block)) = texture_layout(format) else {
            return PrecomputedTexture::default();
        };
        let (bw_shift, bh_shift) = (bw.trailing_zeros(), bh.trailing_zeros());
        let (bw_mask, bh_mask) = ((1 << bw_shift) - 1, (1 << bh_shift) - 1);
        let blocks = |width: usize, height: usize| ((width + bw - 1) >> bw_shift) * ((height + bh - 1) >> bh_shift) * block;
        let base = ((self.bp[texture_register(unit, 0x94)] << 5) & 0x1fff_ffff) as usize;
        let tlut = self.bp[texture_register(unit, 0x98)];

        let mut width = (image & 1023) as usize + 1;
        let mut height = ((image >> 10) & 1023) as usize + 1;
        let mut offset = 0;
        let mut levels = [TexLevel::default(); 11];

        for l in 0..11u32 {
            let level_width = ((image & 1023) as usize >> l) + 1;
            let level_height = (((image >> 10) & 1023) as usize >> l) + 1;
            let is_oob = l > 0 && base + offset + blocks(level_width, level_height) > ram.len();

            let (view, actual_level, w, h) = if is_oob {
                (levels[0].view, 0, levels[0].width, levels[0].height)
            } else {
                (
                    TextureView {
                        format,
                        base: base + offset,
                        row_blocks: (level_width + bw - 1) >> bw_shift,
                        bw_shift,
                        bh_shift,
                        bw_mask,
                        bh_mask,
                        block,
                        tlut,
                    },
                    l,
                    level_width,
                    level_height,
                )
            };

            let mask_s = (w & (w - 1) == 0).then_some(w as i32 - 1);
            let mask_t = (h & (h - 1) == 0).then_some(h as i32 - 1);

            levels[l as usize] = TexLevel {
                view,
                width: w,
                height: h,
                level: actual_level,
                size_mask_s: mask_s,
                size_mask_t: mask_t,
            };

            (width, height) = (width.max(bw), height.max(bh));
            offset += blocks(width, height);
            (width, height) = (width >> 1, height >> 1);
        }

        PrecomputedTexture {
            enabled: true,
            filter: (mode >> 5) & 3,
            bias: i32::from(((mode >> 9) & 255) as u8 as i8) >> 1,
            diagonal: mode & 256 != 0,
            linear_min: mode & 128 != 0,
            linear_mag: mode & 16 != 0,
            min_lod: (limits & 255) as i32,
            max_lod: ((limits >> 8) & 255) as i32,
            wrap_s: mode & 3,
            wrap_t: (mode >> 2) & 3,
            levels,
        }
    }

    fn render_context(&self, ram: &[u8]) -> RenderContext {
        let num_stages = ((self.bp[0] >> 10) & 15) as usize;
        let texgens = (self.bp[0] & 15) as usize;
        let texgens_clamp = match texgens {
            0 => 8,
            count => count.min(8),
        };
        let indirect_count = ((self.bp[0] >> 16) & 7).min(4) as usize;
        let coord_sizes: [[f32; 2]; 8] = std::array::from_fn(|c| {
            let size = |register: usize| ((self.bp[0x30 + c * 2 + register] & 0xffff) + 1) as f32;
            [size(0), size(1)]
        });
        let tex_scales: [[f32; 2]; 8] = std::array::from_fn(|c| {
            [coord_sizes[c][0] * 128.0, coord_sizes[c][1] * 128.0]
        });
        let swap_tables: [[usize; 4]; 4] = std::array::from_fn(|index| {
            let a = self.bp[0xf6 + index * 2];
            let b = self.bp[0xf7 + index * 2];
            [
                (a & 3) as usize,
                ((a >> 2) & 3) as usize,
                (b & 3) as usize,
                ((b >> 2) & 3) as usize,
            ]
        });
        let indirect_descs: [(usize, usize, u32, u32); 4] = std::array::from_fn(|stage| {
            let reference = self.bp[0x27] >> (6 * stage);
            let coord = ((reference >> 3) & 7) as usize;
            let scale = self.bp[0x25 + stage / 2] >> ((stage & 1) * 8);
            let map = (reference & 7) as usize;
            (coord, map, scale & 15, (scale >> 4) & 15)
        });
        let stages: [TevStageDesc; 16] = std::array::from_fn(|stage| {
            let order = self.bp[0x28 + stage / 2] >> ((stage & 1) * 12);
            let ce = self.bp[0xc0 + stage * 2];
            let ae = self.bp[0xc1 + stage * 2];
            let command = self.bp[0x10 + stage] & 0x1f_ffff;
            let coord = ((order >> 3) & 7) as usize;
            let map = (order & 7) as usize;
            let ras_mode = (order >> 7) & 7;
            let tex_enabled = order & 64 != 0;
            let ksel = self.bp[0xf6 + stage / 2] >> ((stage & 1) * 10);
            let kc_val = self.konst_value((ksel >> 4) & 31, false);
            let ka = self.konst_value((ksel >> 9) & 31, true)[3];
            let c_sel = [
                ((ce >> 12) & 15) as u8,
                ((ce >> 8) & 15) as u8,
                ((ce >> 4) & 15) as u8,
                (ce & 15) as u8,
            ];
            let a_sel = [
                ((ae >> 13) & 7) as u8,
                ((ae >> 10) & 7) as u8,
                ((ae >> 7) & 7) as u8,
                ((ae >> 4) & 7) as u8,
            ];
            let arith_c = make_tev_arith(ce, true);
            let arith_a = make_tev_arith(ae, false);
            let ras_swap = swap_tables[(ae & 3) as usize];
            let tex_swap = swap_tables[((ae >> 2) & 3) as usize];
            let dest_c = ((ce >> 22) & 3) as usize;
            let dest_a = ((ae >> 22) & 3) as usize;
            TevStageDesc {
                command,
                coord,
                map,
                ras_mode,
                tex_enabled,
                kc: [kc_val[0], kc_val[1], kc_val[2]],
                ka,
                c_sel,
                a_sel,
                arith_c,
                arith_a,
                ras_swap,
                tex_swap,
                dest_c,
                dest_a,
            }
        });
        let textures: [PrecomputedTexture; 8] = std::array::from_fn(|unit| {
            self.precompute_texture(unit, ram)
        });
        let zmode = self.bp[0x40];
        let early_depth = self.bp[0x43] & 64 != 0;
        let z_texture = (self.bp[0xf5] >> 2) & 3;
        let depth_func = (zmode >> 1) & 7;
        let depth_test = zmode & 1 != 0;
        let depth_update = zmode & 16 != 0;
        let early_depth_test = depth_test && (early_depth || z_texture == 0);
        let early_depth_update = early_depth && depth_update;
        let late_depth_test = depth_test && !early_depth;
        let late_depth_update = depth_test && !early_depth && depth_update;
        let alpha = self.bp[0xf3];
        let alpha_func0 = (alpha >> 16) & 7;
        let alpha_ref0 = alpha & 255;
        let alpha_func1 = (alpha >> 19) & 7;
        let alpha_ref1 = (alpha >> 8) & 255;
        let alpha_op = (alpha >> 22) & 3;
        let alpha_always_pass = alpha_func0 == 7 && alpha_func1 == 7 && alpha_op != 2;
        let blend = self.bp[0x41];
        let rgba6 = self.bp[0x43] & 7 == 1;
        let blend_op = if blend & 1 != 0 {
            BlendOp::Blend {
                src_fn: (blend >> 8) & 7,
                dst_fn: (blend >> 5) & 7,
                subtract: blend & 0x800 != 0,
            }
        } else if blend & 2 != 0 {
            BlendOp::Logic((blend >> 12) & 15)
        } else {
            BlendOp::Opaque
        };
        let write_color = blend & 8 != 0;
        let write_alpha = blend & 16 != 0 && rgba6;
        let fog_active = (self.bp[0xf1] >> 21) & 7 != 0;
        let const_alpha = if self.bp[0x42] & 256 != 0 {
            Some(self.bp[0x42] & 255)
        } else {
            None
        };
        let needs_lod = self.needs_level_of_detail();
        let cull_mode = (self.bp[0] >> 14) & 3;
        let scissor = self.scissor();
        let need_color0 = stages[..=num_stages].iter().any(|s| s.ras_mode == 0);
        let need_color1 = stages[..=num_stages].iter().any(|s| s.ras_mode == 1);
        RenderContext {
            num_stages,
            texgens,
            texgens_clamp,
            indirect_count,
            coord_sizes,
            tex_scales,
            indirect_descs,
            stages,
            textures,
            z_texture,
            depth_func,
            early_depth_test,
            early_depth_update,
            late_depth_test,
            late_depth_update,
            alpha_func0,
            alpha_ref0,
            alpha_func1,
            alpha_ref1,
            alpha_op,
            alpha_always_pass,
            blend,
            blend_op,
            write_color,
            write_alpha,
            rgba6,
            fog_active,
            const_alpha,
            needs_lod,
            cull_mode,
            scissor,
            need_color0,
            need_color1,
        }
    }

    /// Fills the draw's primitives in this thread's rows of the EFB, in order.
    fn fill_items(&self, items: &[Item], rows: &mut Rows, ram: &[u8], ctx: &RenderContext) {
        for item in items {
            self.triangle(item, rows, ram, ctx);
        }
    }

    /// Fills the draw's primitives gathered in `fill.items`: on this thread, or, for a draw large
    /// enough to pay for waking them, on every fill thread, each filling every n-th row of the EFB
    /// with all the primitives in order. Each pixel has one thread, so the picture and the counts
    /// are the same whatever the threads.
    fn rasterize(&mut self, ram: &[u8]) {
        if self.fill.items.is_empty() {
            return;
        }
        let _phase = crate::phase::enter(crate::phase::FILL);
        let items = std::mem::take(&mut self.fill.items);
        let area: f32 = items.iter().map(Item::area).sum();
        let parts = if area < PARALLEL_AREA { 1 } else { self.fill.threads.max(1) };
        let ctx = if self.fill.bp_generation != self.fill.cached_bp_gen
            || self.fill.textures_dirty
            || self.fill.context.is_none()
            || self.bp != self.fill.cached_bp
        {
            let ctx = self.render_context(ram);
            self.fill.context = Some(ctx);
            self.fill.context_id += 1;
            self.fill.cached_bp_gen = self.fill.bp_generation;
            self.fill.cached_bp = self.bp;
            self.fill.textures_dirty = false;
            ctx
        } else {
            self.fill.context.unwrap()
        };

        if self.fill.gpu {
            let needs_fetch = matches!(ctx.blend_op, BlendOp::Logic(f) if logic_reads_destination(f));
            if !needs_fetch || self.fill.renderer.get_mut().unwrap().as_ref().is_some_and(|gpu| gpu.framebuffer_fetch()) {
                self.draw_on_gpu(&items, &ctx, ram);
                self.fill.items = items;
                self.fill.items.clear();
                return;
            }
            // Without framebuffer fetch, overlapping primitives must still
            // see each other's results. Resume on the CPU until the next GPU draw.
            self.fetch_efb(EfbRect { x: 0, y: 0, width: WIDTH, height: HEIGHT }, true);
            self.fill.efb_on_gpu = false;
            self.fill.upload_efb = true;
        }
        if parts <= 1 {
            let mut local_rows = Rows {
                pixels: self.pixels.as_mut_ptr(),
                alpha: self.alpha.as_mut_ptr(),
                depth: self.depth.as_mut_ptr(),
                first: 0,
                step: 1,
                fragments: 0,
                written: 0,
            };
            self.fill_items(&items, &mut local_rows, ram, &ctx);
            self.fragments += local_rows.fragments;
            self.stats.pixels = self.stats.pixels.saturating_add(local_rows.written);
        } else {
            if self.fill.pool.as_ref().is_none_or(|pool| pool.parts() != parts) {
                self.fill.pool = Some(Pool::new(parts - 1));
            }
            struct SyncRow(std::cell::UnsafeCell<Rows>);
            unsafe impl Sync for SyncRow {}

            let (pixels, alpha, depth) = (self.pixels.as_mut_ptr(), self.alpha.as_mut_ptr(), self.depth.as_mut_ptr());
            let make_rows = |first| {
                SyncRow(std::cell::UnsafeCell::new(Rows {
                    pixels,
                    alpha,
                    depth,
                    first,
                    step: parts,
                    fragments: 0,
                    written: 0,
                }))
            };
            // Keep the allocation-free path on four-core boards, while supporting the host's
            // available_parallelism() on machines with more cores.
            let stack_rows: [SyncRow; 4] = std::array::from_fn(make_rows);
            let heap_rows;
            let sync_rows = if parts <= stack_rows.len() {
                &stack_rows[..parts]
            } else {
                heap_rows = (0..parts).map(make_rows).collect::<Vec<_>>();
                &heap_rows[..]
            };
            {
                let gx = &*self;
                let fill = |part: usize| {
                    let rows = unsafe { &mut *sync_rows[part].0.get() };
                    gx.fill_items(&items, rows, ram, &ctx);
                };
                if let Some(pool) = &gx.fill.pool {
                    pool.run(&fill);
                }
            }
            for row in &sync_rows[..parts] {
                unsafe {
                    let r = &*row.0.get();
                    self.fragments += r.fragments;
                    self.stats.pixels = self.stats.pixels.saturating_add(r.written);
                }
            }
        }
        self.fill.items = items;
        self.fill.items.clear();
    }

    /// Gathers a triangle for the fill. As in Dolphin's rasterizer, each triangle drawn without
    /// GEN_MODE's zfreeze leaves its depth plane, and those drawn with it take that plane.
    fn push_triangle(&mut self, vertices: [&ScreenVertex; 3], cull: bool) {
        // The depth plane comes first: a culled or degenerate triangle leaves it as well.
        let frozen_depth = if self.bp[0] & (1 << 19) != 0 {
            self.fill.depth_plane
        } else {
            if let Some(plane) = depth_plane(vertices) {
                self.fill.depth_plane = Some(plane);
            }
            None
        };
        let area = edge(vertices[0], vertices[1], vertices[2].x, vertices[2].y);
        if !area.is_finite() || area.abs() < 1e-8 {
            return;
        }
        let mode = (self.bp[0] >> 14) & 3;
        if cull && (mode == 3 || (mode == 1 && area > 0.0) || (mode == 2 && area < 0.0)) {
            return;
        }
        self.fill.items.push(Item { vertices: [*vertices[0], *vertices[1], *vertices[2]], cull: false, frozen_depth, edge_area: area });
    }

    /// A line as Dolphin's software clipper draws it: clipped to the view volume, then two
    /// triangles as wide as the line size (sixths of a pixel) across it, vertically for a line
    /// flatter than 45 degrees and horizontally otherwise, the far side's texture coordinates
    /// moved by the line offset where a coordinate asks; drawn whichever way they face.
    fn line(&mut self, a: ClipVertex, b: ClipVertex, vp: &Viewport) {
        let Some((a, b)) = clip_line(a, b) else { return };
        let (a, b) = (vp.screen(a), vp.screen(b));
        let half = (self.bp[0x22] & 255) as f32 / 12.0;
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let (px, py) = if dx.abs() > dy.abs() {
            (0.0, if dx > 0.0 { -1.0 } else { 1.0 })
        } else {
            (if dy > 0.0 { 1.0 } else { -1.0 }, 0.0)
        };
        let offset = LINE_POINT_TEXTURE_OFFSETS[((self.bp[0x22] >> 16) & 7) as usize];
        let corner = |v: ScreenVertex, side: f32, far: bool| {
            let mut v = v;
            v.x += side * px * half;
            v.y += side * py * half;
            let rx = 16.0 * v.x;
            let ry = 16.0 * v.y;
            let wx = rx as i64;
            let wy = ry as i64;
            v.fx = (wx + i64::from(rx - wx as f32 >= 0.5)) - 9;
            v.fy = (wy + i64::from(ry - wy as f32 >= 0.5)) - 9;
            if far && offset != 0.0 {
                for coord in 0..(self.xf[0x103f] & 15).min(8) as usize {
                    if self.bp[0x30 + coord * 2] & (1 << 18) != 0 {
                        v.tex[coord][0] += offset;
                    }
                }
            }
            v
        };
        let (near_a, near_b, far_b, far_a) = (corner(a, 1.0, false), corner(b, 1.0, false), corner(b, -1.0, true), corner(a, -1.0, true));
        self.push_triangle([&far_b, &near_b, &near_a], false);
        self.push_triangle([&near_a, &far_a, &far_b], false);
    }

    /// A point as Dolphin's software clipper draws it: a square of the point size (sixths of a
    /// pixel) around it, unclipped, its texture coordinates moved by the point offset towards the
    /// right and bottom sides where a coordinate asks; drawn whichever way it faces.
    fn point(&mut self, v: ClipVertex, vp: &Viewport) {
        if v.position[3] <= 0.0 || v.position.iter().any(|p| !p.is_finite()) {
            return;
        }
        let v = vp.screen(v);
        let radius = ((self.bp[0x22] >> 8) & 255) as f32 / 12.0;
        let offset = LINE_POINT_TEXTURE_OFFSETS[((self.bp[0x22] >> 19) & 7) as usize];
        let corner = |right: bool, bottom: bool| {
            let mut corner = v;
            corner.x += if right { radius } else { -radius };
            corner.y += if bottom { radius } else { -radius };
            let rx = 16.0 * corner.x;
            let ry = 16.0 * corner.y;
            let wx = rx as i64;
            let wy = ry as i64;
            corner.fx = (wx + i64::from(rx - wx as f32 >= 0.5)) - 9;
            corner.fy = (wy + i64::from(ry - wy as f32 >= 0.5)) - 9;
            if offset != 0.0 {
                for coord in 0..(self.xf[0x103f] & 15).min(8) as usize {
                    if self.bp[0x30 + coord * 2] & (1 << 19) != 0 {
                        corner.tex[coord][0] += if right { offset } else { 0.0 };
                        corner.tex[coord][1] += if bottom { offset } else { 0.0 };
                    }
                }
            }
            corner
        };
        let (ll, lr, ur, ul) = (corner(false, false), corner(true, false), corner(true, true), corner(false, true));
        self.push_triangle([&ll, &ul, &lr], false);
        self.push_triangle([&ur, &lr, &ul], false);
    }

    fn triangle(&self, item: &Item, rows: &mut Rows, ram: &[u8], ctx: &RenderContext) {
        let (v, cull) = (&item.vertices, item.cull);
        let area = item.edge_area;
        if !area.is_finite() || area.abs() < 1e-8 {
            return;
        }
        let mode = ctx.cull_mode;
        if cull && (mode == 3 || (mode == 1 && area > 0.0) || (mode == 2 && area < 0.0)) {
            return;
        }
        let corners = if area > 0.0 {
            [(v[0].fx, v[0].fy), (v[1].fx, v[1].fy), (v[2].fx, v[2].fy)]
        } else {
            [(v[0].fx, v[0].fy), (v[2].fx, v[2].fy), (v[1].fx, v[1].fy)]
        };
        let ((x0, y0), (x1, y1), (x2, y2)) = (corners[0], corners[1], corners[2]);
        let (dx0, dy0) = (x0 - x1, y0 - y1);
        let (dx1, dy1) = (x1 - x2, y1 - y2);
        let (dx2, dy2) = (x2 - x0, y2 - y0);
        let e0 = dy0 * x0 - dx0 * y0 + i64::from(dy0 < 0 || (dy0 == 0 && dx0 > 0));
        let e1 = dy1 * x1 - dx1 * y1 + i64::from(dy1 < 0 || (dy1 == 0 && dx1 > 0));
        let e2 = dy2 * x2 - dx2 * y2 + i64::from(dy2 < 0 || (dy2 == 0 && dx2 > 0));

        let (left, top, right, bottom) = ctx.scissor;
        let min_c0 = x0.min(x1).min(x2);
        let max_c0 = x0.max(x1).max(x2);
        let min_c1 = y0.min(y1).min(y2);
        let max_c1 = y0.max(y1).max(y2);
        let minx = (((min_c0 + 15) >> 4).clamp(-1, 2048) as i32).max(0).max(left);
        let maxx = (((max_c0 + 15) >> 4).clamp(-1, 2048) as i32).min(WIDTH as i32).min(right.saturating_add(1));
        let miny = (((min_c1 + 15) >> 4).clamp(-1, 2048) as i32).max(0).max(top);
        let maxy = (((max_c1 + 15) >> 4).clamp(-1, 2048) as i32).min(HEIGHT as i32).min(bottom.saturating_add(1));
        if minx >= maxx || miny >= maxy {
            return;
        }
        let texgens = ctx.texgens_clamp;
        // Texture coordinates at a point, perspective-corrected (the coordinates past the
        // generated ones stay 0).
        // q divides s and t at the pixel, as Dolphin's rasterizer does (not when it comes to 0).
        let coordinates = |weights: [f32; 3], reciprocal: f32| {
            let mut tex = [[0.0; 2]; 8];
            for (unit, coords) in tex.iter_mut().enumerate().take(texgens) {
                let at = |component: usize| {
                    (0..3).map(|n| weights[n] * v[n].tex[unit][component] * v[n].reciprocal_w).sum::<f32>() / reciprocal
                };
                let q = at(2);
                let projection = if q != 0.0 { q } else { 1.0 };
                *coords = [at(0) / projection, at(1) / projection];
            }
            tex
        };
        // Where a texture's level of detail matters, its coordinates' steps across the 2x2 block
        // of pixels a fragment is in, from the block's first pixel, as Dolphin's rasterizer takes them.
        let needs_lod = ctx.needs_lod;
        let steps = |x: i32, y: i32| -> [[f32; 4]; 8] {
            let at = |x: f32, y: f32| {
                let weights = [edge(&v[1], &v[2], x, y) / area, edge(&v[2], &v[0], x, y) / area, edge(&v[0], &v[1], x, y) / area];
                coordinates(weights, (0..3).map(|n| weights[n] * v[n].reciprocal_w).sum::<f32>())
            };
            let (x, y) = ((x & !1) as f32 + 0.5, (y & !1) as f32 + 0.5);
            let (origin, right, below) = (at(x, y), at(x + 1.0, y), at(x, y + 1.0));
            std::array::from_fn(|unit| {
                [
                    (origin[unit][0] - right[unit][0]).abs(),
                    (origin[unit][1] - right[unit][1]).abs(),
                    (origin[unit][0] - below[unit][0]).abs(),
                    (origin[unit][1] - below[unit][1]).abs(),
                ]
            })
        };
        // This thread's rows from the first at or below miny (which is not negative).
        let miny = miny + ((rows.first + rows.step - miny as usize % rows.step) % rows.step) as i32;
        let minx16 = i64::from(minx) << 4;
        let miny16 = i64::from(miny) << 4;
        let mut row_t0 = e0 + dx0 * miny16 - dy0 * minx16;
        let mut row_t1 = e1 + dx1 * miny16 - dy1 * minx16;
        let mut row_t2 = e2 + dx2 * miny16 - dy2 * minx16;
        let dy_step0 = dx0 * ((rows.step as i64) << 4);
        let dy_step1 = dx1 * ((rows.step as i64) << 4);
        let dy_step2 = dx2 * ((rows.step as i64) << 4);
        let s0 = dy0 << 4;
        let s1 = dy1 << 4;
        let s2 = dy2 << 4;
        for y in (miny..maxy).step_by(rows.step) {
            // The steps of the block the last fragment was in: the next pixel shares it.
            let mut block_steps: Option<(i32, [[f32; 4]; 8])> = None;
            let mut t0 = row_t0;
            let mut t1 = row_t1;
            let mut t2 = row_t2;
            row_t0 += dy_step0;
            row_t1 += dy_step1;
            row_t2 += dy_step2;
            let mut entered = false;
            let mut pixel_index = y as usize * WIDTH + minx as usize;
            for x in minx..maxx {
                let covered = t0 > 0 && t1 > 0 && t2 > 0;
                t0 -= s0;
                t1 -= s1;
                t2 -= s2;
                let cur_index = pixel_index;
                pixel_index += 1;
                if !covered {
                    if entered {
                        break;
                    }
                    continue;
                }
                entered = true;
                let xx = x as f32 + 0.5;
                let yy = y as f32 + 0.5;
                // Worked out at each pixel: stepping the weights and the depth by a float along the
                // row piles up rounding errors, and the depth compares then come out differently.
                let weights = [edge(&v[1], &v[2], xx, yy) / area, edge(&v[2], &v[0], xx, yy) / area, edge(&v[0], &v[1], xx, yy) / area];
                let depth = match item.frozen_depth {
                    Some([a, b, c]) => a * xx + b * yy + c,
                    None => weights[0] * v[0].z + weights[1] * v[1].z + weights[2] * v[2].z,
                };
                let reciprocal = weights[0] * v[0].reciprocal_w + weights[1] * v[1].reciprocal_w + weights[2] * v[2].reciprocal_w;
                if !depth.is_finite() || reciprocal == 0.0 {
                    continue;
                }
                self.fragment(rows, cur_index, x, y, depth, ram, ctx, || {
                    let mut color = [[0.0; 4]; 2];
                    let channels = [ctx.need_color0, ctx.need_color1];
                    for (channel, out) in color.iter_mut().enumerate() {
                        if channels[channel] {
                            for (component, value) in out.iter_mut().enumerate() {
                                *value = (0..3)
                                    .map(|n| weights[n] * v[n].color[channel][component] * v[n].reciprocal_w)
                                    .sum::<f32>()
                                    / reciprocal;
                            }
                        }
                    }
                    let tex = coordinates(weights, reciprocal);
                    let steps = needs_lod.then(|| match block_steps {
                        Some((block, steps)) if block == x & !1 => steps,
                        _ => {
                            let steps = steps(x, y);
                            block_steps = Some((x & !1, steps));
                            steps
                        }
                    });
                    (color, tex, steps)
                });
            }
        }
    }

    /// The fog's weight (0-256) at a fragment, as Dolphin's software TEV computes it: the eye
    /// depth from the 24-bit depth (A/(B - (Zs >> shift)) in perspective, A*Zs in orthographic),
    /// adjusted by the range table for the distance from the viewport's centre, less C, clamped
    /// to 0-1 and shaped by the fog's function. None when fog is off.
    fn fog(&self, x: i32, depth: u32) -> Option<u32> {
        let control = self.bp[0xf1];
        let function = (control >> 21) & 7;
        if function == 0 {
            return None;
        }
        // A and C: floats with an 11-bit mantissa (sign 19, exponent 11-18, mantissa 0-10).
        let float = |word: u32| f32::from_bits((word >> 19 & 1) << 31 | (word >> 11 & 255) << 23 | (word & 0x7ff) << 12);
        let (mut a, mut c) = (float(self.bp[0xee]), float(control));
        // Both infinite or NaN: unfogged unless both are positive (Dolphin's IsNaNCase).
        if (self.bp[0xee] >> 11) & 255 == 255 && (control >> 11) & 255 == 255 {
            a = 0.0;
            c = if (self.bp[0xee] >> 19) & 1 == 0 && (control >> 19) & 1 == 0 { f32::NEG_INFINITY } else { f32::INFINITY };
        }
        let mut eye = if (control >> 20) & 1 == 0 {
            let denominator = (self.bp[0xef] as i32).wrapping_sub((depth >> (self.bp[0xf0] & 31)) as i32);
            a * 16_777_215.0 / denominator as f32
        } else {
            a * (depth as f32 / 16_777_215.0)
        };
        let range = self.bp[0xe8];
        if range & (1 << 10) != 0 {
            let offset = (x - ((range & 1023) as i32 - 342)) as f32 / f32::from_bits(self.xf[0x101a]);
            let index = (9.0 - offset.abs() * 9.0).clamp(0.0, 9.0);
            let lower = index as usize;
            // Each register holds two 12-bit factors in 1/256: the even one high, the odd one low.
            let k = |i: usize| {
                let word = self.bp[0xe9 + i / 2];
                (if i % 2 == 1 { word & 0xfff } else { (word >> 12) & 0xfff }) as f32 / 256.0 * 4.0
            };
            let weight = (lower + 1) as f32 - index;
            let k = k(lower) * weight + k((lower + 1).min(9)) * (1.0 - weight);
            eye *= (offset * offset + k * k).sqrt() / k;
        }
        let mut fog = (eye - c).clamp(0.0, 1.0);
        fog = match function {
            4 => 1.0 - (-8.0 * fog).exp2(),
            5 => 1.0 - (-8.0 * fog * fog).exp2(),
            6 => (-8.0 * (1.0 - fog)).exp2(),
            7 => (-8.0 * (1.0 - fog) * (1.0 - fog)).exp2(),
            _ => fog,
        };
        Some((fog * 256.0) as u32)
    }

    /// The scissor rectangle in EFB pixels, inclusive: left, top, right, bottom.
    fn scissor(&self) -> (i32, i32, i32, i32) {
        let offset = (self.bp[0x59] & 1023) as i32 * 2;
        let offset_y = ((self.bp[0x59] >> 10) & 1023) as i32 * 2;
        (
            ((self.bp[0x20] >> 12) & 0x7ff) as i32 - offset,
            (self.bp[0x20] & 0x7ff) as i32 - offset_y,
            ((self.bp[0x21] >> 12) & 0x7ff) as i32 - offset,
            (self.bp[0x21] & 0x7ff) as i32 - offset_y,
        )
    }

    /// A fragment at a pixel; `inputs` gives its colours and texture coordinates, asked only once
    /// it passes the scissor and depth tests.
    #[inline(always)]
    fn fragment(
        &self,
        rows: &mut Rows,
        index: usize,
        x: i32,
        y: i32,
        z: f32,
        ram: &[u8],
        ctx: &RenderContext,
        inputs: impl FnOnce() -> ([[f32; 4]; 2], [[f32; 2]; 8], Option<[[f32; 4]; 8]>),
    ) {
        rows.fragments += 1;
        let depth = z.clamp(0.0, 0xff_ffff as f32) as u32;
        // Depth as Dolphin's software renderer takes it: written only when it is compared, before
        // the texture stages when PE_CONTROL asks for the early test (so a fragment the alpha
        // test drops still writes it), after the alpha test and fog otherwise. The compare's
        // outcome is the same either way, so the late one is made here too, sparing the shading.
        if ctx.early_depth_test {
            if !compare(ctx.depth_func, depth, rows.depth(index)) {
                return;
            }
            if ctx.early_depth_update {
                rows.set_depth(index, depth);
            }
        }
        let (color, tex, steps) = inputs();
        let (output, raw_texture) = self.shade(color, tex, steps.as_ref(), ram, ctx);
        // The last stage's output is kept to eight bits a channel (wrapped, not clamped).
        let mut rgba = output.map(|x| (x & 255) as u32);
        if !ctx.alpha_always_pass {
            let a = compare(ctx.alpha_func0, rgba[3], ctx.alpha_ref0);
            let b = compare(ctx.alpha_func1, rgba[3], ctx.alpha_ref1);
            let pass = match ctx.alpha_op {
                0 => a && b,
                1 => a || b,
                2 => a ^ b,
                _ => !(a ^ b),
            };
            if !pass {
                return;
            }
        }
        // The Z texture: the bias plus the last texture's alpha (8 bits), alpha and red (16) or
        // red, green and blue (24), added to the depth or replacing it.
        let depth = if ctx.z_texture == 0 {
            depth
        } else {
            let [r, g, b, a] = raw_texture.map(|value| (value & 255) as u32);
            let value = (self.bp[0xf4] & 0xff_ffff)
                + match self.bp[0xf5] & 3 {
                    0 => a,
                    1 => a << 8 | r,
                    _ => r << 16 | g << 8 | b,
                };
            let value = if ctx.z_texture == 1 { value + depth } else { value } & 0xff_ffff;
            if ctx.late_depth_test && !compare(ctx.depth_func, value, rows.depth(index)) {
                return;
            }
            value
        };
        if ctx.fog_active {
            if let Some(fog) = self.fog(x, depth) {
                for (channel, color) in rgba.iter_mut().take(3).zip([self.bp[0xf2] >> 16, self.bp[0xf2] >> 8, self.bp[0xf2]]) {
                    *channel = (*channel * (256 - fog) + (color & 255) * fog) >> 8;
                }
            }
        }
        if ctx.late_depth_update {
            rows.set_depth(index, depth);
        }
        // The blend, as Dolphin's software EFB does it: all four channels, factors widened to
        // 0-256 by their top bit, the sum shifted down. The EFB holds alpha only in RGBA6_Z24,
        // six bits a channel there (kept here widened back to eight, as reads see them); in the
        // other formats alpha reads 255 and is not written.
        let rgba6 = ctx.rgba6;
        let mut out = rgba;
        match ctx.blend_op {
            BlendOp::Opaque => {}
            BlendOp::Blend { src_fn, dst_fn, subtract } => {
                let old = rows.pixel(index);
                let destination = [(old >> 16) & 255, (old >> 8) & 255, old & 255, if rgba6 { rows.alpha(index).into() } else { 255 }];
                let widen = |factor: u32| factor + (factor >> 7);
                if subtract {
                    for i in 0..4 {
                        out[i] = destination[i].saturating_sub(rgba[i]);
                    }
                } else if src_fn == 4 && dst_fn == 5 {
                    let src_factor = widen(rgba[3]);
                    let dst_factor = widen(255 - rgba[3]);
                    for i in 0..4 {
                        out[i] = ((rgba[i] * src_factor + destination[i] * dst_factor) >> 8).min(255);
                    }
                } else if src_fn == 4 && dst_fn == 1 {
                    let src_factor = widen(rgba[3]);
                    for i in 0..4 {
                        out[i] = ((rgba[i] * src_factor + (destination[i] << 8)) >> 8).min(255);
                    }
                } else if src_fn == 1 && dst_fn == 1 {
                    for i in 0..4 {
                        out[i] = (rgba[i] + destination[i]).min(255);
                    }
                } else {
                    for i in 0..4 {
                        let src_factor = widen(blend_factor(src_fn, i, rgba, destination, true));
                        let dst_factor = widen(blend_factor(dst_fn, i, rgba, destination, false));
                        out[i] = ((rgba[i] * src_factor + destination[i] * dst_factor) >> 8).min(255);
                    }
                }
            }
            BlendOp::Logic(logic_fn) => {
                let old = rows.pixel(index);
                let destination = [(old >> 16) & 255, (old >> 8) & 255, old & 255, if rgba6 { rows.alpha(index).into() } else { 255 }];
                for i in 0..4 {
                    out[i] = logic(logic_fn, rgba[i], destination[i]) & 255;
                }
            }
        }
        if let Some(const_alpha) = ctx.const_alpha {
            out[3] = const_alpha;
        }
        if rgba6 {
            // A 2x2 Bayer matrix dithers the colour to six bits when asked.
            if ctx.blend & 4 != 0 {
                let dither = [[0, 2], [3, 1]][y as usize & 1][x as usize & 1];
                for value in &mut out[..3] {
                    *value = ((*value - (*value >> 6)) + dither) & 0xfc;
                }
            }
            out = out.map(six_bits);
        }
        if ctx.write_color {
            rows.set_pixel(index, (out[0] << 16) | (out[1] << 8) | out[2]);
        }
        if ctx.write_alpha {
            rows.set_alpha(index, out[3] as u8);
        }
        rows.written += 1;
    }

    fn validate_textures(&mut self, ram: &[u8]) -> Result<(), GxError> {
        // The texture maps of the TEV stages, then those of the indirect stages.
        let stages = 0..=((self.bp[0] >> 10) & 15) as usize;
        let tev = stages.filter_map(|stage| {
            let order = self.bp[0x28 + stage / 2] >> ((stage & 1) * 12);
            (order & 64 != 0).then_some((order & 7) as usize)
        });
        let indirect = (0..((self.bp[0] >> 16) & 7).min(4)).map(|stage| ((self.bp[0x27] >> (6 * stage)) & 7) as usize);
        for unit in tev.chain(indirect) {
            let image = self.bp[texture_register(unit, 0x88)];
            let (w, h, bytes) = texture_layout(image >> 20)?;
            let width = (image & 1023) as usize + 1;
            let height = ((image >> 10) & 1023) as usize + 1;
            let address = self.bp[texture_register(unit, 0x94)] << 5;
            ram_slice(ram, address, width.div_ceil(w) * height.div_ceil(h) * bytes)?;
            if matches!(image >> 20, 8..=10) {
                let palette = self.bp[texture_register(unit, 0x98)];
                if (palette >> 10) & 3 == 3 {
                    return Err(GxError::UnsupportedFeature("reserved TLUT format"));
                }
                let entries = match image >> 20 {
                    8 => 16,
                    9 => 256,
                    _ => 16384,
                };
                if ((palette & 1023) as usize) * 512 + entries * 2 > self.tlut.len() {
                    return Err(GxError::InvalidCommand("TLUT range"));
                }
            }
        }
        Ok(())
    }

    /// The TEV's output for a fragment, and the last texture colour a stage sampled (before its
    /// swap table), which a Z texture reads.
    fn shade(
        &self,
        color: [[f32; 4]; 2],
        coords: [[f32; 2]; 8],
        steps: Option<&[[f32; 4]; 8]>,
        ram: &[u8],
        ctx: &RenderContext,
    ) -> ([i32; 4], [i32; 4]) {
        let mut raw_texture = [0; 4];
        // The rasterized colours, converted when a stage first reads one.
        let mut raster: [Option<[i32; 4]>; 2] = [None; 2];
        let mut regs = self.tev;
        // Texture coordinates in texels (S17.7), scaled by the setup unit's sizes; a coordinate
        // past the generated ones reads the first, as on the console.
        let texgens = ctx.texgens;
        let fixed = |coord: usize| -> [i32; 2] {
            let coord = if coord >= texgens { 0 } else { coord };
            [
                (coords[coord][0] * ctx.tex_scales[coord][0]) as i32,
                (coords[coord][1] * ctx.tex_scales[coord][1]) as i32,
            ]
        };
        let mut indirect = [[0i32; 4]; 4];
        for stage in 0..ctx.indirect_count {
            let (coord, map, scale_s, scale_t) = ctx.indirect_descs[stage];
            let [s, t] = fixed(coord);
            let lod = self.level_of_detail(map, if coord >= texgens { 0 } else { coord }, steps, ctx);
            indirect[stage] = self.texture_texels(map, [s >> scale_s, t >> scale_t], lod, ram, ctx);
        }
        // The last stage's coordinate, for a stage that adds to it.
        let mut previous = [0i32; 2];
        for stage in 0..=ctx.num_stages {
            let desc = &ctx.stages[stage];
            // The bump alpha, from the indirect sample.
            let (offset, bump) = if desc.command != 0 {
                let (coordinate, alpha) = self.indirect_coordinate(desc.command, fixed(desc.coord), &indirect, previous);
                previous = coordinate;
                (Some(coordinate), alpha)
            } else {
                previous = fixed(desc.coord);
                (None, 0)
            };
            let lod = || self.level_of_detail(desc.map, if desc.coord >= texgens { 0 } else { desc.coord }, steps, ctx);
            let mut tex = match (desc.tex_enabled, offset) {
                // Without generated coordinates a texture reads black (Dolphin's Tev::Draw).
                (true, _) if texgens == 0 => [0; 4],
                (true, Some(coordinate)) => self.texture_texels(desc.map, coordinate, lod(), ram, ctx),
                // A coordinate past the generated ones reads the first (Dolphin bug 11462: the
                // Mario portrait in Luigi's Mansion).
                (true, None) => self.texture_texels(desc.map, previous, lod(), ram, ctx),
                _ => [255; 4],
            };
            if desc.tex_enabled {
                raw_texture = tex;
            }
            let mut ras = match desc.ras_mode {
                0 | 1 => {
                    let channel = (desc.ras_mode & 1) as usize;
                    *raster[channel].get_or_insert_with(|| {
                        color[channel].map(|value| round(value * 255.0).clamp(0.0, 255.0) as i32)
                    })
                }
                5 => [bump; 4],
                6 => [bump | bump >> 5; 4],
                _ => [0; 4],
            };
            let kc = desc.kc;
            let ka = desc.ka;
            if desc.ras_swap != [0, 1, 2, 3] {
                ras = [ras[desc.ras_swap[0]], ras[desc.ras_swap[1]], ras[desc.ras_swap[2]], ras[desc.ras_swap[3]]];
            }
            if desc.tex_swap != [0, 1, 2, 3] {
                tex = [tex[desc.tex_swap[0]], tex[desc.tex_swap[1]], tex[desc.tex_swap[2]], tex[desc.tex_swap[3]]];
            }
            let ci = |selector: u8| -> [i32; 3] {
                match selector {
                    0 | 2 | 4 | 6 => {
                        let reg = regs[(selector / 2) as usize];
                        [reg[0], reg[1], reg[2]]
                    }
                    1 | 3 | 5 | 7 => [regs[(selector / 2) as usize][3]; 3],
                    8 => [tex[0], tex[1], tex[2]],
                    9 => [tex[3]; 3],
                    10 => [ras[0], ras[1], ras[2]],
                    11 => [ras[3]; 3],
                    12 => [255; 3],
                    13 => [128; 3],
                    14 => kc,
                    _ => [0; 3],
                }
            };
            let aa = ci(desc.c_sel[0]);
            let bb = ci(desc.c_sel[1]);
            let cc = ci(desc.c_sel[2]);
            let dd = ci(desc.c_sel[3]);
            // Compares pack the red, green and blue of a and b (8 bits each, as the inputs are) by
            // the mode in the scale field: red, green-red, blue-green-red or each channel apart.
            let pack = |value: [i32; 3], mode: u32, channel: usize| match mode {
                0 => value[0] & 255,
                1 => (value[0] & 255) | ((value[1] & 255) << 8),
                2 => (value[0] & 255) | ((value[1] & 255) << 8) | ((value[2] & 255) << 16),
                _ => value[channel] & 255,
            };
            let rgb = if desc.arith_c.compare_mode {
                let mode = desc.arith_c.compare_submode;
                let clamp_0_255 = desc.arith_c.clamp_0_255;
                let mut rgb = [0; 3];
                for channel in 0..3 {
                    let (left, right) = (pack(aa, mode, channel), pack(bb, mode, channel));
                    let hit = if desc.arith_c.compare_equal { left == right } else { left > right };
                    let v = dd[channel] + if hit { cc[channel] & 255 } else { 0 };
                    rgb[channel] = if clamp_0_255 { v.clamp(0, 255) } else { v.clamp(-1024, 1023) };
                }
                rgb
            } else {
                eval_tev_rgb(&desc.arith_c, aa, bb, cc, dd)
            };
            let ai = |selector: u8| match selector {
                0..=3 => regs[selector as usize][3],
                4 => tex[3],
                5 => ras[3],
                6 => ka,
                _ => 0,
            };
            let (color_a, color_b) = (aa, bb);
            let aa = ai(desc.a_sel[0]);
            let bb = ai(desc.a_sel[1]);
            let cc = ai(desc.a_sel[2]);
            let dd = ai(desc.a_sel[3]);
            let alpha = if desc.arith_a.compare_mode {
                // The alpha compare's first three modes compare the colour stage's a and b, as
                // Dolphin's DrawAlphaCompare does; the fourth the alphas.
                let mode = desc.arith_a.compare_submode;
                let (left, right) =
                    if mode == 3 { (aa & 255, bb & 255) } else { (pack(color_a, mode, 0), pack(color_b, mode, 0)) };
                let hit = if desc.arith_a.compare_equal { left == right } else { left > right };
                let v = dd + if hit { cc & 255 } else { 0 };
                if desc.arith_a.clamp_0_255 { v.clamp(0, 255) } else { v.clamp(-1024, 1023) }
            } else {
                eval_tev_alpha(&desc.arith_a, aa, bb, cc, dd)
            };
            regs[desc.dest_c][0] = rgb[0];
            regs[desc.dest_c][1] = rgb[1];
            regs[desc.dest_c][2] = rgb[2];
            regs[desc.dest_a][3] = alpha;
            // The final stage output is the selected destination, regardless
            // of whether the program called that register PREV.
            if stage == ctx.num_stages {
                return ([rgb[0], rgb[1], rgb[2], alpha], raw_texture);
            }
        }
        ([0; 4], raw_texture)
    }

    fn konst_value(&self, selector: u32, alpha: bool) -> [i32; 4] {
        if selector < 8 {
            return [[255, 223, 191, 159, 128, 96, 64, 32][selector as usize]; 4];
        }
        if !alpha && (12..16).contains(&selector) {
            return self.konst[(selector - 12) as usize].map(i32::from);
        }
        if selector >= 16 {
            return [self.konst[((selector - 16) & 3) as usize][((selector - 16) >> 2) as usize]
                as i32; 4];
        }
        [0; 4]
    }

    /// A texture sampled at texel coordinates in S17.7.
    /// A TEV stage's coordinate after its indirect command (Dolphin's Tev::Indirect): the indirect
    /// stage's sample (alpha, blue and green as s, t and u) in its format and bias, through an
    /// offset matrix or scaling the coordinate itself, added to the wrapped coordinate, and to the
    /// previous stage's when asked. The bump alpha comes out too.
    fn indirect_coordinate(&self, command: u32, [s, t]: [i32; 2], indirect: &[[i32; 4]; 4], previous: [i32; 2]) -> ([i32; 2], i32) {
        let sample = indirect[(command & 3) as usize];
        let format = (command >> 2) & 3;
        let bias = if format == 0 { -128 } else { 1 };
        let shift = [0, 3, 4, 5][format as usize];
        let mut values = [sample[3], sample[2], sample[1]];
        for (index, value) in values.iter_mut().enumerate() {
            *value = (*value >> shift) + if command & (16 << index) != 0 { bias } else { 0 };
        }
        let bump = match (command >> 7) & 3 {
            0 => 0,
            1 => sample[3],
            2 => sample[2],
            _ => sample[1],
        };
        let bump = match format {
            0 => bump & 0xf8,
            1 => (bump << 5) & 0xff,
            2 => (bump << 4) & 0xff,
            _ => (bump << 3) & 0xff,
        };
        let mut offset = [0i32; 2];
        let matrix = ((command >> 9) & 3) as usize;
        if matrix != 0 {
            let words = [self.bp[3 + matrix * 3], self.bp[4 + matrix * 3], self.bp[5 + matrix * 3]];
            // Signed 0.10 elements; the scale's bits sit in each column's top bits (one in the third).
            let element = |column: usize, row: u32| ((words[column] >> (row * 11)) as i32) << 21 >> 21;
            let scale = ((words[0] >> 22) & 3) | ((words[1] >> 22) & 3) << 2 | ((words[2] >> 22) & 1) << 4;
            offset = match (command >> 11) & 3 {
                0 => [0, 1].map(|row| {
                    (0..3).fold(0i32, |sum, column| sum.wrapping_add(element(column, row).wrapping_mul(values[column]))) >> 3
                }),
                1 => [s.wrapping_mul(values[0]) / 256, t.wrapping_mul(values[0]) / 256],
                2 => [s.wrapping_mul(values[1]) / 256, t.wrapping_mul(values[1]) / 256],
                _ => [0; 2],
            };
            let shift = 17 - scale as i32;
            offset = offset.map(|value| if shift >= 0 { value >> shift } else { value << -shift });
        }
        let wrap = |coordinate: i32, mode: u32| match mode {
            0 => coordinate,
            1..=5 => coordinate & ((256 >> (mode - 1) << 7) - 1),
            _ => 0,
        };
        let coordinate = [
            wrap(s, (command >> 13) & 7).wrapping_add(offset[0]),
            wrap(t, (command >> 16) & 7).wrapping_add(offset[1]),
        ];
        let coordinate = if command & (1 << 20) != 0 {
            [previous[0].wrapping_add(coordinate[0]), previous[1].wrapping_add(coordinate[1])]
        } else {
            coordinate
        };
        (coordinate, bump)
    }

    /// Whether a texture the stages sample can come out differently with the level of detail:
    /// it has mipmaps to choose from, or its minification filter is not its magnification filter.
    fn needs_level_of_detail(&self) -> bool {
        let stages = (0..=((self.bp[0] >> 10) & 15) as usize).filter_map(|stage| {
            let order = self.bp[0x28 + stage / 2] >> ((stage & 1) * 12);
            (order & 64 != 0).then_some((order & 7) as usize)
        });
        let indirect = (0..((self.bp[0] >> 16) & 7).min(4) as usize).map(|stage| ((self.bp[0x27] >> (6 * stage)) & 7) as usize);
        stages.chain(indirect).any(|unit| {
            let mode = self.bp[texture_register(unit, 0x80)];
            let limits = self.bp[texture_register(unit, 0x84)];
            ((limits >> 8) & 255 != 0 && (mode >> 5) & 3 != 0) || (mode >> 7) & 1 != (mode >> 4) & 1
        })
    }

    /// The level of detail (s28.4) and filter of a sample of texture `unit` at coordinate `coord`,
    /// as Dolphin's CalculateLOD gives them: the log2 of the coordinate's largest step across the
    /// pixel's 2x2 block in texels (or the sums of the steps, for diagonal LOD), plus the bias;
    /// the minification filter above 0, the magnification one at or below; clamped to the
    /// texture's limits. Without steps (lines and points, or draws whose textures do not care) the
    /// step is 0.
    fn level_of_detail(&self, unit: usize, coord: usize, steps: Option<&[[f32; 4]; 8]>, ctx: &RenderContext) -> Lod {
        let tex = &ctx.textures[unit];
        let [du_dx, dv_dx, du_dy, dv_dy] = steps.map_or([0.0; 4], |steps| {
            let [size_x, size_y] = ctx.coord_sizes[coord];
            let [a, b, c, d] = steps[coord];
            [a * size_x, b * size_y, c * size_x, d * size_y]
        });
        let (s_step, t_step) =
            if tex.diagonal { (du_dx + du_dy, dv_dx + dv_dy) } else { (du_dx.max(du_dy), dv_dx.max(dv_dy)) };
        // log2 in s28.4: the exponent and the top four bits of the mantissa.
        let bits = s_step.max(t_step).to_bits();
        let mut level = ((bits & 0x7f80_0000) >> 19) as i32 - 2032 + ((bits & 0x007f_ffff) >> 19) as i32;
        level += tex.bias;
        let linear = if level > 0 { tex.linear_min } else { tex.linear_mag };
        if level > tex.max_lod {
            level = tex.max_lod;
        } else if level < tex.min_lod {
            level = tex.min_lod;
        }
        Lod { level, linear }
    }

    /// A texture sampled at texel coordinates in S17.7 and a level of detail, as Dolphin's
    /// software renderer samples: the mipmap level the LOD picks (the nearest, or the two around
    /// it weighted by its fraction), and in it the nearest texel or four weighted by the
    /// coordinate's 7-bit fractions.
    fn texture_texels(&self, unit: usize, coordinate: [i32; 2], lod: Lod, ram: &[u8], ctx: &RenderContext) -> [i32; 4] {
        let tex = &ctx.textures[unit];
        if !tex.enabled {
            return [255; 4];
        }
        let filter = tex.filter;
        let fraction = lod.level & 15;
        let (mut level, mut between) = (0, false);
        if lod.level > 0 && filter != 0 {
            level = lod.level >> 4;
            between = fraction != 0 && filter == 2;
            if filter == 1 && fraction >= 8 {
                level += 1;
            }
        }
        let sample = self.texture_level(tex, coordinate, level as usize, lod.linear, ram);
        if !between {
            return sample;
        }
        let next = self.texture_level(tex, coordinate, (level + 1) as usize, lod.linear, ram);
        std::array::from_fn(|i| (sample[i] * (16 - fraction) + next[i] * fraction) >> 4)
    }

    /// Mipmap `level` of a texture sampled at texel coordinates of level 0 in S17.7: the nearest
    /// texel, or the four around the point weighted by its 7-bit fractions.
    fn texture_level(&self, tex: &PrecomputedTexture, [s, t]: [i32; 2], level_idx: usize, linear: bool, ram: &[u8]) -> [i32; 4] {
        let level = &tex.levels[level_idx.min(10)];
        let (s, t) = (s >> level.level, t >> level.level);
        if !linear {
            return self.texel(&level.view, wrap(s >> 7, level.width, tex.wrap_s, level.size_mask_s), wrap(t >> 7, level.height, tex.wrap_t, level.size_mask_t), ram);
        }
        let (s, t) = (s.wrapping_sub(64), t.wrapping_sub(64));
        let (fraction_s, fraction_t) = ((s & 127) as u32, (t & 127) as u32);
        let columns = [wrap(s >> 7, level.width, tex.wrap_s, level.size_mask_s), wrap((s >> 7).wrapping_add(1), level.width, tex.wrap_s, level.size_mask_s)];
        let rows = [wrap(t >> 7, level.height, tex.wrap_t, level.size_mask_t), wrap((t >> 7).wrapping_add(1), level.height, tex.wrap_t, level.size_mask_t)];
        if (fraction_s == 0 && fraction_t == 0) || (columns[0] == columns[1] && rows[0] == rows[1]) {
            return self.texel(&level.view, columns[0], rows[0], ram);
        }
        let (t0, t1, t2, t3) = self.texels_bilinear(&level.view, columns, rows, ram);
        let w0 = (128 - fraction_s) * (128 - fraction_t);
        let w1 = fraction_s * (128 - fraction_t);
        let w2 = (128 - fraction_s) * fraction_t;
        let w3 = fraction_s * fraction_t;
        std::array::from_fn(|i| {
            ((t0[i] as u32 * w0 + t1[i] as u32 * w1 + t2[i] as u32 * w2 + t3[i] as u32 * w3) >> 14) as i32
        })
    }

    fn texels_bilinear(&self, view: &TextureView, columns: [usize; 2], rows: [usize; 2], ram: &[u8]) -> ([i32; 4], [i32; 4], [i32; 4], [i32; 4]) {
        let (x0, x1) = (columns[0], columns[1]);
        let (y0, y1) = (rows[0], rows[1]);
        if y0 == y1 {
            let t0 = self.texel(view, x0, y0, ram);
            let t1 = self.texel(view, x1, y0, ram);
            return (t0, t1, t0, t1);
        }
        if x0 == x1 {
            let t0 = self.texel(view, x0, y0, ram);
            let t2 = self.texel(view, x0, y1, ram);
            return (t0, t0, t2, t2);
        }
        let TextureView { format, base, row_blocks, bw_shift, bh_shift, bw_mask, bh_mask, block, tlut: _ } = *view;
        let b0x = x0 >> bw_shift;
        let b1x = x1 >> bw_shift;
        let b0y = y0 >> bh_shift;
        let b1y = y1 >> bh_shift;
        if b0x == b1x && b0y == b1y {
            let tile = (b0y * row_blocks + b0x) * block;
            let bytes = &ram[base + tile..base + tile + block];
            if format == 14 {
                let sub0 = ((y0 & 4) << 2) | ((x0 & 4) << 1);
                let sub1 = ((y1 & 4) << 2) | ((x1 & 4) << 1);
                let decode_palette = |sub: usize| {
                    let a = u16::from_be_bytes([bytes[sub], bytes[sub + 1]]);
                    let b = u16::from_be_bytes([bytes[sub + 2], bytes[sub + 3]]);
                    let aa = rgb565(a);
                    let bb = rgb565(b);
                    let blend = |x: i32, y: i32| (x * 3 + y * 5) >> 3;
                    let midpoint = |x: i32, y: i32| x + (y - x) / 2;
                    if a > b {
                        [
                            aa,
                            bb,
                            [blend(bb[0], aa[0]), blend(bb[1], aa[1]), blend(bb[2], aa[2]), 255],
                            [blend(aa[0], bb[0]), blend(aa[1], bb[1]), blend(aa[2], bb[2]), 255],
                        ]
                    } else {
                        let mid = [midpoint(aa[0], bb[0]), midpoint(aa[1], bb[1]), midpoint(aa[2], bb[2]), 255];
                        [
                            aa,
                            bb,
                            mid,
                            [mid[0], mid[1], mid[2], 0],
                        ]
                    }
                };
                if sub0 == sub1 {
                    let sub = sub0;
                    let palette = decode_palette(sub);
                    let row0 = bytes[sub + 4 + (y0 & 3)];
                    let t0 = palette[((row0 >> (6 - (x0 & 3) * 2)) & 3) as usize];
                    let t1 = palette[((row0 >> (6 - (x1 & 3) * 2)) & 3) as usize];
                    let row1 = bytes[sub + 4 + (y1 & 3)];
                    let t2 = palette[((row1 >> (6 - (x0 & 3) * 2)) & 3) as usize];
                    let t3 = palette[((row1 >> (6 - (x1 & 3) * 2)) & 3) as usize];
                    return (t0, t1, t2, t3);
                } else {
                    let mut pal_cache: [Option<[[i32; 4]; 4]>; 4] = [None; 4];
                    let mut sample = |x: usize, y: usize| -> [i32; 4] {
                        let sub = ((y & 4) << 2) | ((x & 4) << 1);
                        let pal = pal_cache[sub >> 3].get_or_insert_with(|| decode_palette(sub));
                        let row = bytes[sub + 4 + (y & 3)];
                        pal[((row >> (6 - (x & 3) * 2)) & 3) as usize]
                    };
                    return (sample(x0, y0), sample(x1, y0), sample(x0, y1), sample(x1, y1));
                }
            } else if format == 4 {
                let p0 = (((y0 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p1 = (((y0 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let p2 = (((y1 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p3 = (((y1 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let t0 = rgb565(u16::from_be_bytes([bytes[p0], bytes[p0 + 1]]));
                let t1 = rgb565(u16::from_be_bytes([bytes[p1], bytes[p1 + 1]]));
                let t2 = rgb565(u16::from_be_bytes([bytes[p2], bytes[p2 + 1]]));
                let t3 = rgb565(u16::from_be_bytes([bytes[p3], bytes[p3 + 1]]));
                return (t0, t1, t2, t3);
            } else if format == 5 {
                let p0 = (((y0 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p1 = (((y0 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let p2 = (((y1 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p3 = (((y1 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let t0 = rgb5a3(u16::from_be_bytes([bytes[p0], bytes[p0 + 1]]));
                let t1 = rgb5a3(u16::from_be_bytes([bytes[p1], bytes[p1 + 1]]));
                let t2 = rgb5a3(u16::from_be_bytes([bytes[p2], bytes[p2 + 1]]));
                let t3 = rgb5a3(u16::from_be_bytes([bytes[p3], bytes[p3 + 1]]));
                return (t0, t1, t2, t3);
            } else if format == 6 {
                let p0 = (((y0 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p1 = (((y0 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let p2 = (((y1 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p3 = (((y1 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let t0 = [bytes[p0 + 1] as i32, bytes[32 + p0] as i32, bytes[33 + p0] as i32, bytes[p0] as i32];
                let t1 = [bytes[p1 + 1] as i32, bytes[32 + p1] as i32, bytes[33 + p1] as i32, bytes[p1] as i32];
                let t2 = [bytes[p2 + 1] as i32, bytes[32 + p2] as i32, bytes[33 + p2] as i32, bytes[p2] as i32];
                let t3 = [bytes[p3 + 1] as i32, bytes[32 + p3] as i32, bytes[33 + p3] as i32, bytes[p3] as i32];
                return (t0, t1, t2, t3);
            } else if format == 1 {
                let p0 = ((y0 & bh_mask) << bw_shift) + (x0 & bw_mask);
                let p1 = ((y0 & bh_mask) << bw_shift) + (x1 & bw_mask);
                let p2 = ((y1 & bh_mask) << bw_shift) + (x0 & bw_mask);
                let p3 = ((y1 & bh_mask) << bw_shift) + (x1 & bw_mask);
                let t0 = [bytes[p0] as i32; 4];
                let t1 = [bytes[p1] as i32; 4];
                let t2 = [bytes[p2] as i32; 4];
                let t3 = [bytes[p3] as i32; 4];
                return (t0, t1, t2, t3);
            } else if format == 3 {
                let p0 = (((y0 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p1 = (((y0 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let p2 = (((y1 & bh_mask) << bw_shift) + (x0 & bw_mask)) * 2;
                let p3 = (((y1 & bh_mask) << bw_shift) + (x1 & bw_mask)) * 2;
                let t0 = [bytes[p0 + 1] as i32, bytes[p0 + 1] as i32, bytes[p0 + 1] as i32, bytes[p0] as i32];
                let t1 = [bytes[p1 + 1] as i32, bytes[p1 + 1] as i32, bytes[p1 + 1] as i32, bytes[p1] as i32];
                let t2 = [bytes[p2 + 1] as i32, bytes[p2 + 1] as i32, bytes[p2 + 1] as i32, bytes[p2] as i32];
                let t3 = [bytes[p3 + 1] as i32, bytes[p3 + 1] as i32, bytes[p3 + 1] as i32, bytes[p3] as i32];
                return (t0, t1, t2, t3);
            } else if format == 0 {
                let p0 = ((y0 & bh_mask) << bw_shift) + (x0 & bw_mask);
                let p1 = ((y0 & bh_mask) << bw_shift) + (x1 & bw_mask);
                let p2 = ((y1 & bh_mask) << bw_shift) + (x0 & bw_mask);
                let p3 = ((y1 & bh_mask) << bw_shift) + (x1 & bw_mask);
                let v0 = ((bytes[p0 >> 1] >> if p0 & 1 == 0 { 4 } else { 0 }) & 15) as i32 * 17;
                let v1 = ((bytes[p1 >> 1] >> if p1 & 1 == 0 { 4 } else { 0 }) & 15) as i32 * 17;
                let v2 = ((bytes[p2 >> 1] >> if p2 & 1 == 0 { 4 } else { 0 }) & 15) as i32 * 17;
                let v3 = ((bytes[p3 >> 1] >> if p3 & 1 == 0 { 4 } else { 0 }) & 15) as i32 * 17;
                return ([v0; 4], [v1; 4], [v2; 4], [v3; 4]);
            } else if format == 2 {
                let p0 = ((y0 & bh_mask) << bw_shift) + (x0 & bw_mask);
                let p1 = ((y0 & bh_mask) << bw_shift) + (x1 & bw_mask);
                let p2 = ((y1 & bh_mask) << bw_shift) + (x0 & bw_mask);
                let p3 = ((y1 & bh_mask) << bw_shift) + (x1 & bw_mask);
                let v0 = (bytes[p0] & 15) as i32 * 17;
                let v1 = (bytes[p1] & 15) as i32 * 17;
                let v2 = (bytes[p2] & 15) as i32 * 17;
                let v3 = (bytes[p3] & 15) as i32 * 17;
                let t0 = [v0, v0, v0, (bytes[p0] >> 4) as i32 * 17];
                let t1 = [v1, v1, v1, (bytes[p1] >> 4) as i32 * 17];
                let t2 = [v2, v2, v2, (bytes[p2] >> 4) as i32 * 17];
                let t3 = [v3, v3, v3, (bytes[p3] >> 4) as i32 * 17];
                return (t0, t1, t2, t3);
            }
        }
        let t0 = self.texel(view, x0, y0, ram);
        let t1 = self.texel(view, x1, y0, ram);
        let t2 = self.texel(view, x0, y1, ram);
        let t3 = self.texel(view, x1, y1, ram);
        (t0, t1, t2, t3)
    }

    /// A whole level of a texture as RGBA bytes, `width` by `height` texels, what `texel` gives for
    /// each. A CMPR block is decoded once for its 16 texels.
    pub fn decode_level(&self, view: &TextureView, width: usize, height: usize, ram: &[u8], out: &mut [u8]) {
        if view.format != 14 {
            for y in 0..height {
                for x in 0..width {
                    let texel = self.texel(view, x, y, ram);
                    let at = (y * width + x) * 4;
                    out[at..at + 4].copy_from_slice(&[texel[0] as u8, texel[1] as u8, texel[2] as u8, texel[3] as u8]);
                }
            }
            return;
        }
        for block_y in (0..height).step_by(4) {
            for block_x in (0..width).step_by(4) {
                let tile = ((block_y >> view.bh_shift) * view.row_blocks + (block_x >> view.bw_shift)) * view.block;
                let bytes = &ram[view.base + tile..view.base + tile + view.block];
                let sub = ((block_y & 4) << 2) | ((block_x & 4) << 1);
                let a = u16::from_be_bytes([bytes[sub], bytes[sub + 1]]);
                let b = u16::from_be_bytes([bytes[sub + 2], bytes[sub + 3]]);
                let colors = cmpr_colors(a, b);
                for y in 0..4.min(height - block_y) {
                    let row = bytes[sub + 4 + y];
                    for x in 0..4.min(width - block_x) {
                        let color = colors[usize::from((row >> (6 - x * 2)) & 3)];
                        let at = ((block_y + y) * width + block_x + x) * 4;
                        out[at..at + 4].copy_from_slice(&[color[0] as u8, color[1] as u8, color[2] as u8, color[3] as u8]);
                    }
                }
            }
        }
    }

    /// An entry of the TLUT a texture's `tlut` word names, as RGBA.
    #[inline]
    pub fn palette_entry(&self, info: u32, index: usize) -> [i32; 4] {
        let offset = ((info & 1023) as usize) * 512 + index * 2;
        let value = u16::from_be_bytes([self.tlut[offset], self.tlut[offset + 1]]);
        match (info >> 10) & 3 {
            0 => [(value & 255) as i32, (value & 255) as i32, (value & 255) as i32, (value >> 8) as i32],
            1 => rgb565(value),
            _ => rgb5a3(value),
        }
    }

    #[inline(always)]
    pub fn texel(&self, view: &TextureView, x: usize, y: usize, ram: &[u8]) -> [i32; 4] {
        let TextureView { format, base, row_blocks, bw_shift, bh_shift, bw_mask, bh_mask, block, tlut: info } = *view;
        let tile = ((y >> bh_shift) * row_blocks + (x >> bw_shift)) * block;
        let pixel = ((y & bh_mask) << bw_shift) + (x & bw_mask);
        let bytes = &ram[base + tile..base + tile + block];
        let palette = |index: usize| self.palette_entry(info, index);
        match format {
            // Intensity formats give their intensity as alpha too.
            0 => [((bytes[pixel >> 1] >> if pixel & 1 == 0 { 4 } else { 0 }) & 15) as i32 * 17; 4],
            1 => [bytes[pixel] as i32; 4],
            2 => {
                let value = (bytes[pixel] & 15) as i32 * 17;
                [value, value, value, (bytes[pixel] >> 4) as i32 * 17]
            }
            3 => {
                let value = bytes[pixel * 2 + 1] as i32;
                [value, value, value, bytes[pixel * 2] as i32]
            }
            4 => rgb565(u16::from_be_bytes([bytes[pixel * 2], bytes[pixel * 2 + 1]])),
            5 => rgb5a3(u16::from_be_bytes([bytes[pixel * 2], bytes[pixel * 2 + 1]])),
            6 => [
                bytes[pixel * 2 + 1] as i32,
                bytes[32 + pixel * 2] as i32,
                bytes[33 + pixel * 2] as i32,
                bytes[pixel * 2] as i32,
            ],
            8 => palette(((bytes[pixel >> 1] >> if pixel & 1 == 0 { 4 } else { 0 }) & 15) as usize),
            9 => palette(bytes[pixel] as usize),
            10 => palette(
                (u16::from_be_bytes([bytes[pixel * 2], bytes[pixel * 2 + 1]]) & 0x3fff) as usize,
            ),
            14 => {
                let sub = ((y & 4) << 2) | ((x & 4) << 1);
                let a = u16::from_be_bytes([bytes[sub], bytes[sub + 1]]);
                let b = u16::from_be_bytes([bytes[sub + 2], bytes[sub + 3]]);
                let row = bytes[sub + 4 + (y & 3)];
                let selector = (row >> (6 - (x & 3) * 2)) & 3;
                cmpr_colors(a, b)[usize::from(selector)]
            }
            _ => unreachable!(),
        }
    }

    fn load_bp(&mut self, word: u32, ram: &mut [u8]) -> Result<(), GxError> {
        let register = (word >> 24) as usize;
        let value = word & 0xff_ffff;
        if register == 0xfe {
            self.bp_mask = value;
            self.bp[register] = value;
            self.fill.bp_generation = self.fill.bp_generation.wrapping_add(1);
            return Ok(());
        }
        let value = (self.bp[register] & !self.bp_mask) | (value & self.bp_mask);
        if register == 0x00 || register == 0x27 || (0x28..=0x2f).contains(&register) || (0x88..=0xbf).contains(&register) {
            self.fill.textures_dirty = true;
        }
        if register == 0x52 {
            self.copy(value, ram)?;
        }
        if register == 0x65 {
            // The GameCube ignores the address's upper bits, which some
            // games set (Mario Party 4; Dolphin's BPStructs.cpp).
            let address = (self.bp[0x64] << 5) & 0x01ff_ffff;
            let size = (((value >> 10) & 0x7ff) as usize) * 32;
            let offset = ((value & 1023) as usize) * 512;
            if offset
                .checked_add(size)
                .is_none_or(|end| end > self.tlut.len())
            {
                return Err(GxError::InvalidCommand("TLUT upload range"));
            }
            self.tlut[offset..offset + size].copy_from_slice(ram_slice(ram, address, size)?);
        }
        if (0xe0..=0xe7).contains(&register) {
            let index = (register - 0xe0) / 2;
            let first = (value & 0x7ff) as i32;
            let second = ((value >> 12) & 0x7ff) as i32;
            let channels = if register & 1 == 0 { [0, 3] } else { [2, 1] };
            if value & (1 << 23) != 0 {
                self.konst[index][channels[0]] = first as u8;
                self.konst[index][channels[1]] = second as u8;
            } else {
                self.tev[index][channels[0]] = (first << 21) >> 21;
                self.tev[index][channels[1]] = (second << 21) >> 21;
            }
        }
        self.bp[register] = value;
        self.fill.bp_generation = self.fill.bp_generation.wrapping_add(1);
        self.bp_mask = 0xff_ffff;
        match register {
            0x45 if value & 255 == 2 => self.draw_done = true,
            0x47 => self.token = value as u16,
            0x48 => {
                self.token = value as u16;
                self.token_interrupt = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn copy(&mut self, control: u32, ram: &mut [u8]) -> Result<(), GxError> {
        // Copying takes the pixel pipelines' rate too.
        let pixels = (u64::from(self.bp[0x4a] & 1023) + 1) * (u64::from((self.bp[0x4a] >> 10) & 1023) + 1);
        self.cycles += pixels * 3 / 4;
        if control & (1 << 14) == 0 {
            self.copy_to_texture(control, ram)?;
            self.clear_after_copy(control);
            self.stats.copies = self.stats.copies.saturating_add(1);
            return Ok(());
        }
        let x = (self.bp[0x49] & 1023) as usize;
        let y = ((self.bp[0x49] >> 10) & 1023) as usize;
        let width = (self.bp[0x4a] & 1023) as usize + 1;
        let height = ((self.bp[0x4a] >> 10) & 1023) as usize + 1;
        if x + width > WIDTH || y + height > HEIGHT {
            return Err(GxError::InvalidCommand("EFB display copy rectangle"));
        }
        // The copy filter reads a line above and below.
        let top = y.saturating_sub(1);
        // The vertical scale, as Dolphin's software EFB copies: 256/value with the invert bit,
        // value/256 without.
        let value = (self.bp[0x4e] & 511).max(1) as f32;
        let scale = if control & (1 << 10) != 0 { 256.0 / value } else { value / 256.0 };
        let output_height = ((height as f32 * scale) as usize).clamp(1, 1024);
        let address = self.bp[0x4b] << 5;
        let stride = ((self.bp[0x4d] & 1023) as usize) * 32;
        let row_size = width.div_ceil(2) * 4;
        if stride < row_size {
            return Err(GxError::InvalidCommand(
                "XFB stride smaller than copy width",
            ));
        }
        let size = (output_height - 1) * stride + row_size;
        let start = (address & 0x1fff_ffff) as usize;
        if start.checked_add(size).is_none_or(|end| end > ram.len()) {
            return Err(GxError::Memory { address, size });
        }
        // Each line as Dolphin's EncodeXFB makes it: the copy filter's seven weights (in 64ths;
        // 0 and 1 on the line above, 2 to 4 on the line, 5 and 6 on the line below, clamped to
        // the source rectangle when the copy asks), the gamma, BT.601 in integers, and the
        // colour differences filtered 1/4, 1/2, 1/4 around each pair's first pixel.
        let weights: [u32; 7] =
            std::array::from_fn(|n| if n < 4 { (self.bp[0x53] >> (6 * n)) & 63 } else { (self.bp[0x54] >> (6 * (n - 4))) & 63 });
        let (above, middle, below) = (weights[0] + weights[1], weights[2] + weights[3] + weights[4], weights[5] + weights[6]);
        let gamma = [1.0f32, 1.7, 2.2, 2.2][((control >> 7) & 3) as usize];
        if self.fill.gpu && self.fill.efb_on_gpu {
            let copy = XfbCopy {
                x,
                y,
                width,
                height,
                output_height,
                lines: (if control & 1 != 0 { y } else { 0 }, if control & 2 != 0 { y + height } else { HEIGHT }),
                weights: (above, middle, below),
                gamma,
                start,
                stride,
            };
            if let Some(gpu) = self.fill.renderer.get_mut().unwrap().as_mut()
                && gpu.copy_to_xfb(&copy, ram)
            {
                self.clear_after_copy(control);
                self.stats.copies = self.stats.copies.saturating_add(1);
                return Ok(());
            }
        }
        self.fetch_efb(EfbRect { x, y: top, width, height: (y + height + 1).min(HEIGHT) - top }, false);
        // The gamma of each filtered value, worked out once for the copy.
        let gamma_table: Option<[i32; 256]> = (gamma != 1.0)
            .then(|| std::array::from_fn(|value| ((value as f32 / 255.0).powf(1.0 / gamma) * 255.0).clamp(0.0, 255.0) as i32));
        let encode_line = |line: usize, encoded: &mut Vec<(i32, i32, i32)>| {
            let top = if control & 1 != 0 { y } else { 0 };
            let bottom = if control & 2 != 0 { y + height } else { HEIGHT };
            let (previous, next) = (line.saturating_sub(1).max(top), (line + 1).min(bottom - 1));
            encoded.clear();
            encoded.extend((0..width).map(|column| {
                    let at = |row: usize, shift: u32| (self.pixels[row * WIDTH + x + column] >> shift) & 255;
                    let channel = |shift: u32| {
                        let filtered = ((at(previous, shift) * above + at(line, shift) * middle + at(next, shift) * below) >> 6).min(255);
                        match &gamma_table {
                            Some(table) => table[filtered as usize],
                            None => filtered as i32,
                        }
                    };
                    let (r, g, b) = (channel(16), channel(8), channel(0));
                    let round = |value: i32| (value >> 8) + ((value >> 7) & 1);
                    (round(66 * r + 129 * g + 25 * b), round(-38 * r - 74 * g + 112 * b), round(112 * r - 94 * g - 18 * b))
                }));
        };
        // The source line last encoded, in a vector the copies reuse.
        let mut encoded = std::mem::take(&mut self.fill.line);
        let mut encoded_y = None;
        for row in 0..output_height {
            let source_y = y + ((row as f64 * height as f64 / output_height as f64).round() as usize).min(height - 1);
            if encoded_y != Some(source_y) {
                encode_line(source_y, &mut encoded);
                encoded_y = Some(source_y);
            }
            let line = &encoded;
            let pixel = |column: isize| line[column.clamp(0, width as isize - 1) as usize];
            for column in (0..width).step_by(2) {
                let i = column as isize;
                let (first, second) = (pixel(i), pixel(i + 1));
                let u = 128 + ((pixel(i - 1).1 + 2 * first.1 + second.1) >> 2);
                let v = 128 + ((pixel(i - 1).2 + 2 * first.2 + second.2) >> 2);
                let dest = start + row * stride + column / 2 * 4;
                ram[dest..dest + 4].copy_from_slice(&[(first.0 + 16) as u8, u as u8, (second.0 + 16) as u8, v as u8]);
            }
        }
        self.fill.line = encoded;
        self.clear_after_copy(control);
        self.stats.copies = self.stats.copies.saturating_add(1);
        Ok(())
    }

    /// The copy's source rectangle cleared to the clear colour and depth,
    /// when the copy asks for it.
    fn clear_after_copy(&mut self, control: u32) {
        if control & (1 << 11) == 0 {
            return;
        }
        let x = (self.bp[0x49] & 1023) as usize;
        let y = ((self.bp[0x49] >> 10) & 1023) as usize;
        let width = (self.bp[0x4a] & 1023) as usize + 1;
        let height = ((self.bp[0x4a] >> 10) & 1023) as usize + 1;
        let mut color = ((self.bp[0x4f] & 255) << 16) | (self.bp[0x50] & 0xffff);
        let mut alpha = ((self.bp[0x4f] >> 8) & 255) as u8;
        // RGBA6_Z24 holds six bits a channel (see `fragment`).
        if self.bp[0x43] & 7 == 1 {
            color = six_bits(color >> 16 & 255) << 16 | six_bits(color >> 8 & 255) << 8 | six_bits(color & 255);
            alpha = six_bits(alpha.into()) as u8;
        }
        if self.fill.gpu {
            self.upload_efb();
            let rect = EfbRect { x, y, width: width.min(WIDTH.saturating_sub(x)), height: height.min(HEIGHT.saturating_sub(y)) };
            let depth = self.bp[0x51] & 0xff_ffff;
            if let Some(gpu) = self.fill.renderer.get_mut().unwrap().as_mut() {
                gpu.clear(rect, color, alpha, depth);
            }
            self.fill.efb_on_gpu = true;
            return;
        }
        for row in y..(y + height).min(HEIGHT) {
            for column in x..(x + width).min(WIDTH) {
                let index = row * WIDTH + column;
                self.pixels[index] = color;
                self.alpha[index] = alpha;
                self.depth[index] = self.bp[0x51] & 0xff_ffff;
            }
        }
    }

    /// An EFB copy to a texture in RAM (render to texture), in one of the
    /// copy formats, tiled as the texture unit reads it: Dolphin's software
    /// TextureEncoder. The source is the colour buffer, or the depth buffer
    /// when the EFB holds Z24 alone; `half` box-filters 2x2 texels into one,
    /// and the intensity flag turns red into luma for the R/RA formats.
    fn copy_to_texture(&mut self, control: u32, ram: &mut [u8]) -> Result<(), GxError> {
        let x = (self.bp[0x49] & 1023) as usize;
        let y = ((self.bp[0x49] >> 10) & 1023) as usize;
        let half = (control >> 9) & 1;
        let width = (((self.bp[0x4a] & 1023) as usize) >> half) + 1;
        let height = ((((self.bp[0x4a] >> 10) & 1023) as usize) >> half) + 1;
        let raw = (control >> 3) & 15;
        let format = raw / 2 + (raw & 1) * 8;
        let intensity = control & (1 << 15) != 0;
        let efb_format = self.bp[0x43] & 7;
        let depth = efb_format == 3;
        let rgba6 = efb_format == 1;
        if self.fill.gpu_copies && self.fill.gpu && self.fill.efb_on_gpu {
            let copy = TextureCopy {
                x,
                y,
                width,
                height,
                half: half != 0,
                format,
                intensity,
                depth,
                rgba6,
                address: ((self.bp[0x4b] << 5) & 0x01ff_ffe0) as usize,
            };
            if let Some(gpu) = self.fill.renderer.get_mut().unwrap().as_mut()
                && gpu.copy_to_texture(&copy, ram)
            {
                return Ok(());
            }
        }
        self.fetch_efb(EfbRect { x, y, width: (width << half).min(WIDTH - x), height: (height << half).min(HEIGHT - y) }, depth);
        let (block_w, block_h, bytes) = match format {
            0 => (8, 8, 32),
            1 | 2 | 7..=10 => (8, 4, 32),
            3..=5 | 11 | 12 => (4, 4, 32),
            6 => (4, 4, 64),
            _ => return Err(GxError::UnsupportedFeature("EFB copy texture format")),
        };
        let blocks_w = width.div_ceil(block_w);
        let blocks_h = height.div_ceil(block_h);
        let address = (self.bp[0x4b] << 5) & 0x01ff_ffe0;
        let stride = ((self.bp[0x4d] & 1023) as usize) * 32;
        let start = address as usize;
        let size = (blocks_h - 1) * stride + blocks_w * bytes;
        if stride < blocks_w * bytes || start + size > ram.len() {
            return Err(GxError::Memory { address, size });
        }
        let six = |v: u32| (v >> 2 << 2) | (v >> 6);
        let texel = |column: usize, row: usize| -> [u32; 4] {
            let span = 1 + half as usize;
            let mut sum = [0u32; 4];
            for dy in 0..span {
                for dx in 0..span {
                    let px = (x + column * span + dx).min(WIDTH - 1);
                    let py = (y + row * span + dy).min(HEIGHT - 1);
                    let index = py * WIDTH + px;
                    let value = if depth {
                        let z = self.depth[index];
                        [z >> 16 & 255, z >> 8 & 255, z & 255, 255]
                    } else {
                        let c = self.pixels[index];
                        let (r, g, b) = (c >> 16 & 255, c >> 8 & 255, c & 255);
                        if rgba6 {
                            [six(r), six(g), six(b), six(u32::from(self.alpha[index]))]
                        } else {
                            [r, g, b, 255]
                        }
                    };
                    for i in 0..4 {
                        sum[i] += value[i];
                    }
                }
            }
            let count = (span * span) as u32;
            sum.map(|v| v / count)
        };
        let luma = |[r, g, b, _]: [u32; 4]| (4096 + 66 * r + 129 * g + 25 * b) >> 8;
        // Red, or luma for the intensity formats of a colour copy.
        let red = |t: [u32; 4]| if intensity && !depth { luma(t) } else { t[0] };
        for block_y in 0..blocks_h {
            for block_x in 0..blocks_w {
                let base = start + block_y * stride + block_x * bytes;
                for ty in 0..block_h {
                    for tx in 0..block_w {
                        let t = texel(block_x * block_w + tx, block_y * block_h + ty);
                        let n = ty * block_w + tx;
                        match format {
                            0 => {
                                let at = base + n / 2;
                                let nibble = (red(t) >> 4) as u8;
                                ram[at] = if n & 1 == 0 { (ram[at] & 0x0f) | nibble << 4 } else { (ram[at] & 0xf0) | nibble };
                            }
                            1 | 8 => ram[base + n] = red(t) as u8,
                            2 => ram[base + n] = ((t[3] & 0xf0) | (red(t) >> 4)) as u8,
                            7 => ram[base + n] = t[3] as u8,
                            9 => ram[base + n] = t[1] as u8,
                            10 => ram[base + n] = t[2] as u8,
                            6 => {
                                ram[base + n * 2] = t[3] as u8;
                                ram[base + n * 2 + 1] = t[0] as u8;
                                ram[base + 32 + n * 2] = t[1] as u8;
                                ram[base + 32 + n * 2 + 1] = t[2] as u8;
                            }
                            _ => {
                                let pair = match format {
                                    3 => [t[3] as u8, red(t) as u8],
                                    4 => ((t[0] << 8 & 0xf800) | (t[1] << 3 & 0x07e0) | (t[2] >> 3)).to_be_bytes()[2..].try_into().unwrap(),
                                    5 => {
                                        let value = if t[3] >= 0xe0 {
                                            0x8000 | (t[0] << 7 & 0x7c00) | (t[1] << 2 & 0x03e0) | (t[2] >> 3)
                                        } else {
                                            (t[3] << 7 & 0x7000) | (t[0] << 4 & 0x0f00) | (t[1] & 0xf0) | (t[2] >> 4)
                                        };
                                        (value as u16).to_be_bytes()
                                    }
                                    11 => [t[1] as u8, t[0] as u8],
                                    _ => [t[2] as u8, t[1] as u8],
                                };
                                ram[base + n * 2..base + n * 2 + 2].copy_from_slice(&pair);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl State for Gx {
    fn save(&self, out: &mut Vec<u8>) {
        if let Some(thread) = &self.fill.thread {
            // The registers of the commands are the thread's, what the CPU has seen this one's.
            let mut back = thread.snapshot();
            back.stats = self.stats.clone();
            back.draw_done = self.draw_done;
            back.token = self.token;
            back.token_interrupt = self.token_interrupt;
            back.cycles = self.cycles;
            back.bp_mask = self.bp_mask;
            back.pending = self.pending.clone();
            back.save(out);
            return;
        }
        if self.fill.efb_on_gpu {
            // In the shared-context path the host has the display bound
            // between frames. Temporarily bind GX for the full readback.
            let mut snapshot = self.clone();
            if let Some(gpu) = self.fill.renderer.lock().unwrap().as_mut() {
                let rect = EfbRect { x: 0, y: 0, width: WIDTH, height: HEIGHT };
                gpu.begin_frame();
                gpu.read_efb(rect, &mut snapshot.pixels, &mut snapshot.alpha, Some(&mut snapshot.depth));
                gpu.end_frame();
            }
            snapshot.save(out);
            return;
        }
        self.cp.save(out);
        self.bp.save(out);
        self.stats.save(out);
        self.draw_done.save(out);
        self.token.save(out);
        self.token_interrupt.save(out);
        self.cycles.save(out);
        self.bp_mask.save(out);
        self.tev.save(out);
        self.konst.save(out);
        out.extend_from_slice(&self.tlut);
        (self.pending.len() as u32).save(out);
        out.extend_from_slice(&self.pending);
        for words in [&self.xf, &self.pixels, &self.depth] {
            for word in words {
                word.save(out);
            }
        }
        out.extend_from_slice(&self.alpha);
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut candidate = Self::default();
        candidate.cp.load(input)?;
        candidate.bp.load(input)?;
        candidate.stats.load(input)?;
        candidate.draw_done.load(input)?;
        candidate.token.load(input)?;
        candidate.token_interrupt.load(input)?;
        candidate.cycles.load(input)?;
        candidate.bp_mask.load(input)?;
        candidate.tev.load(input)?;
        candidate.konst.load(input)?;
        candidate.tlut.copy_from_slice(take(input, 512 * 1024)?);
        let mut pending = 0u32;
        pending.load(input)?;
        if pending as usize > MAX_PENDING {
            return Err(BadState);
        }
        candidate.pending = take(input, pending as usize)?.to_vec();
        for words in [
            &mut candidate.xf,
            &mut candidate.pixels,
            &mut candidate.depth,
        ] {
            for word in words {
                word.load(input)?;
            }
        }
        candidate
            .alpha
            .copy_from_slice(take(input, WIDTH * HEIGHT)?);
        if candidate.bp_mask > 0xff_ffff
            || candidate.depth.iter().any(|z| *z > 0xff_ffff)
            || candidate.pixels.iter().any(|c| *c > 0xff_ffff)
        {
            return Err(BadState);
        }
        *self = candidate;
        Ok(())
    }
}

#[inline(always)]
fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes[..4].try_into().unwrap())
}
#[inline(always)]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
#[inline(always)]
fn normalize(value: [f32; 3]) -> [f32; 3] {
    let length = dot(value, value).sqrt();
    if length > 0.0 && length.is_finite() {
        value.map(|n| n / length)
    } else {
        [0.0; 3]
    }
}
fn polynomial(coefficients: [f32; 3], value: f32) -> f32 {
    coefficients[0] + coefficients[1] * value + coefficients[2] * value * value
}
fn safe_divide(numerator: f32, denominator: f32) -> f32 {
    if denominator == 0.0 {
        if numerator > 0.0 { 1.0 } else { 0.0 }
    } else {
        numerator / denominator
    }
}
/// A triangle set up for the fill, in screen coordinates: culled by GEN_MODE or drawn whichever
/// way it faces (half of a line or a point), and, under GEN_MODE's zfreeze, the depth plane it
/// takes instead of its own (z = a x + b y + c).
#[derive(Clone, Copy)]
pub struct Item {
    pub vertices: [ScreenVertex; 3],
    pub cull: bool,
    pub frozen_depth: Option<[f32; 3]>,
    pub edge_area: f32,
}

/// Texture coordinate offsets of lines and points (LINEPTWIDTH's offset fields), in texels of the
/// coordinate's scale, as Dolphin's clipper has them.
const LINE_POINT_TEXTURE_OFFSETS: [f32; 8] = [0.0, 1.0 / 16.0, 1.0 / 8.0, 1.0 / 4.0, 1.0 / 2.0, 1.0, 1.0, 1.0];

/// A line clipped to the view volume's six planes, or None when it lies outside one.
fn clip_line(mut a: ClipVertex, mut b: ClipVertex) -> Option<(ClipVertex, ClipVertex)> {
    if a.position.iter().chain(b.position.iter()).any(|p| !p.is_finite()) {
        return None;
    }
    for plane in 0..6 {
        let (from, to) = (distance(a, plane), distance(b, plane));
        if from < 0.0 && to < 0.0 {
            return None;
        }
        if from < 0.0 {
            a = interpolate(a, b, from / (from - to));
        } else if to < 0.0 {
            b = interpolate(b, a, to / (to - from));
        }
    }
    Some((a, b))
}

impl Item {
    /// About how many pixels it covers, to tell whether a draw is worth the fill threads.
    fn area(&self) -> f32 {
        let v = &self.vertices;
        let min_x = v[0].x.min(v[1].x).min(v[2].x);
        let max_x = v[0].x.max(v[1].x).max(v[2].x);
        let min_y = v[0].y.min(v[1].y).min(v[2].y);
        let max_y = v[0].y.max(v[1].y).max(v[2].y);
        ((max_x - min_x) * (max_y - min_y)).min((WIDTH * HEIGHT) as f32)
    }
}

/// The plane z = a x + b y + c through a triangle's screen vertices, if it is not degenerate.
fn depth_plane(v: [&ScreenVertex; 3]) -> Option<[f32; 3]> {
    let (x1, y1, z1) = (v[1].x - v[0].x, v[1].y - v[0].y, v[1].z - v[0].z);
    let (x2, y2, z2) = (v[2].x - v[0].x, v[2].y - v[0].y, v[2].z - v[0].z);
    let area = x1 * y2 - x2 * y1;
    if !area.is_finite() || area == 0.0 {
        return None;
    }
    let (a, b) = ((z1 * y2 - z2 * y1) / area, (x1 * z2 - x2 * z1) / area);
    Some([a, b, v[0].z - a * v[0].x - b * v[0].y])
}

/// Pixels a draw's primitives cover before the fill threads take it (fewer are filled on the
/// machine's thread: waking the threads would cost more).
const PARALLEL_AREA: f32 = 512.0;

/// The draw's primitives gathered for the fill, and the threads that fill them. Host state: not
/// saved (a state loaded between a zfreeze reference and its decals loses the plane), not
/// compared, and a clone starts without threads.
struct Fill {
    items: Vec<Item>,
    /// Vectors reused from draw to draw (and copy to copy): a draw's vertices transformed, the
    /// display list's bytes, an XFB copy's encoded line.
    transformed: Vec<VertexPair>,
    lists: [Vec<u8>; 8],
    line: Vec<(i32, i32, i32)>,
    /// The depth plane of the last triangle drawn without zfreeze (see `Gx::push_triangle`).
    depth_plane: Option<[f32; 3]>,
    /// Threads a large draw is filled on, the machine's included.
    threads: usize,
    pool: Option<Pool>,
    vat_cache: [Option<CachedVat>; 8],
    textures_dirty: bool,
    context: Option<RenderContext>,
    context_id: u64,
    bp_generation: u64,
    cached_bp_gen: u64,
    cached_bp: [u32; 256],
    /// What `Gx::draw_setup` gave, and the lights and XF registers it was worked out from.
    setup: Option<Box<DrawSetup>>,
    setup_lights: [u32; 0x80],
    setup_registers: [u32; 0x58],
    /// The GPU filling the EFB instead of the rasterizer, if the host gave one.
    renderer: std::sync::Mutex<Option<Box<dyn Renderer>>>,
    /// Whether a renderer is set (asked at every draw, without the lock).
    gpu: bool,
    /// Whether the renderer's EFB is newer than `Gx`'s arrays (read back as they are needed).
    efb_on_gpu: bool,
    /// Whether the arrays must replace the renderer's EFB before it next draws (a new renderer, a
    /// state loaded).
    upload_efb: bool,
    /// A draw's vertices decoded for the GX thread, in a vector the draws reuse.
    vertices: Vec<Vertex>,
    /// On the GX thread: the batch's decoded vertices and the next to draw.
    decoded: Vec<Vertex>,
    decoded_at: usize,
    /// Whether this is the GX thread's `Gx`, which alone takes `COMMAND_DECODED`.
    back_thread: bool,
    /// The GX thread, if commands run on one (see `Gx::set_renderer_thread`).
    thread: Option<Box<GxThread>>,
    /// Whether every copy and token waits for that thread (see `Gx::set_thread_syncs`).
    thread_syncs: bool,
    /// On the GX thread: whether a copy to a texture may stay on the GPU.
    gpu_copies: bool,
}

impl Default for Fill {
    /// As many threads as cores, at most four (the Pi Zero 2 W's).
    fn default() -> Self {
        let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get()).min(4);
        Fill { items: Vec::new(), depth_plane: None, threads, pool: None, ..Fill::empty() }
    }
}
impl Fill {
    fn empty() -> Self {
        Fill {
            items: Vec::new(),
            transformed: Vec::new(),
            lists: std::array::from_fn(|_| Vec::new()),
            line: Vec::new(),
            depth_plane: None,
            threads: 1,
            pool: None,
            vat_cache: [None; 8],
            textures_dirty: true,
            context: None,
            context_id: 0,
            bp_generation: 1,
            cached_bp_gen: 0,
            cached_bp: [u32::MAX; 256],
            setup: None,
            setup_lights: [0; 0x80],
            setup_registers: [0; 0x58],
            renderer: std::sync::Mutex::new(None),
            gpu: false,
            efb_on_gpu: false,
            upload_efb: false,
            vertices: Vec::new(),
            decoded: Vec::new(),
            decoded_at: 0,
            back_thread: false,
            thread: None,
            thread_syncs: false,
            gpu_copies: false,
        }
    }
}

impl Clone for Fill {
    fn clone(&self) -> Self {
        Fill { depth_plane: self.depth_plane, threads: self.threads, ..Fill::empty() }
    }
}
impl PartialEq for Fill {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for Fill {}
impl fmt::Debug for Fill {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fill {{ threads: {} }}", self.threads)
    }
}

/// What makes a renderer on the GX thread, where its context is current.
pub type RendererMaker = Box<dyn FnOnce() -> Option<Box<dyn Renderer>> + Send>;

/// What draws for a machine, as `Gx::take_gpu` hands it over.
pub(crate) enum TakenGpu {
    None,
    Renderer(Box<dyn Renderer>),
    Thread(Box<GxThread>),
}

/// RAM, as the GX thread gets to it. Only a copy writes to it, while the machine's thread waits
/// for that copy; for the rest of the time the thread reads what the game has handed to the
/// graphics processor, as the console's reads it while the CPU runs.
#[derive(Clone, Copy)]
struct RamView(*mut u8, usize);
// Safety: see above; it is only used with the machine's RAM, alive as long as the machine is.
unsafe impl Send for RamView {}

/// A draw with its vertices decoded already (the GX thread's alone): the primitive's command and
/// the vertex count, big-endian; the vertices are the batch's next.
const COMMAND_DECODED: u8 = 0xc0;

/// A batch of commands and the vertices of its draws.
#[derive(Default)]
struct Batch {
    bytes: Vec<u8>,
    vertices: Vec<Vertex>,
}

enum Job {
    Commands { batch: Batch, ram: RamView },
    /// The commands before this have run.
    Mark(u64),
    Peek(u32),
    Poke(u32, u32),
    GpuCopies(bool),
    Sync,
    Barrier,
    Snapshot,
    Replace(Box<Gx>),
    Stop,
}

enum Reply {
    Started(bool),
    Done(Option<GxError>),
    Word(u32),
    Snapshot(Box<Gx>),
}

/// The bytes of commands sent to the GX thread at once.
const BATCH: usize = 32 * 1024;
/// Batches waiting at most (several frames' worth), after which the machine's thread waits.
const QUEUE: usize = 256;

pub(crate) struct GxThread {
    jobs: std::sync::mpsc::SyncSender<Job>,
    replies: std::sync::Mutex<std::sync::mpsc::Receiver<Reply>>,
    batch: std::sync::Mutex<(Batch, RamView)>,
    /// Emptied batches coming back.
    spare: std::sync::Mutex<std::sync::mpsc::Receiver<Batch>>,
    handle: Option<std::thread::JoinHandle<()>>,
    /// The last XFB copies: (address, number); and the number the thread has got to, for those waiting.
    copies: std::sync::Mutex<(u64, [(u32, u64); 8])>,
    reached: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
    /// Nanoseconds the thread has worked and the machine's thread has waited.
    busy: std::sync::Arc<std::sync::atomic::AtomicU64>,
    waited: std::sync::atomic::AtomicU64,
}

impl GxThread {
    fn start(back: Box<Gx>, make: RendererMaker) -> Option<Self> {
        let (jobs, jobs_rx) = std::sync::mpsc::sync_channel(QUEUE);
        let (replies_tx, replies) = std::sync::mpsc::channel();
        let (spare_tx, spare) = std::sync::mpsc::sync_channel(QUEUE);
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = busy.clone();
        let reached = std::sync::Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new()));
        let published = reached.clone();
        let handle = std::thread::Builder::new()
            .name("gx".into())
            .spawn(move || gx_thread(back, make, jobs_rx, replies_tx, spare_tx, counter, published))
            .expect("the GX thread");
        if !matches!(replies.recv(), Ok(Reply::Started(true))) {
            let _ = jobs.send(Job::Stop);
            let _ = handle.join();
            return None;
        }
        Some(GxThread {
            jobs,
            replies: std::sync::Mutex::new(replies),
            batch: std::sync::Mutex::new((Batch::default(), RamView(std::ptr::null_mut(), 0))),
            spare: std::sync::Mutex::new(spare),
            handle: Some(handle),
            copies: std::sync::Mutex::new((0, [(u32::MAX, 0); 8])),
            reached,
            busy,
            waited: std::sync::atomic::AtomicU64::new(0),
        })
    }

    fn seconds(&self) -> (f64, f64) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.busy.load(Relaxed) as f64 * 1e-9, self.waited.load(Relaxed) as f64 * 1e-9)
    }

    fn queue(&mut self, bytes: &[u8], ram: RamView) {
        let batch = self.batch.get_mut().unwrap();
        batch.0.bytes.extend_from_slice(bytes);
        batch.1 = ram;
        if batch.0.bytes.len() >= BATCH {
            self.flush();
        }
    }

    fn queue_draw(&mut self, command: u8, count_high: u8, count_low: u8, vertices: &[Vertex], ram: RamView) {
        let batch = self.batch.get_mut().unwrap();
        batch.0.bytes.extend_from_slice(&[COMMAND_DECODED, command, count_high, count_low]);
        batch.0.vertices.extend_from_slice(vertices);
        batch.1 = ram;
        if batch.0.bytes.len() + batch.0.vertices.len() * std::mem::size_of::<Vertex>() >= BATCH {
            self.flush();
        }
    }

    fn flush(&self) {
        let mut batch = self.batch.lock().unwrap();
        if batch.0.bytes.is_empty() {
            return;
        }
        let empty = self.spare.lock().unwrap().try_recv().unwrap_or_default();
        let full = std::mem::replace(&mut batch.0, empty);
        let ram = batch.1;
        drop(batch);
        let started = std::time::Instant::now();
        let _ = self.jobs.send(Job::Commands { batch: full, ram });
        self.waited.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// Sends a job after everything queued and waits for its answer.
    fn ask(&self, job: Job) -> Option<Reply> {
        self.flush();
        let started = std::time::Instant::now();
        let replies = self.replies.lock().unwrap();
        let reply = self.jobs.send(job).ok().and_then(|()| replies.recv().ok());
        self.waited.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        reply
    }

    fn sync(&self) -> Result<(), GxError> {
        match self.ask(Job::Sync) {
            Some(Reply::Done(Some(error))) => Err(error),
            _ => Ok(()),
        }
    }

    /// Notes an XFB copy to `address`, just queued.
    fn mark_copy(&self, address: u32) {
        let mut copies = self.copies.lock().unwrap();
        copies.0 += 1;
        let number = copies.0;
        copies.1[(number % 8) as usize] = (address & 0x1fff_ffff, number);
        drop(copies);
        self.flush();
        let _ = self.jobs.send(Job::Mark(number));
    }

    /// Waits for the thread to have made the latest copy into `size` bytes at `address`.
    fn wait_for_copy(&self, address: u32, size: usize) {
        let address = address & 0x1fff_ffff;
        let copies = self.copies.lock().unwrap();
        let wanted = copies.1.iter().filter(|(to, _)| to.wrapping_sub(address) < size as u32).map(|&(_, number)| number).max();
        drop(copies);
        let Some(wanted) = wanted else { return };
        let started = std::time::Instant::now();
        let (reached, changed) = &*self.reached;
        let mut number = reached.lock().unwrap();
        while *number < wanted {
            number = changed.wait(number).unwrap();
        }
        self.waited.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    fn peek(&self, offset: u32) -> u32 {
        match self.ask(Job::Peek(offset)) {
            Some(Reply::Word(word)) => word,
            _ => 0,
        }
    }

    fn set_gpu_copies(&self, allowed: bool) {
        self.flush();
        let _ = self.jobs.send(Job::GpuCopies(allowed));
    }

    fn poke(&self, offset: u32, value: u32) {
        self.flush();
        let _ = self.jobs.send(Job::Poke(offset, value));
    }

    /// A copy of the state on the thread, with everything so far done.
    fn snapshot(&self) -> Box<Gx> {
        match self.ask(Job::Snapshot) {
            Some(Reply::Snapshot(gx)) => gx,
            _ => Box::default(),
        }
    }

    fn replace(&self, back: Box<Gx>) {
        self.flush();
        let _ = self.jobs.send(Job::Replace(back));
    }
}

impl Drop for GxThread {
    fn drop(&mut self) {
        self.flush();
        let _ = self.jobs.send(Job::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn gx_thread(
    mut gx: Box<Gx>,
    make: RendererMaker,
    jobs: std::sync::mpsc::Receiver<Job>,
    replies: std::sync::mpsc::Sender<Reply>,
    spare: std::sync::mpsc::SyncSender<Batch>,
    busy: std::sync::Arc<std::sync::atomic::AtomicU64>,
    reached: std::sync::Arc<(std::sync::Mutex<u64>, std::sync::Condvar)>,
) {
    crate::phase::mute_this_thread();
    let renderer = make();
    let _ = replies.send(Reply::Started(renderer.is_some()));
    gx.set_renderer(renderer);
    gx.fill.back_thread = true;
    gx.fill.gpu_copies = true;
    let mut fault = None;
    while let Ok(job) = jobs.recv() {
        let started = std::time::Instant::now();
        match job {
            Job::Commands { batch: Batch { mut bytes, vertices }, ram } => {
                gx.fill.decoded = vertices;
                gx.fill.decoded_at = 0;
                if fault.is_none() {
                    // Safety: see `RamView`.
                    let slice = unsafe { std::slice::from_raw_parts_mut(ram.0, ram.1) };
                    if let Err(error) = gx.write_fifo(&bytes, slice) {
                        fault = Some(error);
                    }
                }
                bytes.clear();
                let mut vertices = std::mem::take(&mut gx.fill.decoded);
                vertices.clear();
                let _ = spare.try_send(Batch { bytes, vertices });
            }
            Job::Mark(number) => {
                *reached.0.lock().unwrap() = number;
                reached.1.notify_all();
            }
            Job::Peek(offset) => {
                let _ = replies.send(Reply::Word(gx.efb_peek(offset)));
            }
            Job::Poke(offset, value) => gx.efb_poke(offset, value),
            Job::GpuCopies(allowed) => gx.fill.gpu_copies = allowed,
            Job::Sync => {
                let _ = replies.send(Reply::Done(fault.take()));
            }
            Job::Barrier => {
                // Leave a pending fault for the next guest synchronization.
                let _ = replies.send(Reply::Done(None));
            }
            Job::Snapshot => {
                gx.fetch_efb(EfbRect { x: 0, y: 0, width: WIDTH, height: HEIGHT }, true);
                let _ = replies.send(Reply::Snapshot(Box::new((*gx).clone())));
            }
            Job::Replace(back) => {
                let gpu = gx.take_gpu();
                let gpu_copies = gx.fill.gpu_copies;
                *gx = *back;
                gx.put_gpu(gpu);
                gx.fill.back_thread = true;
                gx.fill.gpu_copies = gpu_copies;
            }
            Job::Stop => break,
        }
        busy.fetch_add(started.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The EFB as a fill thread reaches it: of `step` threads, this one has the rows y with
/// y % step == first, so each pixel has one thread, which fills it in the draw's order. The
/// fragments inside the scissor and the pixels written are counted for the draw's cost and the
/// statistics.
struct Rows {
    pixels: *mut u32,
    alpha: *mut u8,
    depth: *mut u32,
    first: usize,
    step: usize,
    fragments: u64,
    written: u64,
}

// SAFETY: the threads' Rows of one fill reach disjoint rows of buffers that `Gx::rasterize` keeps
// alive and untouched until every thread has finished.
unsafe impl Send for Rows {}

impl Rows {
    fn owns(&self, y: usize) -> bool {
        self.step == 1 || y % self.step == self.first
    }
    // SAFETY (the accessors): `index` is a pixel of the EFB (x < WIDTH, y < HEIGHT) in a row this
    // thread owns, checked by `fragment` before it reaches them.
    #[inline(always)]
    fn pixel(&self, index: usize) -> u32 {
        debug_assert!(index < WIDTH * HEIGHT && self.owns(index / WIDTH));
        unsafe { *self.pixels.add(index) }
    }
    #[inline(always)]
    fn set_pixel(&mut self, index: usize, value: u32) {
        debug_assert!(index < WIDTH * HEIGHT && self.owns(index / WIDTH));
        unsafe { *self.pixels.add(index) = value }
    }
    #[inline(always)]
    fn alpha(&self, index: usize) -> u8 {
        debug_assert!(index < WIDTH * HEIGHT && self.owns(index / WIDTH));
        unsafe { *self.alpha.add(index) }
    }
    #[inline(always)]
    fn set_alpha(&mut self, index: usize, value: u8) {
        debug_assert!(index < WIDTH * HEIGHT && self.owns(index / WIDTH));
        unsafe { *self.alpha.add(index) = value }
    }
    #[inline(always)]
    fn depth(&self, index: usize) -> u32 {
        debug_assert!(index < WIDTH * HEIGHT && self.owns(index / WIDTH));
        unsafe { *self.depth.add(index) }
    }
    #[inline(always)]
    fn set_depth(&mut self, index: usize, value: u32) {
        debug_assert!(index < WIDTH * HEIGHT && self.owns(index / WIDTH));
        unsafe { *self.depth.add(index) = value }
    }
}

/// A sample's level of detail in s28.4 (16 a level) and whether it filters linearly.
#[derive(Clone, Copy)]
pub struct Lod {
    pub level: i32,
    pub linear: bool,
}

fn texture_register(unit: usize, base: usize) -> usize {
    base + if unit < 4 { unit } else { unit + 28 }
}
fn texture_layout(format: u32) -> Result<(usize, usize, usize), GxError> {
    match format {
        0 | 8 => Ok((8, 8, 32)),
        1 | 2 | 9 => Ok((8, 4, 32)),
        3 | 4 | 5 | 10 => Ok((4, 4, 32)),
        6 => Ok((4, 4, 64)),
        14 => Ok((8, 8, 32)),
        _ => Err(GxError::UnsupportedFeature("texture format")),
    }
}
#[inline(always)]
fn wrap(value: i32, size: usize, mode: u32, mask: Option<i32>) -> usize {
    match mode {
        1 => {
            if let Some(m) = mask {
                (value & m) as usize
            } else {
                let size = size as i32;
                if size & (size - 1) == 0 {
                    (value & (size - 1)) as usize
                } else {
                    value.rem_euclid(size) as usize
                }
            }
        }
        2 => {
            let size_i = size as i32;
            let val = if let Some(m) = mask {
                value & ((m << 1) | 1)
            } else if (size_i * 2) & (size_i * 2 - 1) == 0 {
                value & (size_i * 2 - 1)
            } else {
                value.rem_euclid(size_i * 2)
            };
            if val >= size_i {
                (size_i * 2 - 1 - val) as usize
            } else {
                val as usize
            }
        }
        _ => value.clamp(0, size as i32 - 1) as usize,
    }
}
const fn make_expand_table<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    let mut value = 0;
    while value < N {
        out[value] = ((value * 255 + (N - 1) / 2) / (N - 1)) as u8;
        value += 1;
    }
    out
}

const EXPAND3: [u8; 8] = make_expand_table();
const EXPAND4: [u8; 16] = make_expand_table();
const EXPAND5: [u8; 32] = make_expand_table();
const EXPAND6: [u8; 64] = make_expand_table();

/// The four colours of a CMPR block, as Dolphin decodes them from hardware tests: 3/8 and 5/8 blends
/// (not DXT1's thirds) when the first colour is larger, otherwise their midpoint (rounded towards the
/// first), transparent for the fourth.
#[inline(always)]
fn cmpr_colors(a: u16, b: u16) -> [[i32; 4]; 4] {
    let (aa, bb) = (rgb565(a), rgb565(b));
    let blend = |x: i32, y: i32| (x * 3 + y * 5) >> 3;
    let midpoint = |x: i32, y: i32| x + (y - x) / 2;
    if a > b {
        [aa, bb, [blend(bb[0], aa[0]), blend(bb[1], aa[1]), blend(bb[2], aa[2]), 255], [blend(aa[0], bb[0]), blend(aa[1], bb[1]), blend(aa[2], bb[2]), 255]]
    } else {
        let mid = [midpoint(aa[0], bb[0]), midpoint(aa[1], bb[1]), midpoint(aa[2], bb[2]), 255];
        [aa, bb, mid, [mid[0], mid[1], mid[2], 0]]
    }
}

#[inline(always)]
fn rgb565(value: u16) -> [i32; 4] {
    [
        EXPAND5[(value >> 11) as usize] as i32,
        EXPAND6[((value >> 5) & 63) as usize] as i32,
        EXPAND5[(value & 31) as usize] as i32,
        255,
    ]
}

#[inline(always)]
fn rgb5a3(value: u16) -> [i32; 4] {
    if value & 0x8000 != 0 {
        [
            EXPAND5[((value >> 10) & 31) as usize] as i32,
            EXPAND5[((value >> 5) & 31) as usize] as i32,
            EXPAND5[(value & 31) as usize] as i32,
            255,
        ]
    } else {
        [
            EXPAND4[((value >> 8) & 15) as usize] as i32,
            EXPAND4[((value >> 4) & 15) as usize] as i32,
            EXPAND4[(value & 15) as usize] as i32,
            EXPAND3[(value >> 12) as usize] as i32,
        ]
    }
}
/// A TEV stage's arithmetic on one channel, as Dolphin's software TEV does it: a lerp of a and b
/// by c (8 bits each, c widened to 256 by its top bit) shifted by the scale before its rounding
/// (128, 127 for subtraction, none when halving) and its shift down; subtraction negates it after
/// the shift for colour and before it for alpha; then (d + bias) shifted by the scale is added,
/// and the sum halved for the halving scale.
#[allow(dead_code)]
fn tev_arithmetic(env: u32, a: i32, b: i32, c: i32, d: i32, alpha: bool) -> i32 {
    let (a, b, c) = (a & 255, b & 255, c & 255);
    let c = c + (c >> 7);
    let scale = (env >> 20) & 3;
    let left = [0, 1, 2, 0][scale as usize];
    let subtract = env & (1 << 18) != 0;
    let temp = ((a * (256 - c) + b * c) << left) + if scale == 3 { 0 } else if subtract { 127 } else { 128 };
    let temp = match (subtract, alpha) {
        (false, _) => temp >> 8,
        (true, false) => -(temp >> 8),
        (true, true) => (-temp) >> 8,
    };
    let bias = match (env >> 16) & 3 {
        1 => 128,
        2 => -128,
        _ => 0,
    };
    (((d + bias) << left) + temp) >> if scale == 3 { 1 } else { 0 }
}
#[allow(dead_code)]
fn tev_clamp(env: u32, value: i32) -> i32 {
    if env & (1 << 19) != 0 {
        value.clamp(0, 255)
    } else {
        value.clamp(-1024, 1023)
    }
}
#[inline(always)]
fn ram_slice(ram: &[u8], address: u32, size: usize) -> Result<&[u8], GxError> {
    let start = (address & 0x1fff_ffff) as usize;
    start
        .checked_add(size)
        .and_then(|end| ram.get(start..end))
        .ok_or(GxError::Memory { address, size })
}
#[inline(always)]
fn decode_components(input: &[u8], format: u8, components: usize, scale: f32, out: &mut [f32]) {
    match format {
        4 => match components {
            3 => {
                out[0] = f32::from_bits(be32(&input[0..]));
                out[1] = f32::from_bits(be32(&input[4..]));
                out[2] = f32::from_bits(be32(&input[8..]));
            }
            2 => {
                out[0] = f32::from_bits(be32(&input[0..]));
                out[1] = f32::from_bits(be32(&input[4..]));
            }
            _ => {
                for i in 0..components {
                    out[i] = f32::from_bits(be32(&input[i * 4..]));
                }
            }
        },
        3 => match components {
            3 => {
                out[0] = (i16::from_be_bytes([input[0], input[1]]) as f32) * scale;
                out[1] = (i16::from_be_bytes([input[2], input[3]]) as f32) * scale;
                out[2] = (i16::from_be_bytes([input[4], input[5]]) as f32) * scale;
            }
            2 => {
                out[0] = (i16::from_be_bytes([input[0], input[1]]) as f32) * scale;
                out[1] = (i16::from_be_bytes([input[2], input[3]]) as f32) * scale;
            }
            _ => {
                for i in 0..components {
                    out[i] = (i16::from_be_bytes([input[i * 2], input[i * 2 + 1]]) as f32) * scale;
                }
            }
        },
        2 => match components {
            2 => {
                out[0] = (u16::from_be_bytes([input[0], input[1]]) as f32) * scale;
                out[1] = (u16::from_be_bytes([input[2], input[3]]) as f32) * scale;
            }
            3 => {
                out[0] = (u16::from_be_bytes([input[0], input[1]]) as f32) * scale;
                out[1] = (u16::from_be_bytes([input[2], input[3]]) as f32) * scale;
                out[2] = (u16::from_be_bytes([input[4], input[5]]) as f32) * scale;
            }
            _ => {
                for i in 0..components {
                    out[i] = (u16::from_be_bytes([input[i * 2], input[i * 2 + 1]]) as f32) * scale;
                }
            }
        },
        1 => match components {
            3 => {
                out[0] = (input[0] as i8 as f32) * scale;
                out[1] = (input[1] as i8 as f32) * scale;
                out[2] = (input[2] as i8 as f32) * scale;
            }
            2 => {
                out[0] = (input[0] as i8 as f32) * scale;
                out[1] = (input[1] as i8 as f32) * scale;
            }
            _ => {
                for i in 0..components {
                    out[i] = (input[i] as i8 as f32) * scale;
                }
            }
        },
        _ => match components {
            3 => {
                out[0] = (input[0] as f32) * scale;
                out[1] = (input[1] as f32) * scale;
                out[2] = (input[2] as f32) * scale;
            }
            2 => {
                out[0] = (input[0] as f32) * scale;
                out[1] = (input[1] as f32) * scale;
            }
            _ => {
                for i in 0..components {
                    out[i] = (input[i] as f32) * scale;
                }
            }
        },
    }
}
#[inline(always)]
fn decode_color_f32(input: &[u8], format: u32) -> [f32; 4] {
    decode_color(input, format).map(|component| component as f32 / 255.0)
}
#[inline(always)]
fn decode_color(input: &[u8], format: u32) -> [u8; 4] {
    let word = if input.len() >= 2 {
        u16::from_be_bytes([input[0], input[1]]) as u32
    } else {
        0
    };
    match format {
        0 => [
            expand((word >> 11) & 31, 5),
            expand((word >> 5) & 63, 6),
            expand(word & 31, 5),
            255,
        ],
        1 | 2 => [input[0], input[1], input[2], 255],
        3 => [
            expand(word >> 12, 4),
            expand((word >> 8) & 15, 4),
            expand((word >> 4) & 15, 4),
            expand(word & 15, 4),
        ],
        4 => {
            let word = (input[0] as u32) << 16 | (input[1] as u32) << 8 | input[2] as u32;
            [
                expand(word >> 18, 6),
                expand((word >> 12) & 63, 6),
                expand((word >> 6) & 63, 6),
                expand(word & 63, 6),
            ]
        }
        _ => [input[0], input[1], input[2], input[3]],
    }
}
/// A `bits`-bit colour component widened to 8 bits, rounded to nearest; a table per width, as the
/// division by 2^bits - 1 was a fifth of texture decoding.
#[inline(always)]
fn expand(value: u32, bits: u32) -> u8 {
    match bits {
        3 => EXPAND3[value as usize & 7],
        4 => EXPAND4[value as usize & 15],
        5 => EXPAND5[value as usize & 31],
        6 => EXPAND6[value as usize & 63],
        _ => ((value * 255 + ((1 << bits) - 1) / 2) / ((1 << bits) - 1)) as u8,
    }
}
/// `x.round()` (halves away from zero) without the library call that x86-64 and 32-bit ARM make
/// for it, the same value (a zero's sign aside), and without branches on the fraction: a float of
/// 2^23 or more is already whole, `x - whole` is exact, and twice it truncates to -1, 0 or 1.
fn round(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        // SAFETY: |x| < 2^23 fits an i32, and twice the fraction is within (-2, 2).
        let whole = unsafe { x.to_int_unchecked::<i32>() } as f32;
        whole + unsafe { ((x - whole) * 2.0).to_int_unchecked::<i32>() } as f32
    } else {
        x
    }
}
fn distance(v: ClipVertex, plane: usize) -> f32 {
    let p = v.position;
    match plane {
        0 => p[0] + p[3],
        1 => p[3] - p[0],
        2 => p[1] + p[3],
        3 => p[3] - p[1],
        4 => p[2] + p[3],
        _ => -p[2],
    }
}
fn interpolate(a: ClipVertex, b: ClipVertex, t: f32) -> ClipVertex {
    let mut out = a;
    for i in 0..4 {
        out.position[i] = a.position[i] * (1.0 - t) + b.position[i] * t;
        for channel in 0..2 {
            out.color[channel][i] = a.color[channel][i] * (1.0 - t) + b.color[channel][i] * t;
        }
    }
    for tex in 0..8 {
        for i in 0..3 {
            out.tex[tex][i] = a.tex[tex][i] * (1.0 - t) + b.tex[tex][i] * t;
        }
    }
    out.clip_code = clip_code(out.position);
    out
}
#[inline(always)]
fn edge(a: &ScreenVertex, b: &ScreenVertex, x: f32, y: f32) -> f32 {
    (x - a.x) * (b.y - a.y) - (y - a.y) * (b.x - a.x)
}
#[inline(always)]
fn compare(function: u32, a: u32, b: u32) -> bool {
    match function {
        0 => false,
        1 => a < b,
        2 => a == b,
        3 => a <= b,
        4 => a > b,
        5 => a != b,
        6 => a >= b,
        _ => true,
    }
}
#[inline(always)]
fn six_bits(value: u32) -> u32 {
    let six = value >> 2;
    (six << 2) | (six >> 4)
}
fn blend_factor(function: u32, i: usize, src: [u32; 4], dst: [u32; 4], source: bool) -> u32 {
    match function {
        0 => 0,
        1 => 255,
        2 => {
            if source {
                dst[i]
            } else {
                src[i]
            }
        }
        3 => 255 - if source { dst[i] } else { src[i] },
        4 => src[3],
        5 => 255 - src[3],
        6 => dst[3],
        _ => 255 - dst[3],
    }
}

/// Clear, copy, inverted copy and set use only the source or a constant.
pub fn logic_reads_destination(function: u32) -> bool {
    !matches!(function, 0 | 3 | 12 | 15)
}

fn logic(function: u32, src: u32, dst: u32) -> u32 {
    match function {
        0 => 0,
        1 => src & dst,
        2 => src & !dst,
        3 => src,
        4 => !src & dst,
        5 => dst,
        6 => src ^ dst,
        7 => src | dst,
        8 => !(src | dst),
        9 => !(src ^ dst),
        10 => !dst,
        11 => src | !dst,
        12 => !src,
        13 => !src | dst,
        14 => !(src & dst),
        _ => 255,
    }
}

#[cfg(test)]
mod tests {
    /// The TEV's arithmetic rounds after scaling, and subtraction negates colour after the shift
    /// and alpha before it, as Dolphin's software TEV (from hardware tests) does.
    #[test]
    fn tev_arithmetic_rounds_as_dolphin() {
        // Times two: lerp(0, 255, 128) keeps a fractional bit through the scale.
        assert_eq!(super::tev_arithmetic(1 << 20, 0, 255, 128, 0, false), 257);
        // Subtracting lerp(0, 255, 1): -1 for colour, -2 for alpha.
        assert_eq!(super::tev_arithmetic(1 << 18, 0, 255, 1, 0, false), -1);
        assert_eq!(super::tev_arithmetic(1 << 18, 0, 255, 1, 0, true), -2);
        // Halving rounds nothing: (d + lerp) >> 1 with lerp(0, 255, 255) = 255.
        assert_eq!(super::tev_arithmetic(3 << 20, 0, 255, 255, 2, false), 128);
    }

    /// The library-free round gives the library's results, edge cases included.
    #[test]
    fn round_matches_the_library() {
        let mut values = vec![
            0.0, -0.0, 0.5, -0.5, 1.5, -1.5, 2.5, -2.5, 0.499_999_97, -0.499_999_97, 8_388_607.5, -8_388_607.5,
            8_388_608.0, 16_777_217.0, 1e10, -1e10, 2_147_483_648.0, f32::MAX, f32::MIN, f32::INFINITY,
            f32::NEG_INFINITY, f32::MIN_POSITIVE, -f32::MIN_POSITIVE, 1e-45, -1e-45,
        ];
        let mut bits = 0x1234_5678u32;
        for _ in 0..200_000 {
            bits ^= bits << 13;
            bits ^= bits >> 17;
            bits ^= bits << 5;
            values.push(f32::from_bits(bits));
            values.push((bits % 4_000_000) as f32 / 1024.0 - 2000.0);
        }
        // Equal as numbers: a zero may differ in sign, which no caller can see.
        for value in values {
            assert!(super::round(value) == value.round() || value.is_nan(), "round {value}");
            assert_eq!(super::round(value) as i32, value.round() as i32, "round {value}");
        }
        assert!(super::round(f32::NAN).is_nan());
    }
}
