use super::*;

fn palette(ppu: &mut Ppu, index: usize, color: u16) {
    ppu.cgram[index * 2..index * 2 + 2].copy_from_slice(&color.to_le_bytes());
}
fn map(ppu: &mut Ppu, base: usize, x: usize, y: usize, value: u16) {
    let addr = base + (y * 32 + x) * 2;
    ppu.vram[addr..addr + 2].copy_from_slice(&value.to_le_bytes());
}
fn solid(ppu: &mut Ppu, tile: usize, depth: usize, color: u8) {
    for y in 0..8 {
        for plane in 0..depth {
            ppu.vram[tile * depth * 8 + y * 2 + (plane / 2) * 16 + (plane & 1)] =
                if color & (1 << plane) != 0 { 255 } else { 0 };
        }
    }
}
fn tiled(mode: u8, depth: usize) -> Ppu {
    let mut ppu = Ppu::new();
    ppu.regs[0] = 15;
    ppu.regs[5] = mode;
    ppu.regs[7] = 0x10;
    ppu.regs[9] = 0x30;
    ppu.regs[0x2c] = 1;
    for i in 0..8 {
        solid(&mut ppu, i, depth, i as u8 + 1);
        palette(&mut ppu, i + 1, i as u16 + 1);
    }
    for y in 0..32 {
        for x in 0..32 {
            map(&mut ppu, 0x2000, x, y, (x + y * 4) as u16 % 8);
        }
    }
    ppu
}

#[test]
fn mode2_offsets_apply_after_first_column_and_keep_fine_scroll() {
    let mut ppu = tiled(2, 4);
    map(&mut ppu, 0x6000, 0, 0, 0x2017);
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(ppu.picture[..8].iter().all(|&p| p == 1));
    assert!(
        ppu.picture[8..16].iter().all(|&p| p == 4),
        "low three bits of horizontal offset ignored"
    );
    ppu.scroll[0] = 3;
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(ppu.picture[..5].iter().all(|&p| p == 1));
    assert!(ppu.picture[5..13].iter().all(|&p| p == 4));
    map(&mut ppu, 0x6000, 0, 0, 0x4010);
    ppu.scroll[0] = 0;
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(
        ppu.picture[8..16].iter().all(|&p| p == 2),
        "BG2 flag does not scroll BG1"
    );
    map(&mut ppu, 0x6000, 0, 1, 0x2008);
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(
        ppu.picture[8..16].iter().all(|&p| p == 6),
        "vertical offset uses the second table row"
    );
}

#[test]
fn mode4_uses_one_offset_word_to_select_horizontal_or_vertical() {
    let mut ppu = tiled(4, 8);
    map(&mut ppu, 0x6000, 0, 0, 0xa008);
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(ppu.picture[..8].iter().all(|&p| p == 1));
    assert!(ppu.picture[8..16].iter().all(|&p| p == 6));
    map(&mut ppu, 0x6000, 0, 0, 0x2010);
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(ppu.picture[8..16].iter().all(|&p| p == 4));
}

fn affine() -> Ppu {
    let mut ppu = Ppu::new();
    ppu.regs[0] = 15;
    ppu.regs[5] = 7;
    ppu.regs[0x2c] = 1;
    ppu.m7[0] = 256;
    ppu.m7[3] = 256;
    for y in 0..8 {
        for x in 0..8 {
            ppu.vram[(y * 8 + x) * 2 + 1] = (y * 8 + x + 1) as u8;
        }
    }
    for i in 1..=255 {
        palette(&mut ppu, i, i as u16);
    }
    ppu
}

#[test]
fn mosaic_enable_starts_a_shared_block_and_repeated_hdma_writes_do_not_restart_it() {
    let mut ppu = affine();
    ppu.begin_frame();
    for (row, value) in [0, 0, 0x31, 0x31, 0x33, 0x31, 0x31, 0, 0x31].into_iter().enumerate() {
        ppu.write(6, value);
        ppu.render_line(row);
    }
    ppu.finish_frame();
    // At x=1 the BG sample also moves back to x=0 while enabled.
    for (y, expected) in [10, 18, 25, 25, 25, 25, 57, 2, 9].into_iter().enumerate() {
        assert_eq!(ppu.picture[y * WIDTH + 1], expected, "row {y}");
    }
    ppu.begin_frame();
    ppu.render_line(0);
    assert_eq!(ppu.canvas[2], 9);
}

#[test]
fn mosaic_size_change_uses_new_size_but_finishes_the_current_countdown() {
    let mut ppu = tiled(1, 4);
    for y in 0..8 {
        ppu.vram[y * 2] = if y == 4 { 255 } else { 0 };
        ppu.vram[y * 2 + 1] = if y == 4 { 0 } else { 255 };
    }
    ppu.write(6, 0x31);
    ppu.render_line(0);
    ppu.write(6, 1);
    for row in 1..5 {
        ppu.render_line(row);
    }
    ppu.finish_frame();
    for (y, expected) in [2, 1, 1, 1, 2].into_iter().enumerate() {
        assert_eq!(ppu.picture[y * WIDTH], expected, "row {y}");
    }

    // A longer block can address a row above the start of the field.
    let mut ppu = affine();
    ppu.write(6, 0x11);
    ppu.render_line(0);
    ppu.write(6, 0xf1);
    ppu.render_line(1);
    assert_eq!(ppu.canvas[MAX_WIDTH], 25); // Y = 2 - (16 - 1) = -13
}

#[test]
fn brightness_and_forced_blank_change_both_half_pixels_only_after_the_write() {
    for mut ppu in [hires(), affine()] {
        let mut reference = ppu.clone();
        reference.render_line(0);
        for (x, level) in [(25, 6), (90, 0x8f), (177, 15), (256, 0)] {
            ppu.display_change(58 + x * 4);
            ppu.write(0, level);
        }
        ppu.render_line(0);
        for x in 0..MAX_WIDTH {
            let level = match x / 2 {
                0..25 | 177.. => 15,
                25..90 => 6,
                _ => 0,
            };
            assert_eq!(ppu.canvas[x], Ppu::shade(reference.canvas[x], level), "x={x}");
        }
        ppu.render_line(1);
        assert!(ppu.canvas[MAX_WIDTH..2 * MAX_WIDTH].iter().all(|&p| p == 0));
    }
}

#[test]
fn mid_line_snapshot_restores_raster_and_keeps_interleaved_drawing_in_step() {
    use crate::cpu::Bus as _;
    let mut rom = vec![0; 0x8000];
    rom[0x7fd5] = 0x20;
    rom[0x7fd7] = 5;
    rom[0x7ffd] = 0x80;
    let mut machine = crate::Snes::new(&rom).unwrap();
    machine.set_ppu_threads(0);
    machine.bus.ppu = affine();
    let blank = machine.save_state();
    machine.set_ppu_threads(2);
    machine.bus.write(0x2106, 0x31);
    // Two full lines with WRAM refresh, then a write at x=60 on row 1.
    machine.bus.advance(2 * (1364 - 40) + 58 + 60 * 4 - 12);
    machine.bus.write(0x2100, 7);
    let saved = machine.save_state();
    let mut single = crate::Snes::new(&rom).unwrap();
    single.set_ppu_threads(0);
    single.load_state(&saved).unwrap();
    assert_eq!(single.bus.ppu.raster.display.len(), 60);
    assert_eq!(single.bus.ppu.raster.mosaic_left, 4);
    for m in [&mut machine, &mut single] {
        m.bus.advance(8 * (1364 - 40));
        m.set_ppu_threads(0);
        let canvas = &m.bus.ppu.canvas;
        assert_eq!(canvas[MAX_WIDTH + 118], 9);
        assert_eq!(canvas[MAX_WIDTH + 120], Ppu::shade(13, 7));
        assert_eq!(canvas[3 * MAX_WIDTH], Ppu::shade(9, 7));
        assert_eq!(canvas[4 * MAX_WIDTH], Ppu::shade(41, 7));
    }
    assert_eq!(machine.save_state(), single.save_state());
    // Duplicate and impossible records must leave the current run intact.
    let before = machine.save_state();
    let mut duplicate = saved;
    savestate::put_record(&mut duplicate, "raster", &1u8);
    let mut bad_count = blank.clone();
    savestate::put_record(&mut bad_count, "raster", &18u8);
    let mut too_wide = blank;
    savestate::put_record(&mut too_wide, "raster", &[0u8; WIDTH + 2]);
    for bad in [duplicate, bad_count, too_wide] {
        assert!(machine.load_state(&bad).is_err());
        assert_eq!(machine.save_state(), before);
    }
}

#[test]
fn mode7_identity_translation_rotation_and_flip_address_the_expected_pixel() {
    let mut ppu = affine();
    for (x, y) in [(0, 1), (3, 5), (255, 223), (17, 9)] {
        assert_eq!(
            ppu.background(0, x, y, 8),
            Some((((y & 7) * 8 + (x & 7) + 1) as u16, 4))
        );
    }
    ppu.m7[6] = 1;
    ppu.m7[7] = 2;
    assert_eq!(ppu.background(0, 3, 5, 8), Some((61, 4)));
    ppu.m7[6] = 0;
    ppu.m7[7] = 0;
    ppu.m7[0] = 0;
    ppu.m7[1] = 256;
    ppu.m7[2] = 0xff00;
    ppu.m7[3] = 0;
    assert_eq!(ppu.background(0, 3, 5, 8), Some((46, 4)));
    ppu.m7[0] = 256;
    ppu.m7[1] = 0;
    ppu.m7[2] = 0;
    ppu.m7[3] = 256;
    ppu.regs[0x1a] = 3;
    assert_eq!(ppu.background(0, 3, 5, 8), Some((21, 4)));
}

#[test]
fn mode7_screen_over_distinguishes_wrap_transparent_and_tile_zero() {
    let mut ppu = affine();
    for i in (0..0x8000).step_by(2) {
        ppu.vram[i] = 1;
    }
    for i in 64..128 {
        ppu.vram[i * 2 + 1] = 5;
    }
    ppu.m7[0] = 2048;
    assert_eq!(ppu.background(0, 200, 1, 8), Some((5, 4)));
    ppu.regs[0x1a] = 0x80;
    assert_eq!(ppu.background(0, 200, 1, 8), None);
    ppu.regs[0x1a] = 0xc0;
    assert_eq!(ppu.background(0, 200, 1, 8), Some((9, 4)));
}

#[test]
fn mode7_extbg_uses_bit_seven_as_priority_and_its_own_transparency() {
    let mut ppu = affine();
    ppu.vram[17] = 0x81;
    ppu.regs[0x33] = 0x40;
    assert_eq!(ppu.background(0, 0, 1, 8), Some((0x81, 4)));
    assert_eq!(ppu.background(1, 0, 1, 8), Some((1, 7)));
    ppu.vram[17] = 0x80;
    assert_eq!(ppu.background(1, 0, 1, 8), None);
    ppu.regs[0x33] = 0;
    assert_eq!(ppu.background(1, 0, 1, 8), None);
}

#[test]
fn mode7_and_bg_scroll_have_distinct_latches_and_direct_color_uses_palette_bits() {
    let mut ppu = affine();
    ppu.write(0x0d, 0x34);
    ppu.write(0x1b, 0x12);
    ppu.write(0x0e, 0x56);
    assert_eq!(ppu.m7[0], 0x1234);
    assert_eq!(ppu.m7[7], 0x5612);
    assert_eq!(ppu.scroll[1], 0x5634);
    assert_eq!(Ppu::direct_color(0xff, 7), 0x73de);
    assert_eq!(Ppu::direct_color(1, 0), 4);
    let mut ppu = tiled(3, 8);
    ppu.regs[0x30] = 1;
    map(&mut ppu, 0x2000, 0, 0, 7 << 10);
    assert_eq!(ppu.background(0, 0, 1, 8), Some((0x1046, 4)));
}

fn rgb(r: u16, g: u16, b: u16) -> u16 {
    r | g << 5 | b << 10
}

#[test]
fn windows_have_inclusive_edges_inversion_and_four_boolean_operators() {
    let mut ppu = Ppu::new();
    ppu.regs[0x26] = 10;
    ppu.regs[0x27] = 20;
    ppu.regs[0x28] = 15;
    ppu.regs[0x29] = 25;
    for logic in 0..4 {
        ppu.regs[0x23] = 0x0a;
        ppu.regs[0x2a] = logic;
        for x in 0..32 {
            let expected = match logic {
                0 => (10..=25).contains(&x),
                1 => (15..=20).contains(&x),
                2 => (10..=14).contains(&x) || (21..=25).contains(&x),
                _ => x < 10 || (15..=20).contains(&x) || x > 25,
            };
            assert_eq!(ppu.window(0, x), expected, "logic {logic}, x {x}");
        }
    }
    ppu.regs[0x27] = 5;
    for layer in 0..6 {
        ppu.regs[0x23..=0x25].fill(0);
        ppu.regs[0x23 + layer / 2] = 3 << ((layer & 1) * 4);
        for x in 0..WIDTH {
            assert!(ppu.window(layer, x), "inverted empty window, layer {layer}");
        }
    }
    ppu.regs[0x23..=0x25].fill(0);
    assert!(!ppu.window(5, 0));
}

#[test]
fn color_math_saturates_channels_and_halves_before_clamping() {
    assert_eq!(
        Ppu::color_math(rgb(31, 31, 31), rgb(31, 31, 31), false, false),
        rgb(31, 31, 31)
    );
    assert_eq!(
        Ppu::color_math(rgb(31, 31, 31), rgb(31, 31, 31), false, true),
        rgb(31, 31, 31)
    );
    assert_eq!(
        Ppu::color_math(rgb(10, 20, 30), rgb(15, 5, 10), true, false),
        rgb(0, 15, 20)
    );
    assert_eq!(
        Ppu::color_math(rgb(10, 20, 30), rgb(15, 5, 10), true, true),
        rgb(0, 7, 10)
    );
}

fn compositor() -> Ppu {
    let mut ppu = tiled(1, 4);
    ppu.regs[8] = 0x20;
    for y in 0..32 {
        for x in 0..32 {
            map(&mut ppu, 0x2000, x, y, 0);
            map(&mut ppu, 0x4000, x, y, 1);
        }
    }
    palette(&mut ppu, 1, rgb(31, 0, 0));
    palette(&mut ppu, 2, rgb(0, 31, 0));
    ppu.regs[0x2c] = 1;
    ppu.regs[0x2d] = 2;
    ppu.regs[0x30] = 2;
    ppu.regs[0x31] = 1;
    ppu.regs[0x26] = 4;
    ppu.regs[0x27] = 7;
    ppu
}

#[test]
fn main_and_sub_windows_have_independent_masks_and_transparent_sub_skips_half() {
    let mut ppu = compositor();
    ppu.regs[0x23] = 2;
    ppu.regs[0x2e] = 1;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[3], rgb(31, 31, 0));
    assert_eq!(ppu.picture[4], 0);
    assert_eq!(ppu.picture[7], 0);
    assert_eq!(ppu.picture[8], rgb(31, 31, 0));
    ppu.regs[0x23] = 0x20;
    ppu.regs[0x2e] = 0;
    ppu.regs[0x2f] = 2;
    ppu.regs[0x31] = 0x41;
    ppu.write(0x32, 0x9f);
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[3], rgb(15, 15, 0));
    assert_eq!(ppu.picture[4], rgb(31, 0, 31));
    ppu.regs[0x30] = 0;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(
        ppu.picture[4],
        rgb(15, 0, 15),
        "fixed-color source permits half"
    );
}

#[test]
fn color_window_controls_math_and_black_clipping_preserves_layer_identity() {
    let mut ppu = compositor();
    ppu.regs[0x25] = 0x20;
    ppu.regs[0x30] = 0x12;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[3], 31);
    assert_eq!(ppu.picture[4], rgb(31, 31, 0));
    assert_eq!(ppu.picture[8], 31);
    ppu.regs[0x30] = 0x82;
    ppu.regs[0x31] = 0x41;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[3], rgb(15, 15, 0));
    assert_eq!(
        ppu.picture[4],
        rgb(0, 31, 0),
        "black clipping disables half, still adds sub"
    );
    ppu.regs[0x30] = 0xb2;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[3], 31);
    assert_eq!(
        ppu.picture[4], 0,
        "math may be disabled independently of clipping"
    );
}

#[test]
fn object_palette_protection_applies_only_on_the_main_screen() {
    let mut ppu = Ppu::new();
    ppu.regs[0] = 15;
    ppu.regs[0x2c] = 16;
    ppu.regs[0x31] = 16;
    ppu.write(0x32, 0x9f);
    for i in 0..128 {
        ppu.oam[i * 4 + 1] = 240;
    }
    ppu.oam[1] = 0;
    ppu.oam[3] = 0x30;
    solid(&mut ppu, 0, 4, 1);
    palette(&mut ppu, 129, 31);
    palette(&mut ppu, 193, 31);
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(
        ppu.picture[0], 31,
        "OBJ palette 0 bypasses main-screen math"
    );
    ppu.oam[3] = 0x38;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[0], rgb(31, 0, 31));
    ppu.oam[3] = 0x30;
    ppu.regs[0x2c] = 0;
    ppu.regs[0x2d] = 16;
    ppu.regs[0x30] = 2;
    ppu.regs[0x31] = 32;
    palette(&mut ppu, 0, rgb(0, 31, 0));
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[0], rgb(31, 31, 0));
}

#[test]
fn fixed_color_writes_update_only_selected_channels() {
    let mut ppu = Ppu::new();
    ppu.write(0x32, 0xff);
    assert_eq!(ppu.fixed_color, rgb(31, 31, 31));
    ppu.write(0x32, 0x20);
    assert_eq!(ppu.fixed_color, rgb(0, 31, 31));
    ppu.write(0x32, 0x4a);
    assert_eq!(ppu.fixed_color, rgb(0, 10, 31));
    ppu.write(0x32, 0x01);
    assert_eq!(ppu.fixed_color, rgb(0, 10, 31), "no channel selected");
}

fn hires() -> Ppu {
    let mut ppu = Ppu::new();
    ppu.regs[0] = 15;
    ppu.regs[5] = 5;
    ppu.regs[7] = 0x10;
    ppu.regs[0x2c] = 1;
    ppu.regs[0x2d] = 1;
    palette(&mut ppu, 1, rgb(31, 0, 0));
    palette(&mut ppu, 2, rgb(0, 31, 0));
    for tile in 0..2 {
        for y in 0..8 {
            ppu.vram[tile * 32 + y * 2] = 0xaa;
            ppu.vram[tile * 32 + y * 2 + 1] = 0x55;
        }
    }
    ppu
}

#[test]
fn true_hires_interleaves_bg_half_pixels_and_mode6_uses_native_offsets() {
    let mut ppu = hires();
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!((ppu.output_width, ppu.output_height), (512, 224));
    assert_eq!(ppu.picture[0], 0);
    for x in 1..512 {
        assert_eq!(ppu.picture[x], if x % 2 == 0 { 31 } else { 0x3e0 });
    }
    ppu.regs[6] = 1;
    ppu.render_line(0);
    ppu.finish_frame();
    assert!(
        ppu.picture[1..512].iter().all(|&p| p == 31),
        "1x1 mosaic repeats two native half-pixels"
    );
    let mut ppu = tiled(6, 4);
    ppu.regs[0x2d] = 1;
    map(&mut ppu, 0x6000, 0, 0, 0x2010);
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[8], 2, "right half of first 16-pixel tile");
    assert_eq!(
        ppu.picture[16], 3,
        "Mode 6 offset applies after its first 16 half-pixels"
    );
}

#[test]
fn mixed_hires_and_low_res_rows_keep_a_single_stride_until_next_frame() {
    let mut ppu = hires();
    ppu.regs[5] = 1;
    ppu.render_line(0);
    ppu.regs[5] = 5;
    ppu.render_line(1);
    ppu.regs[5] = 1;
    ppu.render_line(2);
    ppu.finish_frame();
    assert_eq!(ppu.output_width, 512);
    for row in [0, 2] {
        assert!(
            ppu.picture[row * 512..(row + 1) * 512]
                .chunks_exact(2)
                .all(|p| p[0] == p[1])
        );
    }
    assert_ne!(ppu.picture[513], ppu.picture[514]);
    ppu.begin_frame();
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.output_width, 256);
}

#[test]
fn pseudo_hires_exposes_both_screens_and_applies_fixed_color_to_both() {
    let mut ppu = compositor();
    ppu.regs[0x33] = 8;
    ppu.regs[0x31] = 0;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.output_width, 512);
    assert_eq!(ppu.picture[0], 0);
    assert_eq!(&ppu.picture[1..5], &[31, 0x3e0, 31, 0x3e0]);
    ppu.regs[0x30] = 0;
    ppu.regs[0x31] = 0x41;
    ppu.write(0x32, 0x9f);
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[1], rgb(15, 0, 15));
    assert_eq!(ppu.picture[2], rgb(0, 15, 15));
}

#[test]
fn overscan_and_interlace_keep_both_fields_of_the_canvas() {
    let mut ppu = hires();
    ppu.regs[0x33] = 5;
    for tile in 0..2 {
        for y in 0..8 {
            ppu.vram[tile * 32 + y * 2] = if y % 2 == 0 { 255 } else { 0 };
            ppu.vram[tile * 32 + y * 2 + 1] = if y % 2 == 0 { 0 } else { 255 };
        }
    }
    ppu.begin_frame();
    assert!(ppu.field());
    for row in 0..239 {
        ppu.render_line(row);
    }
    ppu.finish_frame();
    assert_eq!((ppu.output_width, ppu.output_height), (512, 478));
    assert_eq!(ppu.picture[513], 0x3e0);
    assert_eq!(ppu.picture[1], 0);
    ppu.begin_frame();
    assert!(!ppu.field());
    for row in 0..239 {
        ppu.render_line(row);
    }
    ppu.finish_frame();
    for y in 0..478 {
        assert_eq!(
            ppu.picture[y * 512 + 1],
            if y % 2 == 0 { 31 } else { 0x3e0 },
            "woven row {y}"
        );
    }
}

#[test]
fn interlaced_objects_use_alternating_source_rows_and_half_height() {
    let mut ppu = hires();
    ppu.regs[0x33] = 3;
    for i in 0..128 {
        ppu.oam[i * 4 + 1] = 240;
    }
    ppu.oam[1] = 0;
    ppu.oam[3] = 0x30;
    for y in 0..8 {
        ppu.vram[y * 2] = if y % 2 == 0 { 255 } else { 0 };
        ppu.vram[y * 2 + 1] = if y % 2 == 0 { 0 } else { 255 };
    }
    palette(&mut ppu, 129, 31);
    palette(&mut ppu, 130, 0x3e0);
    ppu.begin_frame();
    assert_eq!(ppu.objects(0)[0].color, 0x3e0);
    ppu.begin_frame();
    assert_eq!(ppu.objects(0)[0].color, 31);
    assert_eq!(ppu.objects(4)[0].rank, 0);
}

#[test]
fn setini_changes_hires_fetch_rows_without_changing_the_field_stride() {
    for mode in [5, 6] {
        let mut ppu = hires();
        ppu.write(5, mode);
        for y in 0..8 {
            ppu.vram[y * 2] = if y == 5 { 255 } else { 0 };
            ppu.vram[y * 2 + 1] = if y == 5 { 0 } else { 255 };
        }
        ppu.begin_frame();
        ppu.render_line(0);
        ppu.write(0x33, 1);
        ppu.render_line(1);
        ppu.write(0x33, 0);
        ppu.render_line(2);
        ppu.finish_frame();
        assert_eq!(ppu.output_height, 224);
        assert_eq!(ppu.picture[1], 0x3e0);
        assert_eq!(ppu.picture[MAX_WIDTH + 1], 31);
        assert_eq!(ppu.picture[2 * MAX_WIDTH + 1], 0x3e0);
    }
}

fn sprite_scene() -> Ppu {
    let mut ppu = Ppu::new();
    ppu.regs[0] = 15;
    ppu.regs[0x2c] = 16;
    for i in 0..128 {
        ppu.oam[i * 4 + 1] = 128;
    }
    for tile in 0..256 {
        solid(&mut ppu, tile, 4, 1);
    }
    palette(&mut ppu, 129, 31);
    palette(&mut ppu, 145, 0x3e0);
    ppu
}

fn sprite(ppu: &mut Ppu, index: usize, x: i16, y: u8, attr: u8, large: bool) {
    ppu.oam[index * 4..index * 4 + 4].copy_from_slice(&[x as u8, y, 0, attr]);
    let shift = (index & 3) * 2;
    ppu.oam[512 + index / 4] = (ppu.oam[512 + index / 4] & !(3 << shift))
        | ((((x >> 8) as u8 & 1) | (u8::from(large) << 1)) << shift);
}

#[test]
fn object_y_zero_starts_at_first_visible_row_and_wraps_at_256() {
    let mut ppu = sprite_scene();
    // Distinct rows expose a one-line error even when the tile is solid.
    for y in 0..8 {
        ppu.vram[y * 2] = if y % 2 == 0 { 255 } else { 0 };
        ppu.vram[y * 2 + 1] = if y % 2 == 0 { 0 } else { 255 };
    }
    palette(&mut ppu, 130, 0x3e0);
    sprite(&mut ppu, 0, 0, 0, 0, false);
    assert_eq!(ppu.objects(0)[0].color, 31);
    assert_eq!(ppu.objects(1)[0].color, 0x3e0);
    assert_ne!(ppu.objects(7)[0].rank, 0);
    assert_eq!(ppu.objects(8)[0].rank, 0);
    sprite(&mut ppu, 0, 0, 253, 0, false);
    assert_eq!(
        ppu.objects(0)[0].color,
        0x3e0,
        "source row 3 wraps into view"
    );
    assert_ne!(ppu.objects(4)[0].rank, 0);
    assert_eq!(ppu.objects(5)[0].rank, 0);
}

#[test]
fn range_limit_keeps_first_32_objects_and_overflow_is_sticky_until_frame_reset() {
    let mut ppu = sprite_scene();
    for i in 0..32 {
        sprite(&mut ppu, i, 0, 0, 0, false);
    }
    sprite(&mut ppu, 32, 32, 0, 0x30, false);
    let line = ppu.objects(0);
    assert_eq!(line[0].color, 31);
    assert_eq!(line[32].rank, 0);
    assert_eq!(ppu.read(0x3e, 0, 0, false) & 0xc0, 0x40);
    ppu.objects(100);
    assert_eq!(ppu.read(0x3e, 0, 0, false) & 0xc0, 0x40);
    ppu.begin_frame();
    assert_eq!(ppu.read(0x3e, 0, 0, false) & 0xc0, 0);
}

#[test]
fn stat77_observes_next_line_evaluation_and_fetch_before_drawing() {
    let mut ppu = sprite_scene();
    for i in 0..33 {
        sprite(&mut ppu, i, 0, 4, 0, true);
    }
    assert_eq!(ppu.read(0x3e, 340, 3, false) & 0xc0, 0);
    assert_eq!(ppu.read(0x3e, 65, 4, false) & 0xc0, 0);
    assert_eq!(ppu.read(0x3e, 66, 4, false) & 0xc0, 0x40);
    assert_eq!(ppu.read(0x3e, 337, 4, false) & 0xc0, 0x40);
    assert_eq!(ppu.read(0x3e, 338, 4, false) & 0xc0, 0xc0);
    ppu.begin_frame();
    assert_eq!(ppu.read(0x3e, 0, 5, false) & 0xc0, 0xc0);
    ppu.begin_frame();
    ppu.write(0, 0x80);
    assert_eq!(ppu.read(0x3e, 340, 4, false) & 0xc0, 0);
}

#[test]
fn tile_budget_is_allocated_backwards_and_partial_objects_keep_leftmost_slivers() {
    for flipped in [false, true] {
        let mut ppu = sprite_scene();
        ppu.regs[1] = 1 << 5; // large = 32x32, four slivers
        sprite(&mut ppu, 0, 0, 0, 0, true);
        sprite(&mut ppu, 1, 32, 0, if flipped { 0x40 } else { 0 }, true);
        // Eight later objects consume 32 slivers even with transparent pixels.
        for i in 2..10 {
            sprite(&mut ppu, i, 128, 0, 0, true);
            ppu.oam[i * 4 + 2] = 64;
        }
        for tile in 64..68 {
            solid(&mut ppu, tile, 4, 0);
        }
        let line = ppu.objects(0);
        assert_eq!(line[0].rank, 0, "object 0 loses all slivers");
        assert_eq!(line[32].color, 31);
        assert_eq!(line[47].color, 31);
        assert_eq!(
            line[48].rank, 0,
            "object 1 loses right slivers, H-flip={flipped}"
        );
        assert_eq!(ppu.read(0x3e, 0, 0, false) & 0xc0, 0x80);
    }
}

#[test]
fn negative_256_objects_consume_both_budgets_while_other_hidden_objects_do_not() {
    let mut ppu = sprite_scene();
    for i in 0..8 {
        sprite(&mut ppu, i, -256, 0, 0, false);
    }
    for i in 8..40 {
        sprite(&mut ppu, i, ((i - 8) * 8) as i16, 0, 0, false);
    }
    let line = ppu.objects(0);
    assert_eq!(line[191].color, 31);
    assert_eq!(
        line[192].rank, 0,
        "eight hidden objects consumed range slots"
    );
    assert_eq!(ppu.regs[0x3e] & 0xc0, 0x40);

    ppu.begin_frame();
    ppu.regs[1] = 1 << 5;
    for i in 0..128 {
        ppu.oam[i * 4 + 1] = 128;
    }
    sprite(&mut ppu, 0, 0, 0, 0, true);
    for i in 1..9 {
        sprite(&mut ppu, i, -256, 0, 0, true);
    }
    let line = ppu.objects(0);
    assert_eq!(line[15].color, 31);
    assert_eq!(
        line[16].rank, 0,
        "32 hidden slivers leave only two visible slivers"
    );
    assert_eq!(ppu.regs[0x3e] & 0xc0, 0x80);
    for i in 1..9 {
        sprite(&mut ppu, i, -255, 0, 0, true);
    }
    ppu.begin_frame();
    let line = ppu.objects(0);
    assert_eq!(line[31].color, 31);
    assert_eq!(ppu.regs[0x3e] & 0xc0, 0);
}

#[test]
fn clipped_left_slivers_count_and_fully_hidden_slivers_do_not() {
    let mut ppu = sprite_scene();
    ppu.regs[1] = 1 << 5;
    sprite(&mut ppu, 0, -1, 0, 0, true);
    for i in 1..9 {
        sprite(&mut ppu, i, 128, 0, 0, true);
    }
    let line = ppu.objects(0);
    assert_eq!(line[14].color, 31);
    assert_eq!(
        line[15].rank, 0,
        "the partial sliver at x=-1 consumes a slot"
    );
    assert_eq!(ppu.regs[0x3e] & 0x80, 0x80);
    // Only the rightmost sliver intersects: 8*4+1=33, no overflow.
    sprite(&mut ppu, 0, -25, 0, 0, true);
    ppu.begin_frame();
    let line = ppu.objects(0);
    assert_eq!(line[6].color, 31);
    assert_eq!(line[7].rank, 0);
    assert_eq!(ppu.regs[0x3e] & 0x80, 0);
}

#[test]
fn oam_order_wins_before_bg_priority_and_rotation_changes_the_winner() {
    let mut ppu = sprite_scene();
    sprite(&mut ppu, 0, 0, 0, 0, false); // red, lowest BG priority
    sprite(&mut ppu, 1, 0, 0, 0x32, false); // green, highest BG priority
    let pixel = ppu.objects(0)[0];
    assert_eq!((pixel.color, pixel.rank), (31, 3));
    ppu.write(2, 2); // byte address 4, first object = 1
    ppu.write(3, 0x80);
    let pixel = ppu.objects(0)[0];
    assert_eq!((pixel.color, pixel.rank), (0x3e0, 12));
    ppu.write(2, 0xff);
    ppu.write(3, 0x80); // first = 127, then wrap to 0 before 1
    assert_eq!(ppu.objects(0)[0].color, 31);
}

#[test]
fn small_rectangular_objects_in_interlace_use_the_hardware_height_quirk() {
    for size in [6, 7] {
        let mut ppu = sprite_scene();
        ppu.regs[1] = size << 5;
        ppu.regs[0x33] = 2;
        sprite(&mut ppu, 0, 0, 0, 0, false);
        assert_ne!(ppu.objects(7)[0].rank, 0);
        assert_eq!(
            ppu.objects(8)[0].rank,
            0,
            "size {size}: 16 source rows, 8 displayed"
        );
    }
}

#[test]
fn hidden_low_priority_object_blocks_later_objects_in_front_of_background() {
    let mut ppu = sprite_scene();
    ppu.regs[5] = 1;
    ppu.regs[7] = 0x10;
    ppu.regs[0x2c] = 17;
    palette(&mut ppu, 1, 0x3e0);
    palette(&mut ppu, 145, 0x7c00);
    sprite(&mut ppu, 0, 0, 0, 0, false);
    sprite(&mut ppu, 1, 0, 0, 0x32, false);
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(
        ppu.picture[0], 0x3e0,
        "BG covers object 0, which masks object 1"
    );
    ppu.write(2, 2);
    ppu.write(3, 0x80);
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.picture[0], 0x7c00, "rotation lets object 1 cover BG");
}

#[test]
fn object_fetch_continues_with_screens_disabled_but_stops_in_forced_blank() {
    let mut ppu = sprite_scene();
    ppu.regs[1] = 1 << 5;
    ppu.regs[0x2c] = 0;
    for i in 0..10 {
        sprite(&mut ppu, i, 0, 0, 0, true);
    }
    ppu.regs[0] = 0x8f;
    ppu.render_line(0);
    assert_eq!(ppu.regs[0x3e] & 0xc0, 0);
    ppu.regs[0] = 15;
    ppu.render_line(0);
    ppu.finish_frame();
    assert_eq!(ppu.regs[0x3e] & 0xc0, 0x80);
    assert_eq!(
        ppu.picture[0], 0,
        "disabling TM hides pixels, not sprite fetch"
    );
}

#[test]
fn parallel_color_math_matches_scalar_for_every_channel_pair_and_cross_channel_carries() {
    let scalar = |a: u16, b: u16, subtract: bool, half: bool| {
        let mut result = 0;
        for shift in [0, 5, 10] {
            let a = a >> shift & 31;
            let b = b >> shift & 31;
            let value = if subtract { a.saturating_sub(b) } else { a + b };
            result |= (if half { value >> 1 } else { value }).min(31) << shift;
        }
        result
    };
    for shift in [0, 5, 10] {
        for a in 0..32 {
            for b in 0..32 {
                for (other_a, other_b) in [
                    (0, 0),
                    (0x7fff, 0x7fff),
                    (0x0421, 0x7bde),
                    (0x7bde, 0x0421),
                    (0xfc1f, 0x03e0),
                    (0x03e0, 0xfc1f),
                    (0x8420, 0x7fff),
                    (0x7fff, 0x8420),
                ] {
                    let a = (other_a & !(31 << shift)) | (a << shift);
                    let b = (other_b & !(31 << shift)) | (b << shift);
                    for subtract in [false, true] {
                        for half in [false, true] {
                            assert_eq!(
                                Ppu::color_math(a, b, subtract, half),
                                scalar(a, b, subtract, half),
                                "{a:04x}, {b:04x}, subtract {subtract}, half {half}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn elided_subscreens_and_plain_output_match_full_math_at_five_brightnesses() {
    let mut fast = Ppu::new();
    let mut seed = 0x63e1_82a9u32;
    for byte in fast
        .vram
        .iter_mut()
        .chain(fast.cgram.iter_mut())
        .chain(fast.oam.iter_mut())
    {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        *byte = seed as u8;
    }
    fast.regs[5] = 1;
    fast.regs[7..10].copy_from_slice(&[0x10, 0x20, 0x30]);
    fast.regs[0x23..0x2a].copy_from_slice(&[0xa3, 0x88, 0xa0, 17, 132, 83, 219]);
    fast.regs[0x2c..0x30].fill(0x17);
    fast.fixed_color = 0x3567;
    for control in 0..16 {
        fast.regs[0x33] = ((control & 1) * 8) | ((control >> 1) & 1);
        fast.begin_frame();
        let mut reference = fast.clone();
        for blend in [0, 2] {
            for math in [0, 0x40, 0x80, 0xc0, 0x3f, 0x7f, 0xbf, 0xff] {
                for brightness in [0, 1, 7, 14, 15] {
                    fast.regs[0] = brightness;
                    fast.regs[0x30] = (control << 4) | blend;
                    fast.regs[0x31] = math;
                    reference.regs = fast.regs;
                    fast.render_line(7);
                    reference.render_line_reference(7);
                    let target = if fast.interlace() {
                        14 + usize::from(fast.field())
                    } else {
                        7
                    };
                    let range = target * MAX_WIDTH..(target + 1) * MAX_WIDTH;
                    assert_eq!(
                        fast.canvas[range.clone()],
                        reference.canvas[range],
                        "control {control:x}, blend {blend}, math {math:x}, brightness {brightness}"
                    );
                    assert_eq!(fast.regs[0x3e], reference.regs[0x3e]);
                }
            }
        }
    }
}

#[test]
fn tiled_slivers_match_the_pixel_reference_across_modes_scrolls_windows_and_fields() {
    let mut seed = 0x91b3_7c25u32;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for mode in 0..8 {
        for scenario in 0..16 {
            let mut fast = Ppu::new();
            for byte in fast
                .vram
                .iter_mut()
                .chain(fast.cgram.iter_mut())
                .chain(fast.oam.iter_mut())
            {
                *byte = random() as u8;
            }
            for byte in fast.cgram.iter_mut().skip(1).step_by(2) {
                *byte &= 0x7f;
            }
            for reg in &mut fast.regs {
                *reg = random() as u8;
            }
            for scroll in &mut fast.scroll {
                *scroll = random() as u16;
            }
            fast.regs[0] = if scenario == 15 { 0x80 } else { scenario };
            fast.regs[5] = (fast.regs[5] & 0xf8) | mode;
            // Mix tiled and pixel paths within one line when only some BGs
            // use mosaic. Include no-mosaic cases at every size/field.
            // A mosaic of one pixel on some BGs (scenarios 3, 7, 11, 15).
            fast.regs[6] = match scenario & 3 {
                0 | 2 => 0,
                1 => fast.regs[6],
                _ => fast.regs[6] & 0x0f,
            };
            fast.regs[0x2c] |= 1;
            fast.regs[0x2d] |= 2;
            fast.begin_frame();
            let mut reference = fast.clone();
            for row in [0, 1, 6, 7, 8, 127, 223, 238] {
                fast.render_line(row);
                reference.render_line_reference(row);
                let mismatch = fast
                    .canvas
                    .iter()
                    .zip(&reference.canvas)
                    .enumerate()
                    .find(|(_, (a, b))| a != b);
                assert!(
                    mismatch.is_none(),
                    "mode {mode}, scenario {scenario}, row {row}: {mismatch:?}"
                );
                assert_eq!(fast.regs[0x3e], reference.regs[0x3e]);
            }
            fast.finish_frame();
            reference.finish_frame();
            assert_eq!(
                (fast.output_width, fast.output_height),
                (reference.output_width, reference.output_height)
            );
            assert_eq!(fast.picture, reference.picture);
        }
    }
}

/// A line's window masks against window_at for every x, layer, range,
/// inversion and combining logic.
#[test]
fn window_masks_match_window_at_everywhere() {
    let mut seed = 0x77a9_d0e5_2026_1030u64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let edges = [0u8, 1, 63, 64, 127, 128, 191, 192, 254, 255];
    for case in 0..20_000 {
        let mut regs = [0u8; 64];
        for r in regs.iter_mut() {
            *r = random() as u8;
        }
        if case % 2 == 0 {
            for edge in &mut regs[0x26..0x2a] {
                *edge = edges[random() as usize % edges.len()];
            }
        }
        for layer in 0..6 {
            let mask = Ppu::window_mask(&regs, layer);
            for x in 0..256 {
                assert_eq!(Ppu::masked(&mask, x), Ppu::window_at(&regs, layer, x), "case {case} layer {layer} x {x}");
            }
        }
    }
}

/// Brightness scales each channel by b/15, rounded: EarthBound's HALKEN
/// logo fades in through colour 6 at brightness 9, which shows as 4 (3 when
/// truncated). Black and full brightness are exact.
#[test]
fn brightness_rounds_each_channel_to_the_nearest_step() {
    let rgb = |r: u16, g: u16, b: u16| r | g << 5 | b << 10;
    assert_eq!(Ppu::shade(rgb(6, 6, 6), 9), rgb(4, 4, 4));
    assert_eq!(Ppu::shade(rgb(31, 16, 8), 8), rgb(17, 9, 4));
    assert_eq!(Ppu::shade(rgb(7, 8, 22), 1), rgb(0, 1, 1));
    assert_eq!(Ppu::shade(rgb(31, 31, 31), 0), 0);
    assert_eq!(Ppu::shade(0xffff, 15), 0x7fff);
    for b in 1..15 {
        for c in 0..32 {
            let exact = f64::from(c * b) / 15.0;
            assert_eq!(Ppu::shade(c, b), (exact + 0.5) as u16, "colour {c}, brightness {b}");
        }
    }
}
