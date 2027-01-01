//! Exercise coverage and write ordering independently of the rasterizer's spans.
use ps2::gs::Gs;

fn vertex(g: &mut Gs, x: u32, y: u32, z: u32) {
    g.write_register(5, u64::from(x) | u64::from(y) << 16 | u64::from(z) << 32)
        .unwrap();
}

#[test]
fn aligned_sprite_clear_matches_individual_writes_with_wrapping_and_aliased_depth() {
    // The second horizontal page wraps around VRAM. A depth buffer on
    // top of the frame also aliases it at a different block in each page.
    for (z_page, z_format, masked) in [(0, 0x30, false), (511, 0x31, false), (511, 0x30, true)] {
        let mut gs = Gs::new();
        let mut expected = Gs::new();
        let colour = 0x0153_290e;
        let z = 0x643210;
        gs.write_register(0x4c, 511 | (2 << 16)).unwrap();
        gs.write_register(
            0x4e,
            u64::from(z_page) | u64::from(z_format & 15) << 24 | u64::from(masked) << 32,
        )
        .unwrap();
        gs.write_register(0x47, 3 << 16).unwrap();
        gs.write_register(0x4a, 1).unwrap();
        gs.write_register(0x40, 8 | (111 << 16) | (39 << 48))
            .unwrap();
        gs.write_register(0, 6).unwrap();
        gs.write_register(1, colour.into()).unwrap();
        vertex(&mut gs, 120 * 16, 40 * 16, 0);
        vertex(&mut gs, 0, 0, z);
        for y in 0..40 {
            for x in 8..112 {
                if !masked {
                    expected
                        .write_pixel(z_page * 8192, 128, z_format, x, y, z)
                        .unwrap();
                }
                expected
                    .write_pixel(511 * 8192, 128, 0, x, y, colour | 0x8000_0000)
                    .unwrap();
            }
        }
        assert!(
            gs.vram() == expected.vram(),
            "z page {z_page}, format {z_format}, mask {masked}"
        );
    }
}

#[test]
fn triangle_spans_match_pointwise_top_left_coverage_in_both_windings() {
    const OFFSET: i32 = 128;
    let mut gs = Gs::new();
    gs.write_register(0x18, OFFSET as u64 | (OFFSET as u64) << 32)
        .unwrap();
    gs.write_register(0x4c, 1 << 16).unwrap();
    gs.write_register(0x40, 2 | (28 << 16) | (3 << 32) | (29 << 48))
        .unwrap();
    gs.write_register(0, 3).unwrap();
    let mut expected = [[0u32; 32]; 32];
    let mut rng = 12487_u32;
    let mut coord = || {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        (rng >> 22) as i32 - OFFSET
    };
    for colour in 1..=128u32 {
        let mut vertices = [(coord(), coord()), (coord(), coord()), (coord(), coord())];
        gs.write_register(1, colour.into()).unwrap();
        for (x, y) in vertices {
            vertex(&mut gs, (x + OFFSET) as u32, (y + OFFSET) as u32, 0);
        }
        let edge = |(x0, y0): (i32, i32), (x1, y1): (i32, i32), (x, y): (i32, i32)| {
            (x1 - x0) * (y - y0) - (y1 - y0) * (x - x0)
        };
        let area = edge(vertices[0], vertices[1], vertices[2]);
        if area < 0 {
            vertices.swap(0, 1);
        }
        for (y, row) in expected.iter_mut().enumerate() {
            for (x, pixel) in row.iter_mut().enumerate() {
                let inside = (0..3).all(|i| {
                    let a = vertices[i];
                    let b = vertices[(i + 1) % 3];
                    let w = edge(a, b, (x as i32 * 16, y as i32 * 16));
                    w > 0 || (w == 0 && (b.1 < a.1 || (a.1 == b.1 && b.0 > a.0)))
                });
                if area != 0 && inside && (2..=28).contains(&x) && (3..=29).contains(&y) {
                    *pixel = colour;
                }
                assert_eq!(
                    gs.read_pixel(0, 64, 0, x as u32, y as u32).unwrap(),
                    *pixel,
                    "triangle {vertices:?}, ({x},{y})"
                );
            }
        }
    }
}

#[test]
fn source_over_blends_each_channel_with_the_original_signed_rounding() {
    let mut gs = Gs::new();
    gs.write_register(0x4c, (1 << 16) | (0xff00_0000 << 32))
        .unwrap();
    gs.write_register(0x42, 0x44).unwrap();
    gs.write_register(0x46, 1).unwrap();
    gs.write_register(0, 0x40).unwrap();
    let dest = 0x351e_f3ff_u32;
    for alpha in 0..=255 {
        let src = 0x00ee_7400_u32 | (alpha << 24);
        gs.write_pixel(0, 64, 0, 0, 0, dest).unwrap();
        gs.write_register(1, src.into()).unwrap();
        vertex(&mut gs, 0, 0, 0);
        let mut expected = dest & 0xff00_0000;
        for shift in [0, 8, 16] {
            let a = ((src >> shift) & 255) as i32;
            let b = ((dest >> shift) & 255) as i32;
            let c = b + (((a - b) * alpha as i32) >> 7);
            expected |= (c.clamp(0, 255) as u32) << shift;
        }
        assert_eq!(
            gs.read_pixel(0, 64, 0, 0, 0).unwrap(),
            expected,
            "alpha {alpha}"
        );
    }
}

#[test]
fn reverse_subtract_clamps_each_colour_lane_and_preserves_source_alpha() {
    let mut gs = Gs::new();
    gs.write_register(0x4c, 1 << 16).unwrap();
    gs.write_register(0x42, 0x81).unwrap();
    gs.write_register(0x46, 1).unwrap();
    gs.write_register(0, 0x40).unwrap();
    gs.write_pixel(0, 64, 0, 0, 0, 0x20ff_11a0).unwrap();
    gs.write_register(1, 0x8002_e055).unwrap();
    vertex(&mut gs, 0, 0, 0);
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 0).unwrap(), 0x80fd_004b);
}
