//! The game's picture on the TV: one RGB565 texture, the size of the
//! console's frame, centred on black, as Settings › Obraz says.
//!
//! Skalowanie (Size) says how large: the whole height (auto), as many whole
//! times its TV lines as fit (whole), or 2 to 6 times if they fit. Proporcje
//! (Aspect) says its shape across: its pixels the shape they had on the TV
//! the console was made for (the NES's 8:7), square, stretched to the
//! screen's width, or a panorama, as wide, its middle the console's shape
//! and its sides taking the stretch.
//!
//! Sharp: each pixel of the frame is one colour on the screen, but where a
//! pixel's edge falls inside a pixel of the screen (a scale that is not
//! whole, as the NES's 8:7 pixels have across), which takes the colours there
//! mixed; at a height that is no whole multiple, the same both ways.
//!
//! Settings › Obraz › Wygląd obrazu (Shader) chooses how each pixel is drawn
//! (see `shaders.rs`): clean, upscale, crt, or lcd; Tło (Background) what is
//! around the picture: black, or the game blurred (`backdrop.rs`).

pub use crate::shaders::Shader;
use glow::HasContext;

/// How large the frame is (Settings › Obraz › Skalowanie, SOLHOST_SCALE):
/// auto (pixel; the old full, smooth and fill too), the whole height; whole,
/// as many whole times its lines as fit; 2x to 6x, that many, fewer when
/// they do not fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Size {
    Auto,
    Whole,
    Times(u32),
}

impl Size {
    pub fn named(word: &str) -> Size {
        match word {
            "whole" => Size::Whole,
            _ => match word.strip_suffix('x').and_then(|n| n.parse().ok()) {
                Some(n @ 1..=8) => Size::Times(n),
                _ => Size::Auto,
            },
        }
    }
}

/// The frame's shape across (Settings › Obraz › Proporcje, SOLHOST_ASPECT):
/// console, its pixels as its TV showed them; square, each as wide as tall;
/// stretch, as wide as the screen (16:9 on a TV); panorama, as wide, the
/// middle as the console's and the sides wider and wider to the edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Aspect {
    Console,
    Square,
    Stretch,
    Panorama,
}

impl Aspect {
    pub fn named(word: &str) -> Aspect {
        match word {
            "square" => Aspect::Square,
            "stretch" => Aspect::Stretch,
            "panorama" => Aspect::Panorama,
            _ => Aspect::Console,
        }
    }
}

/// What is around the frame (Settings › Obraz › Tło, SOLHOST_BACKGROUND):
/// black, or the frame itself covering the screen, blurred and dimmed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Background {
    Black,
    Blur,
}

impl Background {
    pub fn named(word: &str) -> Background {
        if word == "blur" { Background::Blur } else { Background::Black }
    }
}

/// All three: how the frame fills the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub size: Size,
    pub aspect: Aspect,
    pub background: Background,
}

/// A console's frame as the screen takes it: its size; its pixels' width
/// over their height as the TV showed them, and square; and the TV lines it
/// fills (Core::lines).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub size: (usize, usize),
    pub aspect: f64,
    pub square: f64,
    pub lines: usize,
}

fn compile_program(gl: &glow::Context, shader: Shader, smooth: bool) -> Result<(glow::Program, u32), String> {
    let (vs, fs, filter) = shader.sources(smooth);
    Ok((link(gl, vs, fs)?, filter))
}

/// A program of these two shaders, a_pos and a_uv its attributes 0 and 1.
pub(crate) fn link(gl: &glow::Context, vs: &str, fs: &str) -> Result<glow::Program, String> {
    link_made(gl, vs, fs, &mut Vec::new())
}

/// `link`, saying which shader objects it made: they are gone when it returns, whatever came of it. A linked
/// program needs none of them, and each stays on the GPU for good otherwise (two at every change of shader).
fn link_made(gl: &glow::Context, vs: &str, fs: &str, made: &mut Vec<glow::Shader>) -> Result<glow::Program, String> {
    unsafe {
        let program = gl.create_program()?;
        let mut attached = Vec::new();
        let linked = (|| -> Result<(), String> {
            for (kind, source) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
                let s = gl.create_shader(kind)?;
                made.push(s);
                gl.shader_source(s, source);
                gl.compile_shader(s);
                if !gl.get_shader_compile_status(s) {
                    return Err(gl.get_shader_info_log(s));
                }
                gl.attach_shader(program, s);
                attached.push(s);
            }
            gl.bind_attrib_location(program, 0, "a_pos");
            gl.bind_attrib_location(program, 1, "a_uv");
            gl.link_program(program);
            if gl.get_program_link_status(program) { Ok(()) } else { Err(gl.get_program_info_log(program)) }
        })();
        for &s in &attached {
            gl.detach_shader(program, s);
        }
        for &s in made.iter() {
            gl.delete_shader(s);
        }
        match linked {
            Ok(()) => Ok(program),
            Err(e) => {
                gl.delete_program(program);
                Err(e)
            }
        }
    }
}

pub struct Screen {
    program: glow::Program,
    texture: glow::Texture,
    buffer: glow::Buffer,
    size: (usize, usize),
    fit: Fit,
    shader: Shader,
    /// The frame's height is no whole multiple of its rows: Clean mixes
    /// the pixels' edges down too (FS_SMOOTH).
    smooth: bool,
    edges: f64,
    /// The vertices the frame is drawn with: two, top and bottom, at each
    /// of its columns' edges (one column, or a panorama's).
    vertices: i32,
    /// The blurred background, once it has been asked for.
    backdrop: Option<crate::backdrop::Backdrop>,
}

impl Screen {
    /// For a console's frame of `shape` on a display of `display` pixels,
    /// filling it as `fit` says and drawn with `shader`, within the middle
    /// `edges` of it the TV shows.
    pub fn new(
        gl: &glow::Context,
        shape: Shape,
        display: (u32, u32),
        fit: Fit,
        shader: Shader,
        edges: f64,
    ) -> Result<Screen, String> {
        unsafe {
            let (program, filter) = compile_program(gl, shader, false)?;
            gl.use_program(Some(program));

            let texture = gl.create_texture()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (param, value) in [
                (glow::TEXTURE_MIN_FILTER, filter),
                (glow::TEXTURE_MAG_FILTER, filter),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, param, value as i32);
            }
            let buffer = gl.create_buffer()?;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            gl.viewport(0, 0, display.0 as i32, display.1 as i32);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            let size = shape.size;
            let mut screen =
                Screen { program, texture, buffer, size, fit, shader, smooth: false, edges, vertices: 4, backdrop: None };
            screen.reshape(gl, shape, display)?;
            Ok(screen)
        }
    }

    /// The program for `shader`, and the texture's filter with it.
    fn program(&mut self, gl: &glow::Context, shader: Shader, smooth: bool) -> Result<(), String> {
        unsafe {
            let (program, filter) = compile_program(gl, shader, smooth)?;
            gl.delete_program(self.program);
            (self.program, self.shader, self.smooth) = (program, shader, smooth);
            gl.use_program(Some(self.program));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
        }
        Ok(())
    }

    /// Switches to `shader` when resuming from the in-game menu, keeping the
    /// texture and vertex buffer.
    pub fn set_shader(&mut self, gl: &glow::Context, shader: Shader, shape: Shape, display: (u32, u32)) -> Result<(), String> {
        if self.shader == shader {
            return Ok(());
        }
        self.program(gl, shader, self.smooth)?;
        self.reshape(gl, shape, display)
    }

    /// Fills the screen as `fit` says from the next frame (Skalowanie and
    /// Proporcje changed in the in-game menu).
    pub fn set_fit(&mut self, gl: &glow::Context, fit: Fit, shape: Shape, display: (u32, u32)) -> Result<(), String> {
        if self.fit == fit {
            return Ok(());
        }
        self.fit = fit;
        self.reshape(gl, shape, display)
    }

    /// For a frame of another size (a Super Nintendo game's hires or
    /// interlaced mode), or another fit: the texture and where the frame
    /// goes, anew.
    pub fn reshape(&mut self, gl: &glow::Context, shape: Shape, display: (u32, u32)) -> Result<(), String> {
        let size = shape.size;
        self.size = size;
        let at = place_within(shape, display, self.fit, self.edges);
        let (w, h) = (size.0 as f32, size.1 as f32);
        let whole = |k: f32| (k - k.round()).abs() < 1e-3;
        let ky = at.height as f32 / h;
        if self.smooth == whole(ky) {
            self.program(gl, self.shader, !whole(ky))?;
        }
        unsafe {
            gl.use_program(Some(self.program));
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGB as i32,
                size.0 as i32,
                size.1 as i32,
                0,
                glow::RGB,
                glow::UNSIGNED_SHORT_5_6_5,
                glow::PixelUnpackData::Slice(None),
            );

            // x, y, u, v at the top and the bottom of each column's edge.
            let x = |px: f64| (px / f64::from(display.0) * 2.0 - 1.0) as f32;
            let y = |px: u32| 1.0 - px as f32 / display.1 as f32 * 2.0;
            let (top, bottom) = (y(at.top), y(at.top + at.height));
            let columns = columns(at.middle, self.fit.aspect == Aspect::Panorama);
            let mut vertices = Vec::with_capacity(columns.len() * 8);
            for &(u, across) in &columns {
                let px = x(f64::from(at.left) + across * f64::from(at.width));
                vertices.extend([px, top, u as f32, 0.0, px, bottom, u as f32, 1.0]);
            }
            self.vertices = (columns.len() * 2) as i32;
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            let bytes: Vec<u8> = vertices.iter().flat_map(|f| f.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
            let u = |name| gl.get_uniform_location(self.program, name);
            gl.uniform_2_f32(u("u_size").as_ref(), w, h);
            // Across, a panorama's middle's scale: its columns widen from it
            // to the edges, where the pixels' edges mix over a little more.
            let panorama = columns.len() > 2;
            let kx = (f64::from(at.width) * if panorama { at.middle } else { 1.0 }) as f32 / w;
            gl.uniform_2_f32(u("u_scale").as_ref(), kx, ky);
            let mixed = |k: f32| if whole(k) { 0.0 } else { 1.0 };
            gl.uniform_2_f32(u("u_mix").as_ref(), if panorama { 1.0 } else { mixed(kx) }, mixed(ky));
        }
        if self.fit.background == Background::Blur {
            if self.backdrop.is_none() {
                self.backdrop = Some(crate::backdrop::Backdrop::new(gl)?);
            }
            if let Some(backdrop) = &mut self.backdrop {
                backdrop.reshape(gl, size, display, [at.left, at.top, at.width, at.height]);
            }
        }
        Ok(())
    }

    /// The size of frame the texture and the background are made for: the one `draw` takes, whatever the
    /// core says its frame is until the screen is reshaped to it.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// Draws a frame: RGB565, row after row; around it black, or the blurred background. A frame that is
    /// not `size` is not drawn (false), as the GPU and the background would read past its end.
    pub fn draw(&mut self, gl: &glow::Context, frame: &[u16]) -> bool {
        if self.size.0.checked_mul(self.size.1) != Some(frame.len()) {
            return false;
        }
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(frame.as_ptr().cast(), frame.len() * 2) };
        unsafe {
            gl.disable(glow::BLEND);
            gl.active_texture(glow::TEXTURE0);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            if let (Background::Blur, Some(backdrop)) = (self.fit.background, &mut self.backdrop) {
                backdrop.draw(gl, frame, self.size.0);
            }
            gl.use_program(Some(self.program));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 16, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 16, 8);
            for i in 2..5 { gl.disable_vertex_attrib_array(i); }
            gl.bind_texture(glow::TEXTURE_2D, Some(self.texture));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 2);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                self.size.0 as i32,
                self.size.1 as i32,
                glow::RGB,
                glow::UNSIGNED_SHORT_5_6_5,
                glow::PixelUnpackData::Slice(Some(bytes)),
            );
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, self.vertices);
        }
        true
    }
}

/// Where on the display the frame goes, in its pixels: left, top, width and
/// height; and the part of that width its pixels' own shape fills
/// (`middle`, 1 but where it is stretched), which a panorama keeps in the
/// middle.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    middle: f64,
}

/// Its height the display's (auto), a whole multiple of the frame's lines,
/// as many as fit (whole), or that many if they fit (2x to 6x); its
/// width that times the frame's stretched to the pixels' shape, or the
/// display's shape (stretch, panorama; not narrower than the frame's own),
/// centred.
fn place(shape: Shape, display: (u32, u32), fit: Fit) -> Place {
    let (w, h) = (shape.size.0 as f64, shape.size.1 as f64);
    let lines = shape.lines.max(1) as f64;
    let pixel = if fit.aspect == Aspect::Square { shape.square } else { shape.aspect };
    let own = w * pixel / h;
    let (dw, dh) = (f64::from(display.0), f64::from(display.1));
    let across = match fit.aspect {
        Aspect::Stretch | Aspect::Panorama => own.max(dw / dh),
        Aspect::Console | Aspect::Square => own,
    };
    // How many times its lines fit, both ways: fewer than once, smaller.
    let fits = (dh / lines).min(dw / (lines * across));
    let whole = if fits < 1.0 { fits } else { fits.floor() };
    let k = match fit.size {
        Size::Auto => fits,
        Size::Whole => whole,
        Size::Times(n) => whole.min(f64::from(n)),
    };
    let height = ((k * lines).round() as u32).min(display.1);
    let width = ((f64::from(height) * across).round() as u32).min(display.0);
    let (left, top) = (display.0.saturating_sub(width) / 2, display.1.saturating_sub(height) / 2);
    Place { left, top, width, height, middle: own / across }
}

/// place, within the part of the display a TV shows past its overscan:
/// `edges` of its size, centred.
fn place_within(shape: Shape, display: (u32, u32), fit: Fit, edges: f64) -> Place {
    let inner = ((f64::from(display.0) * edges).round() as u32, (f64::from(display.1) * edges).round() as u32);
    let at = place(shape, inner, fit);
    Place { left: at.left + (display.0 - inner.0) / 2, top: at.top + (display.1 - inner.1) / 2, ..at }
}

/// The frame's columns, each a part across it (u) and where its edge falls
/// across its place (x), both 0 to 1: one column, straight; or a panorama's
/// 24, the middle `middle` as wide as the frame's own shape has it and the
/// rest wider toward the edges: from the middle (s, −1 to 1),
/// x = s (m + (1 − m) s²), whose slope is m in the middle and 3 − 2m at
/// the edges (twice the middle's from 4:3 to 16:9).
fn columns(middle: f64, panorama: bool) -> Vec<(f64, f64)> {
    let m = middle.clamp(0.0, 1.0);
    let n = if panorama && m < 0.999 { 24 } else { 1 };
    (0..=n)
        .map(|i| {
            let u = f64::from(i) / f64::from(n);
            let s = 2.0 * u - 1.0;
            (u, (s * (m + (1.0 - m) * s * s) + 1.0) / 2.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of `size`, its pixels `aspect` wide (and `square` so), filling `lines` TV lines.
    fn shape(size: (usize, usize), aspect: f64, square: f64, lines: usize) -> Shape {
        Shape { size, aspect, square, lines }
    }

    const NES: Shape = Shape { size: (240, 224), aspect: 8.0 / 7.0, square: 1.0, lines: 224 };
    const GB: Shape = Shape { size: (160, 144), aspect: 1.0, square: 1.0, lines: 144 };
    const GBA: Shape = Shape { size: (240, 160), aspect: 1.0, square: 1.0, lines: 160 };
    const PSP: Shape = Shape { size: (480, 272), aspect: 1.0, square: 1.0, lines: 272 };
    const HD: (u32, u32) = (1920, 1080);

    fn fit(size: Size, aspect: Aspect) -> Fit {
        Fit { size, aspect, background: Background::Black }
    }

    /// Left, top, width and height.
    fn rect(at: Place) -> (u32, u32, u32, u32) {
        (at.left, at.top, at.width, at.height)
    }

    #[test]
    fn frames_on_a_1080p_display() {
        let whole = fit(Size::Whole, Aspect::Console);
        // NES without its overscan, 8:7 pixels: four times as tall.
        assert_eq!(rect(place(NES, HD, whole)), (411, 92, 1097, 896));
        // The Game Boy and the GBA: square pixels, a whole multiple.
        assert_eq!(rect(place(GB, HD, whole)), (400, 36, 1120, 1008));
        assert_eq!(rect(place(GBA, HD, whole)), (240, 60, 1440, 960));
        // The Super Nintendo: 8:7 at 256 across; hires and interlaced the same shape.
        assert_eq!(rect(place(shape((256, 224), 8.0 / 7.0, 1.0, 224), HD, whole)), (375, 92, 1170, 896));
        assert_eq!(rect(place(shape((512, 224), 4.0 / 7.0, 0.5, 224), HD, whole)), (375, 92, 1170, 896));
        assert_eq!(rect(place(shape((512, 448), 8.0 / 7.0, 1.0, 224), HD, whole)), (375, 92, 1170, 896));
        // Auto: the whole height, the NES's 8:7 near 4:3, the GBA's 3:2 to the sides, the
        // PlayStation's 4:3 (320x240 at 4:3 shape).
        let full = fit(Size::Auto, Aspect::Console);
        assert_eq!(rect(place(NES, HD, full)), (299, 0, 1322, 1080));
        assert_eq!(rect(place(GBA, HD, full)), (150, 0, 1620, 1080));
        let ps1 = shape((320, 240), 1.0, 1.0, 240);
        assert_eq!(rect(place(ps1, HD, full)), (240, 0, 1440, 1080));
        assert_eq!(rect(place(ps1, (1280, 720), full)), (160, 0, 960, 720));
        // The PSP's 480x272, near 16:9: three times, the width before the height.
        assert_eq!(rect(place(PSP, HD, whole)), (240, 132, 1440, 816));
    }

    #[test]
    fn frames_within_the_tvs_edges() {
        // At 90 %, the NES still four times as tall, as without the edges.
        let (whole, full) = (fit(Size::Whole, Aspect::Console), fit(Size::Auto, Aspect::Console));
        assert_eq!(rect(place_within(NES, HD, whole, 0.9)), (411, 92, 1097, 896));
        // Full, the 972 lines of the 1080 the TV shows, 54 from the top.
        assert_eq!(rect(place_within(NES, HD, full, 0.9)), (365, 54, 1190, 972));
        assert_eq!(rect(place_within(NES, HD, full, 1.0)), (299, 0, 1322, 1080));
    }

    #[test]
    fn whole_multiples_as_chosen_where_they_fit() {
        let times = |n| fit(Size::Times(n), Aspect::Console);
        assert_eq!(rect(place(NES, HD, times(2))), (685, 316, 549, 448));
        assert_eq!(rect(place(NES, HD, times(3))), (548, 204, 823, 672));
        // Six do not fit 1080 lines: as many as do, four.
        assert_eq!(place(NES, HD, times(6)), place(NES, HD, fit(Size::Whole, Aspect::Console)));
        // On the handheld's 720 lines, three.
        assert_eq!(rect(place(NES, (1280, 720), times(4))), (228, 24, 823, 672));
        // A Super Nintendo game going interlaced keeps its three times 224 lines.
        let snes = shape((256, 224), 8.0 / 7.0, 1.0, 224);
        let interlaced = shape((512, 448), 8.0 / 7.0, 1.0, 224);
        assert_eq!(place(snes, HD, times(3)), place(interlaced, HD, times(3)));
        // A frame taller than the display, smaller rather than cut.
        assert_eq!(rect(place(shape((256, 384), 1.0, 1.0, 384), (640, 360), times(2))), (200, 0, 240, 360));
    }

    #[test]
    fn square_pixels_and_the_screens_width() {
        let whole = |aspect| fit(Size::Whole, aspect);
        // The NES's 240 across square, narrower than at 8:7; the SNES's hires as its 256.
        assert_eq!(rect(place(NES, HD, whole(Aspect::Square))), (480, 92, 960, 896));
        let hires = shape((512, 224), 4.0 / 7.0, 0.5, 224);
        assert_eq!(rect(place(hires, HD, whole(Aspect::Square))), (448, 92, 1024, 896));
        // Stretched: 16:9 at four times; the whole screen when full.
        assert_eq!(rect(place(NES, HD, whole(Aspect::Stretch))), (163, 92, 1593, 896));
        assert_eq!(rect(place(NES, HD, fit(Size::Auto, Aspect::Stretch))), (0, 0, 1920, 1080));
        assert_eq!(rect(place(GBA, HD, fit(Size::Auto, Aspect::Panorama))), (0, 0, 1920, 1080));
        // Never narrower than the frame's own: the PSP on a 4:3 screen as it is.
        let psp = place(PSP, (640, 480), whole(Aspect::Stretch));
        assert_eq!((rect(psp), psp.middle), ((80, 104, 480, 272), 1.0));
        // The middle a panorama keeps: the NES's 8:7 of the 16:9.
        let middle = place(NES, HD, fit(Size::Auto, Aspect::Panorama)).middle;
        assert!((middle - 240.0 * 8.0 / 7.0 / 224.0 / (16.0 / 9.0)).abs() < 1e-3, "{middle}");
    }

    #[test]
    fn a_panoramas_columns_widen_from_the_middle() {
        assert_eq!(columns(1.0, true), vec![(0.0, 0.0), (1.0, 1.0)]);
        assert_eq!(columns(0.75, false), vec![(0.0, 0.0), (1.0, 1.0)]);
        let m = 0.75;
        let cols = columns(m, true);
        assert_eq!((cols.len(), cols[0], cols[24]), (25, (0.0, 0.0), (1.0, 1.0)));
        let wide: Vec<f64> = cols.windows(2).map(|c| (c[1].1 - c[0].1) / (c[1].0 - c[0].0)).collect();
        assert!(wide.windows(2).take(11).all(|w| w[1] < w[0]), "narrower to the middle: {wide:?}");
        assert!((wide[11] - m).abs() < 0.01 && (wide[12] - m).abs() < 0.01, "the middle as the frame's own: {wide:?}");
        // Symmetric, and at the edges near 3 - 2m, twice the middle from 4:3 to 16:9.
        assert!((wide[0] - wide[23]).abs() < 1e-9);
        assert!((wide[0] - (3.0 - 2.0 * m)).abs() < 0.13, "{}", wide[0]);
    }

    /// An NES frame drawn on a PC's GPU (Mesa's surfaceless EGL) and read
    /// back: 8:7 pixels, each one colour but for a mixed screen pixel where
    /// two meet across, none down, black around them.
    #[test]
    fn nes_pixels_sharp_at_8_to_7() {
        let Ok(egl) = solui::gl::Egl::surfaceless() else {
            eprintln!("skipped: no surfaceless EGL");
            return;
        };
        let gl = egl.glow();
        let (w, h) = (1920, 1080);
        let mut pixels = vec![0u8; w * h * 4];
        unsafe {
            let texture = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let rgba = glow::RGBA;
            let empty = glow::PixelUnpackData::Slice(None);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, rgba as i32, w as i32, h as i32, 0, rgba, glow::UNSIGNED_BYTE, empty);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let whole = fit(Size::Whole, Aspect::Console);
            let mut screen = Screen::new(&gl, NES, (w as u32, h as u32), whole, Shader::Clean, 1.0).unwrap();
            // Red and green columns, with blue on the odd rows.
            let frame: Vec<u16> = (0..224)
                .flat_map(|y| (0..240).map(move |x| [0xf800, 0x07e0][x % 2] | if y % 2 == 1 { 0x001f } else { 0 }))
                .collect();
            screen.draw(&gl, &frame);
            let out = glow::PixelPackData::Slice(Some(&mut pixels));
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, out);
        }
        // From the top left, as the frame's rows go (GL reads from the bottom).
        let at = |x: usize, y: usize| {
            let i = ((h - 1 - y) * w + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        for (x, y) in [(410, 500), (1508, 500), (800, 91), (800, 988)] {
            assert_eq!(at(x, y), [0, 0, 0], "outside the frame at {x}, {y}");
        }
        for y in 92..988 {
            let blue = if (y - 92) / 4 % 2 == 1 { 255 } else { 0 };
            let (mut columns, mut last, mut mixed, mut run) = (0, None, 0, 0);
            for x in 411..1508 {
                let p = at(x, y);
                assert_eq!(p, at(x, 92 + (y - 92) / 4 * 4), "rows of a pixel differ at {x}, {y}");
                // A 256th of the next pixel's colour, mixed in or not.
                let near = |c: [u8; 3]| p.iter().zip(c).all(|(&a, b)| a.abs_diff(b) <= 1);
                if let Some(c) = [[255, 0, blue], [0, 255, blue]].into_iter().find(|&c| near(c)) {
                    if last != Some(c) {
                        assert!(columns == 0 || (2..=5).contains(&run), "a pixel {run} wide at {x}, {y}");
                        (columns, last, run) = (columns + 1, Some(c), 0);
                    }
                    run += 1;
                    mixed = 0;
                } else {
                    // One where two pixels meet, two when the edge falls
                    // right between them.
                    mixed += 1;
                    assert!(mixed <= 2 && x != 411 && x != 1507, "mixed colour {p:?} at {x}, {y}");
                }
            }
            assert_eq!(columns, 240, "line {y}");
        }
    }

    /// An NES frame as a full-height panorama on a PC's GPU: the whole 16:9
    /// width, all 240 columns, those in the middle 8:7 wide (near 5.5 screen
    /// pixels at 1080 lines) and those at the edges over twice that.
    #[test]
    fn nes_panorama_fills_16_to_9_with_its_middle_true() {
        let Ok(egl) = solui::gl::Egl::surfaceless() else {
            eprintln!("skipped: no surfaceless EGL");
            return;
        };
        let gl = egl.glow();
        let (w, h) = (1920, 1080);
        let mut pixels = vec![0u8; w * h * 4];
        unsafe {
            let texture = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let rgba = glow::RGBA;
            let empty = glow::PixelUnpackData::Slice(None);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, rgba as i32, w as i32, h as i32, 0, rgba, glow::UNSIGNED_BYTE, empty);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let panorama = fit(Size::Auto, Aspect::Panorama);
            let mut screen = Screen::new(&gl, NES, (w as u32, h as u32), panorama, Shader::Clean, 1.0).unwrap();
            let frame: Vec<u16> = (0..224).flat_map(|_| (0..240).map(|x| [0xf800, 0x07e0][x % 2])).collect();
            screen.draw(&gl, &frame);
            let out = glow::PixelPackData::Slice(Some(&mut pixels));
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, out);
        }
        // The middle row, each screen pixel red or green as it is more of.
        let row = &pixels[540 * w * 4..541 * w * 4];
        let red: Vec<bool> = row.chunks(4).map(|p| p[0] > p[1]).collect();
        assert!(row.chunks(4).all(|p| p[0] as u32 + p[1] as u32 >= 200), "no black across the 16:9 width");
        let mut runs = vec![1usize];
        for x in 1..w {
            if red[x] == red[x - 1] { *runs.last_mut().unwrap() += 1 } else { runs.push(1) }
        }
        assert_eq!(runs.len(), 240, "every column: {runs:?}");
        let mean = |r: &[usize]| r.iter().sum::<usize>() as f64 / r.len() as f64;
        let (middle, edge) = (mean(&runs[115..125]), mean(&runs[1..6]));
        assert!((5.0..6.0).contains(&middle), "the middle at 8:7: {middle}");
        assert!(edge > 2.0 * middle, "the edges wider: {edge} against {middle}");
    }

    /// The blurred background around an NES frame four times on a PC's GPU:
    /// its left half red and right half blue, the bars take them dimmed, the
    /// one above mixing both in the middle, and the picture is as it was.
    #[test]
    fn a_blurred_background_takes_the_games_colours() {
        let Ok(egl) = solui::gl::Egl::surfaceless() else {
            eprintln!("skipped: no surfaceless EGL");
            return;
        };
        let gl = egl.glow();
        let (w, h) = (1920, 1080);
        let mut pixels = vec![0u8; w * h * 4];
        unsafe {
            let texture = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let rgba = glow::RGBA;
            let empty = glow::PixelUnpackData::Slice(None);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, rgba as i32, w as i32, h as i32, 0, rgba, glow::UNSIGNED_BYTE, empty);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
            let blur = Fit { background: Background::Blur, ..fit(Size::Whole, Aspect::Console) };
            let mut screen = Screen::new(&gl, NES, (w as u32, h as u32), blur, Shader::Clean, 1.0).unwrap();
            let half = |x| if x < 120 { 0xf800 } else { 0x001f };
            let frame: Vec<u16> = (0..224).flat_map(|_| (0..240).map(half)).collect();
            screen.draw(&gl, &frame);
            let out = glow::PixelPackData::Slice(Some(&mut pixels));
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, out);
        }
        let at = |x: usize, y: usize| {
            let i = ((h - 1 - y) * w + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        let [r, g, b] = at(100, 540);
        assert!((70..120).contains(&r) && g < 40 && b < 40, "left bar dim red: {r} {g} {b}");
        let [r, g, b] = at(1820, 540);
        assert!((70..120).contains(&b) && r < 40 && g < 40, "right bar dim blue: {r} {g} {b}");
        let [r, _, b] = at(960, 40);
        assert!(r > 15 && b > 15, "above, both mixed: {r} {b}");
        assert_eq!((at(600, 540), at(1300, 540)), ([255, 0, 0], [0, 0, 255]), "the picture as it was");
    }

    /// A program's two shader objects are deleted once it is linked, and the ones of a program that did not
    /// compile or link too, with the program: a change of shader in the menu left two on the GPU each time.
    #[test]
    fn linking_leaves_no_shader_objects_behind() {
        let Ok(egl) = solui::gl::Egl::surfaceless() else {
            eprintln!("skipped: no surfaceless EGL");
            return;
        };
        let gl = egl.glow();
        let (vs, fs, _) = Shader::Clean.sources(false);
        let mut made = Vec::new();
        let program = link_made(&gl, vs, fs, &mut made).unwrap();
        assert_eq!(made.len(), 2);
        unsafe {
            assert!(gl.is_program(program) && gl.get_program_link_status(program));
            for &shader in &made {
                assert!(!gl.is_shader(shader), "a shader object of a linked program is kept");
            }
            gl.delete_program(program);
        }
        // A fragment shader that does not compile: the error is its log, the vertex shader and the half-made
        // program are gone.
        let mut made = Vec::new();
        let error = link_made(&gl, vs, "void main() { nonsense }", &mut made).unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(made.len(), 2);
        unsafe {
            for &shader in &made {
                assert!(!gl.is_shader(shader), "a shader object of a program that did not build is kept");
            }
        }
    }

    /// A game started again after a change of look: the screen is shaped for the size its new core gave before the
    /// first frame (a PlayStation game's 320×240), the first frame is another (256×240), and drawing it, with the
    /// blurred background, would have read past its end. The screen says its own size, which is what the host
    /// compares the core's with, and refuses a frame that is not that size.
    #[test]
    fn a_frame_of_another_size_than_the_screens_is_not_drawn() {
        let Ok(egl) = solui::gl::Egl::surfaceless() else {
            eprintln!("skipped: no surfaceless EGL");
            return;
        };
        let gl = egl.glow();
        let (w, h) = (1920, 1080);
        unsafe {
            let texture = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let empty = glow::PixelUnpackData::Slice(None);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA as i32, w, h, 0, glow::RGBA, glow::UNSIGNED_BYTE, empty);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);
        }
        let blur = Fit { background: Background::Blur, ..fit(Size::Auto, Aspect::Console) };
        let ps1 = |width| shape((width, 240), 1.0, 1.0, 240);
        let mut screen = Screen::new(&gl, ps1(256), (w as u32, h as u32), blur, Shader::Clean, 1.0).unwrap();
        assert_eq!(screen.size(), (256, 240));
        assert!(screen.draw(&gl, &vec![0xf800; 256 * 240]));
        // The look changes and the game starts again: the adapter says 320 across until its first frame.
        screen.set_shader(&gl, Shader::Crt, ps1(320), (w as u32, h as u32)).unwrap();
        assert_eq!(screen.size(), (320, 240));
        assert!(!screen.draw(&gl, &vec![0xf800; 256 * 240]), "256 across into a screen of 320");
        assert!(!screen.draw(&gl, &[]));
        assert!(!screen.draw(&gl, &vec![0xf800; 321 * 240]));
        // The screen reshaped to the frame's size, as the host does when they differ, takes it.
        screen.reshape(&gl, ps1(256), (w as u32, h as u32)).unwrap();
        assert!(screen.draw(&gl, &vec![0xf800; 256 * 240]));
    }

    /// All four custom shaders on a 4×4 frame scaled 4× to 16×16:
    /// - Upscale bevels 45° diagonal staircase corners while keeping pixel
    ///   centres and 1px checkerboards intact;
    /// - CRT darkens scanline gaps between rows and blooms brighter pixels;
    /// - LCD darkens the 1-screen-pixel inter-cell border on both axes;
    /// - set_shader switches between them live without recreating Screen.
    #[test]
    fn custom_shaders_and_live_switching() {
        let Ok(egl) = solui::gl::Egl::surfaceless() else {
            eprintln!("skipped: no surfaceless EGL");
            return;
        };
        let gl = egl.glow();
        let (w, h) = (16, 16);
        let mut pixels = vec![0u8; w * h * 4];
        unsafe {
            let texture = gl.create_texture().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            let rgba = glow::RGBA;
            let empty = glow::PixelUnpackData::Slice(None);
            gl.tex_image_2d(glow::TEXTURE_2D, 0, rgba as i32, w as i32, h as i32, 0, rgba, glow::UNSIGNED_BYTE, empty);
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);

            // 4×4 frame where the upper-left triangle (x + y <= 2) is white
            // (0xffff) and the lower-right is black (0x0000): texel (1, 2) is
            // black with white N (1, 1) and W (0, 2) and black S (1, 3) and
            // E (2, 2) — a 45° staircase corner in its top-left quadrant.
            let mut frame = [0u16; 16];
            for y in 0..4 {
                for x in 0..4 {
                    if x + y <= 2 {
                        frame[y * 4 + x] = 0xffff;
                    }
                }
            }

            let four = shape((4, 4), 1.0, 1.0, 4);
            let whole = fit(Size::Whole, Aspect::Console);
            let mut screen = Screen::new(&gl, four, (w as u32, h as u32), whole, Shader::Upscale, 1.0).unwrap();
            screen.draw(&gl, &frame);
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
            let luma = |px: &[u8], x: usize, y: usize| px[((h - 1 - y) * w + x) * 4];
            // Texel (1, 2) occupies screen pixels x: 4..8, y: 8..12.
            // Its top-left corner screen pixel (4, 8) is bevelled to white
            // while its bottom-right inner pixel (6, 10) remains black.
            assert!(luma(&pixels, 4, 8) >= 240, "upscale diagonal corner should be reconstructed: {}", luma(&pixels, 4, 8));
            assert_eq!(luma(&pixels, 6, 10), 0, "upscale inner pixel should stay black");

            // 1px checkerboard must not be blurred by Upscale (N == S and W == E).
            let checker: [u16; 16] = std::array::from_fn(|i| if (i / 4 + i % 4) % 2 == 0 { 0xffff } else { 0x0000 });
            screen.draw(&gl, &checker);
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
            assert_eq!(luma(&pixels, 4, 8), 0, "checkerboard corner at black texel (1, 2) must stay black");
            assert_eq!(luma(&pixels, 8, 8), 255, "checkerboard corner at white texel (2, 2) must stay white");

            // Live switch to CRT: on a uniform mid-grey frame, scanline gap rows
            // (y % 4 == 0 or 3) are darker than scanline centres (y % 4 == 1 or 2).
            let grey = [0x8410u16; 16];
            screen.set_shader(&gl, Shader::Crt, four, (w as u32, h as u32)).unwrap();
            screen.draw(&gl, &grey);
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
            assert!(luma(&pixels, 5, 8) < luma(&pixels, 5, 9), "CRT scanline edge should be darker than centre");

            // Live switch to LCD: on a uniform white frame, the cell border
            // (x = 4 or y = 8) is darker than the cell interior (x = 5, y = 9).
            let white = [0xffffu16; 16];
            screen.set_shader(&gl, Shader::Lcd, four, (w as u32, h as u32)).unwrap();
            screen.draw(&gl, &white);
            gl.read_pixels(0, 0, w as i32, h as i32, rgba, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixels)));
            let g = |x: usize, y: usize| pixels[((h - 1 - y) * w + x) * 4 + 1];
            assert!(g(4, 9) < g(5, 9), "LCD vertical cell border should be darker than interior");
            assert!(g(5, 8) < g(5, 9), "LCD horizontal cell border should be darker than interior");
            assert_eq!(g(5, 9), 255, "LCD cell interior green channel should be full brightness");
        }
    }
}
