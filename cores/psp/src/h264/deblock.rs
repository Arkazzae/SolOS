//! The deblocking filter (8.7) over a decoded picture, macroblock by macroblock in raster order: luma
//! vertical edges left to right, then horizontal edges top to bottom, and the same for each chroma plane.

use super::predict::Frame;
use super::slice::{Kind, Mb};
use super::tables::{ALPHA, BETA, CHROMA_QP, TC0};

/// A slice's deblocking settings: disable_deblocking_filter_idc, FilterOffsetA and B, and its chroma QP
/// offset.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SliceFilter {
    pub disable: u32,
    pub alpha_offset: i32,
    pub beta_offset: i32,
    pub chroma_qp_offset: i32,
}

fn clip(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// The boundary strength between 4x4 luma blocks `p` and `q` (raster indices) of macroblocks `pm` and `qm`
/// (8.7.2.1, frame macroblocks only): intra, coefficients, then the reference pictures and motion vectors
/// of each side, compared as sets of one or two (picture, vector) pairs.
fn strength(pm: &Mb, p: usize, qm: &Mb, q: usize, mb_edge: bool) -> u8 {
    if pm.kind.intra() || qm.kind.intra() {
        return if mb_edge { 4 } else { 3 };
    }
    if pm.coded >> p & 1 != 0 || qm.coded >> q & 1 != 0 {
        return 2;
    }
    let side = |m: &Mb, block: usize| {
        let b8 = (block / 8) * 2 + (block % 4) / 2;
        [(m.ref_pic[0][b8], m.mv[0][block]), (m.ref_pic[1][b8], m.mv[1][block])]
    };
    let far = |a: [i16; 2], b: [i16; 2]| (i32::from(a[0]) - i32::from(b[0])).abs() >= 4 || (i32::from(a[1]) - i32::from(b[1])).abs() >= 4;
    let (ps, qs) = (side(pm, p), side(qm, q));
    let used = |s: [(i32, [i16; 2]); 2]| s.into_iter().filter(|(r, _)| *r != -1).collect::<Vec<_>>();
    let (pu, qu) = (used(ps), used(qs));
    if pu.len() != qu.len() {
        return 1;
    }
    match pu.len() {
        0 => 0,
        1 => u8::from(pu[0].0 != qu[0].0 || far(pu[0].1, qu[0].1)),
        _ => {
            let (mut pr, mut qr) = ([pu[0].0, pu[1].0], [qu[0].0, qu[1].0]);
            pr.sort_unstable();
            qr.sort_unstable();
            if pr != qr {
                return 1;
            }
            if pu[0].0 != pu[1].0 {
                // Two different pictures: compare each picture's vectors.
                let (a, b) = if pu[0].0 == qu[0].0 { (qu[0].1, qu[1].1) } else { (qu[1].1, qu[0].1) };
                u8::from(far(pu[0].1, a) || far(pu[1].1, b))
            } else {
                // Both vectors of each side point into the same picture: either pairing may match.
                let straight = far(pu[0].1, qu[0].1) || far(pu[1].1, qu[1].1);
                let crossed = far(pu[0].1, qu[1].1) || far(pu[1].1, qu[0].1);
                u8::from(straight && crossed)
            }
        }
    }
}

/// Filters one line of samples across an edge: `samples[at + k * step]` is q_k for k >= 0 and p_(-k-1)
/// for k < 0.
#[allow(clippy::too_many_arguments)]
fn filter_line(samples: &mut [u8], at: usize, step: isize, bs: u8, alpha: i32, beta: i32, tc0: i32, chroma: bool) {
    let get = |s: &[u8], k: isize| i32::from(s[(at as isize + k * step) as usize]);
    let (p0, p1, q0, q1) = (get(samples, -1), get(samples, -2), get(samples, 0), get(samples, 1));
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    // Luma reads two samples further on each side.
    let (p2, p3, q2, q3) = if chroma {
        (0, 0, 0, 0)
    } else {
        (get(samples, -3), get(samples, -4), get(samples, 2), get(samples, 3))
    };
    let mut set = |k: isize, v: i32| samples[(at as isize + k * step) as usize] = clip(v);
    if chroma {
        if bs < 4 {
            let tc = tc0 + 1;
            let delta = ((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3).clamp(-tc, tc);
            set(-1, p0 + delta);
            set(0, q0 - delta);
        } else {
            set(-1, (2 * p1 + p0 + q1 + 2) >> 2);
            set(0, (2 * q1 + q0 + p1 + 2) >> 2);
        }
        return;
    }
    let ap = (p2 - p0).abs() < beta;
    let aq = (q2 - q0).abs() < beta;
    if bs < 4 {
        let tc = tc0 + i32::from(ap) + i32::from(aq);
        let delta = ((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3).clamp(-tc, tc);
        set(-1, p0 + delta);
        set(0, q0 - delta);
        if ap {
            set(-2, p1 + ((p2 + ((p0 + q0 + 1) >> 1) - (p1 << 1)) >> 1).clamp(-tc0, tc0));
        }
        if aq {
            set(1, q1 + ((q2 + ((p0 + q0 + 1) >> 1) - (q1 << 1)) >> 1).clamp(-tc0, tc0));
        }
    } else {
        let strong = (p0 - q0).abs() < (alpha >> 2) + 2;
        if ap && strong {
            set(-1, (p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3);
            set(-2, (p2 + p1 + p0 + q0 + 2) >> 2);
            set(-3, (2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3);
        } else {
            set(-1, (2 * p1 + p0 + q1 + 2) >> 2);
        }
        if aq && strong {
            set(0, (p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3);
            set(1, (p0 + q0 + q1 + q2 + 2) >> 2);
            set(2, (2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3);
        } else {
            set(0, (2 * q1 + q0 + p1 + 2) >> 2);
        }
    }
}

/// Filters the picture. `slices[id - 1]` holds the settings of slice `id` of `Mb::slice`.
pub(super) fn deblock(frame: &mut Frame, mbs: &[Mb], width_mbs: usize, slices: &[SliceFilter]) {
    for (addr, q_mb) in mbs.iter().enumerate() {
        if q_mb.slice == 0 {
            continue;
        }
        let filter = slices[q_mb.slice as usize - 1];
        if filter.disable == 1 {
            continue;
        }
        let (mx, my) = (addr % width_mbs, addr / width_mbs);
        let left = (mx > 0).then(|| addr - 1).filter(|&a| mbs[a].slice != 0 && (filter.disable != 2 || mbs[a].slice == q_mb.slice));
        let top = (my > 0).then(|| addr - width_mbs).filter(|&a| mbs[a].slice != 0 && (filter.disable != 2 || mbs[a].slice == q_mb.slice));
        let qp_of = |m: &Mb| if m.kind == Kind::Pcm { 0 } else { m.qp };
        // Each edge: vertical (true) or horizontal, its position in 4x4 blocks, and the neighbour across it.
        for vertical in [true, false] {
            for e in 0..4usize {
                let p_mb_addr = match (e, vertical) {
                    (0, true) => match left {
                        Some(a) => a,
                        None => continue,
                    },
                    (0, false) => match top {
                        Some(a) => a,
                        None => continue,
                    },
                    _ => addr,
                };
                let p_mb = &mbs[p_mb_addr];
                let mut bs = [0u8; 4];
                for (k, s) in bs.iter_mut().enumerate() {
                    let (q, p) = if vertical {
                        (k * 4 + e, if e == 0 { k * 4 + 3 } else { k * 4 + e - 1 })
                    } else {
                        (e * 4 + k, if e == 0 { 12 + k } else { (e - 1) * 4 + k })
                    };
                    *s = strength(p_mb, p, q_mb, q, e == 0);
                }
                if bs == [0; 4] {
                    continue;
                }
                // Luma.
                let qp_av = (qp_of(p_mb) + qp_of(q_mb) + 1) >> 1;
                let index_a = (qp_av + filter.alpha_offset).clamp(0, 51) as usize;
                let index_b = (qp_av + filter.beta_offset).clamp(0, 51) as usize;
                let (alpha, beta) = (i32::from(ALPHA[index_a]), i32::from(BETA[index_b]));
                let w = frame.width;
                for line in 0..16 {
                    let b = bs[line / 4];
                    if b == 0 {
                        continue;
                    }
                    let tc0 = if b < 4 { i32::from(TC0[index_a][b as usize - 1]) } else { 0 };
                    let (at, step) = if vertical {
                        ((my * 16 + line) * w + mx * 16 + e * 4, 1)
                    } else {
                        ((my * 16 + e * 4) * w + mx * 16 + line, w as isize)
                    };
                    filter_line(&mut frame.planes[0], at, step, b, alpha, beta, tc0, false);
                }
                // Chroma: the edges at luma 0 and 8 only, each chroma line taking the bS of its luma line.
                if e % 2 == 1 {
                    continue;
                }
                let qpc = |m: &Mb| i32::from(CHROMA_QP[(qp_of(m) + filter.chroma_qp_offset).clamp(0, 51) as usize]);
                let qp_av = (qpc(p_mb) + qpc(q_mb) + 1) >> 1;
                let index_a = (qp_av + filter.alpha_offset).clamp(0, 51) as usize;
                let index_b = (qp_av + filter.beta_offset).clamp(0, 51) as usize;
                let (alpha, beta) = (i32::from(ALPHA[index_a]), i32::from(BETA[index_b]));
                let cw = frame.width / 2;
                for plane in 1..3 {
                    for line in 0..8 {
                        let b = bs[line / 2];
                        if b == 0 {
                            continue;
                        }
                        let tc0 = if b < 4 { i32::from(TC0[index_a][b as usize - 1]) } else { 0 };
                        let (at, step) = if vertical {
                            ((my * 8 + line) * cw + mx * 8 + e * 2, 1)
                        } else {
                            ((my * 8 + e * 2) * cw + mx * 8 + line, cw as isize)
                        };
                        filter_line(&mut frame.planes[plane], at, step, b, alpha, beta, tc0, true);
                    }
                }
            }
        }
    }
}
