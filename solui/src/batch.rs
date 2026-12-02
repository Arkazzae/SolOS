//! UI quads, drawn with GLES 2 programs: a flat one (colour only), a
//! rounded-corner one (signed distance field, with a border and 1 px
//! antialiasing), the same two for pictures from the image atlas, and one
//! for text. Gradients are linear, so the colour at each vertex, interpolated
//! by the GPU, is exact.
//!
//! The distance field costs about 3.5 times as much per pixel as a flat fill
//! on VideoCore IV, so a rounded rectangle is split into nine: its straight
//! parts (fill and border bands) are flat quads and only the four corner
//! squares use the distance field. Straight edges are snapped to whole
//! pixels, which keeps them sharp without antialiasing.
//!
//! Quads are drawn in layers, each layer in passes: opaque quads and
//! pictures first, with blending off (blending lengthens the fragment shader
//! on this GPU), then translucent ones, corners and text. Each pass is one
//! draw call. Within a pass quads are drawn in the order they came; a quad
//! that overlaps one of a later pass of its layer, which would be drawn over
//! it, starts a new layer, so whatever is pushed later is always on top.

use glow::HasContext;

use crate::images::Image;
use crate::text;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

impl Rgba {
    /// From 0xRRGGBB, opaque.
    pub const fn hex(rgb: u32) -> Rgba {
        Rgba(
            ((rgb >> 16) & 0xff) as f32 / 255.0,
            ((rgb >> 8) & 0xff) as f32 / 255.0,
            (rgb & 0xff) as f32 / 255.0,
            1.0,
        )
    }

    pub const fn alpha(self, a: f32) -> Rgba {
        Rgba(self.0, self.1, self.2, self.3 * a)
    }

    pub fn mix(self, other: Rgba, t: f32) -> Rgba {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Rgba(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2), m(self.3, other.3))
    }

    fn premultiplied(self, opacity: f32) -> [f32; 4] {
        let a = self.3 * opacity;
        [self.0 * a, self.1 * a, self.2 * a, a]
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Fill {
    Solid(Rgba),
    /// A CSS linear-gradient: 0 degrees points up, 90 to the right.
    Linear { angle: f32, from: Rgba, to: Rgba },
    /// A picture from the image atlas, stretched over the quad. No border.
    Image(Image),
}

impl Fill {
    /// The colour at an offset (dx, dy) from the centre of a w x h box.
    fn at(self, w: f32, h: f32, dx: f32, dy: f32) -> Rgba {
        match self {
            Fill::Solid(c) => c,
            Fill::Linear { angle, from, to } => {
                let (s, c) = angle.to_radians().sin_cos();
                // CSS sizes the gradient line so its ends touch the corners.
                let len = (w * s).abs() + (h * c).abs();
                let t = 0.5 + (dx * s - dy * c) / len;
                from.mix(to, t.clamp(0.0, 1.0))
            }
            // Pictures are tinted white: drawn as they are.
            Fill::Image(_) => Rgba(1.0, 1.0, 1.0, 1.0),
        }
    }

    fn opaque(self) -> bool {
        match self {
            Fill::Solid(c) => c.3 >= 1.0,
            Fill::Linear { from, to, .. } => from.3 >= 1.0 && to.3 >= 1.0,
            Fill::Image(image) => image.opaque,
        }
    }

    fn invisible(self) -> bool {
        match self {
            Fill::Solid(c) => c.3 <= 0.0,
            Fill::Linear { from, to, .. } => from.3 <= 0.0 && to.3 <= 0.0,
            Fill::Image(_) => false,
        }
    }
}

// Corners of a rounded quad, for Quad::corners.
pub const TOP_LEFT: u8 = 1;
pub const TOP_RIGHT: u8 = 2;
pub const BOTTOM_LEFT: u8 = 4;
pub const BOTTOM_RIGHT: u8 = 8;
pub const TOP: u8 = TOP_LEFT | TOP_RIGHT;
pub const BOTTOM: u8 = BOTTOM_LEFT | BOTTOM_RIGHT;
pub const ALL: u8 = TOP | BOTTOM;

#[derive(Clone, Copy, Debug)]
pub struct Quad {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    /// Which corners the radius rounds.
    pub corners: u8,
    pub border: f32,
    pub fill: Fill,
    pub border_color: Rgba,
    pub opacity: f32,
    /// The box a gradient spans (x, y, w, h), when the quad is a cut piece
    /// of a larger one; by default the quad's own.
    pub fill_box: Option<(f32, f32, f32, f32)>,
}

impl Quad {
    pub fn rect(x: f32, y: f32, w: f32, h: f32, fill: Fill) -> Quad {
        Quad {
            x,
            y,
            w,
            h,
            radius: 0.0,
            corners: ALL,
            border: 0.0,
            fill,
            border_color: Rgba(0.0, 0.0, 0.0, 0.0),
            opacity: 1.0,
            fill_box: None,
        }
    }

    pub fn rounded(self, radius: f32) -> Quad {
        Quad { radius, ..self }
    }

    /// Rounds only some corners (TOP, BOTTOM_LEFT, ...).
    pub fn corners(self, corners: u8) -> Quad {
        Quad { corners, ..self }
    }

    pub fn bordered(self, border: f32, color: Rgba) -> Quad {
        Quad { border, border_color: color, ..self }
    }
}

const FLAT_VS: &str = "
attribute vec2 a_pos;
attribute vec4 a_color;
uniform vec2 u_viewport;
varying vec4 v_color;
void main() {
    v_color = a_color;
    vec2 p = a_pos / u_viewport * 2.0 - 1.0;
    gl_Position = vec4(p.x, -p.y, 0.0, 1.0);
}";

const FLAT_FS: &str = "
precision mediump float;
varying vec4 v_color;
void main() {
    gl_FragColor = v_color;
}";

const ROUND_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_local;
attribute vec4 a_shape;
attribute vec4 a_fill;
attribute vec4 a_border;
uniform vec2 u_viewport;
varying vec2 v_local;
varying vec4 v_shape;
varying vec4 v_fill;
varying vec4 v_border;
void main() {
    v_local = a_local;
    v_shape = a_shape;
    v_fill = a_fill;
    v_border = a_border;
    vec2 p = a_pos / u_viewport * 2.0 - 1.0;
    gl_Position = vec4(p.x, -p.y, 0.0, 1.0);
}";

// v_local is the offset from the rectangle's centre; v_shape holds its half
// width, half height, corner radius and border width. Colours arrive
// premultiplied.
const ROUND_FS: &str = "
precision mediump float;
varying vec2 v_local;
varying vec4 v_shape;
varying vec4 v_fill;
varying vec4 v_border;
void main() {
    vec2 q = abs(v_local) - v_shape.xy + v_shape.z;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - v_shape.z;
    float coverage = clamp(0.5 - d, 0.0, 1.0);
    float border = clamp(d + v_shape.w + 0.5, 0.0, 1.0) * step(0.001, v_shape.w);
    gl_FragColor = mix(v_fill, v_border, border) * coverage;
}";

const TEXT_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_color;
uniform vec2 u_viewport;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    v_uv = a_uv;
    v_color = a_color;
    vec2 p = a_pos / u_viewport * 2.0 - 1.0;
    gl_Position = vec4(p.x, -p.y, 0.0, 1.0);
}";

const TEXT_FS: &str = "
precision mediump float;
uniform sampler2D u_atlas;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    gl_FragColor = v_color * texture2D(u_atlas, v_uv).a;
}";

// Pictures share the text vertex shader; the atlas holds premultiplied RGBA.
const IMAGE_FS: &str = "
precision mediump float;
uniform sampler2D u_image;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    gl_FragColor = texture2D(u_image, v_uv) * v_color;
}";

const IMAGE_ROUND_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_local;
attribute vec4 a_shape;
attribute vec2 a_uv;
attribute vec4 a_color;
uniform vec2 u_viewport;
varying vec2 v_local;
varying vec4 v_shape;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    v_local = a_local;
    v_shape = a_shape;
    v_uv = a_uv;
    v_color = a_color;
    vec2 p = a_pos / u_viewport * 2.0 - 1.0;
    gl_Position = vec4(p.x, -p.y, 0.0, 1.0);
}";

const IMAGE_ROUND_FS: &str = "
precision mediump float;
uniform sampler2D u_image;
varying vec2 v_local;
varying vec4 v_shape;
varying vec2 v_uv;
varying vec4 v_color;
void main() {
    vec2 q = abs(v_local) - v_shape.xy + v_shape.z;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - v_shape.z;
    gl_FragColor = texture2D(u_image, v_uv) * v_color * clamp(0.5 - d, 0.0, 1.0);
}";

// Programs, by index in Batch::programs.
const FLAT: usize = 0;
const ROUND: usize = 1;
const IMAGE: usize = 2;
const IMAGE_ROUND: usize = 3;
const TEXT: usize = 4;

// The passes of a layer, in drawing order.
const OPAQUE: usize = 0;
const OPAQUE_IMAGES: usize = 1;
const TRANSLUCENT: usize = 2;
const TRANSLUCENT_IMAGES: usize = 3;
const CORNERS: usize = 4;
const IMAGE_CORNERS: usize = 5;
const GLYPHS: usize = 6;
/// Each pass's program, and whether it blends.
const PASSES: [(usize, bool); 7] = [
    (FLAT, false),
    (IMAGE, false),
    (FLAT, true),
    (IMAGE, true),
    (ROUND, true),
    (IMAGE_ROUND, true),
    (TEXT, true),
];

const MAX_QUADS: usize = 16_383;
/// The most vertex attributes any program uses.
const MAX_ATTRIBUTES: u32 = 5;

pub struct Batch {
    programs: [Program; 5],
    indices: glow::Buffer,
    atlas: glow::Texture,
    /// The current layer's quads, per pass; appended to their program's
    /// vertices when the layer ends.
    pending: [Vec<f32>; PASSES.len()],
    vertices: [Vec<f32>; 5],
    /// Per layer, each pass's (start, end) range in its program's vertices.
    layers: Vec<[(usize, usize); PASSES.len()]>,
    /// What is drawn is cut to this rectangle (x0, y0, x1, y1), if set.
    clip: Option<[f32; 4]>,
    /// Per pass, the rectangles (x0, y0, x1, y1) taken in the current layer.
    taken: [Vec<[f32; 4]>; PASSES.len()],
    /// The big opaque quads drawn so far, which a later opaque one may hide.
    covers: Vec<Cover>,
    /// Anything drawn yet that is not in covers.
    drawn: bool,
    /// The frame starts cleared to this (premultiplied) colour: an opaque
    /// fill over the whole screen as the first thing drawn costs nothing so.
    clear: [f32; 4],
    width: f32,
    height: f32,
}

/// A big opaque quad: its rectangle, and where its vertices are.
struct Cover {
    rect: [f32; 4],
    at: At,
}

/// A quad's vertices: at a float offset in a pass of the current layer, or
/// in a program's vertices once its layer has ended.
#[derive(Clone, Copy)]
enum At {
    Pending(usize, usize),
    Drawn(usize, usize),
}

/// Quads smaller than this (px) are not worth hiding: shading them twice
/// costs little.
const COVER_MIN: f32 = 32_768.0;

struct Program {
    program: glow::Program,
    buffer: glow::Buffer,
    /// (attribute index, float count) in vertex order.
    layout: &'static [(u32, i32)],
    floats: usize,
}

impl Batch {
    pub fn new(gl: &glow::Context, width: f32, height: f32) -> Result<Batch, String> {
        let flat = Program::new(gl, FLAT_VS, FLAT_FS, &["a_pos", "a_color"], &[(0, 2), (1, 4)])?;
        let round = Program::new(
            gl,
            ROUND_VS,
            ROUND_FS,
            &["a_pos", "a_local", "a_shape", "a_fill", "a_border"],
            &[(0, 2), (1, 2), (2, 4), (3, 4), (4, 4)],
        )?;
        let image = Program::new(gl, TEXT_VS, IMAGE_FS, &["a_pos", "a_uv", "a_color"], &[(0, 2), (1, 2), (2, 4)])?;
        let image_round = Program::new(
            gl,
            IMAGE_ROUND_VS,
            IMAGE_ROUND_FS,
            &["a_pos", "a_local", "a_shape", "a_uv", "a_color"],
            &[(0, 2), (1, 2), (2, 4), (3, 2), (4, 4)],
        )?;
        let text = Program::new(gl, TEXT_VS, TEXT_FS, &["a_pos", "a_uv", "a_color"], &[(0, 2), (1, 2), (2, 4)])?;
        let programs = [flat, round, image, image_round, text];
        for p in &programs {
            unsafe {
                gl.use_program(Some(p.program));
                let viewport = gl.get_uniform_location(p.program, "u_viewport");
                gl.uniform_2_f32(viewport.as_ref(), width, height);
                // The glyph atlas is on texture unit 0, the image atlas on 1.
                gl.uniform_1_i32(gl.get_uniform_location(p.program, "u_atlas").as_ref(), 0);
                gl.uniform_1_i32(gl.get_uniform_location(p.program, "u_image").as_ref(), 1);
            }
        }

        let indices: Vec<u16> = (0..MAX_QUADS as u16)
            .flat_map(|q| {
                let v = q * 4;
                [v, v + 1, v + 2, v + 2, v + 1, v + 3]
            })
            .collect();
        let indices = unsafe {
            let buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(buffer));
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, as_bytes(&indices), glow::STATIC_DRAW);
            buffer
        };
        let atlas = unsafe {
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.active_texture(glow::TEXTURE0);
            let atlas = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(atlas));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::ALPHA as i32,
                text::ATLAS_W as i32,
                text::ATLAS_H as i32,
                0,
                glow::ALPHA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(text::ATLAS)),
            );
            for (param, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, param, value as i32);
            }
            atlas
        };

        // Room for a busy screen, so the frame loop does not allocate.
        let pending = std::array::from_fn(|pass| Vec::with_capacity(1024 * programs[PASSES[pass].0].floats));
        let vertices = std::array::from_fn(|p| Vec::with_capacity(4096 * programs[p].floats));
        let taken = std::array::from_fn(|_| Vec::with_capacity(256));
        let layers = Vec::with_capacity(16);
        let covers = Vec::with_capacity(64);
        let clear = [0.0, 0.0, 0.0, 1.0];
        let (clip, drawn) = (None, false);
        Ok(Batch { programs, indices, atlas, pending, vertices, layers, clip, taken, covers, drawn, clear, width, height })
    }

    pub fn clear(&mut self) {
        self.pending.iter_mut().for_each(Vec::clear);
        self.vertices.iter_mut().for_each(Vec::clear);
        self.layers.clear();
        self.clip = None;
        self.taken.iter_mut().for_each(Vec::clear);
        self.covers.clear();
        self.drawn = false;
        self.clear = [0.0, 0.0, 0.0, 1.0];
    }

    /// Cuts what follows to a rectangle (x, y, w, h), like overflow: hidden,
    /// or stops cutting. It is done on the vertices, so it costs nothing on
    /// the GPU; shapes from Batch::quad are not cut.
    pub fn clip(&mut self, rect: Option<(f32, f32, f32, f32)>) {
        self.clip = rect.map(|(x, y, w, h)| [x, y, x + w, y + h]);
    }

    /// The part of a rectangle inside the clip, if any.
    fn clipped(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Option<(f32, f32, f32, f32)> {
        let (x0, y0, x1, y1) = match self.clip {
            Some([cx0, cy0, cx1, cy1]) => (x0.max(cx0), y0.max(cy0), x1.min(cx1), y1.min(cy1)),
            None => (x0, y0, x1, y1),
        };
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
    }

    /// Ends the current layer: what follows is drawn on top of it.
    pub fn layer(&mut self) {
        let mut ranges = [(0, 0); PASSES.len()];
        for (pass, &(program, _)) in PASSES.iter().enumerate() {
            let vertices = &mut self.vertices[program];
            let start = vertices.len();
            vertices.extend_from_slice(&self.pending[pass]);
            self.pending[pass].clear();
            ranges[pass] = (start, vertices.len());
        }
        for cover in &mut self.covers {
            if let At::Pending(pass, offset) = cover.at {
                cover.at = At::Drawn(PASSES[pass].0, ranges[pass].0 + offset);
            }
        }
        self.layers.push(ranges);
        self.taken.iter_mut().for_each(Vec::clear);
    }

    /// An opaque rectangle about to be drawn hides the big opaque quads
    /// inside it: they are emptied, so the GPU shades nothing for them. When
    /// it is a single colour over the whole screen with nothing else drawn
    /// yet, the frame is cleared to that colour instead: true, it is done.
    fn hide(&mut self, r: [f32; 4], color: Option<Rgba>) -> bool {
        if (r[2] - r[0]) * (r[3] - r[1]) < COVER_MIN {
            return false;
        }
        let mut i = 0;
        while i < self.covers.len() {
            let c = self.covers[i].rect;
            if c[0] >= r[0] && c[1] >= r[1] && c[2] <= r[2] && c[3] <= r[3] {
                let at = self.covers.swap_remove(i).at;
                let (list, n) = match at {
                    At::Pending(pass, at) => (&mut self.pending[pass][at..], self.programs[PASSES[pass].0].floats),
                    At::Drawn(program, at) => (&mut self.vertices[program][at..], self.programs[program].floats),
                };
                for k in 1..4 {
                    list[k * n] = list[0];
                    list[k * n + 1] = list[1];
                }
            } else {
                i += 1;
            }
        }
        let screen = r[0] <= 0.0 && r[1] <= 0.0 && r[2] >= self.width && r[3] >= self.height;
        match color {
            Some(c) if screen && !self.drawn && self.covers.is_empty() => {
                self.clear = c.premultiplied(1.0);
                true
            }
            _ => false,
        }
    }

    /// Takes a rectangle in a pass of the current layer; if a later pass of
    /// the layer has something under it, which that pass would draw over
    /// it, the layer ends first.
    fn take(&mut self, pass: usize, (x0, y0, x1, y1): (f32, f32, f32, f32)) {
        self.drawn = true;
        let over = |r: &[f32; 4]| r[0] < x1 && x0 < r[2] && r[1] < y1 && y0 < r[3];
        if self.taken[pass + 1..].iter().any(|rects| rects.iter().any(over)) {
            self.layer();
        }
        self.taken[pass].push([x0, y0, x1, y1]);
    }

    /// A run of text in one of the baked styles, its baseline at y. Glyphs
    /// land on whole pixels, which keeps them as sharp as they were baked.
    pub fn text(&mut self, style: usize, x: f32, y: f32, s: &str, color: Rgba, tracking: f32) {
        let style = &text::STYLES[style];
        let c = color.premultiplied(1.0);
        let (ox, oy) = (x.round(), y.round());
        let width = style.width(s, tracking);
        self.take(GLYPHS, (ox, oy - style.ascent, ox + width + 1.0, oy - style.descent + 1.0));
        for (pen, g) in style.layout(s, tracking) {
            self.glyph(g, ox + pen.round() + f32::from(g.left), oy + f32::from(g.top), c);
        }
    }

    /// A run shaped beforehand (Style::shape) in one of the baked styles,
    /// its baseline at y.
    pub fn shaped(&mut self, style: usize, x: f32, y: f32, run: &text::Shaped, color: Rgba) {
        let st = &text::STYLES[style];
        let c = color.premultiplied(1.0);
        let (ox, oy) = (x.round(), y.round());
        self.take(GLYPHS, (ox, oy - st.ascent, ox + run.width + 1.0, oy - st.descent + 1.0));
        for &(pen, g) in &run.glyphs {
            self.glyph(g, ox + pen.round() + f32::from(g.left), oy + f32::from(g.top), c);
        }
    }

    /// An icon from the glyph atlas, its top left at (x, y).
    pub fn icon(&mut self, icon: usize, x: f32, y: f32, color: Rgba) {
        let g = &text::ICONS[icon];
        let (x, y) = (x.round(), y.round());
        self.take(GLYPHS, (x, y, x + f32::from(g.w), y + f32::from(g.h)));
        self.glyph(g, x, y, color.premultiplied(1.0));
    }

    fn glyph(&mut self, g: &text::Glyph, x0: f32, y0: f32, c: [f32; 4]) {
        if g.w == 0 {
            return;
        }
        let (aw, ah) = (text::ATLAS_W as f32, text::ATLAS_H as f32);
        let Some((cx0, cy0, cx1, cy1)) = self.clipped(x0, y0, x0 + f32::from(g.w), y0 + f32::from(g.h)) else {
            return;
        };
        // The atlas texels under each (clipped) corner.
        let u = |x: f32| (f32::from(g.x) + x - x0) / aw;
        let v = |y: f32| (f32::from(g.y) + y - y0) / ah;
        for (px, py) in [(cx0, cy0), (cx1, cy0), (cx0, cy1), (cx1, cy1)] {
            self.pending[GLYPHS].extend_from_slice(&[px, py, u(px), v(py)]);
            self.pending[GLYPHS].extend_from_slice(&c);
        }
    }

    /// Any four-sided shape, not antialiased: its corners top left, top
    /// right, bottom left and bottom right, each with its colour.
    pub fn quad(&mut self, corners: [(f32, f32); 4], colors: [Rgba; 4]) {
        let opaque = colors.iter().all(|c| c.3 >= 1.0);
        let pass = if opaque { OPAQUE } else { TRANSLUCENT };
        let (xs, ys) = (corners.map(|c| c.0), corners.map(|c| c.1));
        let min = |v: [f32; 4]| v.into_iter().fold(f32::INFINITY, f32::min);
        let max = |v: [f32; 4]| v.into_iter().fold(f32::NEG_INFINITY, f32::max);
        self.take(pass, (min(xs), min(ys), max(xs), max(ys)));
        let list = &mut self.pending[pass];
        for ((x, y), c) in corners.into_iter().zip(colors) {
            list.extend_from_slice(&[x, y]);
            list.extend_from_slice(&c.premultiplied(1.0));
        }
    }

    pub fn push(&mut self, q: Quad) {
        if (q.radius <= 0.0 || q.corners == 0) && q.border <= 0.0 {
            self.flat_rect(q.x, q.y, q.x + q.w, q.y + q.h, &q, q.fill, true);
            return;
        }

        let (x0, y0) = (q.x.round(), q.y.round());
        let (x1, y1) = ((q.x + q.w).round(), (q.y + q.h).round());
        let (w, h) = (x1 - x0, y1 - y0);
        let r = q.radius.min(w / 2.0).min(h / 2.0).round();
        let b = q.border.round().min(w / 2.0).min(h / 2.0);
        let q = Quad { x: x0, y: y0, w, h, radius: r, border: b, ..q };
        let round = |corner: u8| if q.corners & corner != 0 { r } else { 0.0 };

        // The middle row, full width, then the top and bottom rows: straight
        // between their rounded corners.
        let (top, bottom) = (round(TOP), round(BOTTOM));
        self.band(&q, x0, y0 + top, x1, y1 - bottom);
        for (ya, yb, left, right) in [(y0, y0 + top, TOP_LEFT, TOP_RIGHT), (y1 - bottom, y1, BOTTOM_LEFT, BOTTOM_RIGHT)] {
            if yb <= ya {
                continue;
            }
            let (rl, rr) = (round(left), round(right));
            self.band(&q, x0 + rl, ya, x1 - rr, yb);
            // A pixel of margin outside, for the antialiased edge.
            let (my0, my1) = if ya == y0 { (ya - 1.0, yb) } else { (ya, yb + 1.0) };
            if rl > 0.0 {
                self.corner(&q, x0 - 1.0, my0, x0 + rl, my1);
            }
            if rr > 0.0 {
                self.corner(&q, x1 - rr, my0, x1 + 1.0, my1);
            }
        }
    }

    /// A straight region of a rounded rectangle: border where it lies outside
    /// the inner rectangle, fill where inside.
    fn band(&mut self, q: &Quad, x0: f32, y0: f32, x1: f32, y1: f32) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let b = q.border;
        let (ix0, iy0, ix1, iy1) = (q.x + b, q.y + b, q.x + q.w - b, q.y + q.h - b);
        let border = Fill::Solid(q.border_color);
        // Border strips above, below, left and right of the inner rectangle.
        self.flat_rect(x0, y0, x1, y1.min(iy0), q, border, false);
        self.flat_rect(x0, y0.max(iy1), x1, y1, q, border, false);
        let (my0, my1) = (y0.max(iy0), y1.min(iy1));
        self.flat_rect(x0, my0, x1.min(ix0), my1, q, border, false);
        self.flat_rect(x0.max(ix1), my0, x1, my1, q, border, false);
        self.flat_rect(x0.max(ix0), my0, x1.min(ix1), my1, q, q.fill, false);
    }

    /// A flat rectangle, its colours taken from `fill` across the quad `q`
    /// (or across the rectangle itself when `own_box`).
    fn flat_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, q: &Quad, fill: Fill, own_box: bool) {
        if x1 <= x0 || y1 <= y0 || fill.invisible() || q.opacity <= 0.0 {
            return;
        }
        let (bx, by, bw, bh) = if own_box { (x0, y0, x1 - x0, y1 - y0) } else { (q.x, q.y, q.w, q.h) };
        // A gradient keeps the colours of the box it spans.
        let (gx, gy, gw, gh) = match (fill, q.fill_box) {
            (Fill::Linear { .. }, Some(b)) => b,
            _ => (bx, by, bw, bh),
        };
        // Colours and texture coordinates come from the box, so cutting the
        // corners keeps them right.
        let Some((x0, y0, x1, y1)) = self.clipped(x0, y0, x1, y1) else {
            return;
        };
        let opaque = fill.opaque() && q.opacity >= 1.0;
        let solid = if let Fill::Solid(c) = fill { Some(c) } else { None };
        if opaque && self.hide([x0, y0, x1, y1], solid) {
            return;
        }
        if let Fill::Image(image) = fill {
            let pass = if opaque { OPAQUE_IMAGES } else { TRANSLUCENT_IMAGES };
            let drawn = self.drawn;
            self.take(pass, (x0, y0, x1, y1));
            self.cover(opaque, pass, [x0, y0, x1, y1], drawn);
            let list = &mut self.pending[pass];
            let c = fill.at(bw, bh, 0.0, 0.0).premultiplied(q.opacity);
            for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                let (u, v) = image.uv((x - bx) / bw, (y - by) / bh);
                list.extend_from_slice(&[x, y, u, v]);
                list.extend_from_slice(&c);
            }
            return;
        }
        let pass = if opaque { OPAQUE } else { TRANSLUCENT };
        let drawn = self.drawn;
        self.take(pass, (x0, y0, x1, y1));
        self.cover(opaque, pass, [x0, y0, x1, y1], drawn);
        let list = &mut self.pending[pass];
        let (cx, cy) = (gx + gw / 2.0, gy + gh / 2.0);
        for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let c = fill.at(gw, gh, x - cx, y - cy).premultiplied(q.opacity);
            list.extend_from_slice(&[x, y]);
            list.extend_from_slice(&c);
        }
    }

    /// Notes a big opaque quad about to be pushed to a pass, for a later
    /// opaque one to hide. Kept in covers, it does not count as drawn
    /// (`drawn` is the state from before it).
    fn cover(&mut self, opaque: bool, pass: usize, rect: [f32; 4], drawn: bool) {
        if opaque && (rect[2] - rect[0]) * (rect[3] - rect[1]) >= COVER_MIN {
            let at = At::Pending(pass, self.pending[pass].len());
            self.covers.push(Cover { rect, at });
            self.drawn = drawn;
        }
    }

    /// A corner square of a rounded rectangle, drawn with the distance field.
    fn corner(&mut self, q: &Quad, x0: f32, y0: f32, x1: f32, y1: f32) {
        let Some((x0, y0, x1, y1)) = self.clipped(x0, y0, x1, y1) else {
            return;
        };
        let (hw, hh) = (q.w / 2.0, q.h / 2.0);
        let (cx, cy) = (q.x + hw, q.y + hh);
        self.take(if matches!(q.fill, Fill::Image(_)) { IMAGE_CORNERS } else { CORNERS }, (x0, y0, x1, y1));
        if let Fill::Image(image) = q.fill {
            let shape = [hw, hh, q.radius, 0.0];
            let c = q.fill.at(q.w, q.h, 0.0, 0.0).premultiplied(q.opacity);
            for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                // Just outside the picture, for the antialiased edge, this
                // reads the atlas gutter: copies of the picture's edge.
                let (u, v) = image.uv((x - q.x) / q.w, (y - q.y) / q.h);
                self.pending[IMAGE_CORNERS].extend_from_slice(&[x, y, x - cx, y - cy]);
                self.pending[IMAGE_CORNERS].extend_from_slice(&shape);
                self.pending[IMAGE_CORNERS].extend_from_slice(&[u, v]);
                self.pending[IMAGE_CORNERS].extend_from_slice(&c);
            }
            return;
        }
        let shape = [hw, hh, q.radius, q.border];
        let border = q.border_color.premultiplied(q.opacity);
        let (gx, gy, gw, gh) = q.fill_box.unwrap_or((q.x, q.y, q.w, q.h));
        for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            let (lx, ly) = (x - cx, y - cy);
            let fill = q.fill.at(gw, gh, x - (gx + gw / 2.0), y - (gy + gh / 2.0)).premultiplied(q.opacity);
            self.pending[CORNERS].extend_from_slice(&[x, y, lx, ly]);
            self.pending[CORNERS].extend_from_slice(&shape);
            self.pending[CORNERS].extend_from_slice(&fill);
            self.pending[CORNERS].extend_from_slice(&border);
        }
    }

    /// Quads drawn this frame, and draw calls.
    pub fn counts(&self) -> (usize, usize) {
        let quads = self.programs.iter().zip(&self.vertices).map(|(p, v)| v.len() / (4 * p.floats)).sum();
        let calls = self.layers.iter().map(|l| l.iter().filter(|r| r.1 > r.0).count()).sum();
        (quads, calls)
    }

    /// The draw calls of the frame drawn last, a line each: its layer and
    /// pass, its quads, and the megapixels they cover (with each quad's
    /// overlap counted again, as the GPU shades it again).
    pub fn report(&self) -> String {
        const NAMES: [&str; PASSES.len()] =
            ["opaque", "opaque images", "translucent", "translucent images", "corners", "image corners", "glyphs"];
        let mut out = String::new();
        let mut total = 0.0;
        for (i, layer) in self.layers.iter().enumerate() {
            for (pass, &(program, blend)) in PASSES.iter().enumerate() {
                let (start, end) = layer[pass];
                if end <= start {
                    continue;
                }
                let n = self.programs[program].floats;
                let quads = &self.vertices[program][start..end];
                // A quad's corners are its first, second and third vertices' (x, y).
                let area: f32 = quads.chunks(4 * n).map(|q| (q[n] - q[0]).abs() * (q[2 * n + 1] - q[1]).abs()).sum();
                total += area;
                let (count, blended) = (quads.len() / (4 * n), if blend { "blended" } else { "" });
                out.push_str(&format!("layer {i:2}  {:<18} {count:5} quads {:6.2} Mpx  {blended}\n", NAMES[pass], area / 1e6));
            }
        }
        out.push_str(&format!("total {:.2} Mpx\n", total / 1e6));
        out
    }

    /// Ends the last layer and draws everything.
    pub fn draw(&mut self, gl: &glow::Context) {
        unsafe {
            let [r, g, b, a] = self.clear;
            gl.clear_color(r, g, b, a);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        self.draw_overlay(gl);
    }

    /// Draw over an existing frame. Rebind the glyph atlas because the game uses texture unit 0.
    pub fn draw_overlay(&mut self, gl: &glow::Context) {
        self.layer();
        self.redraw_overlay(gl);
    }

    /// What draw_overlay drew, again over a new frame, with nothing added since: no new layer.
    pub fn redraw_overlay(&mut self, gl: &glow::Context) {
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas));
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(self.indices));
        }
        for (program, vertices) in self.programs.iter().zip(&self.vertices) {
            program.upload(gl, vertices);
        }
        let mut blending = None;
        for layer in &self.layers {
            for (pass, &(program, blend)) in PASSES.iter().enumerate() {
                if layer[pass].1 <= layer[pass].0 {
                    continue;
                }
                if blending != Some(blend) {
                    unsafe {
                        if blend {
                            gl.enable(glow::BLEND);
                        } else {
                            gl.disable(glow::BLEND);
                        }
                    }
                    blending = Some(blend);
                }
                self.programs[program].draw(gl, layer[pass]);
            }
        }
    }
}

impl Program {
    fn new(
        gl: &glow::Context,
        vs: &str,
        fs: &str,
        attributes: &[&str],
        layout: &'static [(u32, i32)],
    ) -> Result<Program, String> {
        unsafe {
            let program = gl.create_program()?;
            for (kind, source) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
                let shader = gl.create_shader(kind)?;
                gl.shader_source(shader, source);
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
            }
            for (index, name) in attributes.iter().enumerate() {
                gl.bind_attrib_location(program, index as u32, name);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            let buffer = gl.create_buffer()?;
            let floats = layout.iter().map(|&(_, n)| n as usize).sum();
            Ok(Program { program, buffer, layout, floats })
        }
    }

    fn upload(&self, gl: &glow::Context, vertices: &[f32]) {
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(vertices), glow::STREAM_DRAW);
        }
    }

    /// Draws the quads in a (start, end) range of the uploaded floats.
    fn draw(&self, gl: &glow::Context, (start, end): (usize, usize)) {
        if end <= start {
            return;
        }
        let stride = (self.floats * 4) as i32;
        let quads = ((end - start) / (4 * self.floats)) as i32;
        unsafe {
            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            // GLES 2 has no base vertex, so the range starts at the attribute offsets.
            let mut offset = (start * 4) as i32;
            for &(index, count) in self.layout {
                gl.enable_vertex_attrib_array(index);
                gl.vertex_attrib_pointer_f32(index, count, glow::FLOAT, false, stride, offset);
                offset += count * 4;
            }
            // Arrays another program left enabled would be read past their data.
            for index in self.layout.len() as u32..MAX_ATTRIBUTES {
                gl.disable_vertex_attrib_array(index);
            }
            gl.draw_elements(glow::TRIANGLES, quads * 6, glow::UNSIGNED_SHORT, 0);
        }
    }
}

fn as_bytes<T: Copy>(data: &[T]) -> &[u8] {
    // Plain numbers only (f32, u16), so every byte is initialised.
    unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), std::mem::size_of_val(data)) }
}
