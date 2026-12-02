//! The sections' wave (the mockup's WAVE): one shape with a vertical
//! gradient in the colour of what has focus, drawn as strips that leave out
//! what covers it.

use crate::batch::Rgba;
use crate::ui::BG;

const WHITE: Rgba = Rgba::hex(0xffffff);

/// A shape for Batch::quad: corners and their colours.
pub type Piece = ([(f32, f32); 4], [Rgba; 4]);

/// The background with the wave: under the curve
/// M0 600 C380 420 900 150 1920 90, a gradient from the wave colour at the
/// curve's top (y 90) to the background three quarters of the way down,
/// with a 2 px edge in 8% white. Made of vertical strips, background above
/// the curve and wave below, so no pixel is drawn twice, and none where a
/// hole (x0, y0, x1, y1) is; a 1 px ramp of coverage smooths the curve.
/// Rebuilt each frame as the cards move, in buffers that are kept.
#[derive(Default)]
pub struct Wave {
    pub holes: Vec<(f32, f32, f32, f32)>,
    pub pieces: Vec<Piece>,
    xs: Vec<f32>,
    covered: Vec<(f32, f32)>,
    runs: Vec<(f32, f32)>,
}

impl Wave {
    pub fn build(&mut self, w: f32, h: f32, color: Rgba) {
        let (sx, sy) = (w / 1920.0, h / 1080.0);
        let point = |t: f32| {
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            ((b * 380.0 + c * 900.0 + d * 1920.0) * sx, (a * 600.0 + b * 420.0 + c * 150.0 + d * 90.0) * sy)
        };
        // The curve's height at x, found by bisection: its x grows with t.
        let curve = |x: f32| {
            let (mut lo, mut hi) = (0.0, 1.0);
            for _ in 0..24 {
                let mid = (lo + hi) / 2.0;
                if point(mid).0 < x { lo = mid } else { hi = mid }
            }
            point((lo + hi) / 2.0).1
        };
        let (top, bottom) = (90.0 * sy, (90.0 + 0.75 * 990.0) * sy);
        let shade = |y: f32| color.mix(BG, ((y - top) / (bottom - top)).clamp(0.0, 1.0));
        let edge = WHITE.alpha(0.08);
        let clear = Rgba(0.0, 0.0, 0.0, 0.0);

        // Strips 20 px wide, also cut at the holes' sides.
        self.xs.clear();
        self.xs.extend((0..=96).map(|i| i as f32 * w / 96.0));
        self.xs.extend(self.holes.iter().flat_map(|h| [h.0, h.2]).filter(|&x| x > 0.0 && x < w));
        self.xs.sort_by(f32::total_cmp);
        self.xs.dedup();

        self.pieces.clear();
        for i in 1..self.xs.len() {
            let (x0, x1) = (self.xs[i - 1], self.xs[i]);
            let (a, b) = (curve(x0) + 0.5, curve(x1) + 0.5);
            // The strip's visible runs, between the holes that span it.
            self.covered.clear();
            self.covered.extend(self.holes.iter().filter(|h| h.0 <= x0 && x1 <= h.2).map(|h| (h.1, h.3)));
            self.covered.sort_by(|p, q| p.0.total_cmp(&q.0));
            self.runs.clear();
            let mut y = 0.0;
            for &(y0, y1) in &self.covered {
                if y0 > y {
                    self.runs.push((y, y0));
                }
                y = f32::max(y, y1);
            }
            if y < h {
                self.runs.push((y, h));
            }
            for &(ya, yb) in &self.runs {
                let (ca, cb) = (a.clamp(ya, yb), b.clamp(ya, yb));
                let end = bottom.clamp(ya, yb);
                if ca > ya || cb > ya {
                    self.pieces.push(([(x0, ya), (x1, ya), (x0, ca), (x1, cb)], [BG; 4]));
                }
                if ca < end || cb < end {
                    let below = shade(end);
                    self.pieces.push(([(x0, ca), (x1, cb), (x0, end), (x1, end)], [shade(ca), shade(cb), below, below]));
                }
                if end < yb {
                    self.pieces.push(([(x0, end), (x1, end), (x0, yb), (x1, yb)], [BG; 4]));
                }
            }
            // The ramp, then the edge: 1 px solid between two 1 px ramps.
            self.pieces.push(([(x0, a - 1.0), (x1, b - 1.0), (x0, a), (x1, b)], [clear, clear, shade(a), shade(b)]));
            for (from, to, top_c, bottom_c) in [(-2.0, -1.0, clear, edge), (-1.0, 0.0, edge, edge), (0.0, 1.0, edge, clear)] {
                let strip = [(x0, a + from), (x1, b + from), (x0, a + to), (x1, b + to)];
                self.pieces.push((strip, [top_c, top_c, bottom_c, bottom_c]));
            }
        }
    }
}
