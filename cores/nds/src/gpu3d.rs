//! The DS geometry engine: the command FIFO and its parameters, the four
//! matrix stacks, vertex transform and lighting, near/far clipping and the
//! viewport, ending in polygon lists the rasterizer in `raster3d.rs` draws.
//!
//! Commands run the moment their last parameter arrives instead of after the
//! engine's real per-command delays; only the FIFO's fill level is modelled,
//! draining at a fixed rate, for GXSTAT, its interrupt and DMA pacing. SWAP_BUFFERS freezes the polygons built so far
//! into `pending`; the next vblank makes them the frame being drawn, as on
//! the console. Formats follow GBATEK's DS 3D chapters: matrices 1.19.12 in
//! the order the parameters arrive, vertices 1.3.12, texture coordinates
//! 1.11.4, normals 1.0.9, colors RGB555 widened to six bits for blending.
//!
//! `Geometry` is the side the bus sees; the `Engine` it feeds may run on a thread of its own. The
//! commands go to it in batches, in order, and anything that looks at what they did (GXSTAT's
//! stack and test bits, the result registers, the polygon counts, the frame at vblank, saving
//! the machine) first waits for the thread to catch up, so the results are the same as when the
//! commands run on the spot.

use savestate::{BadState, State, state};
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, SendError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

pub type Mat = [i32; 16];
pub const IDENTITY: Mat = [
    0x1000, 0, 0, 0, 0, 0x1000, 0, 0, 0, 0, 0x1000, 0, 0, 0, 0, 0x1000,
];

pub const MAX_POLYGONS: usize = 2048;
pub const MAX_VERTICES: usize = 6144;
const STACK: usize = 32;

/// Number of parameter words of a geometry command, or None for a byte that
/// is no command.
fn parameters(command: u8) -> Option<usize> {
    Some(match command {
        0x00 | 0x11 | 0x15 | 0x41 => 0,
        0x10 | 0x12..=0x14 | 0x20..=0x22 | 0x24..=0x2b | 0x30..=0x33 | 0x40 | 0x50 | 0x60 | 0x72 => 1,
        0x23 | 0x71 => 2,
        0x1b | 0x1c | 0x70 => 3,
        0x1a => 9,
        0x17 | 0x19 => 12,
        0x16 | 0x18 => 16,
        0x34 => 32,
        _ => return None,
    })
}

/// Product `a × b` of two matrices in the row-vector convention the DS uses
/// (a vertex goes through `a` first, then `b`).
pub fn multiply(a: &Mat, b: &Mat) -> Mat {
    let mut out = [0; 16];
    for r in 0..4 {
        for c in 0..4 {
            let sum: i64 = (0..4)
                .map(|k| i64::from(a[r * 4 + k]) * i64::from(b[k * 4 + c]))
                .sum();
            out[r * 4 + c] = (sum >> 12) as i32;
        }
    }
    out
}

fn transform(m: &Mat, v: [i64; 4]) -> [i64; 4] {
    std::array::from_fn(|i| (0..4).map(|j| v[j] * i64::from(m[j * 4 + i])).sum::<i64>() >> 12)
}

/// 10-bit signed field `n` of a packed word.
fn field10(word: u32, n: u32) -> i32 {
    ((word >> (n * 10)) as i32 & 0x3ff) << 22 >> 22
}

fn widen(c5: i32) -> i32 {
    if c5 == 0 { 0 } else { c5 * 2 + 1 }
}

#[derive(Clone, Copy, Default)]
pub struct Vertex {
    /// Clip-space x, y, z, w.
    pub pos: [i32; 4],
    /// Red, green, blue widened to six bits.
    pub color: [i32; 3],
    /// Texture coordinates, 1.11.4.
    pub tex: [i32; 2],
    /// Viewport position in whole pixels.
    pub screen: [i32; 2],
    /// 24-bit depth: z-buffer value, or w when w-buffering.
    pub depth: i32,
}
state!(Vertex { pos, color, tex, screen, depth });

#[derive(Clone, Copy, Default)]
pub struct Polygon {
    pub verts: [Vertex; 10],
    pub count: u8,
    pub attr: u32,
    pub tex_param: u32,
    pub pltt_base: u32,
    pub translucent: bool,
    /// Screen y extent, for sorting and for skipping rows.
    pub y_min: i32,
    pub y_max: i32,
}
state!(Polygon { verts, count, attr, tex_param, pltt_base, translucent, y_min, y_max });

/// A growable list that saves its length and its elements.
#[derive(Clone, Default)]
pub struct List<T>(pub Vec<T>);
impl<T: State + Default + Clone> State for List<T> {
    fn save(&self, out: &mut Vec<u8>) {
        self.0.len().save(out);
        self.0.iter().for_each(|x| x.save(out));
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut len = 0usize;
        len.load(input)?;
        if len > MAX_POLYGONS {
            return Err(BadState);
        }
        self.0 = vec![T::default(); len];
        self.0.iter_mut().try_for_each(|x| x.load(input))
    }
}

/// Polygons of one frame, as swapped for drawing.
#[derive(Clone, Default)]
pub struct Frame {
    pub polygons: List<Polygon>,
    pub w_buffer: bool,
    pub manual_sort: bool,
}
state!(Frame { polygons, w_buffer, manual_sort });


/// The matrix stacks' bookkeeping: which matrix the commands work on, how deep the stacks are, and
/// whether a command went wrong. GXSTAT shows it, and it depends on the commands only, never on a
/// matrix, so `Geometry` keeps a copy of its own and answers GXSTAT without waiting for the engine.
#[derive(Clone, Copy, Default)]
struct Pointers {
    /// MTX_MODE: 0 projection, 1 position, 2 position and vector, 3 texture.
    mode: u8,
    stack_ptr: u8,
    proj_ptr: u8,
    stack_error: bool,
}

impl Pointers {
    /// GXSTAT's bits for the stack pointers and the error.
    fn bits(&self) -> u32 {
        u32::from(self.stack_ptr.min(31)) << 8 | u32::from(self.proj_ptr) << 13 | u32::from(self.stack_error) << 15
    }

    /// GXSTAT bit 15 written: the error goes away.
    fn clear_error(&mut self) {
        self.stack_error = false;
        self.stack_ptr = self.stack_ptr.min(31);
    }

    /// PUSH_MATRIX: the stack place the current matrix goes to, if there is one.
    fn push(&mut self) -> Option<usize> {
        match self.mode {
            0 if self.proj_ptr >= 1 => {
                self.stack_error = true;
                None
            }
            0 => {
                self.proj_ptr = 1;
                Some(0)
            }
            1 | 2 => {
                let at = usize::from(self.stack_ptr & 31);
                if self.stack_ptr >= 31 {
                    self.stack_error = true;
                }
                self.stack_ptr = (self.stack_ptr + 1).min(32);
                (at < 31).then_some(at)
            }
            _ => Some(0),
        }
    }

    /// POP_MATRIX: the stack place the current matrix comes from, if there is one.
    fn pop(&mut self, n: i32) -> Option<usize> {
        let n = n << 26 >> 26;
        match self.mode {
            0 if self.proj_ptr == 0 => {
                self.stack_error = true;
                None
            }
            0 => {
                self.proj_ptr = 0;
                Some(0)
            }
            1 | 2 => {
                let to = i32::from(self.stack_ptr) - n;
                if !(0..=30).contains(&to) {
                    self.stack_error = true;
                    self.stack_ptr = to.clamp(0, 32) as u8;
                    return None;
                }
                self.stack_ptr = to as u8;
                Some(to as usize)
            }
            _ => Some(0),
        }
    }

    /// STORE_MATRIX and RESTORE_MATRIX: the stack place `n`, if there is one.
    fn place(&mut self, n: usize) -> Option<usize> {
        if matches!(self.mode, 1 | 2) && n >= 31 {
            self.stack_error = true;
            return None;
        }
        Some(n)
    }

    /// What a command does to the pointers.
    fn run(&mut self, command: u8, param: u32) {
        match command {
            0x10 => self.mode = (param & 3) as u8,
            0x11 => drop(self.push()),
            0x12 => drop(self.pop(param as i32)),
            0x13 | 0x14 => drop(self.place((param & 31) as usize)),
            _ => {}
        }
    }
}

/// The functional half of the geometry engine: matrices, vertex transform and lighting, polygon
/// assembly and clipping. It runs a command when told to (`run`) and holds what software can read
/// back; the FIFO's timing and the assembly of commands from words stay in `Geometry`.
#[derive(Clone)]
struct Engine {
    ptr: Pointers,
    proj: Mat,
    pos: Mat,
    vector: Mat,
    tex: Mat,
    clip: Mat,
    clip_valid: bool,
    proj_stack: Mat,
    tex_stack: Mat,
    pos_stack: [Mat; STACK],
    vector_stack: [Mat; STACK],
    /// The parameters of the command being run.
    params: [u32; 32],
    // Current vertex state.
    vtx: [i32; 3],
    color: [i32; 3],
    tex_coord: [i32; 2],
    normal: [i32; 3],
    attr: u32,
    cur_attr: u32,
    tex_param: u32,
    pltt_base: u32,
    // Lighting.
    diffuse: [i32; 3],
    ambient: [i32; 3],
    specular: [i32; 3],
    emission: [i32; 3],
    shine_table_on: bool,
    shine_table: [u8; 128],
    light_dir: [[i32; 3]; 4],
    light_color: [[i32; 3]; 4],
    viewport: [i32; 4],
    // Polygon assembly.
    primitive: u8,
    open: bool,
    strip: u8,
    held: [Vertex; 4],
    held_count: u8,
    vertex_count: u32,
    polygons: List<Polygon>,
    /// The frame SWAP_BUFFERS froze, for `Geometry` to pick up.
    frozen: Option<Frame>,
    // Test results.
    box_result: bool,
    pos_result: [i32; 4],
    vec_result: [i32; 3],
    overflow: bool,
    swaps: u64,
    /// Buffers kept between polygons and between frames so the hot path allocates nothing: the
    /// corners of the polygon being clipped, and the polygon lists of frames that are done.
    scratch: Vec<Vertex>,
    spare: Vec<Vec<Polygon>>,
}

impl Engine {
    fn new() -> Self {
        Self {
            ptr: Pointers::default(),
            proj: IDENTITY,
            pos: IDENTITY,
            vector: IDENTITY,
            tex: IDENTITY,
            clip: IDENTITY,
            clip_valid: true,
            proj_stack: IDENTITY,
            tex_stack: IDENTITY,
            pos_stack: [IDENTITY; STACK],
            vector_stack: [IDENTITY; STACK],
            params: [0; 32],
            vtx: [0; 3],
            color: [31; 3],
            tex_coord: [0; 2],
            normal: [0; 3],
            attr: 0,
            cur_attr: 0,
            tex_param: 0,
            pltt_base: 0,
            diffuse: [0; 3],
            ambient: [0; 3],
            specular: [0; 3],
            emission: [0; 3],
            shine_table_on: false,
            shine_table: [0; 128],
            light_dir: [[0; 3]; 4],
            light_color: [[0; 3]; 4],
            viewport: [0, 0, 255, 191],
            primitive: 0,
            open: false,
            strip: 0,
            held: [Vertex::default(); 4],
            held_count: 0,
            vertex_count: 0,
            polygons: List::default(),
            frozen: None,
            box_result: false,
            pos_result: [0; 4],
            vec_result: [0; 3],
            overflow: false,
            swaps: 0,
            scratch: Vec::new(),
            spare: Vec::new(),
        }
    }

    /// Runs `command` with its `params`.
    fn run(&mut self, command: u8, params: &[u32]) {
        self.params[..params.len()].copy_from_slice(params);
        self.execute(command);
    }

    /// GXSTAT's box test bit.
    fn box_bit(&self) -> u32 {
        u32::from(self.box_result) << 1
    }

    fn matrices(&mut self) -> [Option<&mut Mat>; 2] {
        match self.ptr.mode {
            0 => [Some(&mut self.proj), None],
            1 => [Some(&mut self.pos), None],
            2 => [Some(&mut self.pos), Some(&mut self.vector)],
            _ => [Some(&mut self.tex), None],
        }
    }

    fn apply(&mut self, f: impl Fn(&Mat) -> Mat) {
        for m in self.matrices().into_iter().flatten() {
            *m = f(m);
        }
        self.clip_valid = false;
    }

    fn clip_matrix(&mut self) -> Mat {
        if !self.clip_valid {
            self.clip = multiply(&self.pos, &self.proj);
            self.clip_valid = true;
        }
        self.clip
    }

    fn mult(&mut self, param: Mat) {
        self.apply(|m| multiply(&param, m));
    }

    fn matrix_param(&self, rows: usize, cols: usize) -> Mat {
        let mut m = IDENTITY;
        for r in 0..rows {
            for c in 0..cols {
                m[r * 4 + c] = self.params[r * cols + c] as i32;
            }
        }
        m
    }

    fn execute(&mut self, command: u8) {
        let p = self.params;
        match command {
            0x10 => self.ptr.mode = (p[0] & 3) as u8,
            0x11 => self.push(),
            0x12 => self.pop(p[0] as i32),
            0x13 => self.store((p[0] & 31) as usize),
            0x14 => self.restore((p[0] & 31) as usize),
            0x15 => self.apply(|_| IDENTITY),
            0x16 => {
                let mut m = [0; 16];
                for (i, v) in m.iter_mut().enumerate() {
                    *v = p[i] as i32;
                }
                self.apply(|_| m);
            }
            0x17 => {
                let m = self.matrix_param(4, 3);
                self.apply(|_| m);
            }
            0x18 => {
                let mut m = [0; 16];
                for (i, v) in m.iter_mut().enumerate() {
                    *v = p[i] as i32;
                }
                self.mult(m);
            }
            0x19 => {
                let m = self.matrix_param(4, 3);
                self.mult(m);
            }
            0x1a => {
                let mut m = self.matrix_param(3, 3);
                m[15] = 0x1000;
                self.mult(m);
            }
            0x1b => {
                let mut m = IDENTITY;
                (m[0], m[5], m[10]) = (p[0] as i32, p[1] as i32, p[2] as i32);
                // Scale applies to the position matrix only; the direction
                // matrix a normal passes through stays unscaled.
                let (mode, vector) = (self.ptr.mode, self.vector);
                self.mult(m);
                if mode == 2 {
                    self.vector = vector;
                }
            }
            0x1c => {
                let mut m = IDENTITY;
                (m[12], m[13], m[14]) = (p[0] as i32, p[1] as i32, p[2] as i32);
                self.mult(m);
            }
            0x20 => {
                self.color = [(p[0] & 31) as i32, (p[0] >> 5 & 31) as i32, (p[0] >> 10 & 31) as i32];
            }
            0x21 => {
                self.normal = [field10(p[0], 0), field10(p[0], 1), field10(p[0], 2)];
                self.light();
            }
            0x22 => {
                self.tex_coord = [i32::from(p[0] as i16), i32::from((p[0] >> 16) as i16)];
            }
            0x23 => {
                self.vtx = [i32::from(p[0] as i16), i32::from((p[0] >> 16) as i16), i32::from(p[1] as i16)];
                self.vertex();
            }
            0x24 => {
                self.vtx = [field10(p[0], 0) << 6, field10(p[0], 1) << 6, field10(p[0], 2) << 6];
                self.vertex();
            }
            0x25 => {
                (self.vtx[0], self.vtx[1]) = (i32::from(p[0] as i16), i32::from((p[0] >> 16) as i16));
                self.vertex();
            }
            0x26 => {
                (self.vtx[0], self.vtx[2]) = (i32::from(p[0] as i16), i32::from((p[0] >> 16) as i16));
                self.vertex();
            }
            0x27 => {
                (self.vtx[1], self.vtx[2]) = (i32::from(p[0] as i16), i32::from((p[0] >> 16) as i16));
                self.vertex();
            }
            0x28 => {
                for i in 0..3 {
                    self.vtx[i] += field10(p[0], i as u32);
                }
                self.vertex();
            }
            0x29 => self.attr = p[0],
            0x2a => self.tex_param = p[0],
            0x2b => self.pltt_base = p[0] & 0x1fff,
            0x30 => {
                self.diffuse = rgb(p[0]);
                self.ambient = rgb(p[0] >> 16);
                if p[0] & 0x8000 != 0 {
                    self.color = self.diffuse;
                }
            }
            0x31 => {
                self.specular = rgb(p[0]);
                self.emission = rgb(p[0] >> 16);
                self.shine_table_on = p[0] & 0x8000 != 0;
            }
            0x32 => {
                let n = (p[0] >> 30) as usize;
                let v = [i64::from(field10(p[0], 0)), i64::from(field10(p[0], 1)), i64::from(field10(p[0], 2)), 0];
                let t = transform(&self.vector, v);
                self.light_dir[n] = [t[0] as i32, t[1] as i32, t[2] as i32];
            }
            0x33 => {
                let n = (p[0] >> 30) as usize;
                self.light_color[n] = rgb(p[0]);
            }
            0x34 => {
                for (i, word) in p.iter().enumerate() {
                    for b in 0..4 {
                        self.shine_table[i * 4 + b] = (word >> (b * 8)) as u8;
                    }
                }
            }
            0x40 => {
                self.cur_attr = self.attr;
                self.primitive = (p[0] & 3) as u8;
                self.open = true;
                self.held_count = 0;
                self.strip = 0;
            }
            0x41 => self.open = false,
            0x50 => self.swap(p[0]),
            0x60 => {
                let (x1, y1, x2, y2) = (p[0] & 255, p[0] >> 8 & 255, p[0] >> 16 & 255, p[0] >> 24);
                self.viewport = [x1 as i32, y1 as i32, x2 as i32, y2 as i32];
            }
            0x70 => self.box_test(),
            0x71 => {
                let v = [i64::from(p[0] as i16), i64::from((p[0] >> 16) as i16), i64::from(p[1] as i16), 0x1000];
                let clip = self.clip_matrix();
                let t = transform(&clip, v);
                self.pos_result = [t[0] as i32, t[1] as i32, t[2] as i32, t[3] as i32];
            }
            0x72 => {
                let v = [i64::from(field10(p[0], 0)), i64::from(field10(p[0], 1)), i64::from(field10(p[0], 2)), 0];
                let t = transform(&self.vector, v);
                // 1.0.9 widened to 1.3.12; results saturate to 16 bits.
                self.vec_result = std::array::from_fn(|i| (t[i] << 3).clamp(-0x8000, 0x7fff) as i32);
            }
            _ => {}
        }
    }

    fn push(&mut self) {
        let slot = self.ptr.push();
        match (self.ptr.mode, slot) {
            (0, Some(_)) => self.proj_stack = self.proj,
            (1 | 2, Some(at)) => {
                self.pos_stack[at] = self.pos;
                self.vector_stack[at] = self.vector;
            }
            (3.., _) => self.tex_stack = self.tex,
            _ => {}
        }
    }

    fn pop(&mut self, n: i32) {
        let slot = self.ptr.pop(n);
        match (self.ptr.mode, slot) {
            (0, Some(_)) => {
                self.proj = self.proj_stack;
                self.clip_valid = false;
            }
            (1 | 2, Some(to)) => {
                self.pos = self.pos_stack[to];
                self.vector = self.vector_stack[to];
                self.clip_valid = false;
            }
            (3.., _) => self.tex = self.tex_stack,
            _ => {}
        }
    }

    fn store(&mut self, n: usize) {
        let slot = self.ptr.place(n);
        match (self.ptr.mode, slot) {
            (0, _) => self.proj_stack = self.proj,
            (1 | 2, Some(n)) => {
                self.pos_stack[n] = self.pos;
                self.vector_stack[n] = self.vector;
            }
            (3.., _) => self.tex_stack = self.tex,
            _ => {}
        }
    }

    fn restore(&mut self, n: usize) {
        let slot = self.ptr.place(n);
        match (self.ptr.mode, slot) {
            (0, _) => self.proj = self.proj_stack,
            (1 | 2, Some(n)) => {
                self.pos = self.pos_stack[n];
                self.vector = self.vector_stack[n];
            }
            (3.., _) => self.tex = self.tex_stack,
            _ => {}
        }
        self.clip_valid = false;
    }

    /// NORMAL: the vertex color becomes the lit color when polygon lights
    /// are enabled.
    fn light(&mut self) {
        let enabled = self.cur_attr & 15;
        if enabled == 0 {
            return;
        }
        let n = transform(&self.vector, [
            i64::from(self.normal[0]),
            i64::from(self.normal[1]),
            i64::from(self.normal[2]),
            0,
        ]);
        let n = [n[0].clamp(-511, 511) as i32, n[1].clamp(-511, 511) as i32, n[2].clamp(-511, 511) as i32];
        let mut out = self.emission;
        for l in 0..4 {
            if enabled & (1 << l) == 0 {
                continue;
            }
            let d = self.light_dir[l];
            let dot = -(n[0] * d[0] + n[1] * d[1] + n[2] * d[2]);
            let diff = (dot >> 10).clamp(0, 255);
            // Half vector between the light and the eye looking down -z.
            let h = -(n[0] * d[0] + n[1] * d[1] + n[2] * (d[2] - 0x200)) >> 1;
            let mut shine = (h >> 10).clamp(0, 255);
            shine = if self.shine_table_on {
                i32::from(self.shine_table[(shine >> 1) as usize])
            } else {
                (shine * shine) >> 8
            };
            for (c, channel) in out.iter_mut().enumerate() {
                let lc = self.light_color[l][c];
                *channel += (self.specular[c] * lc * shine) >> 13;
                *channel += (self.diffuse[c] * lc * diff) >> 13;
                *channel += (self.ambient[c] * lc) >> 5;
            }
        }
        self.color = out.map(|c| c.clamp(0, 31));
    }

    /// Transforms the current vertex and feeds the polygon assembly.
    fn vertex(&mut self) {
        let clip = self.clip_matrix();
        let v = [i64::from(self.vtx[0]), i64::from(self.vtx[1]), i64::from(self.vtx[2]), 0x1000];
        let t = transform(&clip, v);
        let mut tex = self.tex_coord;
        match self.tex_param >> 30 {
            1 => {
                let (s, tt) = (i64::from(tex[0]), i64::from(tex[1]));
                let m = &self.tex;
                tex = [
                    ((s * i64::from(m[0]) + tt * i64::from(m[4]) + 0x10 * i64::from(m[8]) + 0x10 * i64::from(m[12])) >> 12) as i32,
                    ((s * i64::from(m[1]) + tt * i64::from(m[5]) + 0x10 * i64::from(m[9]) + 0x10 * i64::from(m[13])) >> 12) as i32,
                ];
            }
            2 => {
                let n = self.normal.map(i64::from);
                let m = &self.tex;
                tex = [
                    ((n[0] * i64::from(m[0]) + n[1] * i64::from(m[4]) + n[2] * i64::from(m[8])) >> 21) as i32 + tex[0],
                    ((n[0] * i64::from(m[1]) + n[1] * i64::from(m[5]) + n[2] * i64::from(m[9])) >> 21) as i32 + tex[1],
                ];
            }
            _ => {}
        }
        if !self.open {
            return;
        }
        let vertex = Vertex {
            pos: [t[0] as i32, t[1] as i32, t[2] as i32, t[3] as i32],
            color: self.color.map(widen),
            tex,
            screen: [0; 2],
            depth: 0,
        };
        self.feed(vertex);
    }

    fn feed(&mut self, vertex: Vertex) {
        let n = usize::from(self.held_count);
        self.held[n] = vertex;
        self.held_count += 1;
        let h = self.held;
        match self.primitive {
            0 if self.held_count == 3 => {
                self.held_count = 0;
                self.polygon(&[h[0], h[1], h[2]]);
            }
            1 if self.held_count == 4 => {
                self.held_count = 0;
                self.polygon(&[h[0], h[1], h[2], h[3]]);
            }
            2 if self.held_count == 3 => {
                let order = if self.strip & 1 == 0 { [h[0], h[1], h[2]] } else { [h[1], h[0], h[2]] };
                self.strip = self.strip.wrapping_add(1);
                self.held = [h[1], h[2], h[2], h[2]];
                self.held_count = 2;
                self.polygon(&order);
            }
            3 if self.held_count == 4 => {
                self.held = [h[2], h[3], h[3], h[3]];
                self.held_count = 2;
                self.polygon(&[h[0], h[1], h[3], h[2]]);
            }
            _ => {}
        }
    }

    /// Clips one assembled polygon, projects it and, unless culled, stores it.
    fn polygon(&mut self, input: &[Vertex]) {
        let mut verts = std::mem::take(&mut self.scratch);
        verts.clear();
        verts.extend_from_slice(input);
        self.polygon_in(&mut verts);
        self.scratch = verts;
    }

    fn polygon_in(&mut self, verts: &mut Vec<Vertex>) {
        let attr = self.cur_attr;
        let far_ok = attr & (1 << 12) != 0;
        if !clip_plane(verts, |v| i64::from(v.pos[2]) + i64::from(v.pos[3])) {
            return;
        }
        let far = |v: &Vertex| i64::from(v.pos[3]) - i64::from(v.pos[2]);
        if verts.iter().any(|v| far(v) < 0) && (!far_ok || !clip_plane(verts, far)) {
            return;
        }
        // The side planes too: a polygon reaching toward the camera has
        // corners at near-zero w whose screen positions run off to millions
        // of pixels and would warp every plane fitted to them.
        let sides: [fn(&Vertex) -> i64; 4] = [
            |v| i64::from(v.pos[0]) + i64::from(v.pos[3]),
            |v| i64::from(v.pos[3]) - i64::from(v.pos[0]),
            |v| i64::from(v.pos[1]) + i64::from(v.pos[3]),
            |v| i64::from(v.pos[3]) - i64::from(v.pos[1]),
        ];
        for side in sides {
            if !clip_plane(verts, side) {
                return;
            }
        }
        if verts.len() < 3 || verts.iter().any(|v| v.pos[3] <= 0) {
            return;
        }
        if self.polygons.0.len() >= MAX_POLYGONS || self.vertex_count as usize + verts.len() > MAX_VERTICES {
            self.overflow = true;
            return;
        }
        let [x1, y1, x2, y2] = self.viewport;
        let (vw, vh) = (i64::from(x2 - x1 + 1), i64::from(y2 - y1 + 1));
        for v in verts.iter_mut() {
            let w = i64::from(v.pos[3]);
            let sx = i64::from(x1) + (i64::from(v.pos[0]) + w) * vw / (2 * w);
            let sy = i64::from(191 - y2) + (w - i64::from(v.pos[1])) * vh / (2 * w);
            v.screen = [sx.clamp(-0x4000, 0x4000) as i32, sy.clamp(-0x4000, 0x4000) as i32];
            v.depth = ((i64::from(v.pos[2]) * 0x3fff / w) + 0x3fff).clamp(0, 0x7ffe) as i32 * 0x200;
        }
        // Screen-space winding: counter-clockwise in clip space (y up) reads
        // as a negative area once y points down the screen.
        let area = {
            let (a, b, c) = (&verts[0], &verts[1], &verts[2]);
            i64::from(b.screen[0] - a.screen[0]) * i64::from(c.screen[1] - a.screen[1])
                - i64::from(c.screen[0] - a.screen[0]) * i64::from(b.screen[1] - a.screen[1])
        };
        let (front, back) = (attr & 0x80 != 0, attr & 0x40 != 0);
        if (area < 0 && !front) || (area > 0 && !back) || area == 0 && attr & (1 << 13) == 0 {
            return;
        }
        let mut polygon = Polygon {
            count: verts.len() as u8,
            attr,
            tex_param: self.tex_param,
            pltt_base: self.pltt_base,
            ..Polygon::default()
        };
        let alpha = attr >> 16 & 31;
        let texture_alpha = matches!(self.tex_param >> 26 & 7, 1 | 6);
        polygon.translucent = (alpha != 0 && alpha != 31) || texture_alpha;
        polygon.y_min = verts.iter().map(|v| v.screen[1]).min().unwrap_or(0);
        polygon.y_max = verts.iter().map(|v| v.screen[1]).max().unwrap_or(0);
        polygon.verts[..verts.len()].copy_from_slice(verts);
        self.vertex_count += verts.len() as u32;
        self.polygons.0.push(polygon);
    }

    fn swap(&mut self, param: u32) {
        let next = self.spare.pop().unwrap_or_else(|| Vec::with_capacity(256));
        let frame = Frame {
            polygons: List(std::mem::replace(&mut self.polygons.0, next)),
            w_buffer: param & 2 != 0,
            manual_sort: param & 1 != 0,
        };
        self.frozen = Some(frame);
        self.vertex_count = 0;
        self.open = false;
        self.swaps += 1;
    }

    /// BOX_TEST: visible when any of the eight corners could touch the view
    /// volume (every corner outside one plane means hidden).
    fn box_test(&mut self) {
        let p = self.params;
        let (x, y, z) = (i64::from(p[0] as i16), i64::from((p[0] >> 16) as i16), i64::from(p[1] as i16));
        let (w, h, d) = (i64::from((p[1] >> 16) as i16), i64::from(p[2] as i16), i64::from((p[2] >> 16) as i16));
        let clip = self.clip_matrix();
        let corners: Vec<[i64; 4]> = (0..8)
            .map(|i| {
                let c = [
                    x + if i & 1 != 0 { w } else { 0 },
                    y + if i & 2 != 0 { h } else { 0 },
                    z + if i & 4 != 0 { d } else { 0 },
                    0x1000,
                ];
                transform(&clip, c)
            })
            .collect();
        let outside = |f: &dyn Fn(&[i64; 4]) -> bool| corners.iter().all(f);
        self.box_result = !(outside(&|c| c[0] < -c[3])
            || outside(&|c| c[0] > c[3])
            || outside(&|c| c[1] < -c[3])
            || outside(&|c| c[1] > c[3])
            || outside(&|c| c[2] < -c[3])
            || outside(&|c| c[2] > c[3]));
    }

    /// A frame that has been drawn: its polygon list's memory serves a later frame.
    pub fn recycle(&mut self, mut polygons: Vec<Polygon>) {
        polygons.clear();
        if self.spare.len() < 4 && polygons.capacity() != 0 {
            self.spare.push(polygons);
        }
    }

    pub fn vertex_total(&self) -> u32 {
        self.vertex_count
    }

    /// Word `n` of the result area 0x04000620-0x040006a3.
    pub fn result(&mut self, offset: usize) -> u32 {
        match offset {
            0x620..=0x62f => self.pos_result[(offset - 0x620) / 4] as u32,
            0x630 => u32::from(self.vec_result[0] as u16) | u32::from(self.vec_result[1] as u16) << 16,
            0x634 => u32::from(self.vec_result[2] as u16),
            0x640..=0x67f => self.clip_matrix()[(offset - 0x640) / 4] as u32,
            0x680..=0x6a3 => {
                let i = (offset - 0x680) / 4;
                self.vector[(i / 3) * 4 + i % 3] as u32
            }
            _ => 0,
        }
    }
}


/// The geometry engine as the bus sees it: the packed-command FIFO and the parameters of the
/// command being assembled from the words written, the modelled fill level of the FIFO with its
/// interrupt, and the `Engine` the commands run in.
pub struct Geometry {
    // Command assembly.
    packed: u32,
    packed_left: u8,
    command: u8,
    waiting: u8,
    params: [u32; 32],
    received: u8,
    port_command: u8,
    port_received: u8,
    port_params: [u32; 32],
    pub fifo_irq_mode: u8,
    /// Commands waiting in the (modelled) FIFO, draining with time.
    level: u32,
    /// Cycles accumulated towards the next entry drained.
    credit: u64,
    last_tick: u64,
    /// A GXSTAT write happened: the interrupt condition is evaluated again.
    irq_event: bool,
    pub irq_fires: u64,
    engine: Arc<Mutex<Engine>>,
    /// The batch on its way to the engine's thread, and the thread.
    link: RefCell<Link>,
    /// Whether the engine may run on a thread of its own.
    threaded: bool,
    /// Words of commands received since the last vblank, and the frames in a row with few.
    frame_words: u32,
    calm: u8,
    /// The stack bookkeeping the engine has once the commands received are done.
    ptr: Pointers,
    /// GXSTAT's box test bit, good unless a BOX_TEST went in since it was read.
    bit: Cell<u32>,
    bit_stale: Cell<bool>,
}

/// Words of commands collected before they go to the engine's thread.
const BATCH: usize = 512;
/// Words of commands in a frame from which the engine gets a thread of its own, and below which
/// (for `CALM` frames in a row) it gives the thread up again: a thread costs a little for every
/// frame, which a scene with a few thousand words doesn't win back.
const HEAVY: u32 = 12288;
const LIGHT: u32 = 6144;
const CALM: u8 = 60;
/// SWAP_BUFFERS, which freezes the frame.
const SWAP: u8 = 0x50;

/// What a thread of its own is given to do.
enum Job {
    /// Commands: a header word (command | parameter count << 8) and the parameters, again.
    Run(Vec<u32>),
    /// A frame's polygon list that has been drawn, for its memory to serve again.
    Recycle(Vec<Polygon>),
    /// Answer on the reply channel once everything before has been done.
    Sync,
}

struct Worker {
    jobs: Sender<Job>,
    replies: Receiver<()>,
    /// The frames SWAP_BUFFERS froze, as the thread gets to them.
    frames: Receiver<Frame>,
    /// Batches the thread is done with, for their memory to serve again.
    spares: Receiver<Vec<u32>>,
    handle: JoinHandle<()>,
}

#[derive(Default)]
struct Link {
    batch: Vec<u32>,
    worker: Option<Worker>,
    /// Swaps sent to the thread whose frames have not come back.
    outstanding: u32,
    /// The latest frozen frame, which the next vblank takes.
    pending: Option<Frame>,
}

/// BOX_TEST, whose result GXSTAT shows.
const BOX_TEST: u8 = 0x70;

fn locked(engine: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs the commands of a batch; a frame that a SWAP_BUFFERS freezes goes to `frame`.
fn run_words(engine: &mut Engine, words: &[u32], mut frame: impl FnMut(Frame)) {
    let mut at = 0;
    while at < words.len() {
        let (command, count) = (words[at] as u8, (words[at] >> 8) as usize);
        engine.run(command, &words[at + 1..at + 1 + count]);
        if command == SWAP {
            frame(engine.frozen.take().expect("a swap freezes a frame"));
        }
        at += 1 + count;
    }
}

/// Starts the engine's thread (None where the host can't).
fn spawn(engine: &Arc<Mutex<Engine>>) -> Option<Worker> {
    let engine = engine.clone();
    let (jobs, inbox) = channel::<Job>();
    let (outbox, replies) = channel::<()>();
    let (frame_out, frames) = channel::<Frame>();
    let (spare_out, spares) = channel::<Vec<u32>>();
    let handle = std::thread::Builder::new()
        .name("nds-geometry".into())
        .spawn(move || {
            while let Ok(job) = inbox.recv() {
                match job {
                    Job::Run(mut words) => {
                        run_words(&mut locked(&engine), &words, |frame| {
                            let _ = frame_out.send(frame);
                        });
                        words.clear();
                        let _ = spare_out.send(words);
                    }
                    Job::Recycle(polygons) => locked(&engine).recycle(polygons),
                    Job::Sync => {
                        if outbox.send(()).is_err() {
                            break;
                        }
                    }
                }
            }
        })
        .ok()?;
    Some(Worker { jobs, replies, frames, spares, handle })
}

impl Link {
    /// Sends the batch on, or runs it here if there is no thread to take it.
    fn flush(&mut self, engine: &Mutex<Engine>) {
        if self.batch.is_empty() {
            return;
        }
        let Some(worker) = &self.worker else {
            let words = std::mem::take(&mut self.batch);
            run_words(&mut locked(engine), &words, |frame| self.pending = Some(frame));
            self.batch = words;
            self.batch.clear();
            return;
        };
        let fresh = worker.spares.try_recv().unwrap_or_else(|_| Vec::with_capacity(BATCH + 40));
        let words = std::mem::replace(&mut self.batch, fresh);
        if let Err(SendError(Job::Run(words))) = worker.jobs.send(Job::Run(words)) {
            // The thread is gone (it panicked).
            self.stop();
            run_words(&mut locked(engine), &words, |frame| self.pending = Some(frame));
        }
    }

    /// Waits until the thread has done every command sent, and takes in the frames it froze.
    fn drain(&mut self, engine: &Mutex<Engine>) {
        self.flush(engine);
        if let Some(worker) = &self.worker
            && (worker.jobs.send(Job::Sync).is_err() || worker.replies.recv().is_err())
        {
            self.stop();
        }
        self.collect();
    }

    /// Takes in the frames the thread has frozen so far (all of them, once it is done).
    fn collect(&mut self) {
        if let Some(worker) = &self.worker {
            while let Ok(frame) = worker.frames.try_recv() {
                self.pending = Some(frame);
            }
            self.outstanding = 0;
        }
    }

    /// Waits for the frames sent to the thread to be frozen: the latest is the pending one.
    fn wait_for_frames(&mut self) {
        while self.outstanding > 0 {
            let Some(worker) = &self.worker else { break };
            match worker.frames.recv() {
                Ok(frame) => {
                    self.pending = Some(frame);
                    self.outstanding -= 1;
                }
                Err(_) => self.stop(),
            }
        }
        self.outstanding = 0;
    }

    /// Ends the thread, if there is one.
    fn stop(&mut self) {
        if let Some(Worker { jobs, replies, frames, spares, handle }) = self.worker.take() {
            // Without its inbox the thread's loop ends.
            drop(jobs);
            drop(replies);
            drop(frames);
            drop(spares);
            let _ = handle.join();
        }
        self.outstanding = 0;
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Clone for Geometry {
    /// A copy has the engine as it is once the commands received are done, and no thread yet.
    fn clone(&self) -> Self {
        let engine = self.settle().clone();
        let mut link = Link::default();
        link.pending = self.link.borrow().pending.clone();
        Self {
            packed: self.packed,
            packed_left: self.packed_left,
            command: self.command,
            waiting: self.waiting,
            params: self.params,
            received: self.received,
            port_command: self.port_command,
            port_received: self.port_received,
            port_params: self.port_params,
            fifo_irq_mode: self.fifo_irq_mode,
            level: self.level,
            credit: self.credit,
            last_tick: self.last_tick,
            irq_event: self.irq_event,
            irq_fires: self.irq_fires,
            engine: Arc::new(Mutex::new(engine)),
            link: RefCell::new(link),
            threaded: self.threaded,
            frame_words: self.frame_words,
            calm: self.calm,
            ptr: self.ptr,
            bit: self.bit.clone(),
            bit_stale: self.bit_stale.clone(),
        }
    }
}

impl State for Geometry {
    fn save(&self, out: &mut Vec<u8>) {
        let e = &*self.settle();
        e.ptr.mode.save(out);
        e.proj.save(out);
        e.pos.save(out);
        e.vector.save(out);
        e.tex.save(out);
        e.clip.save(out);
        e.clip_valid.save(out);
        e.proj_stack.save(out);
        e.tex_stack.save(out);
        e.pos_stack.save(out);
        e.vector_stack.save(out);
        e.ptr.stack_ptr.save(out);
        e.ptr.proj_ptr.save(out);
        e.ptr.stack_error.save(out);
        self.packed.save(out);
        self.packed_left.save(out);
        self.command.save(out);
        self.waiting.save(out);
        self.params.save(out);
        self.received.save(out);
        self.port_command.save(out);
        self.port_received.save(out);
        self.port_params.save(out);
        e.vtx.save(out);
        e.color.save(out);
        e.tex_coord.save(out);
        e.normal.save(out);
        e.attr.save(out);
        e.cur_attr.save(out);
        e.tex_param.save(out);
        e.pltt_base.save(out);
        e.diffuse.save(out);
        e.ambient.save(out);
        e.specular.save(out);
        e.emission.save(out);
        e.shine_table_on.save(out);
        e.shine_table.save(out);
        e.light_dir.save(out);
        e.light_color.save(out);
        e.viewport.save(out);
        e.primitive.save(out);
        e.open.save(out);
        e.strip.save(out);
        e.held.save(out);
        e.held_count.save(out);
        e.vertex_count.save(out);
        e.polygons.save(out);
        self.link.borrow().pending.save(out);
        e.box_result.save(out);
        e.pos_result.save(out);
        e.vec_result.save(out);
        self.fifo_irq_mode.save(out);
        self.level.save(out);
        self.credit.save(out);
        self.last_tick.save(out);
        self.irq_event.save(out);
        self.irq_fires.save(out);
        e.overflow.save(out);
        e.swaps.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let engine = self.engine.clone();
        self.drain();
        let e = &mut *locked(&engine);
        e.ptr.mode.load(input)?;
        e.proj.load(input)?;
        e.pos.load(input)?;
        e.vector.load(input)?;
        e.tex.load(input)?;
        e.clip.load(input)?;
        e.clip_valid.load(input)?;
        e.proj_stack.load(input)?;
        e.tex_stack.load(input)?;
        e.pos_stack.load(input)?;
        e.vector_stack.load(input)?;
        e.ptr.stack_ptr.load(input)?;
        e.ptr.proj_ptr.load(input)?;
        e.ptr.stack_error.load(input)?;
        self.packed.load(input)?;
        self.packed_left.load(input)?;
        self.command.load(input)?;
        self.waiting.load(input)?;
        self.params.load(input)?;
        self.received.load(input)?;
        self.port_command.load(input)?;
        self.port_received.load(input)?;
        self.port_params.load(input)?;
        e.vtx.load(input)?;
        e.color.load(input)?;
        e.tex_coord.load(input)?;
        e.normal.load(input)?;
        e.attr.load(input)?;
        e.cur_attr.load(input)?;
        e.tex_param.load(input)?;
        e.pltt_base.load(input)?;
        e.diffuse.load(input)?;
        e.ambient.load(input)?;
        e.specular.load(input)?;
        e.emission.load(input)?;
        e.shine_table_on.load(input)?;
        e.shine_table.load(input)?;
        e.light_dir.load(input)?;
        e.light_color.load(input)?;
        e.viewport.load(input)?;
        e.primitive.load(input)?;
        e.open.load(input)?;
        e.strip.load(input)?;
        e.held.load(input)?;
        e.held_count.load(input)?;
        e.vertex_count.load(input)?;
        e.polygons.load(input)?;
        self.link.get_mut().pending.load(input)?;
        e.box_result.load(input)?;
        e.pos_result.load(input)?;
        e.vec_result.load(input)?;
        self.fifo_irq_mode.load(input)?;
        self.level.load(input)?;
        self.credit.load(input)?;
        self.last_tick.load(input)?;
        self.irq_event.load(input)?;
        self.irq_fires.load(input)?;
        e.overflow.load(input)?;
        e.swaps.load(input)?;
        self.ptr = e.ptr;
        self.bit.set(e.box_bit());
        self.bit_stale.set(false);
        Ok(())
    }
}

impl Default for Geometry {
    fn default() -> Self {
        Self::new()
    }
}

impl Geometry {
    pub fn new() -> Self {
        Self {
            packed: 0,
            packed_left: 0,
            command: 0,
            waiting: 0,
            params: [0; 32],
            received: 0,
            port_command: 0,
            port_received: 0,
            port_params: [0; 32],
            fifo_irq_mode: 0,
            level: 0,
            credit: 0,
            last_tick: 0,
            irq_event: false,
            irq_fires: 0,
            engine: Arc::new(Mutex::new(Engine::new())),
            link: RefCell::default(),
            threaded: true,
            frame_words: 0,
            calm: 0,
            ptr: Pointers::default(),
            bit: Cell::new(0),
            bit_stale: Cell::new(false),
        }
    }

    /// Whether the engine may run on a thread of its own (the default, on a host with the cores
    /// for it); the results are the same either way.
    pub fn set_threaded(&mut self, on: bool) {
        self.threaded = on;
        if !on {
            self.drain();
            self.link.get_mut().stop();
        }
    }

    /// At vblank: a frame with a great many commands gets the engine a thread of its own (from the
    /// next frame on), and a long run of quiet ones takes it away.
    fn tune(&mut self) {
        let words = std::mem::take(&mut self.frame_words);
        if !self.threaded {
            return;
        }
        let link = self.link.get_mut();
        if link.worker.is_none() {
            if words >= HEAVY && cores() >= 4 {
                link.worker = spawn(&self.engine);
            }
        } else if words >= LIGHT {
            self.calm = 0;
        } else {
            self.calm += 1;
            if self.calm >= CALM {
                self.calm = 0;
                link.drain(&self.engine);
                link.stop();
            }
        }
    }

    /// Waits until the engine has done every command received.
    fn drain(&self) {
        self.link.borrow_mut().drain(&self.engine);
    }

    /// The engine, once it has done every command received.
    fn settle(&self) -> MutexGuard<'_, Engine> {
        self.drain();
        locked(&self.engine)
    }

    /// Runs a command that has all its parameters: it enters the modelled FIFO and executes.
    fn run(&mut self, command: u8, count: usize, from_port: bool) {
        self.level += count.max(1) as u32;
        self.frame_words = self.frame_words.saturating_add(1 + count as u32);
        let params = if from_port { &self.port_params[..count] } else { &self.params[..count] };
        match command {
            BOX_TEST => self.bit_stale.set(true),
            _ => self.ptr.run(command, params.first().copied().unwrap_or(0)),
        }
        let link = self.link.get_mut();
        if link.worker.is_some() {
            link.batch.push(u32::from(command) | (count as u32) << 8);
            link.batch.extend_from_slice(params);
            if command == SWAP {
                link.outstanding += 1;
            }
            if link.batch.len() >= BATCH || command == SWAP {
                link.flush(&self.engine);
            }
        } else {
            let mut engine = locked(&self.engine);
            engine.run(command, params);
            if command == SWAP {
                link.pending = engine.frozen.take();
            }
        }
    }

    /// A word written to the packed-command FIFO (0x04000400-0x0400043f).
    pub fn write_fifo(&mut self, word: u32) {
        if self.waiting == 0 {
            self.packed = word;
            self.packed_left = 4;
            self.advance();
        } else {
            self.params[usize::from(self.received)] = word;
            self.received += 1;
            if self.received == self.waiting {
                self.waiting = 0;
                self.run(self.command, usize::from(self.received), false);
                self.advance();
            }
        }
    }

    /// A word written to a command port (0x04000440 + 4 * command): each
    /// write is one parameter of that command.
    pub fn write_port(&mut self, offset: u32, word: u32) {
        let command = (offset >> 2) as u8;
        let Some(count) = parameters(command) else {
            return;
        };
        if count == 0 {
            self.run(command, 0, true);
            return;
        }
        if self.port_command != command || self.port_received == 0 {
            self.port_command = command;
            self.port_received = 0;
        }
        self.port_params[usize::from(self.port_received)] = word;
        self.port_received += 1;
        if usize::from(self.port_received) == count {
            self.port_received = 0;
            self.run(command, count, true);
        }
    }

    /// Steps to the next packed command that needs parameters, running those
    /// that need none.
    fn advance(&mut self) {
        while self.packed_left > 0 {
            let command = self.packed as u8;
            self.packed >>= 8;
            self.packed_left -= 1;
            let Some(count) = parameters(command) else {
                continue;
            };
            if command == 0 {
                continue;
            }
            if count == 0 {
                self.run(command, 0, false);
            } else {
                self.command = command;
                self.waiting = count as u8;
                self.received = 0;
                return;
            }
        }
    }

    /// Called at vblank: the frozen polygons become the frame to draw.
    pub fn take_pending(&mut self) -> Option<Frame> {
        self.tune();
        let link = self.link.get_mut();
        link.wait_for_frames();
        link.pending.take()
    }

    /// A frame that has been drawn: its polygon list's memory serves a later frame.
    pub fn recycle(&mut self, polygons: Vec<Polygon>) {
        let link = self.link.get_mut();
        match &link.worker {
            Some(worker) => {
                if worker.jobs.send(Job::Recycle(polygons)).is_err() {
                    link.stop();
                }
            }
            None => locked(&self.engine).recycle(polygons),
        }
    }

    /// The polygons built since the last swap.
    pub fn polygon_count(&self) -> u32 {
        self.settle().polygons.0.len() as u32
    }

    /// Buffer swaps so far.
    pub fn swaps(&self) -> u64 {
        self.settle().swaps
    }

    /// GXSTAT: the FIFO is empty and the engine idle.
    pub fn status(&self) -> u32 {
        if self.bit_stale.get() {
            self.bit.set(self.settle().box_bit());
            self.bit_stale.set(false);
        }
        self.bit.get()
            | self.ptr.bits()
            | self.level.min(256) << 16
            | u32::from(self.level < 128) << 25
            | u32::from(self.level == 0) << 26
            | u32::from(self.level > 0) << 27
            | u32::from(self.fifo_irq_mode) << 30
    }

    pub fn write_status(&mut self, value: u32) {
        self.write_status_byte(1, (value >> 8) as u8);
        self.write_status_byte(3, (value >> 24) as u8);
    }

    /// One byte of GXSTAT; software often sets the FIFO interrupt mode with
    /// a halfword store to 0x04000602. Only byte 1's bit 7 (clear the matrix
    /// stack error) and byte 3's top two bits (the interrupt mode) are
    /// writable.
    pub fn write_status_byte(&mut self, lane: usize, value: u8) {
        match lane {
            1 if value & 0x80 != 0 => {
                self.settle().ptr.clear_error();
                self.ptr.clear_error();
            }
            3 => {
                self.fifo_irq_mode = value >> 6;
                self.irq_event = true;
            }
            _ => {}
        }
    }

    pub fn vertex_total(&self) -> u32 {
        self.settle().vertex_total()
    }

    /// Word `n` of the result area 0x04000620-0x040006a3.
    pub fn result(&mut self, offset: usize) -> u32 {
        self.settle().result(offset)
    }

    /// When `tick` next has something to report: after a GXSTAT write, or
    /// when an entry leaves in a way the interrupt mode cares about (below
    /// half full, or empty). With the request already raised (`pending`) or
    /// no mode set nothing changes until software acts, which resyncs.
    pub fn next_event(&self, pending: bool) -> u64 {
        const DRAIN: u64 = 12;
        if self.irq_event {
            return self.last_tick;
        }
        let pops = match self.fifo_irq_mode {
            _ if pending || self.level == 0 => return u64::MAX,
            1 => u64::from(self.level.saturating_sub(127).max(1)),
            2 => u64::from(self.level),
            _ => return u64::MAX,
        };
        (self.last_tick + pops * DRAIN).saturating_sub(self.credit)
    }

    /// Entries in the command FIFO, for DMA's half-empty trigger.
    pub fn fifo_level(&self) -> u32 {
        self.level
    }

    /// Advances the modelled FIFO to time `now` (ARM9 cycles): commands run
    /// the moment they arrive, but their entries leave the FIFO at
    /// `DRAIN` cycles each, which is what GXSTAT reports and what the
    /// interrupt follows. Returns whether GXFIFO's interrupt request is set:
    /// as on the console that happens whenever entries leave and the
    /// condition holds (under half full, or empty), and when the mode is
    /// written.
    pub fn tick(&mut self, now: u64) -> bool {
        const DRAIN: u32 = 12;
        // More than the whole FIFO's worth of time drains the same entries, so the wide
        // subtraction clamps and the rest is 32-bit (64-bit division is a library call on armv7).
        let delta = now.saturating_sub(self.last_tick).min(1 << 20) as u32;
        self.last_tick = now;
        let mut left = 0;
        if self.level > 0 {
            let credit = self.credit as u32 + delta;
            left = (credit / DRAIN).min(self.level);
            self.level -= left;
            self.credit = u64::from(credit % DRAIN);
        } else {
            self.credit = 0;
        }
        let event = left > 0 || self.irq_event;
        self.irq_event = false;
        let fire = event
            && match self.fifo_irq_mode {
                1 => self.level < 128,
                2 => self.level == 0,
                _ => false,
            };
        if fire {
            self.irq_fires += 1;
        }
        fire
    }
}


/// Cores the host has.
fn cores() -> usize {
    static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

fn rgb(word: u32) -> [i32; 3] {
    [(word & 31) as i32, (word >> 5 & 31) as i32, (word >> 10 & 31) as i32]
}

/// Clips a convex polygon to `distance(v) >= 0`, interpolating every
/// vertex attribute. Returns false when nothing is left.
fn clip_plane(verts: &mut Vec<Vertex>, distance: impl Fn(&Vertex) -> i64) -> bool {
    if verts.iter().all(|v| distance(v) >= 0) {
        return true;
    }
    // A convex polygon of at most four corners gains at most one corner for each of the six
    // planes, so ten fit; the stack holds them.
    let mut out = [Vertex::default(); 10];
    let mut n = 0;
    for i in 0..verts.len() {
        let (a, b) = (verts[i], verts[(i + 1) % verts.len()]);
        let (da, db) = (distance(&a), distance(&b));
        if da >= 0 && n < out.len() {
            out[n] = a;
            n += 1;
        }
        if (da >= 0) != (db >= 0) {
            let lerp = |x: i32, y: i32| (i64::from(x) + (i64::from(y) - i64::from(x)) * da / (da - db)) as i32;
            let mut v = a;
            for k in 0..4 {
                v.pos[k] = lerp(a.pos[k], b.pos[k]);
            }
            for k in 0..3 {
                v.color[k] = lerp(a.color[k], b.color[k]);
            }
            for k in 0..2 {
                v.tex[k] = lerp(a.tex[k], b.tex[k]);
            }
            if n < out.len() {
                out[n] = v;
                n += 1;
            }
        }
    }
    verts.clear();
    verts.extend_from_slice(&out[..n]);
    verts.len() >= 3
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command through its port, one write per parameter.
    fn command(g: &mut Geometry, command: u8, params: &[u32]) {
        for &p in params {
            g.write_port(u32::from(command) * 4, p);
        }
        if params.is_empty() {
            g.write_port(u32::from(command) * 4, 0);
        }
    }
    fn vertex(g: &mut Geometry, x: i32, y: i32, z: i32) {
        command(g, 0x23, &[x as u16 as u32 | (y as u16 as u32) << 16, z as u16 as u32]);
    }
    fn triangle(g: &mut Geometry, points: [(i32, i32); 3]) {
        command(g, 0x40, &[0]);
        for (x, y) in points {
            vertex(g, x, y, 0);
        }
        command(g, 0x41, &[]);
    }
    /// A command through the packed FIFO: its word, then the parameters.
    fn command_through_fifo(g: &mut Geometry, command: u8, params: &[u32]) {
        g.write_fifo(u32::from(command));
        for &p in params {
            g.write_fifo(p);
        }
    }
    const ONE: i32 = 0x1000;

    #[test]
    fn matrices_multiply_in_the_order_gl_programs_expect() {
        let mut g = Geometry::new();
        command(&mut g, 0x10, &[1]);
        // Translate by (1, 2, 3), then scale by 2: a vertex is scaled first.
        command(&mut g, 0x1c, &[ONE as u32, 2 * ONE as u32, 3 * ONE as u32]);
        command(&mut g, 0x1b, &[2 * ONE as u32, 2 * ONE as u32, 2 * ONE as u32]);
        command(&mut g, 0x71, &[(ONE as u32) | (ONE as u32) << 16, ONE as u32]);
        assert_eq!(g.settle().pos_result, [3 * ONE, 4 * ONE, 5 * ONE, ONE]);
        // Push and pop restore the position matrix; the clip matrix follows.
        command(&mut g, 0x11, &[]);
        command(&mut g, 0x15, &[]);
        command(&mut g, 0x71, &[(ONE as u32) | (ONE as u32) << 16, ONE as u32]);
        assert_eq!(g.settle().pos_result[..3], [ONE, ONE, ONE]);
        command(&mut g, 0x12, &[1]);
        command(&mut g, 0x71, &[0, 0]);
        assert_eq!(g.settle().pos_result[..3], [ONE, 2 * ONE, 3 * ONE]);
        assert_eq!(g.status() >> 8 & 31, 0);
        // Popping an empty stack sets the error flag, cleared by writing 1 to bit 15.
        command(&mut g, 0x12, &[1]);
        assert_ne!(g.status() & 0x8000, 0);
        g.write_status(0x8000);
        assert_eq!(g.status() & 0x8000, 0);
    }

    #[test]
    fn packed_words_unpack_commands_and_their_parameters() {
        let mut g = Geometry::new();
        // MTX_MODE(1) and MTX_TRANS(x, y, z) packed into one word, then a
        // second word of two zero-parameter commands and padding.
        g.write_fifo(0x10 | 0x1c << 8);
        for p in [1, ONE as u32, 0, 0] {
            g.write_fifo(p);
        }
        g.write_fifo(0x15 | 0x11 << 8);
        g.write_fifo(0x71);
        g.write_fifo(0);
        g.write_fifo(0);
        // MTX_IDENTITY ran after the translate, so the translation is gone;
        // MTX_PUSH followed it.
        assert_eq!(g.settle().ptr.stack_ptr, 1);
        assert_eq!(g.settle().pos, IDENTITY);
        assert_eq!(g.settle().ptr.mode, 1);
    }

    #[test]
    fn counter_clockwise_triangles_are_front_faces_and_project_to_the_viewport() {
        let mut g = Geometry::new();
        command(&mut g, 0x29, &[31 << 16 | 0x80]); // alpha 31, render front only
        triangle(&mut g, [(-ONE, -ONE), (ONE, -ONE), (0, ONE)]);
        assert_eq!(g.settle().polygons.0.len(), 1);
        {
            let e = g.settle();
            let p = &e.polygons.0[0];
            assert_eq!(p.count, 3);
            let screen: Vec<_> = p.verts[..3].iter().map(|v| v.screen).collect();
            assert_eq!(screen, [[0, 192], [256, 192], [128, 0]]);
        }
        // The same points clockwise are a back face and are culled.
        triangle(&mut g, [(-ONE, -ONE), (0, ONE), (ONE, -ONE)]);
        assert_eq!(g.settle().polygons.0.len(), 1);
        // Rendering both sides keeps it.
        command(&mut g, 0x29, &[31 << 16 | 0xc0]);
        triangle(&mut g, [(-ONE, -ONE), (0, ONE), (ONE, -ONE)]);
        assert_eq!(g.settle().polygons.0.len(), 2);
    }

    #[test]
    fn strips_and_quads_assemble_with_alternating_winding() {
        let mut g = Geometry::new();
        command(&mut g, 0x29, &[31 << 16 | 0x80]);
        command(&mut g, 0x40, &[2]); // triangle strip
        for (x, y) in [(-ONE, -ONE), (0, -ONE), (-ONE, ONE), (0, ONE)] {
            vertex(&mut g, x, y, 0);
        }
        command(&mut g, 0x41, &[]);
        assert_eq!(g.settle().polygons.0.len(), 2, "both triangles keep one winding");
        command(&mut g, 0x29, &[31 << 16 | 0xc0]);
        command(&mut g, 0x40, &[3]); // quad strip: 6 vertices make two quads
        for (x, y) in [(-ONE, -ONE), (-ONE, ONE), (0, -ONE), (0, ONE), (ONE, -ONE), (ONE, ONE)] {
            vertex(&mut g, x, y, 0);
        }
        assert_eq!(g.settle().polygons.0.len(), 4);
        assert_eq!(g.settle().polygons.0[3].count, 4);
    }

    #[test]
    fn near_plane_clipping_keeps_a_polygon_that_crosses_it() {
        let mut g = Geometry::new();
        command(&mut g, 0x29, &[31 << 16 | 0xc0]);
        command(&mut g, 0x40, &[0]);
        vertex(&mut g, -ONE / 2, -ONE / 2, -ONE / 2);
        vertex(&mut g, ONE / 2, -ONE / 2, -ONE / 2);
        // One vertex behind the near plane (z < -w).
        vertex(&mut g, 0, ONE / 2, -2 * ONE);
        assert_eq!(g.settle().polygons.0.len(), 1);
        assert_eq!(g.settle().polygons.0[0].count, 4, "clipping a triangle's corner makes a quad");
        assert!(g.settle().polygons.0[0].verts[..4].iter().all(|v| i64::from(v.pos[2]) + i64::from(v.pos[3]) >= 0));
        // Entirely behind it: nothing.
        command(&mut g, 0x40, &[0]);
        for x in [-ONE, 0, ONE] {
            vertex(&mut g, x, 0, -2 * ONE);
        }
        assert_eq!(g.settle().polygons.0.len(), 1);
    }

    #[test]
    fn polygons_reaching_past_the_view_volume_are_clipped_to_it() {
        let mut g = Geometry::new();
        command(&mut g, 0x29, &[31 << 16 | 0xc0]);
        // A triangle far larger than the screen, corners well outside it.
        command(&mut g, 0x40, &[0]);
        vertex(&mut g, -7 * ONE, -7 * ONE, 0);
        vertex(&mut g, 7 * ONE, -7 * ONE, 0);
        vertex(&mut g, 0, 7 * ONE, 0);
        assert_eq!(g.settle().polygons.0.len(), 1);
        {
            let e = g.settle();
            let p = &e.polygons.0[0];
            assert!(p.count >= 4, "clipping the corners off makes a larger polygon: {}", p.count);
            for v in &p.verts[..usize::from(p.count)] {
                assert!((0..=256).contains(&v.screen[0]) && (0..=192).contains(&v.screen[1]), "{:?}", v.screen);
            }
        }
        // Entirely beside the view volume: nothing.
        command(&mut g, 0x40, &[0]);
        for (x, y) in [(2 * ONE, 0), (3 * ONE, 0), (2 * ONE, ONE)] {
            vertex(&mut g, x, y, 0);
        }
        assert_eq!(g.settle().polygons.0.len(), 1);
    }

    #[test]
    fn swap_buffers_freezes_the_polygons_for_the_next_vblank() {
        let mut g = Geometry::new();
        command(&mut g, 0x29, &[31 << 16 | 0x80]);
        triangle(&mut g, [(-ONE, -ONE), (ONE, -ONE), (0, ONE)]);
        command(&mut g, 0x50, &[2]); // w-buffering
        assert!(g.settle().polygons.0.is_empty());
        assert_eq!(g.settle().swaps, 1);
        let frame = g.take_pending().expect("a frozen frame");
        assert!(frame.w_buffer && !frame.manual_sort);
        assert_eq!(frame.polygons.0.len(), 1);
        assert!(g.take_pending().is_none());
    }

    #[test]
    fn diffuse_lighting_follows_the_normal_and_the_light_direction() {
        let mut g = Geometry::new();
        command(&mut g, 0x29, &[31 << 16 | 0x80 | 1]); // front faces, light 0
        command(&mut g, 0x30, &[0x7fff | 0x8000]); // diffuse white, vertex color follows
        command(&mut g, 0x33, &[0x7fff]); // light 0 white
        command(&mut g, 0x32, &[0x1ff << 20]); // pointing along +z: light 0, z = 511/512
        command(&mut g, 0x40, &[0]);
        // A normal facing the light (-z) is fully lit, one turned away is dark.
        command(&mut g, 0x21, &[0x201 << 20]);
        let facing = g.settle().color[0];
        command(&mut g, 0x21, &[0x1ff << 20]);
        let away = g.settle().color[0];
        assert_eq!(facing, 29, "31 * 31 * 255 >> 13");
        assert_eq!(away, 0);
    }

    #[test]
    fn the_fifo_level_drains_with_time_and_raises_its_interrupt() {
        let mut g = Geometry::new();
        g.write_status(2 << 30); // interrupt when empty
        assert!(g.tick(1), "writing the mode with an empty FIFO fires once");
        assert!(!g.tick(2));
        for _ in 0..40 {
            command(&mut g, 0x20, &[0x7fff]);
        }
        assert_eq!(g.status() >> 16 & 0x1ff, 40);
        assert_eq!(g.status() >> 25 & 3, 1, "under half full, not empty");
        assert!(!g.tick(100), "still draining");
        assert!(g.tick(10_000), "empty: the interrupt fires on the way");
        assert_eq!(g.status() >> 26 & 1, 1);
        g.write_status(1 << 30);
        for _ in 0..200 {
            command(&mut g, 0x20, &[0x7fff]);
        }
        assert_eq!(g.status() >> 25 & 1, 0, "over half full");
        assert!(!g.tick(10_000 + 12 * 30), "30 entries left: still over half");
        assert!(g.tick(10_000 + 12 * 30 + 12 * 50), "under half while entries leave");
    }

    #[test]
    fn a_saved_geometry_state_restores_matrices_and_pending_frame() {
        let mut g = Geometry::new();
        command(&mut g, 0x10, &[1]);
        command(&mut g, 0x1c, &[ONE as u32, 0, 0]);
        command(&mut g, 0x29, &[31 << 16 | 0x80]);
        triangle(&mut g, [(-ONE, -ONE), (ONE, -ONE), (0, ONE)]);
        command(&mut g, 0x50, &[0]);
        triangle(&mut g, [(-ONE, -ONE), (ONE, -ONE), (0, ONE)]);
        let mut bytes = Vec::new();
        g.save(&mut bytes);
        let mut restored = Geometry::new();
        restored.load(&mut &bytes[..]).unwrap();
        assert_eq!(restored.settle().pos, g.settle().pos);
        assert_eq!(restored.settle().polygons.0.len(), 1);
        assert_eq!(restored.link.borrow().pending.as_ref().map(|f| f.polygons.0.len()), Some(1));
        let mut again = Vec::new();
        restored.save(&mut again);
        assert_eq!(bytes, again);
    }
    /// The engine on its own thread gives what it gives on the spot: the same status bits and
    /// results whenever they are read, the same frames at the same swaps, the same saved state.
    #[test]
    fn an_engine_on_a_thread_gives_the_results_of_one_that_runs_on_the_spot() {
        const COMMANDS: [u8; 18] =
            [0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x1c, 0x1b, 0x20, 0x21, 0x23, 0x24, 0x40, 0x41, 0x50, 0x70, 0x71, 0x23];
        let mut inline = Geometry::new();
        inline.threaded = false;
        let mut threaded = Geometry::new();
        threaded.link.get_mut().worker = spawn(&threaded.engine);
        assert!(threaded.link.get_mut().worker.is_some());
        // (It stays: the vblank tuning is left out of this one.)
        threaded.threaded = false;
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as u32
        };
        let mut frames = 0;
        for step in 0..30_000 {
            let command = COMMANDS[next() as usize % COMMANDS.len()];
            let count = parameters(command).unwrap_or(0);
            let params: Vec<u32> = (0..count)
                .map(|_| match command {
                    0x10 | 0x13 | 0x14 | 0x40 => next() & 3,
                    0x12 => next() & 0x3f,
                    0x50 => next() & 3,
                    _ => (next() % 0x4000).wrapping_sub(0x2000) & 0xffff | (next() % 0x4000).wrapping_sub(0x2000) << 16,
                })
                .collect();
            for g in [&mut inline, &mut threaded] {
                command_through_fifo(g, command, &params);
            }
            if step % 53 == 0 {
                inline.write_status(1 << 15);
                threaded.write_status(1 << 15);
            }
            if step % 7 == 0 {
                assert_eq!(inline.status(), threaded.status(), "GXSTAT after step {step}");
                // The bookkeeping GXSTAT is answered from is what the engine has.
                for g in [&inline, &threaded] {
                    assert_eq!(g.ptr.bits(), g.settle().ptr.bits(), "stack bits after step {step}");
                }
            }
            if step % 101 == 0 {
                for offset in [0x620, 0x624, 0x630, 0x640, 0x680] {
                    assert_eq!(inline.result(offset), threaded.result(offset), "result {offset:#x} after step {step}");
                }
                assert_eq!(inline.polygon_count(), threaded.polygon_count());
                assert_eq!(inline.vertex_total(), threaded.vertex_total());
            }
            if step % 997 == 0 {
                let (a, b) = (inline.take_pending(), threaded.take_pending());
                assert_eq!(a.is_some(), b.is_some(), "a frame at step {step}");
                if let (Some(a), Some(b)) = (a, b) {
                    let (mut x, mut y) = (Vec::new(), Vec::new());
                    a.save(&mut x);
                    b.save(&mut y);
                    assert_eq!(x, y, "the frame at step {step}");
                    frames += 1;
                    inline.recycle(a.polygons.0);
                    threaded.recycle(b.polygons.0);
                }
            }
        }
        assert!(frames > 5, "the sequence should have swapped buffers: {frames}");
        // The test bit follows each BOX_TEST, read at once or after others went by.
        for g in [&mut inline, &mut threaded] {
            command_through_fifo(g, 0x10, &[0]);
            command_through_fifo(g, 0x15, &[]);
            command_through_fifo(g, 0x10, &[1]);
            command_through_fifo(g, 0x15, &[]);
        }
        let cube = |x: i32| [x as u16 as u32 | 0xf800 << 16, 0xf800 | 0x1000 << 16, 0x1000 | 0x1000 << 16];
        for (x, visible) in [(0, true), (0x6000, false), (0, true), (0x6000, false), (0x6000, false), (0, true)] {
            for g in [&mut inline, &mut threaded] {
                command_through_fifo(g, 0x70, &cube(x));
                assert_eq!(g.status() >> 1 & 1, u32::from(visible), "box at {x:#x}");
            }
        }
        let (mut x, mut y) = (Vec::new(), Vec::new());
        inline.save(&mut x);
        threaded.save(&mut y);
        assert!(x == y, "the saved states differ");
        // A copy has the same engine, and none of the thread.
        let copy = threaded.clone();
        let mut z = Vec::new();
        copy.save(&mut z);
        assert!(x == z, "the copy's saved state differs");
    }

    #[test]
    fn a_busy_frame_gives_the_engine_a_thread_and_quiet_ones_take_it_away() {
        if cores() < 4 {
            return;
        }
        let mut g = Geometry::new();
        for _ in 0..HEAVY {
            command(&mut g, 0x15, &[]);
        }
        assert!(g.link.get_mut().worker.is_none(), "not before the frame is over");
        assert!(g.take_pending().is_none());
        assert!(g.link.get_mut().worker.is_some(), "a busy frame starts the thread");
        command(&mut g, 0x29, &[31 << 16 | 0x80]);
        triangle(&mut g, [(-ONE, -ONE), (ONE, -ONE), (0, ONE)]);
        command(&mut g, 0x50, &[0]);
        assert_eq!(g.take_pending().expect("the frame").polygons.0.len(), 1);
        for _ in 0..CALM - 1 {
            assert!(g.link.get_mut().worker.is_some());
            g.take_pending();
        }
        assert!(g.link.get_mut().worker.is_none(), "quiet frames end it");
        assert_eq!(g.settle().pos, IDENTITY);
        triangle(&mut g, [(-ONE, -ONE), (ONE, -ONE), (0, ONE)]);
        assert_eq!(g.settle().polygons.0.len(), 1);
    }
}
