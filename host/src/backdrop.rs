//! The background around the game's picture (Settings › Obraz › Tło: Rozmyte z gry): the frame
//! itself, covering the screen, averaged down on the CPU to a small picture of it (ACROSS cells
//! across), blurred, eased from frame to frame so that a flash does not flicker the sides, dimmed,
//! and drawn with linear filtering over the bars the picture leaves. Nothing is drawn, nor worked
//! out, when the picture fills the screen.

use glow::HasContext;

/// Cells across the screen; down, as many as its shape gives (27 at 16:9): 40 screen pixels each at 1080p.
/// With the frame's pixels a cell reads, what the backdrop costs the CPU: 1.1 ms a frame on the Zero 2 W.
const ACROSS: usize = 48;
/// The box blur's radius in cells and its passes each way: near a Gaussian of 2.4 cells (100 screen pixels).
const RADIUS: usize = 2;
const PASSES: usize = 3;
/// How far each frame moves the cells' colours toward its own.
const EASE: f32 = 0.25;
/// How bright the background is, and how much of its colour it keeps.
const DIM: f32 = 0.42;
const SATURATION: f32 = 0.8;

/// A span of the frame's pixels a column or row of cells averages: first, past the last, and the
/// step between the ones it reads (two or three each way: the blur evens out what they miss).
type Span = (usize, usize, usize);

pub struct Backdrop {
    program: glow::Program,
    texture: glow::Texture,
    buffer: glow::Buffer,
    vertices: i32,
    cells: (usize, usize),
    columns: Vec<Span>,
    rows: Vec<Span>,
    /// The cells' colours as shown, eased toward each frame's; `eased` once one frame set them.
    colour: Vec<[f32; 3]>,
    eased: bool,
    scratch: (Vec<[f32; 3]>, Vec<[f32; 3]>),
    rgb: Vec<u8>,
}

impl Backdrop {
    pub fn new(gl: &glow::Context) -> Result<Backdrop, String> {
        let program = crate::screen::link(gl, crate::shaders::VS, crate::shaders::FS_BACKDROP)?;
        unsafe {
            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (param, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, param, value as i32);
            }
            let buffer = gl.create_buffer()?;
            Ok(Backdrop {
                program,
                texture,
                buffer,
                vertices: 0,
                cells: (0, 0),
                columns: Vec::new(),
                rows: Vec::new(),
                colour: Vec::new(),
                eased: false,
                scratch: (Vec::new(), Vec::new()),
                rgb: Vec::new(),
            })
        }
    }

    /// For a frame of `size` whose picture is at `at` (left, top, width, height) on a display of
    /// `display`: the bars around it, and the frame's pixels each cell takes.
    pub fn reshape(&mut self, gl: &glow::Context, size: (usize, usize), display: (u32, u32), at: [u32; 4]) {
        let (dw, dh) = (f64::from(display.0), f64::from(display.1));
        let cells = (ACROSS, ((ACROSS as f64 * dh / dw).round() as usize).max(1));
        let (columns, rows) = spans(size, display, at, cells);
        (self.columns, self.rows) = (columns, rows);
        if self.cells != cells {
            self.cells = cells;
            let n = cells.0 * cells.1;
            self.colour = vec![[0.0; 3]; n];
            self.scratch = (vec![[0.0; 3]; n], vec![[0.0; 3]; n]);
            self.rgb = vec![0; n * 3];
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
                let empty = glow::PixelUnpackData::Slice(None);
                let (w, h) = (cells.0 as i32, cells.1 as i32);
                gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGB as i32, w, h, 0, glow::RGB, glow::UNSIGNED_BYTE, empty);
            }
        }
        self.eased = false;
        let x = |px: u32| px as f32 / display.0 as f32 * 2.0 - 1.0;
        let y = |px: u32| 1.0 - px as f32 / display.1 as f32 * 2.0;
        let (u, v) = (|px: u32| px as f32 / display.0 as f32, |px: u32| px as f32 / display.1 as f32);
        let mut vertices: Vec<f32> = Vec::new();
        for [l, t, r, b] in bars(display, at) {
            for (px, py) in [(l, t), (r, t), (l, b), (l, b), (r, t), (r, b)] {
                vertices.extend([x(px), y(py), u(px), v(py)]);
            }
        }
        self.vertices = (vertices.len() / 4) as i32;
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            let bytes: Vec<u8> = vertices.iter().flat_map(|f| f.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
        }
    }

    /// Draws the bars from `frame` (RGB565, `width` pixels a row).
    pub fn draw(&mut self, gl: &glow::Context, frame: &[u16], width: usize) {
        if self.vertices == 0 {
            return;
        }
        let (across, down) = self.cells;
        let (cells, spare) = (&mut self.scratch.0, &mut self.scratch.1);
        for (j, &(y0, y1, sy)) in self.rows.iter().enumerate() {
            for (i, &(x0, x1, sx)) in self.columns.iter().enumerate() {
                let (mut sum, mut n) = ([0u32; 3], 0u32);
                for row in (y0..y1).step_by(sy) {
                    for &p in frame[row * width..][x0..x1].iter().step_by(sx) {
                        sum[0] += u32::from(p >> 11);
                        sum[1] += u32::from(p >> 5 & 63);
                        sum[2] += u32::from(p & 31);
                        n += 1;
                    }
                }
                let n = n.max(1) as f32;
                cells[j * across + i] = [sum[0] as f32 / 31.0, sum[1] as f32 / 63.0, sum[2] as f32 / 31.0].map(|c| c / n);
            }
        }
        blur(cells, spare, (across, down));
        let ease = if self.eased { EASE } else { 1.0 };
        self.eased = true;
        for ((shown, cell), rgb) in self.colour.iter_mut().zip(cells.iter()).zip(self.rgb.chunks_mut(3)) {
            let luma = 0.299 * cell[0] + 0.587 * cell[1] + 0.114 * cell[2];
            for c in 0..3 {
                shown[c] += (luma + (cell[c] - luma) * SATURATION - shown[c]) * ease;
                // As casts saturate: 0 to 255.
                rgb[c] = (shown[c] * DIM * 255.0 + 0.5) as u8;
            }
        }
        unsafe {
            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            let (w, h) = (across as i32, down as i32);
            let pixels = glow::PixelUnpackData::Slice(Some(&self.rgb));
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w, h, glow::RGB, glow::UNSIGNED_BYTE, pixels);
            gl.draw_arrays(glow::TRIANGLES, 0, self.vertices);
        }
    }
}

/// The bars around the picture at `at` (left, top, width, height): left and right the whole
/// height, above and below it as wide as it; as left, top, right and bottom, none empty.
fn bars(display: (u32, u32), [left, top, width, height]: [u32; 4]) -> Vec<[u32; 4]> {
    let (right, bottom) = ((left + width).min(display.0), (top + height).min(display.1));
    let (dw, dh) = display;
    let all = [[0, 0, left, dh], [right, 0, dw, dh], [left, 0, right, top], [left, bottom, right, dh]];
    all.into_iter().filter(|[l, t, r, b]| r > l && b > t).collect()
}

/// The frame's pixels each column and row of `cells` averages: the frame covering the display,
/// as the picture's shape has it and centred on the picture, as many of each cell's as a few each
/// way take.
fn spans(size: (usize, usize), display: (u32, u32), at: [u32; 4], cells: (usize, usize)) -> (Vec<Span>, Vec<Span>) {
    let [left, top, width, height] = at.map(f64::from);
    let (fw, fh) = (size.0 as f64, size.1 as f64);
    let (dw, dh) = (f64::from(display.0), f64::from(display.1));
    let shape = width.max(1.0) / height.max(1.0);
    // Screen pixels to a row of the frame, covering the display both ways.
    let k = (dw / (shape * fh)).max(dh / fh);
    let (sw, sh) = (k * shape * fh, k * fh);
    let (x0, y0) = (left + (width - sw) / 2.0, top + (height - sh) / 2.0);
    let span = |n: usize, cells: usize, screen: f64, from: f64, shown: f64, pixels: f64| -> Span {
        let at = |i: usize| ((i as f64 * screen / cells as f64 - from) / shown * pixels).clamp(0.0, pixels);
        let (a, b) = (at(n).floor() as usize, at(n + 1).ceil() as usize);
        let b = b.max(a + 1).min(pixels as usize);
        let a = a.min(b - 1);
        (a, b, ((b - a) / 2).max(1))
    };
    let columns = (0..cells.0).map(|i| span(i, cells.0, dw, x0, sw, fw)).collect();
    let rows = (0..cells.1).map(|j| span(j, cells.1, dh, y0, sh, fh)).collect();
    (columns, rows)
}

/// A box blur of RADIUS, PASSES times across and down, edges held: each line
/// a running sum, a cell in and one out per step, whatever the radius.
fn blur(cells: &mut [[f32; 3]], spare: &mut [[f32; 3]], (across, down): (usize, usize)) {
    for _ in 0..PASSES {
        for j in 0..down {
            blur_line(cells, spare, j * across, 1, across);
        }
        for i in 0..across {
            blur_line(cells, spare, i, across, down);
        }
    }
}

/// One line of `n` cells from `start`, `step` apart; `line` holds it as it was.
fn blur_line(cells: &mut [[f32; 3]], line: &mut [[f32; 3]], start: usize, step: usize, n: usize) {
    for (k, cell) in line[..n].iter_mut().enumerate() {
        *cell = cells[start + k * step];
    }
    let r = RADIUS as isize;
    let at = |i: isize| line[i.clamp(0, n as isize - 1) as usize];
    let mut sum = [0.0f32; 3];
    for k in -r..=r {
        let c = at(k);
        sum = [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]];
    }
    let scale = 1.0 / (2 * RADIUS + 1) as f32;
    for i in 0..n as isize {
        cells[start + i as usize * step] = sum.map(|v| v * scale);
        let (inn, out) = (at(i + r + 1), at(i - r));
        sum = [sum[0] + inn[0] - out[0], sum[1] + inn[1] - out[1], sum[2] + inn[2] - out[2]];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_around_the_picture() {
        // The NES four times on 1080p: both sides the whole height, above and below as wide as it.
        let four = bars((1920, 1080), [411, 92, 1097, 896]);
        assert_eq!(four, vec![[0, 0, 411, 1080], [1508, 0, 1920, 1080], [411, 0, 1508, 92], [411, 988, 1508, 1080]]);
        // The whole height: the sides alone; the whole screen: none.
        assert_eq!(bars((1920, 1080), [299, 0, 1322, 1080]).len(), 2);
        assert!(bars((1920, 1080), [0, 0, 1920, 1080]).is_empty());
    }

    #[test]
    fn the_frame_covers_the_screen_around_the_picture() {
        // The NES at 8:7, four times: 7 screen pixels a row to cover 1920 across, 154 rows of 224
        // seen down, the middle ones.
        let (columns, rows) = spans((240, 224), (1920, 1080), [411, 92, 1097, 896], (48, 27));
        assert_eq!((columns.len(), rows.len()), (48, 27));
        assert_eq!((columns[0].0, columns[47].1), (0, 240), "all across");
        assert!(rows[0].0 >= 34 && rows[26].1 <= 190, "the middle rows: {:?} {:?}", rows[0], rows[26]);
        assert!(columns.windows(2).all(|c| c[1].0 >= c[0].0) && columns.iter().all(|c| c.1 > c.0 && c.2 >= 1));
    }

    #[test]
    fn blur_spreads_and_keeps_the_light() {
        let (across, down) = (20, 14);
        let mut cells = vec![[0.0; 3]; across * down];
        cells[7 * across + 10] = [1.0; 3];
        let mut spare = cells.clone();
        blur(&mut cells, &mut spare, (across, down));
        let total: f32 = cells.iter().map(|c| c[0]).sum();
        assert!((total - 1.0).abs() < 1e-4, "{total}");
        assert!(cells[7 * across + 10][0] < 0.05 && cells[7 * across + 6][0] > 0.0 && cells[3 * across + 10][0] > 0.0);
    }
}
