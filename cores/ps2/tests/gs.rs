#[path = "../src/gs.rs"]
mod gs;

use gs::{Gs, GsError, VRAM_SIZE, pixel_address};

fn setup(psm: u8) -> Gs {
    let mut gs = Gs::new();
    gs.write_register(0x4c, (1 << 16) | (u64::from(psm) << 24))
        .unwrap();
    gs.write_register(0x40, (63 << 16) | (63 << 48)).unwrap();
    gs.write_register(0x4e, 32 | (1 << 32)).unwrap();
    gs
}

fn xyz(x: u32, y: u32, z: u32) -> u64 {
    u64::from(x * 16) | (u64::from(y * 16) << 16) | (u64::from(z) << 32)
}

fn vertex(gs: &mut Gs, x: u32, y: u32, z: u32) {
    gs.write_register(5, xyz(x, y, z)).unwrap();
}

fn point(gs: &mut Gs, x: u32, y: u32, z: u32, colour: u32) {
    gs.write_register(0, 0).unwrap();
    gs.write_register(1, u64::from(colour)).unwrap();
    vertex(gs, x, y, z);
}

fn tag(loops: u32, format: u32, registers: &[u8], prim: Option<u32>) -> u128 {
    let mut value =
        u128::from(loops) | (u128::from(format) << 58) | (((registers.len() & 15) as u128) << 60);
    if let Some(prim) = prim {
        value |= (1 << 46) | (u128::from(prim) << 47);
    }
    for (index, reg) in registers.iter().enumerate() {
        value |= u128::from(*reg) << (64 + index * 4);
    }
    value
}

fn packed_rgba(rgba: u32) -> u128 {
    (0..4).fold(0, |value, i| {
        value | (u128::from((rgba >> (i * 8)) & 255) << (i * 32))
    })
}

fn packed_xyz(x: u32, y: u32, z: u32) -> u128 {
    u128::from(x * 16) | (u128::from(y * 16) << 32) | (u128::from(z) << 64)
}

fn transfer(gs: &mut Gs, psm: u8, width: u32, height: u32, direction: u64, position: u64) {
    let buffer = (1 << 16) | (u64::from(psm) << 24) | (1 << 48) | (u64::from(psm) << 56);
    gs.write_register(0x50, buffer).unwrap();
    gs.write_register(0x51, position).unwrap();
    gs.write_register(0x52, u64::from(width) | (u64::from(height) << 32))
        .unwrap();
    gs.write_register(0x53, direction).unwrap();
}

#[test]
fn psmct32_and_psmct16_swizzle_matches_known_block_column_and_page_addresses() {
    for (x, y, expected) in [
        (0, 0, 0),
        (1, 0, 4),
        (0, 1, 8),
        (2, 0, 16),
        (0, 2, 64),
        (0, 4, 128),
        (8, 0, 256),
        (0, 8, 512),
        (16, 0, 1024),
        (0, 16, 2048),
        (32, 0, 4096),
        (63, 31, 8188),
        (64, 0, 8192),
        (0, 32, 16384),
    ] {
        assert_eq!(
            pixel_address(0, 128, 0, x, y).unwrap(),
            expected,
            "32-bit {x},{y}"
        );
    }
    for (x, y, expected) in [
        (0, 0, 0),
        (1, 0, 4),
        (8, 0, 2),
        (0, 1, 8),
        (2, 0, 16),
        (0, 2, 64),
        (0, 4, 128),
        (16, 0, 512),
        (0, 8, 256),
        (0, 16, 1024),
        (32, 0, 2048),
        (0, 32, 4096),
        (63, 63, 8190),
        (64, 0, 8192),
        (0, 64, 16384),
    ] {
        assert_eq!(
            pixel_address(0, 128, 2, x, y).unwrap(),
            expected,
            "16-bit {x},{y}"
        );
    }
    assert_eq!(pixel_address(0, 64, 0xa, 32, 0).unwrap(), 4096);
    assert_eq!(pixel_address(0, 64, 0xa, 0, 32).unwrap(), 1024);
    assert_eq!(pixel_address(0, 64, 0x30, 0, 0).unwrap(), 6144);
    assert_eq!(pixel_address(0, 64, 0x32, 0, 0).unwrap(), 6144);
    // A transfer base may start at any block, unlike page-aligned FRAME/ZBUF.
    assert_eq!(pixel_address(256, 64, 0x30, 56, 0).unwrap(), 3584);
}

#[test]
fn swizzle_is_bijective_for_a_page_and_wraps_at_vram_and_coordinate_limits() {
    for (psm, height, bytes) in [
        (0, 32, 4),
        (2, 64, 2),
        (0xa, 64, 2),
        (0x30, 32, 4),
        (0x32, 64, 2),
    ] {
        let mut used = vec![false; 8192 / bytes];
        for y in 0..height {
            for x in 0..64 {
                let at = pixel_address(0, 64, psm, x, y).unwrap();
                assert_eq!(at % bytes, 0);
                assert!(!used[at / bytes], "collision format {psm:#x} at{x},{y}");
                used[at / bytes] = true;
            }
        }
        assert!(used.iter().all(|bit| *bit));
    }
    assert_eq!(
        pixel_address(VRAM_SIZE as u32 - 256, 64, 0, 8, 0).unwrap(),
        0
    );
    assert_eq!(pixel_address(0, 64, 0, 2048, 2048).unwrap(), 0);
    assert!(pixel_address(u32::MAX, 64, 0, 0, 0).is_err());
    assert_eq!(
        pixel_address(0, 0, 0, 0, 0).unwrap(),
        0,
        "BW = 0 is a real width"
    );
    assert!(pixel_address(0, 0xffff_ffc0, 0, 0, 2047).is_err());
    assert!(matches!(
        pixel_address(0, 64, 0x12, 0, 0),
        Err(GsError::UnsupportedFormat(0x12))
    ));
}

#[test]
fn raw_pixel_readback_preserves_unwritten_24bit_alpha_and_16bit_neighbours() {
    let mut gs = Gs::new();
    gs.write_pixel(0, 64, 0, 0, 0, 0xaabb_ccdd).unwrap();
    gs.write_pixel(0, 64, 1, 0, 0, 0x0011_2233).unwrap();
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 0).unwrap(), 0xaa11_2233);
    assert_eq!(gs.read_pixel(0, 64, 1, 0, 0).unwrap(), 0x0011_2233);
    gs.write_pixel(8192, 64, 2, 0, 0, 0x1234).unwrap();
    gs.write_pixel(8192, 64, 2, 8, 0, 0xabcd).unwrap();
    assert_eq!(&gs.vram()[8192..8196], &[0x34, 0x12, 0xcd, 0xab]);
}

#[test]
fn host_image_transfer_and_local_readback_use_real_swizzle_and_padding() {
    for psm in [0, 2, 0xa] {
        let mut gs = Gs::new();
        let width = if psm == 0 { 4 } else { 8 };
        transfer(&mut gs, psm, width, 1, 0, 0);
        gs.push_gif(tag(1, 2, &[], None)).unwrap();
        assert!(gs.gif_image(3));
        let payload = 0x8877_6655_4433_2211_ffee_ddcc_bbaa_0099_u128;
        gs.push_gif(payload).unwrap();
        if psm == 0 {
            assert_eq!(gs.read_pixel(0, 64, psm, 0, 0).unwrap(), 0xbbaa_0099);
            assert_eq!(gs.read_pixel(0, 64, psm, 3, 0).unwrap(), 0x8877_6655);
            assert_eq!(&gs.vram()[16..20], &0x4433_2211u32.to_le_bytes());
        } else {
            assert_eq!(gs.read_pixel(0, 64, psm, 0, 0).unwrap(), 0x0099);
            assert_eq!(gs.read_pixel(0, 64, psm, 7, 0).unwrap(), 0x8877);
        }
        gs.write_hw(0x1040, 1).unwrap();
        transfer(&mut gs, psm, width, 1, 1, 0);
        assert_eq!(gs.read_hwreg().unwrap(), payload as u64);
        assert_eq!(gs.read_hwreg().unwrap(), (payload >> 64) as u64);
        assert_eq!(gs.read_hwreg().unwrap(), 0);
    }
}

#[test]
fn twenty_four_bit_stream_keeps_partial_pixels_across_hwreg_doublewords() {
    let mut gs = Gs::new();
    transfer(&mut gs, 1, 7, 1, 0, 0);
    let mut bytes = [0; 24];
    for (i, byte) in bytes[..21].iter_mut().enumerate() {
        *byte = (i + 1) as u8;
    }
    for chunk in bytes.chunks_exact(8) {
        gs.write_hwreg(u64::from_le_bytes(chunk.try_into().unwrap()))
            .unwrap();
    }
    for x in 0..7 {
        let at = x as usize * 3;
        assert_eq!(
            gs.read_pixel(0, 64, 1, x, 0).unwrap(),
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], 0])
        );
    }
    gs.write_hw(0x1040, 1).unwrap();
    transfer(&mut gs, 1, 7, 1, 1, 0);
    for chunk in bytes.chunks_exact(8) {
        assert_eq!(
            gs.read_hwreg().unwrap(),
            u64::from_le_bytes(chunk.try_into().unwrap())
        );
    }
}

#[test]
fn local_copy_direction_handles_overlap_and_transfer_coordinates_wrap_at_2048() {
    let mut gs = Gs::new();
    for x in 0..4 {
        gs.write_pixel(0, 64, 0, x, 0, x + 1).unwrap();
    }
    // Source [0..3), destination [1..4), traversed from the right.
    transfer(&mut gs, 0, 3, 1, 2, (1 << 32) | (2 << 59));
    for (x, expected) in [1, 1, 2, 3].into_iter().enumerate() {
        assert_eq!(gs.read_pixel(0, 64, 0, x as u32, 0).unwrap(), expected);
    }
    transfer(&mut gs, 0, 3, 1, 0, 2047 << 32);
    gs.write_hwreg(0x2222_2222_1111_1111).unwrap();
    gs.write_hwreg(0x3333_3333).unwrap();
    for (x, expected) in [(2047, 0x1111_1111), (0, 0x2222_2222), (1, 0x3333_3333)] {
        assert_eq!(gs.read_pixel(0, 64, 0, x, 0).unwrap(), expected);
    }
}

#[test]
fn packed_gif_rgba_xyz_sprite_generates_real_vram_pixels() {
    let mut gs = setup(0);
    gs.push_gif(tag(1, 0, &[1, 5, 5], Some(6))).unwrap();
    assert!(gs.gif_busy(3));
    gs.push_gif(packed_rgba(0x8040_20ff)).unwrap();
    gs.push_gif(packed_xyz(2, 3, 0)).unwrap();
    gs.push_gif(packed_xyz(5, 5, 0)).unwrap();
    assert!(!gs.gif_busy(3));
    assert_eq!(gs.draws(), 1);
    for y in 0..8 {
        for x in 0..8 {
            let expected = if (2..5).contains(&x) && (3..5).contains(&y) {
                0x8040_20ff
            } else {
                0
            };
            assert_eq!(gs.read_pixel(0, 64, 0, x, y).unwrap(), expected, "{x},{y}");
        }
    }
}

#[test]
fn gif_ad_reglist_padding_nreg_zero_and_zero_loop_tags_are_decoded() {
    let mut gs = setup(0);
    gs.push_gif(tag(1, 0, &[14], None)).unwrap();
    gs.push_gif(u128::from(0x0040_0020u64) | (0x18u128 << 64))
        .unwrap();
    assert_eq!(gs.register(0x18), Some(0x0040_0020));
    gs.write_register(0x18, 0).unwrap();
    gs.write_register(0, 0).unwrap();
    gs.push_gif(tag(1, 1, &[1, 5, 15], None)).unwrap();
    gs.push_gif(0x80ab_cdefu128 | (u128::from(xyz(1, 1, 0)) << 64))
        .unwrap();
    gs.push_gif(u128::MAX).unwrap(); // Only low NOP consumed; high is padding.
    assert_eq!(gs.draws(), 1);
    assert_eq!(gs.read_pixel(0, 64, 0, 1, 1).unwrap(), 0x80ab_cdef);
    gs.push_gif(tag(0, 0, &[0], Some(7))).unwrap();
    assert_eq!(gs.register(0), Some(0));
    let regs = [15; 16];
    gs.push_gif(tag(1, 0, &regs, None)).unwrap();
    for _ in 0..16 {
        gs.push_gif(u128::MAX).unwrap();
    }
    gs.push_gif(tag(1, 0, &[14], None)).unwrap();
    gs.push_gif(0x1234 | (0x3bu128 << 64)).unwrap();
    assert_eq!(gs.register(0x3b), Some(0x1234));
}

#[test]
fn packed_fog_and_stq_fields_are_not_misdecoded_as_xyz_or_rgba() {
    let mut gs = setup(0);
    gs.push_gif(tag(1, 0, &[2, 1, 0xa], None)).unwrap();
    gs.push_gif(0x3e80_0000u128 << 64).unwrap();
    gs.push_gif(packed_rgba(0x8012_3456)).unwrap();
    gs.push_gif(0x7bu128 << 100).unwrap();
    assert_eq!(gs.register(1), Some(0x3e80_0000_8012_3456));
    assert_eq!(gs.register(0xa), Some(0x7b00_0000_0000_0000));
    assert_eq!(gs.draws(), 0);
    gs.push_gif(tag(1, 0, &[1], None)).unwrap();
    gs.push_gif(packed_rgba(0x8044_5566)).unwrap();
    assert_eq!(gs.register(1), Some(0x3f80_0000_8044_5566));
}

#[test]
fn xyz3_and_packed_adc_advance_vertex_queue_without_drawing() {
    let mut gs = setup(0);
    gs.write_register(0, 3).unwrap();
    vertex(&mut gs, 0, 0, 0);
    vertex(&mut gs, 4, 0, 0);
    gs.write_register(0xd, xyz(0, 4, 0)).unwrap();
    assert_eq!(gs.draws(), 0);
    gs.push_gif(tag(1, 0, &[5], Some(0))).unwrap();
    gs.push_gif(packed_xyz(2, 2, 0) | (1 << 111)).unwrap();
    assert_eq!(gs.draws(), 0);
    point(&mut gs, 3, 3, 0, 0x80ff_0000);
    assert_eq!(gs.draws(), 1);
}

#[test]
fn xyoffset_scissor_and_primitive_context_choose_actual_destination_pixels() {
    let mut gs = setup(0);
    gs.write_register(0x18, 0x8000 | (0x8000 << 32)).unwrap();
    gs.write_register(0x40, 2 | (3 << 16) | (2 << 32) | (3 << 48))
        .unwrap();
    gs.write_register(0, 6).unwrap();
    gs.write_register(1, 0x80ff_0000).unwrap();
    gs.write_register(5, 0x8000 | (0x8000 << 16)).unwrap();
    gs.write_register(5, 0x8040 | (0x8040 << 16)).unwrap();
    for y in 0..5 {
        for x in 0..5 {
            assert_eq!(
                gs.read_pixel(0, 64, 0, x, y).unwrap(),
                if (2..=3).contains(&x) && (2..=3).contains(&y) {
                    0x80ff_0000
                } else {
                    0
                }
            );
        }
    }
    gs.write_register(0x4d, 1 | (1 << 16)).unwrap();
    gs.write_register(0x41, (63 << 16) | (63 << 48)).unwrap();
    gs.write_register(0x1a, 0).unwrap();
    gs.write_register(0x1b, 1 << 9).unwrap();
    gs.write_register(0, 0).unwrap();
    gs.write_register(1, 0x8012_3456).unwrap();
    vertex(&mut gs, 1, 1, 0);
    assert_eq!(gs.read_pixel(8192, 64, 0, 1, 1).unwrap(), 0x8012_3456);
}

#[test]
fn triangle_top_left_rule_covers_adjacent_triangles_without_gaps() {
    let mut gs = setup(0);
    gs.write_register(0, 3).unwrap();
    gs.write_register(1, 0x8000_00ff).unwrap();
    for (x, y) in [(0, 0), (4, 0), (0, 4)] {
        vertex(&mut gs, x, y, 1);
    }
    gs.write_register(1, 0x80ff_0000).unwrap();
    for (x, y) in [(4, 0), (4, 4), (0, 4)] {
        vertex(&mut gs, x, y, 1);
    }
    let (mut red, mut blue) = (0, 0);
    for y in 0..4 {
        for x in 0..4 {
            match gs.read_pixel(0, 64, 0, x, y).unwrap() {
                0x8000_00ff => red += 1,
                0x80ff_0000 => blue += 1,
                other => panic!("gap {x},{y}: {other:#x}"),
            }
        }
    }
    assert_eq!((red, blue), (10, 6));
    assert_eq!(gs.draws(), 2);
}

#[test]
fn non_antialiased_line_uses_last_vertex_colour_and_excludes_final_endpoint() {
    let mut gs = setup(0);
    gs.write_register(0, 1).unwrap();
    gs.write_register(1, 0x8000_00ff).unwrap();
    vertex(&mut gs, 1, 2, 0);
    gs.write_register(1, 0x8000_ff00).unwrap();
    vertex(&mut gs, 5, 2, 0);
    for x in 0..7 {
        assert_eq!(
            gs.read_pixel(0, 64, 0, x, 2).unwrap(),
            if (1..5).contains(&x) { 0x8000_ff00 } else { 0 }
        );
    }
}

#[test]
fn depth_gequal_greater_and_write_mask_operate_in_separately_swizzled_zbuffer() {
    let mut gs = setup(0);
    gs.write_register(0x4e, 32).unwrap();
    gs.write_register(0x47, (1 << 16) | (1 << 17)).unwrap();
    point(&mut gs, 2, 2, 5, 0x8000_00ff);
    assert_eq!(gs.read_pixel(32 * 8192, 64, 0x30, 2, 2).unwrap(), 5);
    gs.write_register(0x47, (1 << 16) | (2 << 17)).unwrap();
    point(&mut gs, 2, 2, 4, 0x8000_ff00);
    assert_eq!(gs.read_pixel(0, 64, 0, 2, 2).unwrap(), 0x8000_00ff);
    point(&mut gs, 2, 2, 5, 0x8000_ff00);
    assert_eq!(gs.read_pixel(0, 64, 0, 2, 2).unwrap(), 0x8000_ff00);
    gs.write_register(0x47, (1 << 16) | (3 << 17)).unwrap();
    point(&mut gs, 2, 2, 5, 0x80ff_0000);
    assert_eq!(gs.read_pixel(0, 64, 0, 2, 2).unwrap(), 0x8000_ff00);
    gs.write_register(0x4e, 32 | (1 << 32)).unwrap();
    point(&mut gs, 2, 2, 6, 0x80ff_0000);
    assert_eq!(gs.read_pixel(0, 64, 0, 2, 2).unwrap(), 0x80ff_0000);
    assert_eq!(gs.read_pixel(32 * 8192, 64, 0x30, 2, 2).unwrap(), 5);
}

#[test]
fn alpha_fail_actions_preserve_the_correct_frame_alpha_and_depth_destinations() {
    let mut gs = setup(0);
    gs.write_register(0x4e, 32).unwrap();
    for action in 0..4 {
        gs.write_pixel(0, 64, 0, 1, 1, 0x8044_3322).unwrap();
        gs.write_pixel(32 * 8192, 64, 0x30, 1, 1, 7).unwrap();
        gs.write_register(0x47, 1 | (action << 12) | (1 << 16) | (1 << 17))
            .unwrap(); // ATST=NEVER.
        point(&mut gs, 1, 1, 9, 0x12aa_bbcc);
        assert_eq!(
            gs.read_pixel(0, 64, 0, 1, 1).unwrap(),
            match action {
                0 | 2 => 0x8044_3322,
                1 => 0x12aa_bbcc,
                _ => 0x80aa_bbcc,
            }
        );
        assert_eq!(
            gs.read_pixel(32 * 8192, 64, 0x30, 1, 1).unwrap(),
            if action == 2 { 9 } else { 7 }
        );
    }
}

#[test]
fn frame_mask_fba_and_16bit_conversion_apply_to_real_colour_bits() {
    let mut gs = setup(0);
    gs.write_pixel(0, 64, 0, 0, 0, 0x8044_3322).unwrap();
    gs.write_register(0x4c, (1 << 16) | (0x00ff_00ff << 32))
        .unwrap();
    point(&mut gs, 0, 0, 0, 0x90aa_bbcc);
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 0).unwrap(), 0x9044_bb22);
    let mut gs = setup(2);
    gs.write_register(0x4c, (1 << 16) | (2 << 24) | (0x8000_0000 << 32))
        .unwrap();
    point(&mut gs, 0, 0, 0, 0xff00_00ff);
    assert_eq!(gs.read_pixel(0, 64, 2, 0, 0).unwrap(), 0x001f);
    gs.write_register(0x4c, (1 << 16) | (2 << 24)).unwrap();
    gs.write_register(0x4a, 1).unwrap();
    point(&mut gs, 0, 0, 0, 0x0000_00ff);
    assert_eq!(gs.read_pixel(0, 64, 2, 0, 0).unwrap(), 0x801f);
    let mut gs = setup(1);
    gs.write_register(0x47, 1 << 14).unwrap(); // DATE on PSMCT24 discards pixels.
    point(&mut gs, 0, 0, 0, 0x80ff_ffff);
    assert_eq!(gs.read_pixel(0, 64, 1, 0, 0).unwrap(), 0);
}

#[test]
fn display_frame_uses_buffer_origin_width_format_and_display_magnification() {
    let mut gs = setup(2);
    gs.write_pixel(8192, 64, 2, 3, 4, 0x001f).unwrap();
    gs.write_pixel(8192, 64, 2, 4, 4, 0x03e0).unwrap();
    gs.write_pixel(8192, 64, 2, 3, 5, 0x7c00).unwrap();
    gs.write_pixel(8192, 64, 2, 4, 5, 0x7fff).unwrap();
    gs.write_hw(0, 1).unwrap();
    gs.write_hw(0x70, 1 | (1 << 9) | (2 << 15) | (3 << 32) | (4 << 43))
        .unwrap();
    gs.write_hw(0x80, (1 << 23) | (1 << 27) | (3 << 32) | (3 << 44))
        .unwrap();
    let frame = gs.display_frame().unwrap();
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(frame.scanout, gs::Scanout::Progressive);
    assert_eq!(
        frame.pixels,
        [0xff00_00f8, 0xff00_f800, 0xfff8_0000, 0xfff8_f8f8]
    );
    // With Circuit 2 having an unsupported indexed format (0x13), dual-circuit mode reports Unsupported
    gs.write_hw(0x90, 0x13 << 15).unwrap();
    gs.write_hw(0, 3).unwrap();
    assert!(matches!(gs.display_frame(), Err(GsError::Unsupported(_))));
}

#[test]
fn signal_label_finish_and_vblank_raise_maskable_acknowledged_status() {
    let mut gs = Gs::new();
    gs.write_register(0x60, 0xffff_ffff_1234_5678).unwrap();
    assert_eq!(gs.read_hw(0x1080).unwrap(), 0x1234_5678);
    assert!(!gs.interrupt_pending());
    gs.write_hw(0x1010, 0x1e00).unwrap();
    assert!(gs.interrupt_pending());
    gs.write_hw(0x1000, 1).unwrap();
    assert!(!gs.interrupt_pending());
    gs.write_register(0x62, 0xffff_ffff_dead_beef).unwrap();
    assert_eq!(gs.read_hw(0x1080).unwrap(), 0xdead_beef_1234_5678);
    gs.write_register(0x61, 0).unwrap();
    gs.write_hw(0x1010, 0x1d00).unwrap();
    assert!(gs.interrupt_pending());
    gs.write_hw(0x1000, 2).unwrap();
    assert!(!gs.interrupt_pending());
    gs.vblank();
    assert_ne!(gs.read_hw(0x1000).unwrap() & (1 << 13), 0);
    assert_ne!(gs.read_hw(0x1000).unwrap() & (1 << 3), 0);
    gs.write_hw(0x1000, 1 << 3).unwrap();
    gs.vblank();
    assert_eq!(gs.read_hw(0x1000).unwrap() & (1 << 13), 0);
    gs.write_hw(0x1000, 1 << 3).unwrap();
    gs.write_hw(0x1010, 0x1f00).unwrap();
    gs.hblank();
    assert_ne!(gs.read_hw(0x1000).unwrap() & (1 << 2), 0);
    assert!(!gs.interrupt_pending());
    gs.write_hw(0x1010, 0x1b00).unwrap(); // Unmask HSINT only.
    assert!(gs.interrupt_pending());
    gs.write_hw(0x1000, 1 << 2).unwrap();
    assert!(!gs.interrupt_pending());
    for _ in 0..2 {
        gs.vblank_field(false);
        assert_eq!(gs.read_hw(0x1000).unwrap() & (1 << 13), 0);
        assert_ne!(gs.read_hw(0x1000).unwrap() & (1 << 3), 0);
    }
}

#[test]
fn unsupported_rendering_retains_registers_and_does_not_draw_placeholder_pixels() {
    // Antialiasing (PRIM bit 7) is not drawn; fog (bit 5) is.
    let feature = 7;
    let mut gs = setup(0);
    gs.write_register(6, 0xdead_beef).unwrap();
    gs.write_register(0, 6 | (1 << feature)).unwrap();
    gs.write_register(1, 0x80ff_ffff).unwrap();
    vertex(&mut gs, 0, 0, 0);
    assert!(matches!(
        gs.write_register(5, xyz(4, 4, 0)),
        Err(GsError::Unsupported(_))
    ));
    assert_eq!(gs.register(6), Some(0xdead_beef));
    assert_eq!(gs.register(5), Some(xyz(4, 4, 0)));
    assert!(gs.vram().iter().all(|byte| *byte == 0));
    assert_eq!(gs.draws(), 0);
    let mut gs = setup(0);
    gs.write_register(0, 1).unwrap();
    gs.write_register(5, 8).unwrap(); // Fractional 0.5-pixel line endpoint.
    assert!(matches!(
        gs.write_register(5, xyz(4, 4, 0)),
        Err(GsError::Unsupported(_))
    ));
    assert!(gs.vram().iter().all(|byte| *byte == 0));
    let mut gs = setup(0);
    gs.write_register(0x4e, 32 | (2 << 24)).unwrap();
    gs.write_register(0x47, (1 << 16) | (1 << 17)).unwrap();
    assert!(matches!(
        gs.write_register(5, xyz(1, 1, 0x10000)),
        Err(GsError::Unsupported(_))
    ));
    assert!(gs.vram().iter().all(|byte| *byte == 0));
    assert!(gs.read_hw(3).is_err());
    assert!(gs.write_register(128, 0).is_err());
}

#[test]
fn a_zero_buffer_width_keeps_rows_on_the_same_pages() {
    for (psm, page_width, page_height) in [
        (0u8, 64, 32),
        (2, 64, 64),
        (0x13, 128, 64),
        (0x14, 128, 128),
    ] {
        for (x, y) in [(5, 3), (17, page_height - 1), (page_width + 9, 7)] {
            // Below one page's height, BW = 0 addresses as the narrowest real
            // width does; a page further down comes back to the same place.
            let zero = pixel_address(0x2000, 0, psm, x, y).unwrap();
            assert_eq!(
                zero,
                pixel_address(0x2000, page_width, psm, x, y).unwrap(),
                "psm {psm:#x}"
            );
            assert_eq!(
                pixel_address(0x2000, 0, psm, x, y + page_height).unwrap(),
                zero,
                "psm {psm:#x}"
            );
        }
    }
    assert!(pixel_address(0, 4096, 0, 0, 0).is_err());
    assert!(pixel_address(0, 100, 0, 0, 0).is_err());
}

#[test]
fn gs_dithering_applies_dimx_matrix_offsets_and_clamps() {
    let mut gs = setup(0);
    // Draw without dithering first
    point(&mut gs, 0, 0, 10, 0x8064_6464);
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 0).unwrap(), 0x8064_6464);

    // Enable dithering (DTHE = 1)
    gs.write_register(0x45, 1).unwrap();

    // With default DIMX 0x6273_0415_7362_1504:
    // (0,0): raw = 4 (-4) -> 100 - 4 = 96 (0x60)
    point(&mut gs, 0, 0, 10, 0x8064_6464);
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 0).unwrap(), 0x8060_6060);

    // (1,0): raw = 0 (0) -> 100 + 0 = 100 (0x64)
    point(&mut gs, 1, 0, 10, 0x8064_6464);
    assert_eq!(gs.read_pixel(0, 64, 0, 1, 0).unwrap(), 0x8064_6464);

    // (2,0): raw = 5 (-3) -> 100 - 3 = 97 (0x61)
    point(&mut gs, 2, 0, 10, 0x8064_6464);
    assert_eq!(gs.read_pixel(0, 64, 0, 2, 0).unwrap(), 0x8061_6161);

    // (3,0): raw = 1 (+1) -> 100 + 1 = 101 (0x65)
    point(&mut gs, 3, 0, 10, 0x8064_6464);
    assert_eq!(gs.read_pixel(0, 64, 0, 3, 0).unwrap(), 0x8065_6565);

    // (0,1): raw = 2 (+2) -> 100 + 2 = 102 (0x66)
    point(&mut gs, 0, 1, 10, 0x8064_6464);
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 1).unwrap(), 0x8066_6666);

    // Clamping test: lower bound clamp to 0
    point(&mut gs, 0, 0, 10, 0x8002_0202);
    assert_eq!(gs.read_pixel(0, 64, 0, 0, 0).unwrap(), 0x8000_0000);

    // Clamping test: upper bound clamp to 255
    point(&mut gs, 3, 0, 10, 0x80ff_ffff);
    assert_eq!(gs.read_pixel(0, 64, 0, 3, 0).unwrap(), 0x80ff_ffff);
}

/// ps2tek's fog equation, per colour component.
fn fogged(colour: u32, fog: u32, fog_colour: u32) -> u32 {
    (0..3).fold(colour & 0xff00_0000, |out, i| {
        let (c, f) = ((colour >> (i * 8)) & 255, (fog_colour >> (i * 8)) & 255);
        out | ((((fog * c) >> 8) + (((255 - fog) * f) >> 8)) << (i * 8))
    })
}

#[test]
fn fog_blends_the_pixel_towards_fogcol_by_f_only_when_the_primitive_enables_it() {
    let (colour, fog_colour) = (0x80_40_c0_80u32, 0x00_f0_20_10u32);
    for fge in [false, true] {
        let mut gs = setup(0);
        gs.write_register(0x3d, u64::from(fog_colour)).unwrap();
        gs.write_register(0x0a, 0x40 << 56).unwrap();
        gs.write_register(0, u64::from(fge) << 5).unwrap();
        gs.write_register(1, u64::from(colour)).unwrap();
        vertex(&mut gs, 3, 3, 0);
        let expected = if fge {
            fogged(colour, 0x40, fog_colour)
        } else {
            colour
        };
        assert_eq!(gs.read_pixel(0, 64, 0, 3, 3).unwrap(), expected);
    }
    // The alpha byte is not fogged.
    assert_eq!(fogged(colour, 0x40, fog_colour) >> 24, 0x80);
}

#[test]
fn xyzf_sets_the_vertex_fog_and_a_sprite_takes_it_from_its_second_vertex() {
    let (colour, fog_colour) = (0x80_40_c0_80u32, 0x00_ff_00_00u32);
    let mut gs = setup(0);
    gs.write_register(0x3d, u64::from(fog_colour)).unwrap();
    gs.write_register(0, 6 | (1 << 5)).unwrap();
    gs.write_register(1, u64::from(colour)).unwrap();
    // XYZF2: F in bits 56-63 of the register word.
    gs.write_register(4, xyz(2, 2, 0) | (0xff << 56)).unwrap();
    gs.write_register(4, xyz(4, 4, 0) | (0x10 << 56)).unwrap();
    for (x, y) in [(2, 2), (3, 3)] {
        assert_eq!(
            gs.read_pixel(0, 64, 0, x, y).unwrap(),
            fogged(colour, 0x10, fog_colour)
        );
    }
}

#[test]
fn fog_runs_through_a_line_and_a_gouraud_triangle() {
    let fog_colour = 0x00_00_00_ffu32;
    // A flat white line from F=0 (all fog colour) to F=240.
    let mut gs = setup(0);
    gs.write_register(0x3d, u64::from(fog_colour)).unwrap();
    gs.write_register(0, 1 | (1 << 5)).unwrap();
    gs.write_register(1, 0x80ff_ffff).unwrap();
    gs.write_register(4, xyz(0, 2, 0)).unwrap();
    gs.write_register(4, xyz(8, 2, 0) | (240 << 56)).unwrap();
    let mut last = 0;
    for x in 0..8 {
        let pixel = gs.read_pixel(0, 64, 0, x, 2).unwrap();
        assert_eq!(pixel, fogged(0x80ff_ffff, x * 240 / 8, fog_colour), "x {x}");
        assert!(
            pixel & 0xff >= 0xff || x == 0 || (pixel >> 8) & 255 >= last,
            "green rises"
        );
        last = (pixel >> 8) & 255;
    }
    // A triangle with F 0, 0, 255 across: the far corner's side is close to the white colour.
    let mut gs = setup(0);
    gs.write_register(0x3d, 0).unwrap();
    gs.write_register(0, 3 | (1 << 5)).unwrap();
    gs.write_register(1, 0x80ff_ffff).unwrap();
    gs.write_register(4, xyz(0, 0, 0)).unwrap();
    gs.write_register(4, xyz(16, 0, 0)).unwrap();
    gs.write_register(4, xyz(0, 16, 0) | (255 << 56)).unwrap();
    let near = gs.read_pixel(0, 64, 0, 0, 14).unwrap() & 255;
    let far = gs.read_pixel(0, 64, 0, 12, 0).unwrap() & 255;
    assert!(near > 0xd0 && far < 0x30, "near {near:#x} far {far:#x}");
}
