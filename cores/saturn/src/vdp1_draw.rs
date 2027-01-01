//! VDP1's drawing: the command list in VRAM executed into the drawing frame buffer.
//!
//! A command is 16 words: control (the end flag, the jump and the command), link, draw mode, colour, the source
//! address and size of the texture, four vertices, and the address of a Gouraud table. The commands draw sprites
//! (unscaled, scaled or distorted onto any quadrilateral), filled quadrilaterals, outlines and lines, and set the
//! clipping windows and the local origin.
//!
//! A quadrilateral is drawn the way the chip does it: it walks the two side edges A-D and B-C together, and between
//! each pair of points draws a line, taking the texture a row at a time.
use crate::vdp1::Vdp1;

const MAX_COMMANDS: usize = 20_000;

/// Colour modes of a texture.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cm {
    Bank16,
    Lookup16,
    Bank64,
    Bank128,
    Bank256,
    Rgb,
}

struct Cmd {
    ctrl: u16,
    pmod: u16,
    colr: u16,
    srca: u32,
    size: u16,
    x: [i32; 4],
    y: [i32; 4],
    grda: u32,
}

impl Cmd {
    fn word(vram: &[u8], at: usize) -> u16 {
        u16::from_be_bytes([vram[at & 0x7ffff], vram[(at + 1) & 0x7ffff]])
    }

    fn read(vram: &[u8], base: usize) -> Cmd {
        let w = |i: usize| Self::word(vram, base + 2 * i);
        let s = |i: usize| i32::from(w(i) as i16);
        Cmd {
            ctrl: w(0),
            pmod: w(2),
            colr: w(3),
            srca: u32::from(w(4)) * 8,
            size: w(5),
            x: [s(6), s(8), s(10), s(12)],
            y: [s(7), s(9), s(11), s(13)],
            grda: u32::from(w(14)) * 8,
        }
    }

    fn cm(&self) -> Cm {
        match (self.pmod >> 3) & 7 {
            0 => Cm::Bank16,
            1 => Cm::Lookup16,
            2 => Cm::Bank64,
            3 => Cm::Bank128,
            4 => Cm::Bank256,
            _ => Cm::Rgb,
        }
    }

    fn width(&self) -> i32 {
        i32::from((self.size >> 8) & 0x3f) * 8
    }

    fn height(&self) -> i32 {
        i32::from(self.size & 0xff)
    }
}

/// The drawing state the commands carry along.
struct Pen {
    sys_clip: (i32, i32),
    user_clip: ((i32, i32), (i32, i32)),
    origin: (i32, i32),
    pixels: u32,
    eight_bit: bool,
}

#[derive(Clone, Copy)]
struct Gouraud {
    /// The four vertex colours as (r, g, b) in 0..32.
    c: [[i32; 3]; 4],
}

/// Runs the command list from the first command and returns the cycles the drawing takes.
pub fn draw(v: &mut Vdp1) -> u32 {
    let mut pen = Pen {
        sys_clip: (v.sys_clip[0], v.sys_clip[1]),
        user_clip: ((v.user_clip[0], v.user_clip[1]), (v.user_clip[2], v.user_clip[3])),
        origin: (v.origin[0], v.origin[1]),
        pixels: 0,
        eight_bit: v.pixels_8bit(),
    };
    let mut addr = 0usize;
    let mut ret: Option<usize> = None;
    let mut commands = 0u32;
    for _ in 0..MAX_COMMANDS {
        let cmd = Cmd::read(&v.vram[..], addr);
        v.copr = (addr >> 3) as u16;
        commands += 1;
        if cmd.ctrl & 0x8000 != 0 {
            break;
        }
        if cmd.ctrl & 0x4000 == 0 {
            execute(v, &cmd, &mut pen);
        }
        let link = Cmd::word(&v.vram[..], addr + 2) as usize * 8;
        match (cmd.ctrl >> 12) & 3 {
            0 => addr += 32,
            1 => addr = link,
            2 => {
                ret = Some(addr + 32);
                addr = link;
            }
            _ => addr = ret.take().unwrap_or(addr + 32),
        }
        if addr >= 0x8_0000 {
            break;
        }
    }
    v.lopr = v.copr;
    v.sys_clip = [pen.sys_clip.0, pen.sys_clip.1];
    v.user_clip = [pen.user_clip.0 .0, pen.user_clip.0 .1, pen.user_clip.1 .0, pen.user_clip.1 .1];
    v.origin = [pen.origin.0, pen.origin.1];
    // About two CPU cycles a pixel and a few dozen for each command.
    pen.pixels * 2 + commands * 40
}

fn execute(v: &mut Vdp1, c: &Cmd, pen: &mut Pen) {
    match c.ctrl & 0xf {
        0 => sprite(v, c, pen, false),
        1 => sprite(v, c, pen, true),
        2 => distorted(v, c, pen),
        4 => polygon(v, c, pen),
        5 => polyline(v, c, pen),
        6 => {
            let g = gouraud(v, c);
            line_color(v, pen, c, (c.x[0], c.y[0]), (c.x[1], c.y[1]), c.colr, g.map(|g| (g.c[0], g.c[1])));
        }
        8 => pen.user_clip = ((c.x[0], c.y[0]), (c.x[2], c.y[2])),
        9 => pen.sys_clip = (c.x[2], c.y[2]),
        10 => pen.origin = (c.x[0], c.y[0]),
        _ => {}
    }
}

fn gouraud(v: &Vdp1, c: &Cmd) -> Option<Gouraud> {
    if c.pmod & 4 == 0 {
        return None;
    }
    let mut g = Gouraud { c: [[16; 3]; 4] };
    for i in 0..4 {
        let w = Cmd::word(&v.vram[..], c.grda as usize + 2 * i);
        g.c[i] = [i32::from(w & 31), i32::from(w >> 5 & 31), i32::from(w >> 10 & 31)];
    }
    Some(g)
}

// ---- the frame buffer ------------------------------------------------------------------------------------------

/// Writes a pixel if the clipping windows let it through, with the draw mode's colour calculation.
fn plot(v: &mut Vdp1, pen: &mut Pen, c: &Cmd, x: i32, y: i32, color: u16, gour: Option<[i32; 3]>) {
    let (x, y) = (x + pen.origin.0, y + pen.origin.1);
    if x < 0 || y < 0 || x > pen.sys_clip.0 || y > pen.sys_clip.1 {
        return;
    }
    match (c.pmod >> 9) & 3 {
        2 => {
            let (a, b) = pen.user_clip;
            if x < a.0 || x > b.0 || y < a.1 || y > b.1 {
                return;
            }
        }
        3 => {
            let (a, b) = pen.user_clip;
            if x >= a.0 && x <= b.0 && y >= a.1 && y <= b.1 {
                return;
            }
        }
        _ => {}
    }
    if c.pmod & 0x100 != 0 && (x + y) & 1 != 0 {
        return; // mesh
    }
    if pen.eight_bit {
        if x >= 1024 || y >= 256 {
            return;
        }
        v.fb[v.draw_fb][y as usize * 1024 + x as usize] = color as u8;
        pen.pixels += 1;
        return;
    }
    if x >= 512 || y >= 256 {
        return;
    }
    let at = (y as usize * 512 + x as usize) * 2;
    let old = u16::from_be_bytes([v.fb[v.draw_fb][at], v.fb[v.draw_fb][at + 1]]);
    let mut px = color;
    let mode = c.pmod & 7;
    let rgb = px & 0x8000 != 0;
    // Gouraud only acts on direct colours.
    if let Some(g) = gour.filter(|_| mode & 4 != 0 && rgb) {
        let ch = |shift: u32, i: usize| ((i32::from(px >> shift & 31) + g[i] - 16).clamp(0, 31)) as u16;
        px = 0x8000 | ch(10, 2) << 10 | ch(5, 1) << 5 | ch(0, 0);
    }
    match mode & 3 {
        // half luminance
        2 if rgb => px = 0x8000 | (px >> 1 & 0x3def),
        // half transparent against an existing direct colour
        3 if rgb && old & 0x8000 != 0 => {
            let avg = |s: u16, d: u16| ((s + d) >> 1) & 31;
            px = 0x8000
                | avg(px >> 10 & 31, old >> 10 & 31) << 10
                | avg(px >> 5 & 31, old >> 5 & 31) << 5
                | avg(px & 31, old & 31);
        }
        // shadow: the pixel under it is darkened and the sprite's own colour is not drawn
        1 => {
            if old & 0x8000 != 0 {
                px = 0x8000 | (old >> 1 & 0x3def);
            } else {
                return;
            }
        }
        _ => {}
    }
    if c.pmod & 0x8000 != 0 {
        px |= 0x8000; // MSB on
    }
    v.fb[v.draw_fb][at..at + 2].copy_from_slice(&px.to_be_bytes());
    pen.pixels += 1;
}

// ---- lines -----------------------------------------------------------------------------------------------------

fn steps(a: (i32, i32), b: (i32, i32)) -> i32 {
    (b.0 - a.0).abs().max((b.1 - a.1).abs())
}

fn lerp(a: i32, b: i32, i: i32, n: i32) -> i32 {
    if n == 0 { a } else { a + ((b - a) * i * 2 + if b >= a { n } else { -n }) / (2 * n) }
}

fn lerp3(a: [i32; 3], b: [i32; 3], i: i32, n: i32) -> [i32; 3] {
    [lerp(a[0], b[0], i, n), lerp(a[1], b[1], i, n), lerp(a[2], b[2], i, n)]
}

fn line_color(v: &mut Vdp1, pen: &mut Pen, c: &Cmd, a: (i32, i32), b: (i32, i32), color: u16, g: Option<([i32; 3], [i32; 3])>) {
    let n = steps(a, b);
    for i in 0..=n {
        let p = (lerp(a.0, b.0, i, n), lerp(a.1, b.1, i, n));
        let gc = g.map(|(ga, gb)| lerp3(ga, gb, i, n));
        plot(v, pen, c, p.0, p.1, color, gc);
    }
}

fn polygon(v: &mut Vdp1, c: &Cmd, pen: &mut Pen) {
    let g = gouraud(v, c);
    fill_quad(v, pen, c, g, |_, _| Some(c.colr));
}

fn polyline(v: &mut Vdp1, c: &Cmd, pen: &mut Pen) {
    let g = gouraud(v, c);
    for (i, j) in [(0, 1), (1, 2), (2, 3), (3, 0)] {
        line_color(v, pen, c, (c.x[i], c.y[i]), (c.x[j], c.y[j]), c.colr, g.map(|g| (g.c[i], g.c[j])));
    }
}

// ---- quadrilaterals ---------------------------------------------------------------------------------------------

/// Walks the quadrilateral A B C D (A-B along the top, A-D down the left) and plots each point with whatever
/// `sample(column fraction, row fraction)` returns, where the fractions are in 1/65536 of the texture's size.
fn fill_quad(
    v: &mut Vdp1,
    pen: &mut Pen,
    c: &Cmd,
    g: Option<Gouraud>,
    mut sample: impl FnMut(i32, i32) -> Option<u16>,
) {
    let a = (c.x[0], c.y[0]);
    let b = (c.x[1], c.y[1]);
    let cc = (c.x[2], c.y[2]);
    let d = (c.x[3], c.y[3]);
    let n = steps(a, d).max(steps(b, cc));
    for i in 0..=n {
        let left = (lerp(a.0, d.0, i, n), lerp(a.1, d.1, i, n));
        let right = (lerp(b.0, cc.0, i, n), lerp(b.1, cc.1, i, n));
        let row = if n == 0 { 0 } else { (i * 65536) / (n + 1) };
        let gl = g.map(|g| lerp3(g.c[0], g.c[3], i, n));
        let gr = g.map(|g| lerp3(g.c[1], g.c[2], i, n));
        let m = steps(left, right);
        for j in 0..=m {
            let p = (lerp(left.0, right.0, j, m), lerp(left.1, right.1, j, m));
            let col = if m == 0 { 0 } else { (j * 65536) / (m + 1) };
            let gc = match (gl, gr) {
                (Some(l), Some(r)) => Some(lerp3(l, r, j, m)),
                _ => None,
            };
            if let Some(color) = sample(col, row) {
                plot(v, pen, c, p.0, p.1, color, gc);
            }
        }
    }
}

// ---- textures --------------------------------------------------------------------------------------------------

/// The pixel (u, v) of the command's texture as the colour to plot, or `None` where it is transparent; the `bool`
/// tells that it was an end code.
fn texel(v: &Vdp1, c: &Cmd, u: i32, vv: i32) -> (Option<u16>, bool) {
    let w = c.width();
    let ecd = c.pmod & 0x80 != 0; // end code disable
    let spd = c.pmod & 0x40 != 0; // transparent pixel disable
    let base = c.srca as usize;
    let vram = &v.vram[..];
    let byte = |at: usize| vram[at & 0x7ffff];
    match c.cm() {
        Cm::Bank16 | Cm::Lookup16 => {
            let off = (vv * w + u) as usize;
            let b = byte(base + off / 2);
            let n = if off & 1 == 0 { b >> 4 } else { b & 15 };
            if n == 0xf && !ecd {
                return (None, true);
            }
            if n == 0 && !spd {
                return (None, false);
            }
            let color = if c.cm() == Cm::Bank16 {
                (c.colr & 0xfff0) | u16::from(n)
            } else {
                Cmd::word(vram, c.colr as usize * 8 + usize::from(n) * 2)
            };
            (Some(color), false)
        }
        Cm::Bank64 | Cm::Bank128 | Cm::Bank256 => {
            let p = byte(base + (vv * w + u) as usize);
            if p == 0xff && !ecd {
                return (None, true);
            }
            if p == 0 && !spd {
                return (None, false);
            }
            let (mask, keep) = match c.cm() {
                Cm::Bank64 => (0x3f, 0xffc0),
                Cm::Bank128 => (0x7f, 0xff80),
                _ => (0xff, 0xff00),
            };
            (Some((c.colr & keep) | (u16::from(p) & mask)), false)
        }
        Cm::Rgb => {
            let px = Cmd::word(vram, base + (vv * w + u) as usize * 2);
            if px == 0x7fff && !ecd {
                return (None, true);
            }
            if px == 0 && !spd {
                return (None, false);
            }
            (Some(px), false)
        }
    }
}

fn sprite(v: &mut Vdp1, c: &Cmd, pen: &mut Pen, scaled: bool) {
    let (w, h) = (c.width(), c.height());
    if w == 0 || h == 0 {
        return;
    }
    let hflip = c.ctrl & 0x10 != 0;
    let vflip = c.ctrl & 0x20 != 0;
    let mut cmd_pts = Cmd { ctrl: c.ctrl, pmod: c.pmod, colr: c.colr, srca: c.srca, size: c.size, x: c.x, y: c.y, grda: c.grda };
    if !scaled {
        let (x0, y0) = (c.x[0], c.y[0]);
        cmd_pts.x = [x0, x0 + w - 1, x0 + w - 1, x0];
        cmd_pts.y = [y0, y0, y0 + h - 1, y0 + h - 1];
    } else {
        let zp = (c.ctrl >> 8) & 15;
        if zp == 0 {
            let (x0, y0, x2, y2) = (c.x[0], c.y[0], c.x[2], c.y[2]);
            cmd_pts.x = [x0, x2, x2, x0];
            cmd_pts.y = [y0, y0, y2, y2];
        } else {
            let (sw, sh) = (c.x[1], c.y[1]);
            let (ax, ay) = (c.x[0], c.y[0]);
            let x0 = match zp & 3 {
                1 => ax,
                2 => ax - sw / 2,
                _ => ax - sw,
            };
            let y0 = match zp >> 2 {
                1 => ay,
                2 => ay - sh / 2,
                _ => ay - sh,
            };
            cmd_pts.x = [x0, x0 + sw, x0 + sw, x0];
            cmd_pts.y = [y0, y0, y0 + sh, y0 + sh];
        }
    }
    quad_texture(v, pen, &cmd_pts, hflip, vflip);
}

fn distorted(v: &mut Vdp1, c: &Cmd, pen: &mut Pen) {
    if c.width() == 0 || c.height() == 0 {
        return;
    }
    let hflip = c.ctrl & 0x10 != 0;
    let vflip = c.ctrl & 0x20 != 0;
    let copy = Cmd { ctrl: c.ctrl, pmod: c.pmod, colr: c.colr, srca: c.srca, size: c.size, x: c.x, y: c.y, grda: c.grda };
    quad_texture(v, pen, &copy, hflip, vflip);
}

fn quad_texture(v: &mut Vdp1, pen: &mut Pen, c: &Cmd, hflip: bool, vflip: bool) {
    let (w, h) = (c.width(), c.height());
    let g = gouraud(v, c);
    // Collect the texture first: the fill needs the frame buffer mutably and the texture lives in VRAM.
    let mut tex: Vec<Option<u16>> = Vec::with_capacity((w * h) as usize);
    let mut row_end: Vec<i32> = vec![w; h as usize];
    for vv in 0..h {
        for u in 0..w {
            let (px, end) = texel(v, c, u, vv);
            if end && row_end[vv as usize] == w {
                row_end[vv as usize] = u;
            }
            tex.push(if u >= row_end[vv as usize] { None } else { px });
        }
    }
    fill_quad(v, pen, c, g, |col, row| {
        let mut u = ((i64::from(col) * i64::from(w)) >> 16) as i32;
        let mut r = ((i64::from(row) * i64::from(h)) >> 16) as i32;
        if hflip {
            u = w - 1 - u;
        }
        if vflip {
            r = h - 1 - r;
        }
        tex[(r.clamp(0, h - 1) * w + u.clamp(0, w - 1)) as usize]
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(v: &mut Vdp1, index: usize, words: [u16; 16]) {
        for (i, w) in words.iter().enumerate() {
            let at = index * 32 + i * 2;
            v.vram[at..at + 2].copy_from_slice(&w.to_be_bytes());
        }
    }

    fn end(v: &mut Vdp1, index: usize) {
        cmd(v, index, [0x8000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    fn px(v: &Vdp1, x: usize, y: usize) -> u16 {
        let at = (y * 512 + x) * 2;
        u16::from_be_bytes([v.fb[v.draw_fb][at], v.fb[v.draw_fb][at + 1]])
    }

    #[test]
    fn a_polygon_fills_its_quadrilateral_and_the_clip_windows_cut_it() {
        let mut v = Vdp1::new();
        // system clip 0..99, local origin (10, 20), a 8x4 polygon at (0,0) coloured 0x801f
        cmd(&mut v, 0, [0x0009, 0, 0, 0, 0, 0, 0, 0, 0, 0, 99, 99, 0, 0, 0, 0]);
        cmd(&mut v, 1, [0x000a, 0, 0, 0, 0, 0, 10, 20, 0, 0, 0, 0, 0, 0, 0, 0]);
        cmd(&mut v, 2, [0x0004, 0, 0, 0x801f, 0, 0, 0, 0, 7, 0, 7, 3, 0, 3, 0, 0]);
        end(&mut v, 3);
        let cycles = draw(&mut v);
        assert!(cycles > 32 * 2);
        assert_eq!(px(&v, 10, 20), 0x801f);
        assert_eq!(px(&v, 17, 23), 0x801f);
        assert_eq!(px(&v, 9, 20), 0);
        assert_eq!(px(&v, 10, 24), 0);
        // the same polygon with a system clip that stops it at x = 13
        cmd(&mut v, 0, [0x0009, 0, 0, 0, 0, 0, 0, 0, 0, 0, 13, 99, 0, 0, 0, 0]);
        v.fb[v.draw_fb].fill(0);
        draw(&mut v);
        assert_eq!(px(&v, 13, 20), 0x801f);
        assert_eq!(px(&v, 14, 20), 0);
    }

    #[test]
    fn an_unscaled_sprite_from_a_16_colour_bank_with_flips_and_transparency() {
        let mut v = Vdp1::new();
        // 8x2 texture at 0x100: row 0 = pixels 0,1,2,3,4,5,6,7; row 1 all 0 (transparent)
        v.vram[0x100..0x104].copy_from_slice(&[0x01, 0x23, 0x45, 0x67]);
        let size = 1 << 8 | 2;
        let sprite = |ctrl: u16| [ctrl, 0, 0x0000, 0x1230, 0x100 / 8, size, 4, 5, 0, 0, 0, 0, 0, 0, 0, 0];
        cmd(&mut v, 0, sprite(0x0000));
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 4, 5), 0, "texel 0 is transparent");
        assert_eq!(px(&v, 5, 5), 0x1231, "bank | texel");
        assert_eq!(px(&v, 11, 5), 0x1237);
        assert_eq!(px(&v, 5, 6), 0, "the second row is all transparent");
        // flipped horizontally: texel 7 is at the left
        v.fb[v.draw_fb].fill(0);
        cmd(&mut v, 0, sprite(0x0010));
        draw(&mut v);
        assert_eq!(px(&v, 4, 5), 0x1237);
        assert_eq!(px(&v, 10, 5), 0x1231);
        // with transparent pixels disabled texel 0 is drawn too
        v.fb[v.draw_fb].fill(0);
        let mut w = sprite(0x0000);
        w[2] = 0x0040;
        cmd(&mut v, 0, w);
        draw(&mut v);
        assert_eq!(px(&v, 4, 5), 0x1230);
    }

    #[test]
    fn a_scaled_sprite_stretches_its_texture_over_the_given_corners() {
        let mut v = Vdp1::new();
        // 8x1 RGB texture: left half red, right half green (4 pixels each)
        for i in 0..8usize {
            let c: u16 = if i < 4 { 0x801f } else { 0x83e0 };
            v.vram[0x200 + i * 2..0x200 + i * 2 + 2].copy_from_slice(&c.to_be_bytes());
        }
        let size = 1 << 8 | 1;
        // upper-left (0,0), lower-right (15, 1): twice as wide and tall
        cmd(&mut v, 0, [0x0001, 0, 5 << 3, 0, 0x200 / 8, size, 0, 0, 0, 0, 15, 1, 0, 0, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 0, 0), 0x801f);
        assert_eq!(px(&v, 7, 1), 0x801f);
        assert_eq!(px(&v, 8, 0), 0x83e0);
        assert_eq!(px(&v, 15, 1), 0x83e0);
    }

    #[test]
    fn lines_polylines_and_the_end_code() {
        let mut v = Vdp1::new();
        cmd(&mut v, 0, [0x0006, 0, 0, 0x8001, 0, 0, 2, 2, 6, 2, 0, 0, 0, 0, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        for x in 2..=6 {
            assert_eq!(px(&v, x, 2), 0x8001);
        }
        assert_eq!(px(&v, 7, 2), 0);
        // a texture with an end code (0xF) after two pixels: the rest of the row is not drawn
        let mut v = Vdp1::new();
        v.vram[0x100..0x104].copy_from_slice(&[0x12, 0xf3, 0x45, 0x67]);
        cmd(&mut v, 0, [0x0000, 0, 0, 0, 0x100 / 8, 1 << 8 | 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_ne!(px(&v, 1, 0), 0);
        assert_eq!(px(&v, 2, 0), 0, "the end code stops the row");
        assert_eq!(px(&v, 3, 0), 0);
    }

    #[test]
    fn jumps_calls_and_skips_walk_the_list() {
        let mut v = Vdp1::new();
        // 0: jump to command 2 (link = 2 * 32 / 8 = 8), 1: would draw at x=0 (skipped), 2: draw a point, end
        cmd(&mut v, 0, [0x1004, 8, 0, 0x8002, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        cmd(&mut v, 1, [0x0006, 0, 0, 0x8003, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        cmd(&mut v, 2, [0x0006, 0, 0, 0x8004, 0, 0, 5, 5, 5, 5, 0, 0, 0, 0, 0, 0]);
        end(&mut v, 3);
        draw(&mut v);
        assert_eq!(px(&v, 0, 0), 0x8002, "command 0 is a line from (0,0) to (0,0) before its jump");
        assert_eq!(px(&v, 5, 5), 0x8004);
        // a skip-flagged command does not draw
        let mut v = Vdp1::new();
        cmd(&mut v, 0, [0x4006, 0, 0, 0x8002, 0, 0, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 1, 1), 0);
    }

    #[test]
    fn colour_calculation_half_luminance_half_transparent_and_gouraud() {
        let mut v = Vdp1::new();
        cmd(&mut v, 0, [0x0006, 0, 0x0002, 0xfffe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 0, 0), 0x8000 | (0xfffe >> 1 & 0x3def), "half luminance");
        // half transparent over an existing colour
        let mut v = Vdp1::new();
        let at = 0;
        v.fb[0][at..at + 2].copy_from_slice(&(0x8000u16 | 20).to_be_bytes());
        cmd(&mut v, 0, [0x0006, 0, 0x0003, 0x8000 | 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 0, 0), 0x8000 | 15);
        // gouraud: a table whose red channel is 20 against 16 adds 4
        let mut v = Vdp1::new();
        for i in 0..4 {
            v.vram[0x300 + 2 * i..0x300 + 2 * i + 2].copy_from_slice(&((16u16 << 10) | (16 << 5) | 20).to_be_bytes());
        }
        cmd(&mut v, 0, [0x0006, 0, 0x0004, 0x8000 | 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x300 / 8, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 0, 0), 0x8000 | 14);
    }

    #[test]
    fn a_distorted_sprite_covers_a_slanted_quadrilateral() {
        let mut v = Vdp1::new();
        for i in 0..64usize {
            v.vram[0x400 + i * 2..0x400 + i * 2 + 2].copy_from_slice(&0x8123u16.to_be_bytes());
        }
        // 8x8 RGB texture onto a parallelogram
        cmd(&mut v, 0, [0x0002, 0, 5 << 3, 0, 0x400 / 8, 1 << 8 | 8, 10, 10, 30, 10, 40, 30, 20, 30, 0, 0]);
        end(&mut v, 1);
        draw(&mut v);
        assert_eq!(px(&v, 10, 10), 0x8123);
        assert_eq!(px(&v, 25, 20), 0x8123);
        assert_eq!(px(&v, 10, 30), 0, "outside");
    }
}
