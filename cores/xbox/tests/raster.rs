use xbox::raster::{Bounds, Winding, area, perspective, triangle};

const ALL: Bounds = Bounds { left: -100, top: -100, right: 100, bottom: 100 };

fn covered(v: [[f32; 2]; 3], bounds: Bounds) -> Vec<(i32, i32)> {
    let mut pixels = Vec::new();
    triangle(v, bounds, |x, y, _| pixels.push((x, y)));
    pixels
}

#[test]
fn a_right_triangle_covers_the_pixels_whose_centres_are_inside_and_not_on_its_far_edge() {
    let pixels = covered([[0.0, 0.0], [4.0, 0.0], [0.0, 4.0]], ALL);
    // Centres (x + 0.5, y + 0.5) with x + y + 1 < 4; those on the hypotenuse (x + y = 3) are out.
    let mut expected: Vec<(i32, i32)> = (0..4)
        .flat_map(|y| (0..4).map(move |x| (x, y)))
        .filter(|&(x, y)| x + y < 3)
        .collect();
    expected.sort_by_key(|&(x, y)| (y, x));
    assert_eq!(pixels, expected);
    assert_eq!(pixels.len(), 6);
}

#[test]
fn the_two_triangles_of_a_rectangle_draw_each_pixel_once_in_either_winding() {
    let (l, t, r, b) = (1.0, 1.0, 6.0, 5.0);
    let corners = [[l, t], [r, t], [l, b], [r, b]];
    for flip in [false, true] {
        let mut counts = [[0u32; 8]; 8];
        let mut windings = Vec::new();
        for tri in [[0, 1, 2], [1, 3, 2]] {
            let mut v = tri.map(|i| corners[i]);
            if flip {
                v.swap(1, 2);
            }
            windings.push(triangle(v, ALL, |x, y, _| counts[y as usize][x as usize] += 1));
        }
        // Rows 1..5 and columns 1..6 exactly, once each.
        for (y, row) in counts.iter().enumerate() {
            for (x, &count) in row.iter().enumerate() {
                let inside = (1..5).contains(&y) && (1..6).contains(&x);
                assert_eq!(count, u32::from(inside), "pixel {x},{y} flip {flip}");
            }
        }
        let expected = if flip { Winding::Negative } else { Winding::Positive };
        assert_eq!(windings, [Some(expected), Some(expected)]);
    }
}

#[test]
fn the_edges_between_pixels_belong_to_one_triangle_even_off_the_pixel_grid() {
    // Two triangles meeting along a slanted edge through pixel centres: (0,0)-(6,6) is the
    // diagonal, passing through every centre (k + 0.5, k + 0.5).
    let upper = [[0.0, 0.0], [6.0, 0.0], [6.0, 6.0]];
    let lower = [[0.0, 0.0], [6.0, 6.0], [0.0, 6.0]];
    let mut counts = [[0u32; 6]; 6];
    for v in [upper, lower] {
        triangle(v, ALL, |x, y, _| counts[y as usize][x as usize] += 1);
    }
    assert!(counts.iter().flatten().all(|&c| c == 1), "{counts:?}");
}

#[test]
fn weights_sum_to_one_and_rebuild_the_centre() {
    let v = [[1.2, 0.7], [9.4, 2.1], [3.3, 8.8]];
    let mut seen = 0;
    triangle(v, ALL, |x, y, w| {
        seen += 1;
        assert!((w[0] + w[1] + w[2] - 1.0).abs() < 1e-5);
        assert!(w.iter().all(|&w| w >= 0.0));
        let rx: f32 = (0..3).map(|i| w[i] * v[i][0]).sum();
        let ry: f32 = (0..3).map(|i| w[i] * v[i][1]).sum();
        assert!((rx - (x as f32 + 0.5)).abs() < 1e-4 && (ry - (y as f32 + 0.5)).abs() < 1e-4);
    });
    assert!(seen > 20);
}

#[test]
fn a_triangle_without_area_draws_nothing_and_bounds_clip() {
    assert_eq!(triangle([[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]], ALL, |_, _, _| panic!()), None);
    assert_eq!(triangle([[0.0, 0.0], [0.0, 0.0], [0.0, 0.0]], ALL, |_, _, _| panic!()), None);
    assert_eq!(triangle([[0.0, 0.0], [f32::NAN, 1.0], [2.0, 5.0]], ALL, |_, _, _| panic!()), None);
    let big = [[-50.0, -50.0], [150.0, -50.0], [-50.0, 150.0]];
    let clipped = Bounds { left: 2, top: 3, right: 5, bottom: 7 };
    let pixels = covered(big, clipped);
    assert_eq!(pixels.len(), 12);
    assert!(pixels.iter().all(|&(x, y)| (2..5).contains(&x) && (3..7).contains(&y)));
    assert_eq!(area([0.0, 0.0], [4.0, 0.0], [0.0, 4.0]), 16.0);
}

#[test]
fn perspective_weights_favour_the_nearer_vertices() {
    assert_eq!(perspective([0.25, 0.25, 0.5], [2.0, 2.0, 2.0]), [0.25, 0.25, 0.5]);
    // Halfway along an edge between w = 1 and w = 3: the nearer vertex counts for 3/4.
    let p = perspective([0.5, 0.5, 0.0], [1.0, 3.0, 1.0]);
    assert!((p[0] - 0.75).abs() < 1e-6 && (p[1] - 0.25).abs() < 1e-6 && p[2] == 0.0);
    // A vertex at or behind the eye leaves the weights as they were.
    assert_eq!(perspective([0.5, 0.5, 0.0], [1.0, 0.0, 1.0]), [0.5, 0.5, 0.0]);
}
