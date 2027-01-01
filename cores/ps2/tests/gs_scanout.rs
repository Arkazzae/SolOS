use ps2::gs::{FieldParity, Gs, GsError, InterlaceMode, Scanout};

const BASE: u32 = 8192;
const PITCH: u32 = 128;

fn configure(
    gs: &mut Gs,
    circuit: u32,
    psm: u8,
    origin: (u32, u32),
    extent: (u32, u32),
    magnification: (u32, u32),
) {
    let offset = if circuit == 1 { 0x70 } else { 0x90 };
    gs.write_hw(0, 1 << (circuit - 1)).unwrap();
    gs.write_hw(
        offset,
        1 | (2 << 9)
            | (u64::from(psm) << 15)
            | (u64::from(origin.0) << 32)
            | (u64::from(origin.1) << 43),
    )
    .unwrap();
    gs.write_hw(
        offset + 16,
        (u64::from(magnification.0 - 1) << 23)
            | (u64::from(magnification.1 - 1) << 27)
            | (u64::from(extent.0 * magnification.0 - 1) << 32)
            | (u64::from(extent.1 * magnification.1 - 1) << 44)
            | 13
            | (35 << 12), // Display placement does not change the cropped source.
    )
    .unwrap();
}

fn colour(x: u32, y: u32) -> u32 {
    0x8000_0000 | (y << 8) | x
}

fn fill(gs: &mut Gs) {
    for y in 0..64 {
        for x in 0..PITCH {
            gs.write_pixel(BASE, PITCH, 0, x, y, colour(x, y)).unwrap();
        }
    }
}

fn expected(xs: std::ops::Range<u32>, ys: &[u32]) -> Vec<u32> {
    ys.iter()
        .flat_map(|&y| xs.clone().map(move |x| colour(x, y) | 0xff00_0000))
        .collect()
}

#[test]
fn field_mode_selects_lines_relative_to_odd_dby_across_swizzled_pages() {
    let mut gs = Gs::new();
    configure(&mut gs, 1, 0, (63, 31), (3, 4), (1, 1));
    fill(&mut gs);
    gs.write_hw(0x20, 1).unwrap();
    let even = gs.display_frame().unwrap();
    assert_eq!((even.width, even.height), (3, 2));
    assert_eq!(even.pixels, expected(63..66, &[31, 33]));
    assert_eq!(
        even.scanout,
        Scanout::Interlaced {
            field: FieldParity::Even,
            read_mode: InterlaceMode::Field,
            source_height: 4,
            display_height: 4,
        }
    );
    gs.vblank_field(true);
    let odd = gs.display_frame().unwrap();
    assert_eq!((odd.width, odd.height), (3, 2));
    assert_eq!(odd.pixels, expected(63..66, &[32, 34]));
    assert!(matches!(
        odd.scanout,
        Scanout::Interlaced {
            field: FieldParity::Odd,
            ..
        }
    ));
}

#[test]
fn frame_mode_reads_consecutive_half_height_source_for_both_fields() {
    let mut gs = Gs::new();
    configure(&mut gs, 2, 0, (63, 31), (3, 4), (1, 1));
    fill(&mut gs);
    gs.write_hw(0x20, 3).unwrap();
    for field in [FieldParity::Even, FieldParity::Odd] {
        let frame = gs.display_frame().unwrap();
        assert_eq!((frame.width, frame.height), (3, 2));
        assert_eq!(frame.pixels, expected(63..66, &[31, 32]));
        assert_eq!(
            frame.scanout,
            Scanout::Interlaced {
                field,
                read_mode: InterlaceMode::Frame,
                source_height: 2,
                display_height: 4,
            }
        );
        gs.vblank_field(true);
    }
}

#[test]
fn odd_display_extent_does_not_invent_a_final_line_for_the_odd_field() {
    for (smode2, mode, source_height, even_rows, odd_rows) in [
        (1, InterlaceMode::Field, 5, [7, 9, 11], [8, 10]),
        (3, InterlaceMode::Frame, 3, [7, 8, 9], [7, 8]),
    ] {
        let mut gs = Gs::new();
        configure(&mut gs, 1, 0, (2, 7), (2, 5), (1, 1));
        fill(&mut gs);
        gs.write_hw(0x20, smode2).unwrap();
        let even = gs.display_frame().unwrap();
        assert_eq!(even.height, 3);
        assert_eq!(even.pixels, expected(2..4, &even_rows));
        assert_eq!(
            even.scanout,
            Scanout::Interlaced {
                field: FieldParity::Even,
                read_mode: mode,
                source_height,
                display_height: 5,
            }
        );
        gs.vblank_field(true);
        let odd = gs.display_frame().unwrap();
        assert_eq!(odd.height, 2);
        assert_eq!(odd.pixels, expected(2..4, &odd_rows));
    }
}

#[test]
fn one_line_display_has_an_empty_odd_field_instead_of_a_duplicated_line() {
    for smode2 in [1, 3] {
        let mut gs = Gs::new();
        configure(&mut gs, 2, 0, (0, 0), (2, 1), (1, 1));
        gs.write_hw(0x20, smode2).unwrap();
        assert_eq!(gs.display_frame().unwrap().height, 1);
        gs.vblank_field(true);
        let odd = gs.display_frame().unwrap();
        assert_eq!((odd.width, odd.height), (2, 0));
        assert!(odd.pixels.is_empty());
        assert!(matches!(
            odd.scanout,
            Scanout::Interlaced {
                field: FieldParity::Odd,
                source_height: 1,
                display_height: 1,
                ..
            }
        ));
    }
}

#[test]
fn progressive_scanout_ignores_ffmd_and_field_without_changing_source_rows() {
    let mut gs = Gs::new();
    configure(&mut gs, 2, 0, (2, 4), (3, 5), (2, 2));
    fill(&mut gs);
    gs.write_hw(0x20, 2).unwrap();
    gs.vblank();
    let frame = gs.display_frame().unwrap();
    assert_eq!((frame.width, frame.height), (3, 5));
    assert_eq!(frame.scanout, Scanout::Progressive);
    assert_eq!(frame.pixels, expected(2..5, &[4, 5, 6, 7, 8]));
    gs.vblank_field(false);
    assert_eq!(gs.display_frame().unwrap(), frame);
}

#[test]
fn magnification_is_removed_before_field_selection_for_both_read_modes() {
    for (smode2, rows, source_height) in [(1, [3, 5, 7], 6), (3, [3, 4, 5], 3)] {
        let mut gs = Gs::new();
        configure(&mut gs, 1, 0, (1, 3), (2, 6), (3, 2));
        fill(&mut gs);
        gs.write_hw(0x20, smode2).unwrap();
        let frame = gs.display_frame().unwrap();
        assert_eq!((frame.width, frame.height), (2, 3));
        assert_eq!(frame.pixels, expected(1..3, &rows));
        assert!(matches!(
            frame.scanout,
            Scanout::Interlaced {
                source_height: height,
                display_height: 6,
                ..
            } if height == source_height
        ));
    }
}

#[test]
fn reading_a_later_field_uses_live_vram_and_never_weaves_previous_samples() {
    let mut gs = Gs::new();
    configure(&mut gs, 1, 0, (0, 0), (1, 4), (1, 1));
    gs.write_hw(0x20, 1).unwrap();
    gs.write_pixel(BASE, PITCH, 0, 0, 0, 0x80aa_0000).unwrap();
    let even = gs.display_frame().unwrap();
    assert_eq!(even.pixels, [0xffaa_0000, 0xff00_0000]);
    gs.vblank_field(true);
    gs.write_pixel(BASE, PITCH, 0, 0, 1, 0x8000_bb00).unwrap();
    assert_eq!(
        gs.display_frame().unwrap().pixels,
        [0xff00_bb00, 0xff00_0000]
    );
    gs.vblank_field(true);
    gs.write_pixel(BASE, PITCH, 0, 0, 0, 0x8000_00cc).unwrap();
    assert_eq!(
        gs.display_frame().unwrap().pixels,
        [0xff00_00cc, 0xff00_0000]
    );
    assert_eq!(even.pixels, [0xffaa_0000, 0xff00_0000]);
}

#[test]
fn supported_colour_formats_and_both_circuits_use_real_swizzled_pixels() {
    for circuit in [1, 2] {
        for (psm, raw, presented) in [
            (0, 0x1211_2233, 0xff11_2233),
            (1, 0x0011_2233, 0xff11_2233),
            (2, 0x801f, 0xff00_00f8),
            (0xa, 0x03e0, 0xff00_f800),
        ] {
            let mut gs = Gs::new();
            configure(&mut gs, circuit, psm, (63, 31), (2, 4), (1, 1));
            gs.write_hw(0x20, 1).unwrap();
            gs.write_pixel(BASE, PITCH, psm, 63, 31, raw).unwrap();
            gs.write_pixel(BASE, PITCH, psm, 64, 33, raw).unwrap();
            let frame = gs.display_frame().unwrap();
            assert_eq!(
                frame.pixels,
                [presented, 0xff00_0000, 0xff00_0000, presented]
            );
        }
    }
}

#[test]
fn actual_sotc_register_layout_returns_the_selected_field_with_correct_metadata() {
    let mut gs = Gs::new();
    gs.write_hw(0, 0x66).unwrap();
    gs.write_hw(0x10, 0x0000_0007_4080_4504).unwrap();
    gs.write_hw(0x20, 1).unwrap();
    gs.write_hw(0x90, 0x1400).unwrap();
    gs.write_hw(0xa0, 0x001b_f9ff_0183_227c).unwrap();
    gs.write_pixel(0, 640, 0, 0, 0, 0x8000_00ff).unwrap();
    gs.write_pixel(0, 640, 0, 0, 1, 0x8000_ff00).unwrap();
    let even = gs.display_frame().unwrap();
    assert_eq!((even.width, even.height), (640, 224));
    assert_eq!(even.pixels[0], 0xff00_00ff);
    assert_eq!(even.pixels.len(), 640 * 224);
    assert_eq!(
        even.scanout,
        Scanout::Interlaced {
            field: FieldParity::Even,
            read_mode: InterlaceMode::Field,
            source_height: 448,
            display_height: 448,
        }
    );
    gs.vblank_field(true);
    let odd = gs.display_frame().unwrap();
    assert_eq!((odd.width, odd.height), (640, 224));
    assert_eq!(odd.pixels[0], 0xff00_ff00);
    assert_eq!(gs.draws(), 0); // Reading a display cannot invent rendering work.
}

#[test]
fn disabled_indexed_and_invalid_layouts_remain_explicit_errors() {
    let mut gs = Gs::new();
    assert!(matches!(gs.display_frame(), Err(GsError::Invalid(_))));
    configure(&mut gs, 1, 0x13, (0, 0), (2, 4), (1, 1));
    gs.write_hw(0x20, 1).unwrap();
    assert!(matches!(gs.display_frame(), Err(GsError::Unsupported(_))));
    configure(&mut gs, 1, 0, (0, 0), (2, 4), (1, 1));
    // Circuit 2 with unsupported indexed PSM in dual-circuit mode
    gs.write_hw(0x90, 0x13 << 15).unwrap();
    gs.write_hw(0, 3).unwrap();
    assert!(matches!(gs.display_frame(), Err(GsError::Unsupported(_))));
    gs.write_hw(0, 1).unwrap();
    gs.write_hw(0x80, 15 << 23).unwrap(); // DW+1 cannot provide one magnified pixel.
    assert!(matches!(gs.display_frame(), Err(GsError::Invalid(_))));
}

#[test]
fn dual_circuit_and_background_merging_blend_layers() {
    let mut gs = Gs::new();
    // Configure Circuit 1 at BASE (0x2000)
    configure(&mut gs, 1, 0, (0, 0), (2, 2), (1, 1));
    // Configure Circuit 2 at BASE + 8192
    let offset = 0x90;
    gs.write_hw(offset, 2 | (2 << 9)).unwrap();
    gs.write_hw(
        offset + 16,
        (1u64 << 32)
            | (1u64 << 44)
            | 13
            | (35 << 12),
    )
    .unwrap();

    // Circuit 1 pixel is pure red (0x0000_00ff)
    gs.write_pixel(BASE, PITCH, 0, 0, 0, 0x0000_00ff).unwrap();
    // Circuit 2 pixel is pure green (0x0000_ff00)
    gs.write_pixel(BASE + 8192, PITCH, 0, 0, 0, 0x0000_ff00).unwrap();

    // Enable both circuits with PMODE: EN1=1, EN2=1, MMOD=1 (ALP), ALP=128 (50/50)
    gs.write_hw(0, 3 | (1 << 5) | (128 << 8)).unwrap();
    let frame = gs.display_frame().unwrap();
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(frame.pixels[0], 0xff00_7f80);

    // Test background merging: SLBG=1 (bit 7), BGCOLOR=blue (0x00ff_0000)
    gs.write_hw(0xe0, 0x00ff_0000).unwrap();
    gs.write_hw(0, 1 | (1 << 5) | (1 << 7) | (128 << 8)).unwrap();
    let frame = gs.display_frame().unwrap();
    // Blended colour: 50% red (128) + 50% blue (127) = purple (0xff7f_0080)
    assert_eq!(frame.pixels[0], 0xff7f_0080);
}

#[test]
fn scanline_groups_match_individual_reads_across_pages_and_wraps() {
    // At the last page, a group on the last row reaches the last byte
    // of VRAM. A second page then wraps to the beginning of memory.
    let mut gs = Gs::new();
    let base = 511 * 8192;
    for psm in [0, 1, 2, 10] {
        let height: u32 = if psm < 2 { 32 } else { 64 };
        for y in [height - 1, height] {
            for x in 0..128 {
                let value = (x + 137 * y).wrapping_mul(0x9e37_79b9);
                gs.write_pixel(base, PITCH, psm, x, y, value).unwrap();
            }
        }
        for x0 in [0, 1, 5, 7, 8, 53, 63, 2045] {
            configure(&mut gs, 1, psm, (x0, height - 1), (81, 2), (1, 1));
            let buffer = gs.read_hw(0x70).unwrap();
            gs.write_hw(0x70, buffer | 511).unwrap();
            let frame = gs.display_frame().unwrap();
            for (index, &pixel) in frame.pixels.iter().enumerate() {
                let x = x0 + index as u32 % frame.width;
                let y = height - 1 + index as u32 / frame.width;
                let raw = gs.read_pixel(base, PITCH, psm, x, y).unwrap();
                let rgb = if psm < 2 {
                    raw
                } else {
                    ((raw & 31) << 3) | (((raw >> 5) & 31) << 11) | (((raw >> 10) & 31) << 19)
                };
                assert_eq!(pixel, rgb | 0xff00_0000, "PSM {psm}, ({x}, {y})");
            }
        }
    }
}

#[test]
fn merging_cropped_circuits_obeys_alpha_and_background_at_both_edges() {
    let mut gs = Gs::new();
    for x in 0..16 {
        for y in 0..2 {
            gs.write_pixel(BASE, PITCH, 0, x, y, 0x8000_00ff).unwrap();
        }
        gs.write_pixel(BASE, PITCH, 0, x, 2, 0x0000_ff00).unwrap();
    }
    configure(&mut gs, 2, 0, (0, 2), (10, 1), (1, 1));
    gs.write_hw(0xe0, 0x00ff_0000).unwrap();
    for (psm, inside, outside) in [(0, 0xff00_7f80, 0xff7f_0080), (1, 0xff00_ff00, 0xffff_0000)] {
        configure(&mut gs, 1, psm, (0, 0), (16, 2), (1, 1));
        gs.write_hw(0, 3).unwrap();
        let pixels = gs.display_frame().unwrap().pixels;
        assert_eq!(pixels[..10], [inside; 10]);
        assert_eq!(pixels[10..], [outside; 22]);
        gs.write_hw(0, 3 | (1 << 5) | (255 << 8)).unwrap();
        assert_eq!(gs.display_frame().unwrap().pixels, [0xff00_00ff; 32]);
    }
}
