//! Sample prediction and reconstruction (clause 8.3 to 8.5): intra prediction of 4x4 and 16x16 luma blocks
//! and 8x8 chroma blocks, inter prediction (the 6-tap quarter-sample luma filter and eighth-sample
//! bilinear chroma, with explicit weights), and the inverse transforms with their scaling.

use super::tables::DEQUANT;

/// One picture's three planes, 4:2:0, at the coded size.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Frame {
    pub width: usize,
    pub height: usize,
    pub planes: [Vec<u8>; 3],
}

impl Frame {
    pub(super) fn new(width: usize, height: usize) -> Self {
        let chroma = (width / 2) * (height / 2);
        Self { width, height, planes: [vec![16; width * height], vec![128; chroma], vec![128; chroma]] }
    }

    pub(super) fn stride(&self, plane: usize) -> usize {
        if plane == 0 { self.width } else { self.width / 2 }
    }
}

fn clip(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// The samples around a macroblock for intra prediction: the corner p[-1,-1], the row above and the column to
/// the left; `None` where they are not available.
pub(super) struct Edges {
    pub corner: Option<i32>,
    pub top: Option<[i32; 16]>,
    pub left: Option<[i32; 16]>,
}

/// Intra_4x4 prediction (8.3.1.2) into `out` (4x4, raster). `top` has 8 samples: the block's 4 then the 4 to
/// its upper right (already substituted with p[3,-1] when those are not available).
pub(super) fn intra4x4(mode: u8, top: Option<[i32; 8]>, left: Option<[i32; 4]>, corner: Option<i32>) -> [u8; 16] {
    let mut out = [0u8; 16];
    let t = top.unwrap_or([128; 8]);
    let l = left.unwrap_or([128; 4]);
    let q = corner.unwrap_or(128);
    let mut set = |x: usize, y: usize, v: i32| out[y * 4 + x] = v as u8;
    match mode {
        0 => {
            for y in 0..4 {
                for x in 0..4 {
                    set(x, y, t[x]);
                }
            }
        }
        1 => {
            for y in 0..4 {
                for x in 0..4 {
                    set(x, y, l[y]);
                }
            }
        }
        2 => {
            let dc = match (top, left) {
                (Some(_), Some(_)) => (t[..4].iter().sum::<i32>() + l.iter().sum::<i32>() + 4) >> 3,
                (None, Some(_)) => (l.iter().sum::<i32>() + 2) >> 2,
                (Some(_), None) => (t[..4].iter().sum::<i32>() + 2) >> 2,
                (None, None) => 128,
            };
            for y in 0..4 {
                for x in 0..4 {
                    set(x, y, dc);
                }
            }
        }
        3 => {
            for y in 0..4 {
                for x in 0..4 {
                    let v = if x == 3 && y == 3 {
                        (t[6] + 3 * t[7] + 2) >> 2
                    } else {
                        (t[x + y] + 2 * t[x + y + 1] + t[x + y + 2] + 2) >> 2
                    };
                    set(x, y, v);
                }
            }
        }
        4 => {
            // p[-1,-1] and the edges as one line: left (bottom up), corner, top.
            let line = |i: i32| -> i32 {
                match i {
                    i if i < 0 => l[(-i - 1) as usize],
                    0 => q,
                    i => t[(i - 1) as usize],
                }
            };
            for y in 0..4i32 {
                for x in 0..4i32 {
                    let d = x - y;
                    let v = (line(d - 1) + 2 * line(d) + line(d + 1) + 2) >> 2;
                    set(x as usize, y as usize, v);
                }
            }
        }
        5 => {
            for y in 0..4i32 {
                for x in 0..4i32 {
                    let z = 2 * x - y;
                    let p = |x: i32| if x < 0 { q } else { t[x as usize] };
                    let v = match z {
                        0 | 2 | 4 | 6 => (p(x - (y >> 1) - 1) + p(x - (y >> 1)) + 1) >> 1,
                        1 | 3 | 5 => (p(x - (y >> 1) - 2) + 2 * p(x - (y >> 1) - 1) + p(x - (y >> 1)) + 2) >> 2,
                        -1 => (l[0] + 2 * q + t[0] + 2) >> 2,
                        _ => {
                            // z = -2 or -3: p[-1, y-1] and p[-1, y-2], p[-1, y-3].
                            let pl = |y: i32| if y < 0 { q } else { l[y as usize] };
                            (pl(y - 1) + 2 * pl(y - 2) + pl(y - 3) + 2) >> 2
                        }
                    };
                    set(x as usize, y as usize, v);
                }
            }
        }
        6 => {
            for y in 0..4i32 {
                for x in 0..4i32 {
                    let z = 2 * y - x;
                    let pl = |y: i32| if y < 0 { q } else { l[y as usize] };
                    let v = match z {
                        0 | 2 | 4 | 6 => (pl(y - (x >> 1) - 1) + pl(y - (x >> 1)) + 1) >> 1,
                        1 | 3 | 5 => (pl(y - (x >> 1) - 2) + 2 * pl(y - (x >> 1) - 1) + pl(y - (x >> 1)) + 2) >> 2,
                        -1 => (l[0] + 2 * q + t[0] + 2) >> 2,
                        _ => {
                            let pt = |x: i32| if x < 0 { q } else { t[x as usize] };
                            (pt(x - 1) + 2 * pt(x - 2) + pt(x - 3) + 2) >> 2
                        }
                    };
                    set(x as usize, y as usize, v);
                }
            }
        }
        7 => {
            for y in 0..4usize {
                for x in 0..4usize {
                    let i = x + (y >> 1);
                    let v = if y % 2 == 0 {
                        (t[i] + t[i + 1] + 1) >> 1
                    } else {
                        (t[i] + 2 * t[i + 1] + t[i + 2] + 2) >> 2
                    };
                    set(x, y, v);
                }
            }
        }
        _ => {
            for y in 0..4usize {
                for x in 0..4usize {
                    let z = x + 2 * y;
                    let v = match z {
                        0 | 2 | 4 => (l[y + (x >> 1)] + l[y + (x >> 1) + 1] + 1) >> 1,
                        1 | 3 => (l[y + (x >> 1)] + 2 * l[y + (x >> 1) + 1] + l[y + (x >> 1) + 2] + 2) >> 2,
                        5 => (l[2] + 3 * l[3] + 2) >> 2,
                        _ => l[3],
                    };
                    set(x, y, v);
                }
            }
        }
    }
    out
}

/// Intra_16x16 prediction (8.3.3) into a 16x16 raster block.
pub(super) fn intra16x16(mode: u8, edges: &Edges) -> [u8; 256] {
    let mut out = [0u8; 256];
    match mode {
        0 => {
            let top = edges.top.unwrap_or([128; 16]);
            for y in 0..16 {
                for x in 0..16 {
                    out[y * 16 + x] = top[x] as u8;
                }
            }
        }
        1 => {
            let left = edges.left.unwrap_or([128; 16]);
            for y in 0..16 {
                for x in 0..16 {
                    out[y * 16 + x] = left[y] as u8;
                }
            }
        }
        2 => {
            let dc = match (edges.top, edges.left) {
                (Some(t), Some(l)) => (t.iter().sum::<i32>() + l.iter().sum::<i32>() + 16) >> 5,
                (None, Some(l)) => (l.iter().sum::<i32>() + 8) >> 4,
                (Some(t), None) => (t.iter().sum::<i32>() + 8) >> 4,
                (None, None) => 128,
            };
            out.fill(dc as u8);
        }
        _ => {
            let (t, l, q) = (edges.top.unwrap_or([128; 16]), edges.left.unwrap_or([128; 16]), edges.corner.unwrap_or(128));
            let pt = |x: i32| if x < 0 { q } else { t[x as usize] };
            let pl = |y: i32| if y < 0 { q } else { l[y as usize] };
            let h: i32 = (0..8).map(|x| (x + 1) * (pt(8 + x) - pt(6 - x))).sum();
            let v: i32 = (0..8).map(|y| (y + 1) * (pl(8 + y) - pl(6 - y))).sum();
            let a = 16 * (l[15] + t[15]);
            let b = (5 * h + 32) >> 6;
            let c = (5 * v + 32) >> 6;
            for y in 0..16i32 {
                for x in 0..16i32 {
                    out[(y * 16 + x) as usize] = clip((a + b * (x - 7) + c * (y - 7) + 16) >> 5);
                }
            }
        }
    }
    out
}

/// Intra chroma prediction for 4:2:0 (8.3.4) into an 8x8 raster block; `edges` uses 8 of its 16 samples.
pub(super) fn intra_chroma(mode: u8, edges: &Edges) -> [u8; 64] {
    let mut out = [0u8; 64];
    let (t, l, q) = (edges.top.unwrap_or([128; 16]), edges.left.unwrap_or([128; 16]), edges.corner.unwrap_or(128));
    match mode {
        0 => {
            for block in 0..4 {
                let (xo, yo) = ((block % 2) * 4, (block / 2) * 4);
                let sum_top = || t[xo..xo + 4].iter().sum::<i32>();
                let sum_left = || l[yo..yo + 4].iter().sum::<i32>();
                let (top, left) = (edges.top.is_some(), edges.left.is_some());
                let dc = if (xo, yo) == (0, 0) || (xo, yo) == (4, 4) {
                    match (top, left) {
                        (true, true) => (sum_top() + sum_left() + 4) >> 3,
                        (false, true) => (sum_left() + 2) >> 2,
                        (true, false) => (sum_top() + 2) >> 2,
                        _ => 128,
                    }
                } else if xo == 4 {
                    if top {
                        (sum_top() + 2) >> 2
                    } else if left {
                        (sum_left() + 2) >> 2
                    } else {
                        128
                    }
                } else if left {
                    (sum_left() + 2) >> 2
                } else if top {
                    (sum_top() + 2) >> 2
                } else {
                    128
                };
                for y in yo..yo + 4 {
                    for x in xo..xo + 4 {
                        out[y * 8 + x] = dc as u8;
                    }
                }
            }
        }
        1 => {
            for y in 0..8 {
                for x in 0..8 {
                    out[y * 8 + x] = l[y] as u8;
                }
            }
        }
        2 => {
            for y in 0..8 {
                for x in 0..8 {
                    out[y * 8 + x] = t[x] as u8;
                }
            }
        }
        _ => {
            let pt = |x: i32| if x < 0 { q } else { t[x as usize] };
            let pl = |y: i32| if y < 0 { q } else { l[y as usize] };
            let h: i32 = (0..4).map(|x| (x + 1) * (pt(4 + x) - pt(2 - x))).sum();
            let v: i32 = (0..4).map(|y| (y + 1) * (pl(4 + y) - pl(2 - y))).sum();
            let a = 16 * (l[7] + t[7]);
            let b = (34 * h + 32) >> 6;
            let c = (34 * v + 32) >> 6;
            for y in 0..8i32 {
                for x in 0..8i32 {
                    out[(y * 8 + x) as usize] = clip((a + b * (x - 3) + c * (y - 3) + 16) >> 5);
                }
            }
        }
    }
    out
}

/// The largest block predicted at once and the window of reference samples it needs (5 more each way).
const BLOCK: usize = 16;
const WINDOW: usize = BLOCK + 5;

/// Copies the `width` x `height` samples at (x, y) of `plane` into `window` (rows of WINDOW), repeating the
/// picture's edges for samples outside it.
fn fetch(plane: &[u8], (pw, ph): (usize, usize), (x, y): (i32, i32), (width, height): (usize, usize), window: &mut [u8]) {
    if x >= 0 && y >= 0 && x as usize + width <= pw && y as usize + height <= ph {
        let (x, y) = (x as usize, y as usize);
        for row in 0..height {
            let from = (y + row) * pw + x;
            window[row * WINDOW..row * WINDOW + width].copy_from_slice(&plane[from..from + width]);
        }
        return;
    }
    for row in 0..height {
        let sy = (y + row as i32).clamp(0, ph as i32 - 1) as usize;
        for col in 0..width {
            let sx = (x + col as i32).clamp(0, pw as i32 - 1) as usize;
            window[row * WINDOW + col] = plane[sy * pw + sx];
        }
    }
}

/// The six-tap filter over six equal-length rows of values, into `out` (a form the compiler vectorises).
fn six_tap(rows: [&[i16]; 6], out: &mut [i16]) {
    let n = out.len();
    let [a, b, c, d, e, f] = rows.map(|row| &row[..n]);
    for i in 0..n {
        out[i] = a[i] - 5 * b[i] + 20 * c[i] + 20 * d[i] - 5 * e[i] + f[i];
    }
}

/// Luma inter prediction (8.4.2.2.1) of a `width` x `height` block (at most 16 x 16) at (x, y) in the
/// picture, moved by `mv` (quarter samples), from `plane`; samples outside the picture repeat its edges.
/// The six-tap filter runs once over a window of reference samples into planes of half samples, which
/// the quarter positions then average: horizontal (b, and s a row lower), vertical (h, and m a column
/// to the right) and the centre (j, from the unrounded horizontal values).
pub(super) fn luma_mc(plane: &[u8], size: (usize, usize), (x, y): (i32, i32), mv: [i16; 2], (width, height): (usize, usize), out: &mut [u8]) {
    let (xi, yi) = (x + (i32::from(mv[0]) >> 2), y + (i32::from(mv[1]) >> 2));
    let (xf, yf) = (mv[0] & 3, mv[1] & 3);
    let mut window = [0u8; WINDOW * WINDOW];
    fetch(plane, size, (xi - 2, yi - 2), (width + 5, height + 5), &mut window);
    if (xf, yf) == (0, 0) {
        for r in 0..height {
            out[r * width..r * width + width].copy_from_slice(&window[(r + 2) * WINDOW + 2..(r + 2) * WINDOW + 2 + width]);
        }
        return;
    }
    // The window widened to 16 bits, rows of WINDOW.
    let mut wide = [0i16; WINDOW * WINDOW];
    for (w, &v) in wide.iter_mut().zip(window.iter()).take((height + 5) * WINDOW) {
        *w = i16::from(v);
    }
    let wrow = |r: usize, from: usize, n: usize| &wide[r * WINDOW + from..r * WINDOW + from + n];
    // Unrounded horizontal half samples b1, by window row (rows of BLOCK), when a horizontal fraction needs them.
    let mut b1 = [0i16; WINDOW * BLOCK];
    let j_needed = matches!((xf, yf), (1, 2) | (2, 1) | (2, 2) | (2, 3) | (3, 2));
    if xf != 0 {
        let rows = if j_needed { 0..height + 5 } else { 2..height + 4 };
        for wr in rows {
            let row = [0, 1, 2, 3, 4, 5].map(|k| wrow(wr, k, width));
            six_tap(row, &mut b1[wr * BLOCK..wr * BLOCK + width]);
        }
    }
    let round = |v: i32, shift: u32| clip((v + (1 << (shift - 1))) >> shift);
    let mut first = [0u8; BLOCK * BLOCK];
    let mut second = [0u8; BLOCK * BLOCK];
    // G with a row or column offset.
    let g = |dr: usize, dc: usize, plane: &mut [u8; BLOCK * BLOCK]| {
        for r in 0..height {
            let from = (r + 2 + dr) * WINDOW + 2 + dc;
            plane[r * BLOCK..r * BLOCK + width].copy_from_slice(&window[from..from + width]);
        }
    };
    // b (row offset 0) or s (row offset 1).
    let b = |dr: usize, plane: &mut [u8; BLOCK * BLOCK]| {
        for r in 0..height {
            let from = &b1[(r + 2 + dr) * BLOCK..(r + 2 + dr) * BLOCK + width];
            for (o, &v) in plane[r * BLOCK..r * BLOCK + width].iter_mut().zip(from) {
                *o = round(i32::from(v), 5);
            }
        }
    };
    // h (column offset 0) or m (column offset 1).
    let h = |dc: usize, plane: &mut [u8; BLOCK * BLOCK]| {
        let mut taps = [0i16; BLOCK];
        for r in 0..height {
            let rows = [0, 1, 2, 3, 4, 5].map(|k| wrow(r + k, 2 + dc, width));
            six_tap(rows, &mut taps[..width]);
            for (o, &v) in plane[r * BLOCK..r * BLOCK + width].iter_mut().zip(&taps[..width]) {
                *o = round(i32::from(v), 5);
            }
        }
    };
    let j = |plane: &mut [u8; BLOCK * BLOCK]| {
        for r in 0..height {
            let rows = [0, 1, 2, 3, 4, 5].map(|k| &b1[(r + k) * BLOCK..(r + k) * BLOCK + width]);
            let [p0, p1, p2, p3, p4, p5] = rows;
            for c in 0..width {
                let t = |v: &[i16]| i32::from(v[c]);
                let j1 = t(p0) - 5 * t(p1) + 20 * t(p2) + 20 * t(p3) - 5 * t(p4) + t(p5);
                plane[r * BLOCK + c] = round(j1, 10);
            }
        }
    };
    // The prediction is `first`, or the rounded average of `first` and `second`.
    let averaged = match (xf, yf) {
        (0, 2) => {
            h(0, &mut first);
            false
        }
        (2, 0) => {
            b(0, &mut first);
            false
        }
        (2, 2) => {
            j(&mut first);
            false
        }
        (0, 1) | (0, 3) => {
            g(usize::from(yf == 3), 0, &mut first);
            h(0, &mut second);
            true
        }
        (1, 0) | (3, 0) => {
            g(0, usize::from(xf == 3), &mut first);
            b(0, &mut second);
            true
        }
        (1, 2) | (3, 2) => {
            j(&mut first);
            h(usize::from(xf == 3), &mut second);
            true
        }
        (2, 1) | (2, 3) => {
            j(&mut first);
            b(usize::from(yf == 3), &mut second);
            true
        }
        // The diagonal quarter positions: b or s with h or m.
        _ => {
            b(usize::from(yf == 3), &mut first);
            h(usize::from(xf == 3), &mut second);
            true
        }
    };
    for r in 0..height {
        let (a, b) = (&first[r * BLOCK..r * BLOCK + width], &second[r * BLOCK..r * BLOCK + width]);
        let out = &mut out[r * width..r * width + width];
        if averaged {
            for c in 0..width {
                out[c] = ((u16::from(a[c]) + u16::from(b[c]) + 1) >> 1) as u8;
            }
        } else {
            out.copy_from_slice(a);
        }
    }
}

/// Chroma inter prediction (8.4.2.2.2) of a block (at most 8 x 8) at (x, y) in the chroma plane, moved by
/// the luma `mv` (eighth chroma samples in 4:2:0).
pub(super) fn chroma_mc(plane: &[u8], size: (usize, usize), (x, y): (i32, i32), mv: [i16; 2], (width, height): (usize, usize), out: &mut [u8]) {
    let (xi, yi) = (x + (i32::from(mv[0]) >> 3), y + (i32::from(mv[1]) >> 3));
    let (xf, yf) = (i32::from(mv[0] & 7), i32::from(mv[1] & 7));
    let mut window = [0u8; WINDOW * WINDOW];
    fetch(plane, size, (xi, yi), (width + 1, height + 1), &mut window);
    let at = |r: usize, c: usize| i32::from(window[r * WINDOW + c]);
    let (wa, wb, wc, wd) = ((8 - xf) * (8 - yf), xf * (8 - yf), (8 - xf) * yf, xf * yf);
    for r in 0..height {
        for c in 0..width {
            let v = wa * at(r, c) + wb * at(r, c + 1) + wc * at(r + 1, c) + wd * at(r + 1, c + 1);
            out[r * width + c] = ((v + 32) >> 6) as u8;
        }
    }
}

/// Explicit weighted prediction of one list (8.4.2.3.2).
pub(super) fn weight(samples: &mut [u8], log_wd: u32, weight: i32, offset: i32) {
    for sample in samples {
        let v = i32::from(*sample);
        *sample = if log_wd >= 1 {
            clip(((v * weight + (1 << (log_wd - 1))) >> log_wd) + offset)
        } else {
            clip(v * weight + offset)
        };
    }
}

/// The frame zig-zag scan: scan position to raster index (row * 4 + column) in a 4x4 block.
pub(super) const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// LevelScale4x4 for flat weights (16 x normAdjust4x4) at a raster position.
fn level_scale(qp_rem: usize, index: usize) -> i32 {
    let (row, col) = (index / 4, index % 4);
    let class = match (row % 2, col % 2) {
        (0, 0) => 0,
        (1, 1) => 2,
        _ => 1,
    };
    16 * i32::from(DEQUANT[qp_rem][class])
}

/// Scales a 4x4 block's coefficients (raster order) in place (8.5.12.1), all but the DC when `skip_dc`.
pub(super) fn dequantise(block: &mut [i32; 16], qp: i32, skip_dc: bool) {
    let (rem, div) = ((qp % 6) as usize, qp / 6);
    for (index, value) in block.iter_mut().enumerate() {
        if (skip_dc && index == 0) || *value == 0 {
            continue;
        }
        let scaled = *value * level_scale(rem, index);
        *value = if div >= 4 { scaled << (div - 4) } else { (scaled + (1 << (3 - div))) >> (4 - div) };
    }
}

/// The Intra_16x16 luma DC: the inverse Hadamard transform of the 4x4 DC levels (raster order) and their
/// scaling (8.5.10); the result's raster position is the 4x4 block's.
pub(super) fn luma_dc(levels: &[i32; 16], qp: i32) -> [i32; 16] {
    let mut f = [0i32; 16];
    // Rows, then columns.
    let mut tmp = [0i32; 16];
    for r in 0..4 {
        let c = &levels[r * 4..r * 4 + 4];
        tmp[r * 4] = c[0] + c[1] + c[2] + c[3];
        tmp[r * 4 + 1] = c[0] + c[1] - c[2] - c[3];
        tmp[r * 4 + 2] = c[0] - c[1] - c[2] + c[3];
        tmp[r * 4 + 3] = c[0] - c[1] + c[2] - c[3];
    }
    for col in 0..4 {
        let c = [tmp[col], tmp[4 + col], tmp[8 + col], tmp[12 + col]];
        f[col] = c[0] + c[1] + c[2] + c[3];
        f[4 + col] = c[0] + c[1] - c[2] - c[3];
        f[8 + col] = c[0] - c[1] - c[2] + c[3];
        f[12 + col] = c[0] - c[1] + c[2] - c[3];
    }
    let (rem, div) = ((qp % 6) as usize, qp / 6);
    let scale = level_scale(rem, 0);
    f.map(|v| if div >= 6 { (v * scale) << (div - 6) } else { (v * scale + (1 << (5 - div))) >> (6 - div) })
}

/// The 4:2:0 chroma DC: the 2x2 transform of the levels and their scaling (8.5.11.2).
pub(super) fn chroma_dc(levels: [i32; 4], qp: i32) -> [i32; 4] {
    let f = [
        levels[0] + levels[1] + levels[2] + levels[3],
        levels[0] - levels[1] + levels[2] - levels[3],
        levels[0] + levels[1] - levels[2] - levels[3],
        levels[0] - levels[1] - levels[2] + levels[3],
    ];
    let (rem, div) = ((qp % 6) as usize, qp / 6);
    let scale = level_scale(rem, 0);
    f.map(|v| ((v * scale) << div) >> 5)
}

/// The inverse 4x4 transform (8.5.12.2) of scaled coefficients (raster), added to the prediction `dst`
/// (a 4x4 block in a plane of stride `stride`).
pub(super) fn idct_add(block: &[i32; 16], dst: &mut [u8], at: usize, stride: usize) {
    let mut tmp = [0i32; 16];
    for r in 0..4 {
        let d = &block[r * 4..r * 4 + 4];
        let e0 = d[0] + d[2];
        let e1 = d[0] - d[2];
        let e2 = (d[1] >> 1) - d[3];
        let e3 = d[1] + (d[3] >> 1);
        tmp[r * 4] = e0 + e3;
        tmp[r * 4 + 1] = e1 + e2;
        tmp[r * 4 + 2] = e1 - e2;
        tmp[r * 4 + 3] = e0 - e3;
    }
    for col in 0..4 {
        let f = [tmp[col], tmp[4 + col], tmp[8 + col], tmp[12 + col]];
        let g0 = f[0] + f[2];
        let g1 = f[0] - f[2];
        let g2 = (f[1] >> 1) - f[3];
        let g3 = f[1] + (f[3] >> 1);
        let h = [g0 + g3, g1 + g2, g1 - g2, g0 - g3];
        for (row, value) in h.iter().enumerate() {
            let index = at + row * stride + col;
            dst[index] = clip(i32::from(dst[index]) + ((value + 32) >> 6));
        }
    }
}
