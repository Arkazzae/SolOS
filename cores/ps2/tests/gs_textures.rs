use ps2::gs::{Gs, GsError, VRAM_SIZE, pixel_address};
const TBP: u32 = 0x10000;
const CBP: u32 = 0x20000;
fn setup() -> Gs {
    let mut g = Gs::new();
    g.write_register(0x4c, 1 << 16).unwrap();
    g.write_register(0x40, (31 << 16) | (31u64 << 48)).unwrap();
    g.write_register(0x4e, 32 | (1 << 32)).unwrap();
    g.write_register(0x46, 1).unwrap();
    g.write_register(1, (0x3f800000u64 << 32) | 0x80808080)
        .unwrap();
    g
}
fn tex(psm: u8, tw: u32, th: u32, function: u32, tcc: bool) -> u64 {
    u64::from(TBP / 256)
        | (2 << 14)
        | (u64::from(psm) << 20)
        | (u64::from(tw) << 26)
        | (u64::from(th) << 30)
        | (u64::from(tcc) << 34)
        | (u64::from(function) << 35)
}
fn pal(psm: u8, cpsm: u8, csm2: bool, csa: u32, cld: u32) -> u64 {
    tex(psm, 4, 4, 1, true)
        | (u64::from(CBP / 256) << 37)
        | (u64::from(cpsm) << 51)
        | (u64::from(csm2) << 55)
        | (u64::from(csa) << 56)
        | (u64::from(cld) << 61)
}
fn xy(x: u32, y: u32) -> u64 {
    u64::from(x * 16) | (u64::from(y * 16) << 16)
}
fn uv(g: &mut Gs, u: u32, v: u32) {
    g.write_register(3, u64::from(u) | (u64::from(v) << 16))
        .unwrap();
}
fn colour(g: &mut Gs, c: u32, q: f32) {
    g.write_register(1, u64::from(c) | (u64::from(q.to_bits()) << 32))
        .unwrap();
}
fn point(g: &mut Gs, x: u32, y: u32, u: u32, v: u32) -> u32 {
    g.write_register(0, (1 << 4) | (1 << 8)).unwrap();
    uv(g, u, v);
    g.write_register(5, xy(x, y)).unwrap();
    g.read_pixel(0, 64, 0, x, y).unwrap()
}
fn put(g: &mut Gs, psm: u8, x: u32, y: u32, c: u32) {
    g.write_pixel(TBP, 128, psm, x, y, c).unwrap();
}

#[test]
fn clipped_uv_sprite_matches_full_pipeline_with_wrapped_frame_and_depth() {
    let mut gs = setup();
    gs.write_register(0x4c, 511 | (2 << 16) | (0x2200_0000 << 32))
        .unwrap();
    gs.write_register(0x40, 4 | (91 << 16) | (3 << 32) | (35 << 48))
        .unwrap();
    gs.write_register(0x3b, 127 | (1 << 15)).unwrap();
    gs.write_register(6, tex(1, 7, 6, 0, true)).unwrap();
    gs.write_register(0, 0x156).unwrap();
    for y in 0..64 {
        for x in 0..128 {
            put(&mut gs, 1, x, y, (y << 16) | (x << 8) | (x ^ y));
        }
    }
    let mut general = gs.clone();
    // A zero dither matrix forces the general path without changing colours.
    general.write_register(0x45, 1).unwrap();
    general.write_register(0x44, 0).unwrap();
    for (ztst, z, zfmt, blend) in [
        (1, 17, 1, 0x44),
        (2, 17, 1, 0x81),
        (3, 5, 0, 0x44),
        (3, 27, 0, 0x44),
    ] {
        for target in [&mut gs, &mut general] {
            target.write_register(0x42, blend).unwrap();
            target.write_register(0x4e, 511 | (zfmt << 24)).unwrap();
            target
                .write_register(0x47, (1 << 16) | (ztst << 17))
                .unwrap();
            uv(target, 193 * 16, 75 * 16);
            target.write_register(5, xy(0, 0) + 6).unwrap();
            uv(target, 1, 3);
            target.write_register(5, xy(100, 40) | (z << 32)).unwrap();
        }
        assert!(gs.vram() == general.vram(), "ztst={ztst}, z={z}");
    }
}
fn palette(g: &mut Gs, cpsm: u8, index: u32, value: u32) {
    let j = (index & !0x18) | ((index & 8) << 1) | ((index & 16) >> 1);
    g.write_pixel(CBP, 64, cpsm, j & 15, j >> 4, value).unwrap();
}

#[test]
fn indexed_swizzle_known_addresses_and_page_bijections() {
    for (psm, x, y, expected) in [
        (0x13, 0, 0, 0),
        (0x13, 1, 0, 4),
        (0x13, 8, 0, 2),
        (0x13, 0, 2, 33),
        (0x13, 0, 4, 96),
        (0x13, 16, 0, 256),
        (0x13, 0, 16, 512),
        (0x13, 128, 0, 8192),
        (0x14, 0, 0, 0),
        (0x14, 1, 0, 4),
        (0x14, 8, 0, 1),
        (0x14, 0, 2, 32),
        (0x14, 0, 4, 96),
        (0x14, 32, 0, 512),
        (0x14, 0, 16, 256),
        (0x14, 0, 128, 8192),
    ] {
        assert_eq!(
            pixel_address(0, 128, psm, x, y).unwrap(),
            expected,
            "PSM{psm:x} {x},{y}"
        );
    }
    for (psm, height) in [(0x13, 64), (0x14, 128)] {
        let mut g = Gs::new();
        let mut counts = vec![0u8; 8192];
        for y in 0..height {
            for x in 0..128 {
                counts[pixel_address(0, 128, psm, x, y).unwrap()] += 1;
                g.write_pixel(
                    0,
                    128,
                    psm,
                    x,
                    y,
                    (x + 3 * y) & if psm == 0x13 { 255 } else { 15 },
                )
                .unwrap();
            }
        }
        assert!(counts.iter().all(|c| *c == if psm == 0x13 { 1 } else { 2 }));
        for y in 0..height {
            for x in 0..128 {
                assert_eq!(
                    g.read_pixel(0, 128, psm, x, y).unwrap(),
                    (x + 3 * y) & if psm == 0x13 { 255 } else { 15 }
                );
            }
        }
        assert!(pixel_address(0xffff_ff00, 128, psm, 127, 2047).unwrap() < VRAM_SIZE);
    }
}

#[test]
fn high_index_formats_preserve_other_channels_and_nibbles() {
    let mut g = Gs::new();
    g.write_pixel(TBP, 128, 0, 0, 0, 0xab123456).unwrap();
    assert_eq!(g.read_pixel(TBP, 128, 0x1b, 0, 0).unwrap(), 0xab);
    g.write_pixel(TBP, 128, 0x24, 0, 0, 3).unwrap();
    assert_eq!(g.read_pixel(TBP, 128, 0, 0, 0).unwrap(), 0xa3123456);
    g.write_pixel(TBP, 128, 0x2c, 0, 0, 5).unwrap();
    assert_eq!(g.read_pixel(TBP, 128, 0, 0, 0).unwrap(), 0x53123456);
}

#[test]
fn texa_expands_24_and_16_bit_texture_alpha_with_black_transparency() {
    for (psm, raw, texa, expected) in [
        (0, 0x77112233, 0, 0x77112233),
        (1, 0x112233, 0x55, 0x55112233),
        (1, 0, 0x8055, 0),
        (1, 1, 0x8055, 0x55000001),
        (2, 0x001f, 0x66u64 << 32 | 0x22, 0x220000f8),
        (2, 0x801f, 0x66u64 << 32 | 0x22, 0x660000f8),
        (2, 0, 0x66u64 << 32 | 0x8022, 0),
        (2, 0x8000, 0x66u64 << 32 | 0x8022, 0x66000000),
        (0xa, 0x03e0, 0x22, 0x2200f800),
    ] {
        let mut g = setup();
        put(&mut g, psm, 0, 0, raw);
        g.write_register(0x3b, texa).unwrap();
        g.write_register(6, tex(psm, 0, 0, 1, true)).unwrap();
        assert_eq!(point(&mut g, 0, 0, 0, 0), expected, "PSM{psm:x} raw{raw:x}");
    }
}

#[test]
fn texture_colour_functions_and_tcc_are_independent_of_vertex_alpha_blending() {
    // Vertex RGB=(64,128,192), A=32. Texture RGB=(128,64,32), A=64.
    for (function, tcc, expected) in [
        (0, false, 0x20304040),
        (0, true, 0x10304040),
        (1, false, 0x20204080),
        (1, true, 0x40204080),
        (2, false, 0x20506060),
        (2, true, 0x60506060),
        (3, false, 0x20506060),
        (3, true, 0x40506060),
    ] {
        let mut g = setup();
        put(&mut g, 0, 0, 0, 0x40204080);
        colour(&mut g, 0x20c08040, 1.0);
        g.write_register(6, tex(0, 0, 0, function, tcc)).unwrap();
        assert_eq!(
            point(&mut g, 0, 0, 0, 0),
            expected,
            "TFX{function} TCC{tcc}"
        );
    }
    let mut g = setup();
    put(&mut g, 0, 0, 0, 0xffffffff);
    colour(&mut g, 0xffffffff, 1.);
    g.write_register(6, tex(0, 0, 0, 2, true)).unwrap();
    assert_eq!(point(&mut g, 0, 0, 0, 0), u32::MAX);
}

#[test]
fn clamp_repeat_region_clamp_and_region_repeat_use_each_axis() {
    for (mode, min, max, u, expected) in [
        (0, 0, 0, 5, 1),
        (1, 0, 0, 5, 3),
        (2, 1, 2, 0, 1),
        (2, 1, 2, 5, 2),
        (3, 1, 2, 0, 2),
        (3, 1, 2, 5, 3),
    ] {
        let mut g = setup();
        for x in 0..4 {
            put(&mut g, 0, x, 0, 0x80000000 | x);
        }
        g.write_register(6, tex(0, 2, 0, 1, true)).unwrap();
        g.write_register(8, mode | (min << 4) | (max << 14))
            .unwrap();
        assert_eq!(point(&mut g, 0, 0, u * 16, 0), 0x80000000 | expected);
    }
    let mut g = setup();
    put(&mut g, 0, 0, 2, 0x80765432);
    g.write_register(6, tex(0, 0, 2, 1, true)).unwrap();
    g.write_register(8, (2 << 2) | (2u64 << 24) | (2u64 << 34))
        .unwrap();
    assert_eq!(point(&mut g, 0, 0, 0, 0), 0x80765432);
}

#[test]
fn bilinear_filter_uses_half_texel_origin_four_bit_weights_and_address_modes() {
    let mut g = setup();
    g.write_register(6, tex(0, 1, 1, 1, true)).unwrap();
    for (x, y, c) in [
        (0, 0, 0x80000000),
        (1, 0, 0x80000080),
        (0, 1, 0x80008000),
        (1, 1, 0x80800000),
    ] {
        put(&mut g, 0, x, y, c);
    }
    g.write_register(0x14, 1 << 5).unwrap();
    assert_eq!(point(&mut g, 0, 0, 16, 16), 0x80202020);
    assert_eq!(point(&mut g, 1, 0, 8, 8), 0x80000000);
    g.write_register(8, 1 | (1 << 2)).unwrap(); // clamp both axes.
    assert_eq!(point(&mut g, 2, 0, 0, 0), 0x80000000);
    g.write_register(8, 0).unwrap(); // repeat samples opposite edges at 0.
    assert_eq!(point(&mut g, 3, 0, 0, 0), 0x80202020);
}

#[test]
fn indexed_bilinear_wraps_both_axes_and_truncates_between_the_two_filters() {
    let mut g = setup();
    let colours = [0xff00_73ff, 0x097f_2a01, 0x0001_ff57, 0x8002_ece3];
    for (i, &c) in colours.iter().enumerate() {
        let index = 252 + i as u32;
        palette(&mut g, 0, index, c);
        put(&mut g, 0x13, [15, 0][i % 2], [15, 0][i / 2], index);
    }
    g.write_register(6, pal(0x13, 0, false, 0, 1)).unwrap();
    g.write_register(0x14, 0x60).unwrap();
    for fv in 0..16 {
        for fu in 0..16 {
            let mut expected = 0;
            for shift in [0, 8, 16, 24] {
                let [a, b, c, d] = colours.map(|v| (v >> shift) & 255);
                let first = (a * (16 - fu) + b * fu) / 16;
                let second = (c * (16 - fu) + d * fu) / 16;
                expected |= ((first * (16 - fv) + second * fv) / 16) << shift;
            }
            assert_eq!(
                point(&mut g, 0, 0, 248 + fu, 248 + fv),
                expected,
                "{fu},{fv}"
            );
        }
    }
}

#[test]
fn csm1_palettes_resolve_all_indices_for_32_and_16_bit_cluts() {
    for (psm, cpsm, count) in [
        (0x13, 0, 256),
        (0x14, 0, 16),
        (0x13, 2, 256),
        (0x14, 0xa, 16),
    ] {
        let mut g = setup();
        g.write_register(0x3b, 0x80u64 << 32 | 0x40).unwrap();
        for i in 0..count {
            palette(
                &mut g,
                cpsm,
                i,
                if cpsm == 0 {
                    0x80000000 | (i * 0x010101)
                } else {
                    0x8000 | (i & 31)
                },
            );
            put(&mut g, psm, i & 15, i >> 4, i);
        }
        g.write_register(6, pal(psm, cpsm, false, 0, 1)).unwrap();
        for i in 0..count {
            let expected = if cpsm == 0 {
                0x80000000 | (i * 0x010101)
            } else {
                0x80000000 | ((i & 31) << 3)
            };
            assert_eq!(
                point(&mut g, i & 15, i >> 4, (i & 15) * 16, (i >> 4) * 16),
                expected,
                "PSM{psm:x} CPSM{cpsm:x} i{i}"
            );
        }
    }
}

#[test]
fn clut_load_controls_retain_cache_and_compare_cbp_banks() {
    let mut g = setup();
    put(&mut g, 0x14, 0, 0, 0);
    palette(&mut g, 0, 0, 0x80112233);
    g.write_register(6, pal(0x14, 0, false, 0, 2)).unwrap();
    palette(&mut g, 0, 0, 0x80445566);
    g.write_register(6, pal(0x14, 0, false, 0, 0)).unwrap();
    assert_eq!(point(&mut g, 0, 0, 0, 0), 0x80112233);
    g.write_register(6, pal(0x14, 0, false, 0, 4)).unwrap();
    assert_eq!(point(&mut g, 1, 0, 0, 0), 0x80112233);
    g.write_register(6, pal(0x14, 0, false, 0, 1)).unwrap();
    assert_eq!(point(&mut g, 2, 0, 0, 0), 0x80445566);
    palette(&mut g, 0, 0, 0x80778899);
    g.write_register(6, pal(0x14, 0, false, 0, 3)).unwrap();
    assert_eq!(point(&mut g, 3, 0, 0, 0), 0x80778899);
    palette(&mut g, 0, 0, 0x80aabbcc);
    g.write_register(6, pal(0x14, 0, false, 0, 5)).unwrap();
    assert_eq!(point(&mut g, 4, 0, 0, 0), 0x80778899);
    g.write_register(6, pal(0x14, 0, false, 0, 7)).unwrap();
    assert_eq!(point(&mut g, 5, 0, 0, 0), 0x80778899);
}

#[test]
fn csa_banks_preserve_other_palettes_and_tex2_updates_only_its_subset() {
    let mut g = setup();
    put(&mut g, 0x14, 0, 0, 3);
    palette(&mut g, 0, 3, 0x80000011);
    let original = pal(0x14, 0, false, 0, 1);
    g.write_register(6, original).unwrap();
    palette(&mut g, 0, 3, 0x80000022);
    g.write_register(6, pal(0x14, 0, false, 2, 1)).unwrap();
    assert_eq!(point(&mut g, 0, 0, 0, 0), 0x80000022);
    g.write_register(0x16, pal(0x14, 0, false, 0, 0)).unwrap();
    assert_eq!(point(&mut g, 1, 0, 0, 0), 0x80000011);
    let mask = (0x3fu64 << 20) | (!0u64 << 37);
    assert_eq!(g.register(6).unwrap() & !mask, original & !mask);
}

#[test]
fn csm2_texclut_uses_linear_source_row_and_offset_in_both_clut_formats() {
    for cpsm in [0, 2] {
        let mut g = setup();
        put(&mut g, 0x13, 0, 0, 27);
        g.write_register(0x3b, 0x80u64 << 32).unwrap();
        g.write_register(0x1c, 2 | (1 << 6) | (3 << 12)).unwrap();
        let raw = if cpsm == 0 { 0x80887766 } else { 0x801f };
        g.write_pixel(CBP, 128, cpsm, 16 + 27, 3, raw).unwrap();
        g.write_register(6, pal(0x13, cpsm, true, 0, 1)).unwrap();
        assert_eq!(
            point(&mut g, 0, 0, 0, 0),
            if cpsm == 0 { raw } else { 0x800000f8 }
        );
    }
}

#[test]
fn indexed_host_transfer_uploads_packed_pixels_and_preserves_unused_nibble() {
    for (psm, width, data) in [(0x13, 3, 0x0000000000030201), (0x14, 3, 0x321)] {
        let mut g = setup();
        g.write_pixel(TBP, 128, psm, 3, 0, 15).unwrap();
        g.write_register(
            0x50,
            (u64::from(TBP / 256) << 32) | (2 << 48) | (u64::from(psm) << 56),
        )
        .unwrap();
        g.write_register(0x52, width | 1 << 32).unwrap();
        g.write_register(0x53, 0).unwrap();
        g.write_hwreg(data).unwrap();
        for x in 0..3 {
            assert_eq!(g.read_pixel(TBP, 128, psm, x, 0).unwrap(), x + 1);
        }
        assert_eq!(g.read_pixel(TBP, 128, psm, 3, 0).unwrap(), 15);
    }
}

#[test]
fn textured_sprite_interpolates_uv_and_uses_second_vertex_colour() {
    let mut g = setup();
    for i in 0..4 {
        put(&mut g, 0, i, 0, 0x80000010 + i);
    }
    g.write_register(6, tex(0, 2, 0, 1, true)).unwrap();
    g.write_register(0, 6 | (1 << 4) | (1 << 8) | 8).unwrap();
    colour(&mut g, 0, 1.);
    uv(&mut g, 0, 0);
    g.write_register(5, xy(0, 0)).unwrap();
    colour(&mut g, 0x80808080, 1.);
    uv(&mut g, 64, 16);
    g.write_register(5, xy(4, 1)).unwrap();
    for x in 0..4 {
        assert_eq!(g.read_pixel(0, 64, 0, x, 0).unwrap(), 0x80000010 + x);
    }
}

#[test]
fn stq_triangle_divides_interpolated_coordinates_by_interpolated_q() {
    let mut g = setup();
    for x in 0..4 {
        for y in 0..4 {
            put(&mut g, 0, x, y, 0x80000000 | x | (y << 8));
        }
    }
    g.write_register(6, tex(0, 2, 2, 1, true)).unwrap();
    g.write_register(0, 3 | (1 << 4)).unwrap();
    for (x, y, s, t, q) in [
        (0, 0, 0f32, 0f32, 1f32),
        (4, 0, 2., 0., 2.),
        (0, 4, 0., 1., 1.),
    ] {
        colour(&mut g, 0x80808080, q);
        g.write_register(2, u64::from(s.to_bits()) | (u64::from(t.to_bits()) << 32))
            .unwrap();
        g.write_register(5, xy(x, y)).unwrap();
    }
    // At (1,1): S=.5,T=.25,Q=1.25 -> U=1.6,V=.8 -> texel(1,0).
    assert_eq!(g.read_pixel(0, 64, 0, 1, 1).unwrap(), 0x80000001);
}

#[test]
fn gouraud_triangle_interpolates_rgba_and_flat_mode_keeps_last_vertex() {
    for gouraud in [false, true] {
        let mut g = setup();
        g.write_register(0, 3 | if gouraud { 8 } else { 0 })
            .unwrap();
        for (x, y, c) in [(0, 0, 0x80000080), (4, 0, 0x80008000), (0, 4, 0x80800000)] {
            colour(&mut g, c, 1.);
            g.write_register(5, xy(x, y)).unwrap();
        }
        assert_eq!(
            g.read_pixel(0, 64, 0, 1, 1).unwrap(),
            if gouraud { 0x80202040 } else { 0x80800000 }
        );
    }
}

#[test]
fn alpha_blending_uses_fix_source_destination_and_colclamp_after_signed_math() {
    for (alpha, clamp, source, destination, expected) in [
        (0x44, 1, 0x400000c8, 0x80000064, 0x40000096), // (Cs-Cd)*As/128+Cd.
        (0x68 | (64u64 << 32), 1, 0x400000c8, 0x80000064, 0x400000c8), // (Cs-0)*FIX/128+Cd.
        (0xa8 | (255u64 << 32), 1, 0x800000ff, 0, 0x800000ff), // (Cs-0)*FIX/128+0.
        (0xa8 | (255u64 << 32), 0, 0x800000ff, 0, 0x800000fc),
        (0x54, 1, 0x80000064, 0x400000c8, 0x80000096), // Destination alpha=64.
        (0xa2 | (64u64 << 32), 1, 0x80000014, 0, 0x80000000),
        (0xa2 | (64u64 << 32), 0, 0x80000014, 0, 0x800000f6),
        (0x44, 1, 0x01000000, 0x00000001, 0x01000000), // Negative product floors before D.
    ] {
        let mut g = setup();
        g.write_pixel(0, 64, 0, 0, 0, destination).unwrap();
        colour(&mut g, source, 1.);
        g.write_register(0x42, alpha).unwrap();
        g.write_register(0x46, clamp).unwrap();
        g.write_register(0, 1 << 6).unwrap();
        g.write_register(5, xy(0, 0)).unwrap();
        assert_eq!(
            g.read_pixel(0, 64, 0, 0, 0).unwrap(),
            expected,
            "ALPHA{alpha:x}"
        );
    }
}

#[test]
fn pabe_skips_blend_for_low_source_alpha_and_fba_is_after_blend() {
    let mut g = setup();
    g.write_pixel(0, 64, 0, 0, 0, 0x80000080).unwrap();
    colour(&mut g, 0x40000020, 1.);
    g.write_register(0x42, 0x44).unwrap();
    g.write_register(0x49, 1).unwrap();
    g.write_register(0x4a, 1).unwrap();
    g.write_register(0, 1 << 6).unwrap();
    g.write_register(5, xy(0, 0)).unwrap();
    assert_eq!(g.read_pixel(0, 64, 0, 0, 0).unwrap(), 0xc0000020);
}

#[test]
fn gif_paths_keep_packet_parsers_and_q_independent() {
    let mut g = setup();
    let tag = 1u128 | (2u128 << 60) | (0x12u128 << 64);
    g.push_gif_path(1, tag).unwrap();
    g.push_gif_path(1, u128::from(2f32.to_bits()) << 64)
        .unwrap();
    g.push_gif_path(3, tag).unwrap();
    g.push_gif_path(3, u128::from(4f32.to_bits()) << 64)
        .unwrap();
    assert!(g.gif_busy(1) && g.gif_busy(3));
    assert!(!g.gif_busy(2));
    g.push_gif_path(1, 0x80).unwrap();
    assert_eq!(g.register(1).unwrap() >> 32, u64::from(2f32.to_bits()));
    assert!(!g.gif_busy(1) && g.gif_busy(3));
    g.push_gif(0x40).unwrap();
    assert_eq!(g.register(1).unwrap() >> 32, u64::from(4f32.to_bits()));
    assert!(!g.gif_busy(3));
    assert!(!g.gif_image(3));
    assert!(g.push_gif_path(0, 0).is_err());
    assert!(!g.gif_busy(9));
}

#[test]
fn tex1_selects_magnification_or_minification_from_fixed_lod_and_q() {
    let mut g = setup();
    put(&mut g, 0, 0, 0, 0x80000000);
    put(&mut g, 0, 1, 0, 0x80000080);
    g.write_register(6, tex(0, 1, 0, 1, true)).unwrap();
    g.write_register(0x14, 1 | (1 << 6)).unwrap(); // LCM fixed, K=0, MAG nearest.
    assert_eq!(point(&mut g, 0, 0, 16, 8), 0x80000080);
    g.write_register(0x14, 1 | (1 << 6) | (16u64 << 32))
        .unwrap(); // K=1, MIN bilinear.
    assert_eq!(point(&mut g, 1, 0, 16, 8), 0x80000040);
    g.write_register(0x14, 1 << 6).unwrap();
    g.write_register(0, 1 << 4).unwrap();
    colour(&mut g, 0x80808080, 0.5);
    g.write_register(
        2,
        u64::from(0.25f32.to_bits()) | (u64::from(0.25f32.to_bits()) << 32),
    )
    .unwrap();
    g.write_register(5, xy(2, 0)).unwrap(); // STQ gives U=1,V=.5, LOD=1.
    assert_eq!(g.read_pixel(0, 64, 0, 2, 0).unwrap(), 0x80000040);
}

/// MMIN 6 and 7 are reserved; a game that leaves one in TEX1 is not refused: the filter follows the
/// low bit and there are no mipmaps.
#[test]
fn reserved_minification_filters_filter_by_their_low_bit() {
    for (mmin, expected) in [
        (0u64, 0x80000080),
        (1, 0x80000040),
        (6, 0x80000080),
        (7, 0x80000040),
    ] {
        let mut g = setup();
        put(&mut g, 0, 0, 0, 0x80000000);
        put(&mut g, 0, 1, 0, 0x80000080);
        g.write_register(6, tex(0, 1, 0, 1, true)).unwrap();
        // LCM fixed, MXL 0, K=1 (a level of 1), the MMIN under test.
        g.write_register(0x14, 1 | (mmin << 6) | (16u64 << 32))
            .unwrap();
        assert_eq!(point(&mut g, 1, 0, 16, 8), expected, "MMIN {mmin}");
    }
}

#[test]
fn thirty_two_bit_i8_csa_clamps_palette_banks_and_keeps_unloaded_entries() {
    let mut g = setup();
    for i in 0..256 {
        palette(&mut g, 0, i, 0x80000000 | i);
    }
    put(&mut g, 0x13, 0, 0, 0);
    put(&mut g, 0x13, 1, 0, 223);
    put(&mut g, 0x13, 2, 0, 255);
    g.write_register(6, pal(0x13, 0, false, 0, 1)).unwrap();
    g.write_register(6, pal(0x13, 0, false, 2, 0)).unwrap();
    for (x, expected) in [(0, 32), (1, 255), (2, 255)] {
        assert_eq!(point(&mut g, x, 0, x * 16, 0), 0x80000000 | expected);
    }
    palette(&mut g, 0, 0, 0x80000099);
    g.write_register(6, pal(0x13, 0, false, 1, 1)).unwrap(); // Reloads banks1..15 only.
    g.write_register(6, pal(0x13, 0, false, 0, 0)).unwrap();
    assert_eq!(point(&mut g, 3, 0, 0, 0), 0x80000000);
}

#[test]
fn clut_is_shared_between_contexts_but_texa_expansion_happens_when_sampling() {
    let mut g = setup();
    put(&mut g, 0x14, 0, 0, 1);
    palette(&mut g, 2, 1, 31);
    g.write_register(6, pal(0x14, 2, false, 0, 1)).unwrap();
    g.write_register(0x3b, 0x22).unwrap();
    assert_eq!(point(&mut g, 0, 0, 0, 0), 0x220000f8);
    g.write_register(0x3b, 0x55).unwrap();
    assert_eq!(point(&mut g, 1, 0, 0, 0), 0x550000f8);
    palette(&mut g, 2, 1, 0x03e0);
    g.write_register(7, pal(0x14, 2, false, 0, 1)).unwrap();
    assert_eq!(point(&mut g, 2, 0, 0, 0), 0x5500f800);
}

#[test]
fn csm1_reads_known_physical_palette_offsets_without_linearizing_vram() {
    // Published GSTables CLUT permutations, expressed as physical word/halfword offsets.
    for (cpsm, offsets) in [
        (0, [0, 1, 4, 5, 2, 64, 16, 128]),
        (2, [0, 2, 8, 10, 4, 1, 32, 128]),
    ] {
        let mut g = setup();
        g.write_register(0x3b, 0x80u64 << 32 | 0x80).unwrap();
        for y in 0..32 {
            for x in 0..64 {
                let word = ((pixel_address(CBP, 64, 0, x, y).unwrap() - CBP as usize) / 4) as u32;
                let raw = if cpsm == 0 {
                    0x80000000 | word
                } else {
                    (0x8000 | ((word * 2) & 31)) | ((0x8000 | ((word * 2 + 1) & 31)) << 16)
                };
                g.write_pixel(CBP, 64, 0, x, y, raw).unwrap();
            }
        }
        for (x, index) in [0, 1, 2, 3, 8, 16, 32, 128].into_iter().enumerate() {
            put(&mut g, 0x13, x as u32, 0, index);
        }
        g.write_register(6, pal(0x13, cpsm, false, 0, 1)).unwrap();
        for (x, offset) in offsets.into_iter().enumerate() {
            let expected = if cpsm == 0 {
                0x80000000 | offset
            } else {
                0x80000000 | ((offset & 31) << 3)
            };
            assert_eq!(
                point(&mut g, x as u32, 0, x as u32 * 16, 0),
                expected,
                "CPSM{cpsm:x} x{x}"
            );
        }
    }
}

#[test]
fn nonfinite_coordinates_do_not_draw_a_placeholder() {
    let mut g = setup();
    put(&mut g, 0, 0, 0, 0xffffffff);
    g.write_register(6, tex(0, 0, 0, 1, true)).unwrap();
    g.write_register(0, 1 << 4).unwrap();
    colour(&mut g, 0x80808080, 0.);
    assert!(matches!(
        g.write_register(5, 0),
        Err(GsError::Unsupported(_))
    ));
    assert_eq!(g.draws(), 0);
    assert_eq!(g.read_pixel(0, 64, 0, 0, 0).unwrap(), 0);
}

#[test]
fn mtba_latches_three_levels_on_tex0_and_keeps_manual_overrides() {
    let mut g = setup();
    let texture = tex(0, 8, 2, 1, true);
    g.write_register(6, texture).unwrap();
    g.write_register(0x14, 1 << 9).unwrap();
    assert_eq!(g.register(0x34), Some(0));
    g.write_register(0x36, 0x1234).unwrap();
    g.write_register(6, texture).unwrap();
    // TW=8 gives 256x256 CT32, even with TBW=2 and TH=2. The first
    // three levels follow 1024, 256 and 64 blocks of 256 bytes.
    let table = 0x8500 | (0x4600u64 << 20) | (0x4640u64 << 40);
    assert_eq!(g.register(0x34), Some(table));
    assert_eq!(g.register(0x35), Some(0));
    assert_eq!(g.register(0x36), Some(0x1234));
    assert_eq!(g.register(0x14), Some(1 << 9)); // MXL unchanged
    for (level, base) in [(1u64, 0x500), (2, 0x600), (3, 0x640)] {
        let value = 0x8000_0000 | base;
        g.write_pixel(base * 256, 128, 0, 0, 0, value).unwrap();
        g.write_register(0x14, (1 << 9) | (2 << 6) | (3 << 2) | (level << 36))
            .unwrap();
        assert_eq!(point(&mut g, 0, 0, 0, 0), value);
    }
    // Explicit MIPTBP1 changes take effect immediately. A partial write
    // through TEX2 must not trigger the automatic calculation again.
    g.write_register(0x34, 0x4600u64 << 40).unwrap();
    g.write_register(0x16, 0).unwrap();
    assert_eq!(point(&mut g, 0, 0, 0, 0), 0x8000_0600);
}

#[test]
fn mtba_uses_storage_depth_and_wraps_each_pointer_in_gs_memory() {
    let mut g = setup();
    g.write_register(0x15, 1 << 9).unwrap();
    for (psm, blocks) in [
        (0, 16u64),
        (1, 16),
        (0x1b, 16),
        (0x24, 16),
        (0x2c, 16),
        (2, 8),
        (0xa, 8),
        (0x13, 4),
        (0x14, 2),
    ] {
        // A 32-pixel base, one block before wrap. Every level takes at
        // least one block and uses a stride of at least 64 pixels.
        g.write_register(7, tex(psm, 5, 5, 1, true) | 0x3fff)
            .unwrap();
        let first = 0x4000 + blocks - 1;
        let second = first + (blocks / 4).max(1);
        assert_eq!(
            g.register(0x35),
            Some(first | (second << 20) | ((second + 1) << 40)),
            "PSM {psm:#x}"
        );
    }
    g.write_register(7, tex(2, 10, 10, 1, true)).unwrap();
    let wide = 0x22100 | (0x12900u64 << 20) | (0xab00u64 << 40);
    assert_eq!(g.register(0x35), Some(wide));
    for (psm, tw) in [(0, 4), (0x30, 7), (0x32, 7), (0, 10), (0x1b, 10), (2, 11)] {
        g.write_register(7, tex(psm, tw, 5, 1, true)).unwrap();
        assert_eq!(g.register(0x35), Some(wide));
    }
    assert_eq!(g.register(0x34), Some(0));
}

#[test]
fn mip_tables_are_paired_by_level_group_then_context() {
    let mut g = setup();
    for index in [0x4c, 0x40, 0x4e] {
        g.write_register(index + 1, g.register(index).unwrap())
            .unwrap();
    }
    for index in 0x34..=0x37 {
        let base = u32::from(index) * 32;
        g.write_register(index, u64::from(base) | (1 << 14))
            .unwrap();
        g.write_pixel(base * 256, 64, 0, 0, 0, 0x8000_0000 | base)
            .unwrap();
    }
    for (ctx, level, table) in [(0, 1, 0x34), (1, 1, 0x35), (0, 4, 0x36), (1, 4, 0x37)] {
        g.write_register(6 + ctx, tex(0, 6, 6, 1, true)).unwrap();
        g.write_register(0x14 + ctx, (2 << 6) | (4 << 2) | (level << 36))
            .unwrap();
        g.write_register(0, (1 << 4) | (1 << 8) | (u64::from(ctx) << 9))
            .unwrap();
        g.write_register(5, 0).unwrap();
        assert_eq!(
            g.read_pixel(0, 64, 0, 0, 0).unwrap(),
            0x8000_0000 | (table * 32)
        );
    }
}

const MIP1: u32 = 0x30000;
const MIP2: u32 = 0x40000;
/// A 4x4 texture with its 2x2 and 1x1 mip levels in their own pages, each level one flat value,
/// drawn as decal points in UV mode where the LOD is K.
fn mip_machine(l0: u32, l1: u32, l2: u32) -> Gs {
    let mut g = setup();
    for (base, size, value) in [(TBP, 4, l0), (MIP1, 2, l1), (MIP2, 1, l2)] {
        for y in 0..size {
            for x in 0..size {
                g.write_pixel(base, 128, 0, x, y, value).unwrap();
            }
        }
    }
    g.write_register(6, tex(0, 2, 2, 1, true)).unwrap();
    // MIPTBP1: levels 1 and 2, each 128 pixels wide.
    let table = u64::from(MIP1 / 256) | (2 << 14) | (u64::from(MIP2 / 256) << 20) | (2 << 34);
    g.write_register(0x34, table).unwrap();
    g
}
fn mip_point(g: &mut Gs, mmin: u64, mxl: u64, k: i64) -> u32 {
    g.write_register(
        0x14,
        (mxl << 2) | (mmin << 6) | (((k & 0xfff) as u64) << 32),
    )
    .unwrap();
    // Texel (3.5, 0.5) of level 0: (1.75, 0.25) of level 1 and (0.875, 0.125) of level 2; bilinear
    // filtering reads the neighbours, which hold the same value.
    point(g, 4, 4, 3 * 16 + 8, 8)
}

#[test]
fn mipmapped_minification_picks_the_level_from_the_lod_and_clamps_it_to_mxl() {
    let (l0, l1, l2) = (0x8000_0011, 0x8000_0022, 0x8000_0033);
    // MMIN 2: the nearest level to the LOD (K in UV mode, in sixteenths), nearest texels.
    for (k, expected) in [
        (0, l0),
        (6, l0),  // 0.375
        (10, l1), // 0.625
        (16, l1),
        (32, l2),
        (80, l2),  // 5.0, past MXL 2
        (-16, l0), // magnification: level 0
    ] {
        let mut g = mip_machine(l0, l1, l2);
        assert_eq!(mip_point(&mut g, 2, 2, k), expected, "K {k}");
    }
    // The same with MXL 1: level 2 is out of reach.
    let mut g = mip_machine(l0, l1, l2);
    assert_eq!(mip_point(&mut g, 2, 1, 32), l1);
    // With MXL 0 the texture is not mipmapped at all.
    let mut g = mip_machine(l0, l1, l2);
    assert_eq!(mip_point(&mut g, 2, 0, 32), l0);
}

#[test]
fn trilinear_mipmapping_blends_the_two_levels_around_the_lod() {
    // Colour R 0x10 on level 0 and 0x30 on level 1: halfway is 0x20; alpha stays 0x80.
    for mmin in [3, 5] {
        let mut g = mip_machine(0x8000_0010, 0x8000_0030, 0x8000_0050);
        assert_eq!(mip_point(&mut g, mmin, 2, 8), 0x8000_0020, "MMIN {mmin}");
        let mut g = mip_machine(0x8000_0010, 0x8000_0030, 0x8000_0050);
        // At an exact level the other level has no weight; at MXL it is the last level.
        assert_eq!(mip_point(&mut g, mmin, 2, 16), 0x8000_0030);
        assert_eq!(mip_point(&mut g, mmin, 2, 40), 0x8000_0050);
    }
}
