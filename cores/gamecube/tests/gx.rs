use gamecube::gx::{Gx, GxError, WIDTH};
use savestate::State;

fn cp(index: u8, value: u32) -> Vec<u8> {
    let mut out = vec![8, index];
    out.extend(value.to_be_bytes());
    out
}
fn bp(index: u8, value: u32) -> Vec<u8> {
    let mut out = vec![0x61];
    out.extend(((index as u32) << 24 | value).to_be_bytes());
    out
}
fn xf(address: u16, words: &[u32]) -> Vec<u8> {
    let mut out = vec![0x10];
    out.extend(((words.len() as u32 - 1) << 16 | address as u32).to_be_bytes());
    for word in words {
        out.extend(word.to_be_bytes());
    }
    out
}

fn configured() -> Gx {
    let mut gx = Gx::default();
    gx.cp[0x50] = 1 << 9 | 1 << 13;
    gx.cp[0x70] = 1 | 4 << 1 | 5 << 14;
    for index in [0, 5, 10] {
        gx.xf[index] = 1f32.to_bits();
    }
    gx.xf[0x100e] = 1;
    gx.xf[0x1010] = 1;
    gx.xf[0x1009] = 1;
    gx.bp[0] = 1 << 4;
    for index in [0x1020, 0x1022, 0x1024] {
        gx.xf[index] = 1f32.to_bits();
    }
    gx.xf[0x1026] = 1;
    gx.xf[0x101a] = 8f32.to_bits();
    gx.xf[0x101b] = (-8f32).to_bits();
    gx.xf[0x101c] = (0xffffffu32 as f32).to_bits();
    gx.xf[0x101f] = (0xffffffu32 as f32).to_bits();
    gx.xf[0x101d] = 350f32.to_bits();
    gx.xf[0x101e] = 350f32.to_bits();
    gx.bp[0x20] = 342 | 342 << 12;
    gx.bp[0x21] = 357 | 357 << 12;
    gx.bp[0x59] = 171 | 171 << 10;
    gx.bp[0x41] = 24;
    gx.bp[0xf3] = 7 << 16 | 7 << 19;
    gx.bp[0xc0] = 15 << 12 | 15 << 8 | 15 << 4 | 10 | 1 << 19;
    gx.bp[0xc1] = 7 << 13 | 7 << 10 | 7 << 7 | 5 << 4 | 1 << 19;
    gx.bp[0xf6] = 4;
    gx.bp[0xf7] = 14;
    // Points and lines two pixels wide (sixths of a pixel), squares and strips around them.
    gx.bp[0x22] = 12 << 8 | 12;
    gx
}

fn vertices() -> Vec<u8> {
    let mut data = Vec::new();
    for (position, color) in [
        ([-0.8f32, -0.8, -0.5], [255, 0, 0, 255]),
        ([0.8f32, -0.8, -0.5], [0, 255, 0, 255]),
        ([0f32, 0.8, -0.5], [0, 0, 255, 255]),
    ] {
        for component in position {
            data.extend(component.to_bits().to_be_bytes());
        }
        data.extend(color);
    }
    data
}

fn triangle() -> Vec<u8> {
    let mut out = vec![0x90, 0, 3];
    out.extend(vertices());
    out
}

#[test]
fn fifo_fragments_do_not_execute_incomplete_register_writes() {
    let mut gx = Gx::default();
    let mut ram = vec![0; 1024];
    let words = cp(0x50, 0x1234);
    for byte in &words[..5] {
        gx.write_fifo(&[*byte], &mut ram).unwrap();
        assert_eq!(gx.cp[0x50], 0);
    }
    gx.write_fifo(&words[5..], &mut ram).unwrap();
    assert_eq!(gx.cp[0x50], 0x1234);
    assert_eq!(gx.pending_bytes(), 0);
    assert_eq!(gx.read_cp_status(), 0xc);
}

#[test]
fn xf_direct_and_indexed_loads_preserve_big_endian_words() {
    let mut gx = Gx::default();
    let mut ram = vec![0; 1024];
    gx.write_fifo(&xf(4, &[0x12345678, 0x89abcdef]), &mut ram)
        .unwrap();
    assert_eq!(&gx.xf[4..6], &[0x12345678, 0x89abcdef]);
    gx.cp[0xac] = 0x100;
    gx.cp[0xbc] = 8;
    ram[0x108..0x110].copy_from_slice(&[0x3f, 0x80, 0, 0, 0x40, 0, 0, 0]);
    let mut indexed = vec![0x20];
    indexed.extend((1u32 << 16 | 1 << 12 | 12).to_be_bytes());
    gx.write_fifo(&indexed, &mut ram).unwrap();
    assert_eq!(&gx.xf[12..14], &[1f32.to_bits(), 2f32.to_bits()]);
}

#[test]
fn bp_mask_applies_to_exactly_one_following_write() {
    let mut gx = Gx::default();
    let mut ram = vec![0; 1024];
    gx.write_fifo(&bp(0x41, 0x123456), &mut ram).unwrap();
    gx.write_fifo(&bp(0xfe, 0xff), &mut ram).unwrap();
    gx.write_fifo(&bp(0x41, 0xabcdef), &mut ram).unwrap();
    assert_eq!(gx.bp[0x41], 0x1234ef);
    gx.write_fifo(&bp(0x41, 0x654321), &mut ram).unwrap();
    assert_eq!(gx.bp[0x41], 0x654321);
}

#[test]
fn direct_triangle_is_rasterized_after_complete_primitive_arrives() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    let stream = triangle();
    gx.write_fifo(&stream[..stream.len() - 1], &mut ram)
        .unwrap();
    assert_eq!(gx.stats.draw_calls, 0);
    gx.write_fifo(&stream[stream.len() - 1..], &mut ram)
        .unwrap();
    assert_eq!(
        (gx.stats.draw_calls, gx.stats.vertices, gx.stats.primitives),
        (1, 3, 1)
    );
    let center = gx.frame()[8 * WIDTH + 8];
    assert_ne!(center >> 16, 0);
    assert_ne!((center >> 8) & 255, 0);
    assert_ne!(center & 255, 0);
    assert_eq!(gx.frame()[0], 0);
    assert!(gx.stats.pixels > 50);
}

#[test]
fn index16_position_and_index8_color_fetch_their_own_arrays() {
    let mut gx = configured();
    let mut ram = vec![0; 4096];
    gx.cp[0x50] = 3 << 9 | 2 << 13;
    gx.cp[0xa0] = 0x100;
    gx.cp[0xb0] = 12;
    gx.cp[0xa2] = 0x200;
    gx.cp[0xb2] = 4;
    let direct = vertices();
    for i in 0..3 {
        ram[0x100 + i * 12..0x10c + i * 12].copy_from_slice(&direct[i * 16..i * 16 + 12]);
        ram[0x200 + i * 4..0x204 + i * 4].copy_from_slice(&direct[i * 16 + 12..i * 16 + 16]);
    }
    gx.write_fifo(&[0x90, 0, 3, 0, 0, 0, 0, 1, 1, 0, 2, 2], &mut ram)
        .unwrap();
    assert_ne!(gx.frame()[8 * WIDTH + 8], 0);
    assert_eq!(gx.stats.draw_calls, 1);
}

/// The EFB holds alpha only in RGBA6_Z24: a blend by the destination's alpha keeps the colour in
/// RGB8_Z24, where alpha reads 255, and clears it in RGBA6_Z24 where the alpha written is 0.
#[test]
fn destination_alpha_exists_only_in_rgba6() {
    for (format, keeps) in [(0, true), (1, false)] {
        let mut gx = configured();
        let mut ram = vec![0; 1024];
        gx.bp[0x43] = format;
        gx.write_fifo(&triangle(), &mut ram).unwrap();
        let drawn = gx.frame()[8 * WIDTH + 8];
        assert_ne!(drawn, 0);
        gx.efb_poke(8 << 12 | 8 << 2, drawn);
        // Source factor zero, destination factor the destination's alpha, colour written.
        gx.bp[0x41] = 1 | 6 << 5 | 8;
        gx.write_fifo(&triangle(), &mut ram).unwrap();
        assert_eq!(gx.frame()[8 * WIDTH + 8], if keeps { drawn } else { 0 }, "format {format}");
    }
}

/// Linear orthographic fog with C at -2 fogs every depth fully: the pixel takes the fog's colour.
#[test]
fn fog_blends_towards_its_colour() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.bp[0xee] = 127 << 11;
    gx.bp[0xf1] = 1 << 19 | 128 << 11 | 1 << 20 | 2 << 21;
    gx.bp[0xf2] = 0x12_3456;
    gx.write_fifo(&triangle(), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x12_3456);
}

/// The early depth test (PE_CONTROL bit 6) writes depth before the texture stages, so a fragment
/// the alpha test then drops leaves it; the late one writes only fragments that pass.
#[test]
fn early_depth_is_written_before_the_alpha_test() {
    for (early, written) in [(64, true), (0, false)] {
        let mut gx = configured();
        let mut ram = vec![0; 1024];
        gx.bp[0x40] = 1 | 7 << 1 | 16;
        gx.bp[0x43] = early;
        gx.bp[0xf3] = 0;
        gx.write_fifo(&triangle(), &mut ram).unwrap();
        let depth = gx.efb_peek(0x40_0000 | 8 << 12 | 8 << 2);
        assert_eq!(depth != 0xff_ffff, written, "early {early}: depth {depth:#x}");
    }
}

/// Under GEN_MODE's zfreeze a triangle takes the depth plane of the last one drawn without it: a
/// nearer white triangle passes a less-than depth test by its own depth and fails by the frozen
/// one, which equals what is drawn.
#[test]
fn zfreeze_draws_with_the_last_depth_plane() {
    for (frozen, drawn) in [(false, true), (true, false)] {
        let mut gx = configured();
        let mut ram = vec![0; 1024];
        gx.bp[0x40] = 1 | 1 << 1 | 16;
        gx.write_fifo(&triangle(), &mut ram).unwrap();
        let before = gx.frame()[8 * WIDTH + 8];
        if frozen {
            gx.bp[0] |= 1 << 19;
        }
        let mut stream = vec![0x90, 0, 3];
        for position in [[-0.8f32, -0.8, -0.9], [0.8, -0.8, -0.9], [0.0, 0.8, -0.9]] {
            for value in position {
                stream.extend(value.to_bits().to_be_bytes());
            }
            stream.extend([255, 255, 255, 255]);
        }
        gx.write_fifo(&stream, &mut ram).unwrap();
        assert_eq!(gx.frame()[8 * WIDTH + 8] != before, drawn, "zfreeze {frozen}");
    }
}

/// GEN_MODE culls, whatever LINEPTWIDTH (whose bits 14 and 15 sit where GEN_MODE's do) holds.
#[test]
fn gen_mode_culls_and_linepointwidth_does_not() {
    for (gen_mode, line_point, drawn) in [(0, 3, true), (3, 0, false)] {
        let mut gx = configured();
        let mut ram = vec![0; 1024];
        gx.bp[0] |= gen_mode << 14;
        gx.bp[0x22] |= line_point << 14;
        gx.write_fifo(&triangle(), &mut ram).unwrap();
        assert_eq!(gx.frame()[8 * WIDTH + 8] != 0, drawn, "GEN_MODE cull {gen_mode}");
    }
}

/// A culled triangle leaves its depth plane too: a frozen triangle takes the culled one's nearer
/// plane and passes a less-than test against what is drawn.
#[test]
fn zfreeze_takes_the_depth_plane_of_a_culled_triangle() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.bp[0x40] = 1 | 1 << 1 | 16;
    gx.write_fifo(&triangle(), &mut ram).unwrap();
    let before = gx.frame()[8 * WIDTH + 8];
    let mut near = vec![0x90, 0, 3];
    for position in [[-0.8f32, -0.8, -0.9], [0.8, -0.8, -0.9], [0.0, 0.8, -0.9]] {
        for value in position {
            near.extend(value.to_bits().to_be_bytes());
        }
        near.extend([255, 255, 255, 255]);
    }
    gx.bp[0] |= 3 << 14;
    gx.write_fifo(&near, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], before, "the culled triangle draws nothing");
    gx.bp[0] = (gx.bp[0] & !(3 << 14)) | 1 << 19;
    let mut far = vec![0x90, 0, 3];
    for position in [[-0.8f32, -0.8, -0.5], [0.8, -0.8, -0.5], [0.0, 0.8, -0.5]] {
        for value in position {
            far.extend(value.to_bits().to_be_bytes());
        }
        far.extend([255, 255, 255, 255]);
    }
    gx.write_fifo(&far, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xffffff);
}

#[test]
fn depth_test_rejects_farther_triangle() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.bp[0x40] = 1 | 1 << 1 | 16;
    gx.write_fifo(&triangle(), &mut ram).unwrap();
    let before = gx.frame().to_vec();
    let mut stream = vec![0x90, 0, 3];
    for (position, color) in [
        ([-0.8f32, -0.8, -0.1], [255, 255, 255, 255]),
        ([0.8f32, -0.8, -0.1], [255, 255, 255, 255]),
        ([0f32, 0.8, -0.1], [255, 255, 255, 255]),
    ] {
        for value in position {
            stream.extend(value.to_bits().to_be_bytes());
        }
        stream.extend(color);
    }
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(gx.frame(), before);
}

/// Overlapping blended triangles over most of the EFB come out the same filled on one thread or
/// on four or eight, each filling its own rows: the picture, the alpha and the statistics.
#[test]
fn the_fill_threads_draw_what_one_thread_draws() {
    let draw = |threads: usize| {
        let mut gx = configured();
        gx.set_fill_threads(threads);
        let mut ram = vec![0; 1024];
        // A 640x528 viewport and scissor, depth tested, colour blended by the source's alpha.
        gx.xf[0x101a] = 300f32.to_bits();
        gx.xf[0x101b] = (-250f32).to_bits();
        gx.xf[0x101d] = (342.0f32 + 320.0).to_bits();
        gx.xf[0x101e] = (342.0f32 + 264.0).to_bits();
        gx.bp[0x20] = 342 | 342 << 12;
        gx.bp[0x21] = (342 + 527) | (342 + 639) << 12;
        gx.bp[0x40] = 1 | 3 << 1 | 16;
        gx.bp[0x41] = 1 | 5 << 5 | 4 << 8 | 8 | 16;
        let mut stream = vec![0x90, 0, 90];
        for index in 0..30u8 {
            let shift = f32::from(index) / 15.0 - 1.0;
            for (position, color) in [
                ([shift - 0.9, -0.9, -0.5], [255 - index * 8, index * 8, 40, 128]),
                ([shift + 0.9, -0.7, -0.4], [index * 8, 90, 255 - index * 8, 100]),
                ([shift * 0.5, 0.95, -0.6], [30, 255 - index * 8, index * 8, 200]),
            ] {
                for value in position {
                    stream.extend(value.to_bits().to_be_bytes());
                }
                stream.extend(color);
            }
        }
        gx.write_fifo(&stream, &mut ram).unwrap();
        gx
    };
    let one = draw(1);
    assert!(one.stats.pixels > 100_000, "the scene covers {} pixels", one.stats.pixels);
    let mut saved_one = Vec::new();
    one.save(&mut saved_one);
    for threads in [4, 8] {
        let parallel = draw(threads);
        assert_eq!(one.frame(), parallel.frame(), "{threads} fill threads");
        assert_eq!(one.stats, parallel.stats, "{threads} fill threads");
        let mut saved_parallel = Vec::new();
        parallel.save(&mut saved_parallel);
        assert!(saved_one == saved_parallel, "the saved EFBs differ with {threads} fill threads");
    }
}

#[test]
fn display_list_runs_its_commands_and_recursive_list_is_bounded() {
    let mut gx = Gx::default();
    let mut ram = vec![0; 1024];
    let list = cp(0x50, 0x1234);
    ram[0x100..0x100 + list.len()].copy_from_slice(&list);
    let mut command = vec![0x40];
    command.extend(0x100u32.to_be_bytes());
    command.extend((list.len() as u32).to_be_bytes());
    gx.write_fifo(&command, &mut ram).unwrap();
    assert_eq!(gx.cp[0x50], 0x1234);
    assert_eq!(gx.stats.display_lists, 1);
    let mut recursive = vec![0x40];
    recursive.extend(0x100u32.to_be_bytes());
    recursive.extend(9u32.to_be_bytes());
    ram[0x100..0x109].copy_from_slice(&recursive);
    assert_eq!(
        gx.write_fifo(&recursive, &mut ram),
        Err(GxError::DisplayListRecursion)
    );
}

#[test]
fn display_copy_writes_yuyv_then_clears_efb() {
    let mut gx = configured();
    let mut ram = vec![0; 4096];
    gx.write_fifo(&triangle(), &mut ram).unwrap();
    gx.bp[0x49] = 0;
    gx.bp[0x4a] = 15 | 15 << 10;
    gx.bp[0x4b] = 0x400 >> 5;
    gx.bp[0x4d] = 1;
    gx.bp[0x4f] = 0xff00;
    gx.bp[0x50] = 0;
    gx.bp[0x51] = 0xffffff;
    gx.write_fifo(&bp(0x52, 1 << 14 | 1 << 11), &mut ram)
        .unwrap();
    assert_eq!(&ram[0x400..0x404], &[16, 128, 16, 128]);
    assert!(ram[0x400..0x600].iter().any(|value| *value != 0));
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0);
    assert_eq!(gx.stats.copies, 1);
}

#[test]
fn bad_copy_range_and_unknown_opcode_are_explicit_errors() {
    let mut gx = Gx::default();
    let mut ram = vec![0; 64];
    gx.bp[0x4a] = 31;
    gx.bp[0x4b] = 1;
    gx.bp[0x4d] = 2;
    assert!(matches!(
        gx.write_fifo(&bp(0x52, 1 << 14), &mut ram),
        Err(GxError::Memory { .. })
    ));
    let mut gx = Gx::default();
    assert_eq!(
        gx.write_fifo(&[0x7f], &mut ram),
        Err(GxError::UnknownCommand(0x7f))
    );
}

#[test]
fn save_state_retains_partial_fifo_and_rendered_pixels() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    let stream = triangle();
    gx.write_fifo(&stream[..20], &mut ram).unwrap();
    let mut bytes = Vec::new();
    gx.save(&mut bytes);
    let mut resumed = Gx::default();
    resumed.load(&mut bytes.as_slice()).unwrap();
    assert_eq!(gx, resumed);
    gx.write_fifo(&stream[20..], &mut ram).unwrap();
    resumed.write_fifo(&stream[20..], &mut ram).unwrap();
    assert_eq!(gx, resumed);
    let before = resumed.clone();
    let mut bad = Vec::new();
    gx.save(&mut bad);
    bad.pop();
    assert!(resumed.load(&mut bad.as_slice()).is_err());
    assert_eq!(resumed, before);
}

fn textured(format: u32, width: u32, height: u32) -> Gx {
    let mut gx = configured();
    // One generated texture coordinate (a texture reads black without any).
    gx.bp[0] |= 1;
    gx.cp[0x60] = 1;
    gx.cp[0x70] |= 1 << 21 | 4 << 22;
    gx.bp[0x28] = 64;
    gx.bp[0x88] = (width - 1) | ((height - 1) << 10) | (format << 20);
    gx.bp[0x94] = 0x400 >> 5;
    // The setup unit scales the first two coordinates to the texture's size, as the SDK sets it
    // when a texture is loaded; samples are taken in texels.
    for coord in 0..2 {
        gx.bp[0x30 + coord * 2] = width - 1;
        gx.bp[0x31 + coord * 2] = height - 1;
    }
    gx.bp[0xc0] = 15 << 12 | 15 << 8 | 15 << 4 | 8 | 1 << 19;
    gx.bp[0xc1] = 7 << 13 | 7 << 10 | 7 << 7 | 4 << 4 | 1 << 19;
    gx
}

fn point(coord: [f32; 2]) -> Vec<u8> {
    let mut out = vec![0xb8, 0, 1];
    for value in [0.0f32, 0.0, -0.5] {
        out.extend(value.to_bits().to_be_bytes());
    }
    out.extend([255; 4]);
    for value in coord {
        out.extend(value.to_bits().to_be_bytes());
    }
    out
}

#[test]
fn tiled_direct_texture_formats_decode_known_texels() {
    let mut ram = vec![0; 4096];
    for (format, data, expected) in [
        (0, vec![0xa0], 0xaaaaaa),
        (1, vec![0x76], 0x767676),
        (2, vec![0xf9], 0x999999),
        (3, vec![255, 0x64], 0x646464),
        (4, vec![0xf8, 0], 0xff0000),
        (5, vec![0xfc, 0], 0xff0000),
    ] {
        ram[0x400..0x440].fill(0);
        ram[0x400..0x400 + data.len()].copy_from_slice(&data);
        let mut gx = textured(format, 8, 8);
        gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
        assert_eq!(gx.frame()[8 * WIDTH + 8], expected, "format {format}");
    }
    let mut gx = textured(6, 4, 4);
    ram[0x400..0x440].fill(0);
    ram[0x400] = 255;
    ram[0x401] = 0x12;
    ram[0x420] = 0x34;
    ram[0x421] = 0x56;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x123456);
}

#[test]
fn texture_addressing_steps_between_tiles_and_wraps_negative_coordinates() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x420].fill(0x11);
    ram[0x420..0x440].fill(0xbb);
    let mut gx = textured(0, 16, 8);
    gx.bp[0x80] = 1;
    gx.write_fifo(&point([0.5, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xbbbbbb);
    gx.write_fifo(&point([-0.1, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xbbbbbb);
}

/// Between two texels the filter weighs each channel on its own: blue and alpha that differ
/// between the texels add nothing to red and green, which are 0 in both.
#[test]
fn the_bilinear_filter_keeps_the_channels_apart() {
    let mut ram = vec![0; 4096];
    // RGBA8 in its two halves of a tile: alpha and red, then green and blue.
    ram[0x400] = 255;
    ram[0x421] = 255;
    let mut gx = textured(6, 4, 4);
    gx.bp[0x80] = 16;
    // 0.75 of a texel along s and half a texel along t: columns 0 and 1 weigh 3/4 and 1/4, row 0
    // alone.
    gx.write_fifo(&point([0.1875, 0.125]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x0000bf);
}

/// An indirect stage reads its map (an I8 texture of 0x80s) and the stage's offset matrix turns
/// the sample into 8 texels along s: the point samples the atlas's right half instead of its left.
#[test]
fn indirect_offsets_move_the_regular_coordinate_in_texels() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x420].fill(0x11);
    ram[0x420..0x440].fill(0xbb);
    ram[0x800..0x820].fill(0x80);
    let mut gx = textured(1, 16, 4);
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x111111);
    // One indirect stage on texture map 1 and coordinate 0, the coordinate scaled to 16x4 texels.
    gx.bp[0] |= 1 | 1 << 16;
    gx.bp[0x27] = 1;
    gx.bp[0x30] = 15;
    gx.bp[0x31] = 3;
    gx.bp[0x89] = 7 | 3 << 10 | 1 << 20;
    gx.bp[0x95] = 0x800 >> 5;
    // Matrix 0: 0.5 in its first element and scale 14, so 128 * 0.5 becomes 8 texels (1024 in S17.7).
    gx.bp[0x06] = 512 | 2 << 22;
    gx.bp[0x07] = 3 << 22;
    gx.bp[0x08] = 0;
    gx.bp[0x10] = 1 << 9;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xbbbbbb);
    // Wrapping the regular coordinate to nothing, without a matrix, samples texel 0 wherever the
    // point is (texel 12 otherwise).
    gx.bp[0x10] = 6 << 13;
    gx.write_fifo(&point([0.75, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x111111);
}

/// An emboss texgen shifts an earlier coordinate by the direction to its light along the binormals
/// the normal matrix turns: a light to the right and a normal matrix halving x move s by 0.5.
#[test]
fn emboss_shifts_a_coordinate_towards_its_light() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x420].fill(0x11);
    ram[0x420..0x440].fill(0xbb);
    let mut gx = textured(1, 16, 4);
    // Texgen 0 passes texture coordinate 0 through matrix 0; texgen 1 embosses it with light 0.
    gx.xf[0x103f] = 2;
    gx.bp[0] = (gx.bp[0] & !15) | 2;
    gx.xf[0x1040] = 5 << 7;
    gx.xf[0x1041] = 1 << 4;
    for (index, value) in [(0x60a, 10.0f32), (0x60b, 0.0), (0x60c, -0.5), (0x400, 0.5), (0x404, 1.0), (0x408, 1.0)] {
        gx.xf[index] = value.to_bits();
    }
    gx.bp[0x28] = 64 | 1 << 3;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xbbbbbb);
    // Texgen 0 itself samples the left half.
    gx.bp[0x28] = 64;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x111111);
}

/// A texture's mipmap levels follow each other in memory: with its LOD held at 1.0 (TX_SETMODE1's
/// limits) and point mipmapping, an I8 16x16 texture reads its 8x8 level 1 after level 0's 256
/// bytes.
#[test]
fn the_level_of_detail_picks_a_mipmap_level() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x500].fill(0x11);
    ram[0x500..0x540].fill(0xbb);
    let mut gx = textured(1, 16, 16);
    gx.bp[0x80] = 1 << 5;
    gx.bp[0x84] = 16 | 16 << 8;
    gx.write_fifo(&point([0.5, 0.5]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xbbbbbb);
    gx.bp[0x84] = 0;
    gx.write_fifo(&point([0.5, 0.5]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x111111);
}

/// A Z texture replaces the depth with its bias plus the texture's alpha (U8): an I8 texel of 0x40
/// on a bias of 0x1000 writes depth 0x1040.
#[test]
fn a_z_texture_replaces_the_depth() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x420].fill(0x40);
    let mut gx = textured(1, 8, 4);
    gx.bp[0x40] = 1 | 7 << 1 | 16;
    gx.bp[0xf4] = 0x1000;
    gx.bp[0xf5] = 2 << 2;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.efb_peek(0x40_0000 | 8 << 12 | 8 << 2), 0x1040);
}

/// A colour texgen takes the lit colour's red and green as s and t: a white vertex samples the
/// texture's right edge, where its own coordinate (0, 0) samples the left.
#[test]
fn a_colour_texgen_takes_red_and_green() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x420].fill(0x11);
    ram[0x420..0x440].fill(0xbb);
    let mut gx = textured(1, 16, 4);
    gx.xf[0x103f] = 1;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x111111);
    gx.xf[0x1040] = 2 << 4;
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xbbbbbb);
}

#[test]
fn palette_upload_and_ci_texture_read_the_loaded_tlut() {
    let mut ram = vec![0; 4096];
    ram[0x800..0x802].copy_from_slice(&[0xf8, 0]);
    for format in [8, 9, 10] {
        let mut gx = textured(format, 8, 8);
        gx.bp[0x98] = 1 << 10;
        gx.write_fifo(&bp(0x64, 0x800 >> 5), &mut ram).unwrap();
        gx.write_fifo(&bp(0x65, 1 << 10), &mut ram).unwrap();
        gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
        assert_eq!(gx.frame()[8 * WIDTH + 8], 0xff0000);
    }
}

#[test]
fn cmpr_endpoint_and_selector_decode_to_rgb565_colors() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x408].copy_from_slice(&[0xf8, 0, 0, 0x1f, 0x1b, 0, 0, 0]);
    let mut gx = textured(14, 8, 8);
    gx.write_fifo(&point([0.0, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xff0000);
    gx.write_fifo(&point([0.125, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x0000ff);
    // The third colour blends 5/8 of the first and 3/8 of the second, as the hardware does.
    gx.write_fifo(&point([0.25, 0.0]), &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x9f005f);
}

#[test]
fn tev_modulation_combines_texture_and_vertex_color() {
    let mut ram = vec![0; 4096];
    ram[0x400..0x420].fill(128);
    let mut gx = textured(1, 8, 4);
    gx.bp[0xc0] = 15 << 12 | 8 << 8 | 10 << 4 | 15 | 1 << 19;
    let mut data = point([0.0, 0.0]);
    data[15..19].copy_from_slice(&[255, 128, 0, 255]);
    gx.write_fifo(&data, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x804100);
}

fn colored_point(colors: &[[u8; 4]], normal: Option<[f32; 3]>) -> Vec<u8> {
    let mut out = vec![0xb8, 0, 1];
    for value in [0.0f32, 0.0, -0.5] {
        out.extend(value.to_bits().to_be_bytes());
    }
    if let Some(normal) = normal {
        for value in normal {
            out.extend(value.to_bits().to_be_bytes());
        }
    }
    for color in colors {
        out.extend(color);
    }
    out
}

fn color_channels(gx: &mut Gx, count: u32) {
    gx.xf[0x1009] = count;
    gx.bp[0] = (gx.bp[0] & !0x70) | (count << 4);
}

#[test]
fn xf_zero_color_channels_zeroes_tev_raster_even_with_vertex_color() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    let stream = colored_point(&[[21, 101, 203, 255]], None);
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x1565cb);
    let first = gx.stats.pixels;
    color_channels(&mut gx, 0);
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0);
    assert_eq!(gx.stats.pixels, 2 * first, "disabled raster still writes black fragments");
}

/// A point is a square of its size (sixths of a pixel) around it: 36 covers 6x6 pixels.
#[test]
fn points_are_squares_of_their_size() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.bp[0x22] = 36 << 8;
    gx.write_fifo(&colored_point(&[[21, 101, 203, 255]], None), &mut ram).unwrap();
    for (x, y, drawn) in [(8, 8, true), (10, 10, true), (6, 5, true), (12, 8, false), (8, 12, false)] {
        assert_eq!(gx.frame()[y * WIDTH + x] != 0, drawn, "pixel {x},{y}");
    }
}

#[test]
fn sole_color1_attribute_feeds_lighting_channel_zero() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.cp[0x50] = 1 << 9 | 1 << 15; // Position + COLOR1; COLOR0 is absent.
    gx.cp[0x70] = 1 | 4 << 1 | 5 << 18; // XYZ f32, COLOR1 RGBA8.
    gx.write_fifo(&colored_point(&[[17, 34, 51, 255]], None), &mut ram)
        .unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x112233);
}

#[test]
fn second_raster_channel_requires_two_enabled_channels_and_keeps_its_color() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.cp[0x50] |= 1 << 15;
    gx.cp[0x70] |= 5 << 18;
    gx.xf[0x100f] = 1;
    gx.xf[0x1011] = 1;
    gx.bp[0x28] = 1 << 7; // Raster channel 1.
    let stream = colored_point(&[[230, 17, 33, 255], [13, 181, 61, 255]], None);
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(
        gx.frame()[8 * WIDTH + 8],
        0,
        "one XF channel disables raster 1"
    );
    color_channels(&mut gx, 2);
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x0db53d);
    gx.bp[0x28] = 0;
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0xe61121);
}

#[test]
fn ambient_and_directional_lighting_transform_and_normalize_the_normal() {
    let mut gx = configured();
    let mut ram = vec![0; 1024];
    gx.cp[0x50] |= 1 << 11; // Direct normal attribute.
    gx.cp[0x70] |= 4 << 10; // f32 normal.
    // Rotate normal +X to +Z. A length-four input must be normalized after
    // transformation; using the raw normal or its length gives another color.
    for index in [0x402, 0x404, 0x406] {
        gx.xf[index] = 1f32.to_bits();
    }
    gx.xf[0x100a] = 0x1020_30ff;
    gx.xf[0x100c] = 0xffff_ffff;
    gx.xf[0x100e] = 2; // Register material/ambient, lighting enabled, no lights.
    let stream = colored_point(&[[255; 4]], Some([4.0, 0.0, 0.0]));
    gx.write_fifo(&stream, &mut ram).unwrap();
    // XF's integer material product maps ambient 16/32/48 to 15/31/47.
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x0f1f2f);
    gx.xf[0x603] = 0x4020_1000; // Light 0: RGB 64/32/16.
    gx.xf[0x60c] = 1000f32.to_bits(); // Light position on eye-space +Z.
    gx.xf[0x100e] = 2 | 1 << 2 | 2 << 7 | 2 << 9; // Light0, clamp diffuse, directional.
    gx.write_fifo(&stream, &mut ram).unwrap();
    assert_eq!(gx.frame()[8 * WIDTH + 8], 0x4f3f3f);
    gx.write_fifo(
        &colored_point(&[[255; 4]], Some([-4.0, 0.0, 0.0])),
        &mut ram,
    )
    .unwrap();
    assert_eq!(
        gx.frame()[8 * WIDTH + 8],
        0x0f1f2f,
        "back-facing normal receives ambient only"
    );
}

#[test]
fn texture_copies_encode_the_efb_in_tiles() {
    // Fill a 4x4 EFB corner with one colour through a clearing copy, then
    // copy it to textures: RGBA8 (AR then GB planes), RGB565, and I8 from
    // luma; and half scale averages 2x2 texels.
    let mut gx = Gx::default();
    let mut ram = vec![0; 4096];
    gx.bp[0x49] = 0;
    gx.bp[0x4a] = 3 | 3 << 10;
    gx.bp[0x4b] = 0x800 >> 5;
    gx.bp[0x4d] = 2;
    gx.bp[0x4f] = 0x7f00 | 0x40; // alpha 0x7f, red 0x40
    gx.bp[0x50] = 0x80c0; // green 0x80, blue 0xc0
    gx.write_fifo(&bp(0x52, 1 << 14 | 1 << 11), &mut ram).unwrap();
    // RGBA8 is copy format 6 (raw 12); the EFB is RGB8, so alpha reads 255.
    gx.write_fifo(&bp(0x52, 12 << 3), &mut ram).unwrap();
    assert_eq!(&ram[0x800..0x804], &[0xff, 0x40, 0xff, 0x40]);
    assert_eq!(&ram[0x820..0x824], &[0x80, 0xc0, 0x80, 0xc0]);
    // RGB565 is format 4 (raw 8).
    gx.write_fifo(&bp(0x52, 8 << 3), &mut ram).unwrap();
    let value = (0x40u16 >> 3) << 11 | (0x80 >> 2) << 5 | 0xc0 >> 3;
    assert_eq!(&ram[0x800..0x802], &value.to_be_bytes());
    // I8 (raw 2) with the intensity flag: (4096 + 66 r + 129 g + 25 b) >> 8.
    gx.write_fifo(&bp(0x52, 2 << 3 | 1 << 15), &mut ram).unwrap();
    let luma = ((4096 + 66 * 0x40 + 129 * 0x80 + 25 * 0xc0) >> 8) as u8;
    assert_eq!(&ram[0x800..0x804], &[luma; 4]);
    // Half scale: a 4x4 source becomes a 2x2 texture, still one block.
    gx.write_fifo(&bp(0x52, 12 << 3 | 1 << 9), &mut ram).unwrap();
    assert_eq!(&ram[0x800..0x802], &[0xff, 0x40]);
    assert_eq!(gx.stats.copies, 5);
}

#[test]
fn snapshots_capture_gpu_color_and_depth_on_both_rendering_paths() {
    use gamecube::gx::{Draw, EfbRect, Renderer};

    #[derive(Default)]
    struct Pixel(u32, u8, u32);
    impl Renderer for Pixel {
        fn framebuffer_fetch(&self) -> bool { false }
        fn draw(&mut self, _: &Draw<'_>) { panic!("logic draw needs the software fill"); }
        fn clear(&mut self, _: EfbRect, color: u32, alpha: u8, depth: u32) {
            *self = Self(color, alpha, depth);
        }
        fn read_efb(&mut self, _: EfbRect, pixels: &mut [u32], alpha: &mut [u8], depth: Option<&mut [u32]>) {
            pixels[0] = self.0;
            alpha[0] = self.1;
            if let Some(z) = depth { z[0] = self.2; }
        }
        fn write_efb(&mut self, pixels: &[u32], alpha: &[u8], depth: &[u32]) {
            *self = Self(pixels[0], alpha[0], depth[0]);
        }
        fn peek(&mut self, _: usize, _: usize, _: bool) -> u32 { unreachable!() }
        fn poke(&mut self, _: usize, _: usize, _: bool, _: u32) { unreachable!() }
    }

    for threaded in [false, true] {
        let mut ram = vec![0; 4096];
        let mut gx = configured();
        gx.bp[0x4a] = 15 | 15 << 10;
        gx.bp[0x4b] = 0x400 >> 5;
        gx.bp[0x4d] = 1;
        gx.bp[0x4f] = 0xff12;
        gx.bp[0x50] = 0x3456;
        gx.bp[0x51] = 0xabcdef;
        if threaded {
            assert!(gx.set_renderer_thread(Box::new(|| Some(Box::<Pixel>::default()))));
        } else {
            gx.set_renderer(Some(Box::<Pixel>::default()));
        }
        gx.write_fifo(&bp(0x52, 1 << 14 | 1 << 11), &mut ram).unwrap();
        let mut data = Vec::new();
        gx.save(&mut data);
        let mut restored = Gx::default();
        restored.load(&mut data.as_slice()).unwrap();
        assert_eq!(restored.efb_peek(0), 0xff12_3456);
        assert_eq!(restored.efb_peek(0x40_0000), 0xabcdef);

        // XOR needs the destination. A renderer without framebuffer fetch hands
        // this back to the CPU, with the original colour still present.
        let xor = bp(0x41, 6 << 12 | 2 | 8);
        for target in [&mut gx, &mut restored] {
            target.write_fifo(&xor, &mut ram).unwrap();
            target.write_fifo(&triangle(), &mut ram).unwrap();
        }
        let center = 8 << 12 | 8 << 2;
        assert_ne!(restored.efb_peek(center), 0xff00_0000);
        assert_eq!(gx.efb_peek(center), restored.efb_peek(center));
    }
}
