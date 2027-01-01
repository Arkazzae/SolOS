//! Triangle scan conversion in screen space.
//!
//! A pixel belongs to a triangle when its centre (x + 0.5, y + 0.5) is inside it; a centre exactly
//! on an edge belongs to the triangle that has the edge on its top or left side, so the two
//! triangles that share an edge draw each pixel along it once. Weights are the barycentric
//! coordinates of the centre, which sum to 1 and interpolate attributes linearly in screen space
//! (perspective-correct interpolation divides attributes by w first; see `perspective`).

/// The sign of a triangle's `area`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Winding {
    Positive,
    Negative,
}

/// The pixel box `[left, right) x [top, bottom)` triangles are clipped to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Twice the signed area of the triangle `a b c`: positive when going a -> b -> c turns towards
/// larger y (clockwise as seen on a screen whose y grows downwards).
pub fn area(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f64 {
    (f64::from(b[0]) - f64::from(a[0])) * (f64::from(c[1]) - f64::from(a[1]))
        - (f64::from(b[1]) - f64::from(a[1])) * (f64::from(c[0]) - f64::from(a[0]))
}

/// Calls `emit(x, y, weights)` for every pixel the triangle covers inside `bounds`, in rows from the
/// top and left to right, and returns the triangle's winding (None when it has no area, in which
/// case nothing is drawn). The weights are for the vertices in the order given.
pub fn triangle(
    v: [[f32; 2]; 3],
    bounds: Bounds,
    mut emit: impl FnMut(i32, i32, [f32; 3]),
) -> Option<Winding> {
    try_triangle(v, bounds, |x, y, weights| {
        emit(x, y, weights);
        Ok::<_, std::convert::Infallible>(())
    })
    .unwrap()
}

/// Stream fragments straight to a fallible pixel shader. Stop on the
/// first fault, leaving earlier pixels written in scan order.
pub(crate) fn try_triangle<E>(
    v: [[f32; 2]; 3],
    bounds: Bounds,
    mut emit: impl FnMut(i32, i32, [f32; 3]) -> Result<(), E>,
) -> Result<Option<Winding>, E> {
    let total = area(v[0], v[1], v[2]);
    if total == 0.0 || !total.is_finite() {
        return Ok(None);
    }
    let winding = if total > 0.0 { Winding::Positive } else { Winding::Negative };
    // Edge i is opposite vertex i; make every edge function positive inside.
    let sign = total.signum();
    let edge = |i: usize, x: f64, y: f64| {
        let (a, b) = (v[(i + 1) % 3], v[(i + 2) % 3]);
        sign * ((f64::from(b[0]) - f64::from(a[0])) * (y - f64::from(a[1]))
            - (f64::from(b[1]) - f64::from(a[1])) * (x - f64::from(a[0])))
    };
    // A centre exactly on an edge counts when the edge is a top or a left one. Every edge function
    // above is positive towards the inside, which orients its edge: seen on a y-down screen with
    // the inside on the positive side, an edge is a left edge when it runs towards smaller y, and a
    // top edge when it is horizontal and runs towards larger x.
    let owns = |i: usize| {
        let (a, b) = (v[(i + 1) % 3], v[(i + 2) % 3]);
        let (dx, dy) = if sign > 0.0 {
            (f64::from(b[0]) - f64::from(a[0]), f64::from(b[1]) - f64::from(a[1]))
        } else {
            (f64::from(a[0]) - f64::from(b[0]), f64::from(a[1]) - f64::from(b[1]))
        };
        dy < 0.0 || (dy == 0.0 && dx > 0.0)
    };
    let own = [owns(0), owns(1), owns(2)];
    let min_x = v.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
    let max_x = v.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
    let min_y = v.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
    let max_y = v.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
    // The pixels whose centres can be inside: floor(min - 0.5) + 1 ... ceil(max - 0.5).
    let first = |low: f32, bound: i32| (((f64::from(low) - 0.5).ceil()) as i64).max(i64::from(bound)) as i32;
    let last = |high: f32, bound: i32| (((f64::from(high) - 0.5).floor()) as i64 + 1).min(i64::from(bound)) as i32;
    let (x0, x1) = (first(min_x, bounds.left), last(max_x, bounds.right));
    let (y0, y1) = (first(min_y, bounds.top), last(max_y, bounds.bottom));
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let e = [edge(0, px, py), edge(1, px, py), edge(2, px, py)];
            let inside = (0..3).all(|i| e[i] > 0.0 || (e[i] == 0.0 && own[i]));
            if inside {
                let norm = sign * total;
                emit(
                    x,
                    y,
                    [(e[0] / norm) as f32, (e[1] / norm) as f32, (e[2] / norm) as f32],
                )?;
            }
        }
    }
    Ok(Some(winding))
}

#[test]
fn a_fragment_fault_stops_the_scan_in_row_order() {
    let bounds = Bounds { left: 0, top: 0, right: 4, bottom: 4 };
    let mut visited = Vec::new();
    let result = try_triangle([[0., 0.], [4., 0.], [0., 4.]], bounds, |x, y, _| {
        visited.push((x, y));
        if y == 1 { Err("fragment fault") } else { Ok(()) }
    });
    assert_eq!(result, Err("fragment fault"));
    assert_eq!(visited, [(0, 0), (1, 0), (2, 0), (0, 1)]);
}

/// Perspective-correct weights from screen-space ones: each is scaled by the vertex's 1/w and the
/// set renormalised. A vertex with a w of zero or less leaves the screen-space weights as they are.
pub fn perspective(weights: [f32; 3], w: [f32; 3]) -> [f32; 3] {
    if w.iter().any(|&w| w <= 0.0 || !w.is_finite()) {
        return weights;
    }
    let scaled = [weights[0] / w[0], weights[1] / w[1], weights[2] / w[2]];
    let sum = scaled[0] + scaled[1] + scaled[2];
    if sum == 0.0 {
        return weights;
    }
    [scaled[0] / sum, scaled[1] / sum, scaled[2] / sum]
}
