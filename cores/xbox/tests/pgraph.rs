use xbox::memory::Memory;
use xbox::nv2a::{Method, ObjectBinding, PRAMIN_BASE};
use xbox::pgraph::{
    COLOR_ARGB8888, COLOR_RGB565, Effect, Error, Pgraph, ZETA_Z16, ZETA_Z24S8, method,
};

const GRAPHICS: u32 = 0x300;
const COLOR_DMA: u32 = 0x400;
const ZETA_DMA: u32 = 0x410;
const COLOR: u32 = 0x2000;
const ZETA: u32 = 0x4000;
const COLOR_OFFSET: u32 = 0x40;
const ZETA_OFFSET: u32 = 0x20;

fn command(method: u16, parameter: u32) -> Method {
    Method {
        channel: 0,
        subchannel: 0,
        method,
        parameter,
        object: Some(ObjectBinding {
            handle: 0xa097,
            instance: GRAPHICS,
            class: 0x97,
            context: [0x97, 0, 0, 0],
        }),
        resolved_parameter: if method == 0 { Some(GRAPHICS) } else { None },
    }
}

fn issue(graph: &mut Pgraph, memory: &mut Memory, method: u16, value: u32) -> Effect {
    graph.execute(&command(method, value), memory).unwrap()
}

fn dma(memory: &mut Memory, instance: u32, base: u32, limit: u32) {
    for (offset, value) in [(0, 0xb03d), (4, limit), (8, base | 3)] {
        memory
            .write32(PRAMIN_BASE + instance + offset, value)
            .unwrap();
    }
}

fn setup(color_format: u32, zeta_format: u32) -> (Pgraph, Memory) {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    for base in [COLOR, ZETA] {
        memory.map_zeroed(0x80000000 + base, 4096).unwrap();
        memory
            .write_bytes(0x80000000 + base, &[0xaa; 4096])
            .unwrap();
    }
    dma(&mut memory, COLOR_DMA, COLOR, 4095);
    dma(&mut memory, ZETA_DMA, ZETA, 4095);
    let mut graph = Pgraph::new();
    assert_eq!(
        issue(&mut graph, &mut memory, method::SET_OBJECT, 0xa097),
        Effect::ObjectBound
    );
    for (method, instance) in [(method::DMA_COLOR, COLOR_DMA), (method::DMA_ZETA, ZETA_DMA)] {
        let mut cmd = command(method, 0xa000 + instance);
        cmd.resolved_parameter = Some(instance);
        assert_eq!(
            graph.execute(&cmd, &mut memory).unwrap(),
            Effect::StateChanged
        );
    }
    for (method, value) in [
        (method::CLIP_HORIZONTAL, 4 << 16),
        (method::CLIP_VERTICAL, 3 << 16),
        (
            method::SURFACE_FORMAT,
            0x100 | color_format | (zeta_format << 4),
        ),
        (method::SURFACE_PITCH, (24 << 16) | 24),
        (method::COLOR_OFFSET, COLOR_OFFSET),
        (method::ZETA_OFFSET, ZETA_OFFSET),
        (method::CLEAR_RECT_HORIZONTAL, 3 << 16),
        (method::CLEAR_RECT_VERTICAL, 2 << 16),
    ] {
        issue(&mut graph, &mut memory, method, value);
    }
    (graph, memory)
}

fn one_pixel(graph: &mut Pgraph, memory: &mut Memory) {
    issue(graph, memory, method::CLEAR_RECT_HORIZONTAL, 0);
    issue(graph, memory, method::CLEAR_RECT_VERTICAL, 0);
}

#[test]
fn argb_clear_has_inclusive_rectangle_and_preserves_pitch_padding() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x12345678,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_HORIZONTAL,
        (2 << 16) | 1,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_VERTICAL,
        (1 << 16) | 1,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0),
        Effect::Clear {
            color_pixels: 2,
            zeta_pixels: 0
        }
    );
    let row = COLOR + COLOR_OFFSET + 24;
    assert_eq!(memory.read_physical32(row), Ok(0xaaaaaaaa));
    assert_eq!(memory.read_physical32(row + 4), Ok(0x12345678));
    assert_eq!(memory.read32(0x80000000 + row + 8), Ok(0x12345678));
    assert_eq!(memory.read_physical32(row + 12), Ok(0xaaaaaaaa));
    assert_eq!(memory.read_physical32(row + 16), Ok(0xaaaaaaaa));
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xaaaaaaaa));
    assert_eq!(memory.nv2a().unwrap().scanout_start(), 0);
}

#[test]
fn argb_channel_mask_preserves_unrequested_alpha_and_green_bits() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    one_pixel(&mut graph, &mut memory);
    memory
        .write32(0x80000000 + COLOR + COLOR_OFFSET, 0xa1b2c3d4)
        .unwrap();
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x10203040,
    );
    issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0x50); // R and B only.
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xa120c340));
}

#[test]
fn rgb565_clear_uses_packed_low_halfword_and_preserves_neighbor_pixel() {
    let (mut graph, mut memory) = setup(COLOR_RGB565, ZETA_Z16);
    one_pixel(&mut graph, &mut memory);
    memory
        .write32(0x80000000 + COLOR + COLOR_OFFSET, 0x07e007e0)
        .unwrap();
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0xabcdf800,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0x10),
        Effect::Clear {
            color_pixels: 1,
            zeta_pixels: 0
        }
    );
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0x07e0ffe0));
    // RGB565 has no alpha storage; an alpha-only clear touches no pixels.
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0x80),
        Effect::Clear {
            color_pixels: 0,
            zeta_pixels: 0
        }
    );
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0x07e0ffe0));
}

#[test]
fn z24s8_depth_and_stencil_masks_preserve_the_other_component() {
    for (mask, expected) in [(1, 0xaabbcc44), (2, 0x112233dd), (3, 0xaabbccdd)] {
        let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
        one_pixel(&mut graph, &mut memory);
        memory
            .write32(0x80000000 + ZETA + ZETA_OFFSET, 0x11223344)
            .unwrap();
        issue(
            &mut graph,
            &mut memory,
            method::ZSTENCIL_CLEAR_VALUE,
            0xaabbccdd,
        );
        assert_eq!(
            issue(&mut graph, &mut memory, method::CLEAR_SURFACE, mask),
            Effect::Clear {
                color_pixels: 0,
                zeta_pixels: 1
            }
        );
        assert_eq!(memory.read_physical32(ZETA + ZETA_OFFSET), Ok(expected));
    }
}

#[test]
fn z16_clear_preserves_neighbor_depth_and_has_no_stencil_component() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z16);
    one_pixel(&mut graph, &mut memory);
    memory
        .write32(0x80000000 + ZETA + ZETA_OFFSET, 0x11223344)
        .unwrap();
    issue(
        &mut graph,
        &mut memory,
        method::ZSTENCIL_CLEAR_VALUE,
        0x1234abcd,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 1),
        Effect::Clear {
            color_pixels: 0,
            zeta_pixels: 1
        }
    );
    assert_eq!(memory.read_physical32(ZETA + ZETA_OFFSET), Ok(0x1122abcd));
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 2),
        Effect::Clear {
            color_pixels: 0,
            zeta_pixels: 0
        }
    );
    assert_eq!(memory.read_physical32(ZETA + ZETA_OFFSET), Ok(0x1122abcd));
}

#[test]
fn color_and_zeta_are_both_preflighted_before_either_is_modified() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    one_pixel(&mut graph, &mut memory);
    dma(&mut memory, ZETA_DMA, 0x6000, 4095); // Entirely unmapped physical page.
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x12345678,
    );
    assert!(matches!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf3), &mut memory),
        Err(Error::Memory(_))
    ));
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xaaaaaaaa));
    assert_eq!(memory.read_physical32(ZETA + ZETA_OFFSET), Ok(0xaaaaaaaa));
}

#[test]
fn pitched_clear_crosses_page_edges_only_after_preflighting_the_whole_row() {
    for (format, bpp, value) in [
        (COLOR_ARGB8888, 4, 0x1234_5678),
        (COLOR_RGB565, 2, 0x5678_5678),
    ] {
        let (mut graph, mut memory) = setup(format, ZETA_Z24S8);
        dma(&mut memory, COLOR_DMA, COLOR, 8191);
        for (reg, setting) in [
            (method::CLIP_HORIZONTAL, 4 << 16),
            (method::CLIP_VERTICAL, 1 << 16),
            (method::COLOR_OFFSET, 4096 - bpp),
            (method::COLOR_CLEAR_VALUE, 0x1234_5678),
        ] {
            issue(&mut graph, &mut memory, reg, setting);
        }
        assert!(matches!(
            graph.execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory),
            Err(Error::Memory(_))
        ));
        assert_eq!(memory.read_physical32(COLOR + 4092), Ok(0xaaaa_aaaa));
        memory.map_zeroed(0x8000_0000 + COLOR + 4096, 4096).unwrap();
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0);
        let first = if bpp == 2 { 0x5678_aaaa } else { value };
        assert_eq!(memory.read_physical32(COLOR + 4092), Ok(first));
        assert_eq!(memory.read_physical32(COLOR + 4096), Ok(value));
        assert_eq!(memory.read_physical32(COLOR + 4096 + 3 * bpp), Ok(0));
    }
}

#[test]
fn a_late_unmapped_clear_row_does_not_partially_clear_earlier_rows() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    dma(&mut memory, COLOR_DMA, COLOR, 8191);
    for (method, value) in [
        (method::CLIP_HORIZONTAL, 2 << 16),
        (method::CLIP_VERTICAL, 2 << 16),
        (method::SURFACE_PITCH, (24 << 16) | 4096),
        (method::COLOR_OFFSET, 0),
        (method::CLEAR_RECT_HORIZONTAL, 1 << 16),
        (method::CLEAR_RECT_VERTICAL, 1 << 16),
        (method::COLOR_CLEAR_VALUE, 0x12345678),
    ] {
        issue(&mut graph, &mut memory, method, value);
    }
    assert!(matches!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory),
        Err(Error::Memory(_))
    ));
    assert_eq!(memory.read_physical32(COLOR), Ok(0xaaaaaaaa));
    assert_eq!(memory.read_physical32(COLOR + 4), Ok(0xaaaaaaaa));
}

#[test]
fn dma_limits_targets_alignment_and_pitch_fail_before_any_write() {
    for scenario in 0..4 {
        let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
        match scenario {
            0 => dma(&mut memory, COLOR_DMA, COLOR, 8),
            1 => {
                memory.write32(PRAMIN_BASE + COLOR_DMA, 0xb002).unwrap();
            } // Read-only DMA.
            2 => {
                issue(&mut graph, &mut memory, method::COLOR_OFFSET, 1);
            }
            3 => {
                issue(
                    &mut graph,
                    &mut memory,
                    method::SURFACE_PITCH,
                    (24 << 16) | 3,
                );
            }
            _ => unreachable!(),
        }
        assert!(
            graph
                .execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory)
                .is_err()
        );
        assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xaaaaaaaa));
    }
}

#[test]
fn clip_dimensions_bound_the_inclusive_clear_rectangle() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x12345678,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_HORIZONTAL,
        (15 << 16) | 3,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_VERTICAL,
        15 << 16,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0),
        Effect::Clear {
            color_pixels: 3,
            zeta_pixels: 0
        }
    );
    for row in 0..3 {
        assert_eq!(
            memory.read_physical32(COLOR + COLOR_OFFSET + row * 24 + 12),
            Ok(0x12345678)
        );
    }
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_HORIZONTAL,
        (15 << 16) | 10,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0),
        Effect::Clear {
            color_pixels: 0,
            zeta_pixels: 0
        }
    );
}

#[test]
fn unsupported_layout_multisampling_and_clip_origins_are_not_fake_clears() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    assert_eq!(
        graph.execute(&command(method::SURFACE_FORMAT, 0x328), &mut memory),
        Err(Error::UnsupportedLayout { layout: 3 })
    );
    // A swizzled surface names its size: 0x228 has none.
    assert!(matches!(
        graph.execute(&command(method::SURFACE_FORMAT, 0x228), &mut memory),
        Err(Error::InvalidGeometry(_))
    ));
    assert!(matches!(
        graph.execute(&command(method::SURFACE_FORMAT, 0x0c02_0228), &mut memory),
        Err(Error::InvalidGeometry(_))
    ));
    assert_eq!(
        graph.execute(&command(method::SURFACE_FORMAT, 0x1128), &mut memory),
        Err(Error::UnsupportedAntiAliasing { mode: 1 })
    );
    assert!(matches!(
        graph.execute(&command(method::SURFACE_FORMAT, 0x124), &mut memory),
        Err(Error::UnsupportedFormat { .. })
    ));
    issue(
        &mut graph,
        &mut memory,
        method::CLIP_HORIZONTAL,
        (4 << 16) | 1,
    );
    assert_eq!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory),
        Err(Error::UnsupportedClipOrigin { x: 1, y: 0 })
    );
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xaaaaaaaa));
}

#[test]
fn draws_flips_reports_and_invalid_clear_masks_remain_explicit_errors() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    // Texture and shader state latch (0x1b00, 0x1e70); acting methods stop.
    for method in [0x1b00, 0x1e70] {
        assert_eq!(
            graph.execute(&command(method, 0), &mut memory),
            Ok(Effect::StateChanged)
        );
    }
    for method in [0x17fc, 0x1818, 0x1810, 0x17d0] {
        assert_eq!(
            graph.execute(&command(method, 0), &mut memory),
            Err(Error::UnsupportedMethod { method })
        );
    }
    assert_eq!(
        graph.execute(&command(method::CLEAR_SURFACE, 4), &mut memory),
        Err(Error::UnsupportedClearMask { mask: 4 })
    );
    assert_eq!(memory.nv2a().unwrap().scanout_start(), 0);
}

#[test]
fn channel_and_object_state_are_independent_and_rebinding_preserves_state() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    one_pixel(&mut graph, &mut memory);
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x12345678,
    );
    for (channel, instance, handle) in [(1, GRAPHICS, 0xa097), (0, 0x500, 0xb097)] {
        let mut bind = command(method::SET_OBJECT, handle);
        bind.channel = channel;
        bind.object.as_mut().unwrap().instance = instance;
        bind.object.as_mut().unwrap().handle = handle;
        bind.resolved_parameter = Some(instance);
        graph.execute(&bind, &mut memory).unwrap();
        bind.method = method::CLEAR_SURFACE;
        bind.parameter = 0xf0;
        assert_eq!(
            graph.execute(&bind, &mut memory),
            Err(Error::MissingState("surface format"))
        );
    }
    issue(&mut graph, &mut memory, method::SET_OBJECT, 0xa097);
    issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0);
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0x12345678));
}

#[test]
fn unresolved_dma_parameter_is_not_mistaken_for_an_instance_address() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    assert_eq!(
        graph.execute(&command(method::DMA_COLOR, COLOR_DMA), &mut memory),
        Err(Error::InvalidBinding("unresolved DMA object handle"))
    );
    // A failed binding update preserves the valid earlier DMA context.
    one_pixel(&mut graph, &mut memory);
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0),
        Effect::Clear {
            color_pixels: 1,
            zeta_pixels: 0
        }
    );
}

#[test]
fn overlapping_color_and_depth_surfaces_fail_without_order_dependent_writes() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    dma(&mut memory, ZETA_DMA, COLOR, 4095);
    issue(&mut graph, &mut memory, method::ZETA_OFFSET, COLOR_OFFSET);
    assert_eq!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf3), &mut memory),
        Err(Error::OverlappingSurfaces)
    );
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xaaaaaaaa));
}

#[test]
fn reversed_and_excessive_rectangles_cannot_create_unbounded_work() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    issue(&mut graph, &mut memory, method::CLEAR_RECT_HORIZONTAL, 1);
    assert!(matches!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory),
        Err(Error::InvalidGeometry(_))
    ));
    issue(&mut graph, &mut memory, method::CLIP_HORIZONTAL, 4096 << 16);
    issue(&mut graph, &mut memory, method::CLIP_VERTICAL, 4096 << 16);
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_HORIZONTAL,
        4095 << 16,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_VERTICAL,
        4095 << 16,
    );
    assert_eq!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory),
        Err(Error::LimitExceeded)
    );
    assert_eq!(memory.read_physical32(COLOR + COLOR_OFFSET), Ok(0xaaaaaaaa));
}

/// The offset, in pixels, of (x, y) in an 8 by 4 swizzled surface: x and y
/// bits alternate from the lowest, x first, and x's third bit follows.
fn swizzled_8x4(x: u32, y: u32) -> u32 {
    (x & 1) | (y & 1) << 1 | (x >> 1 & 1) << 2 | (y >> 1 & 1) << 3 | (x >> 2 & 1) << 4
}

#[test]
fn swizzled_surfaces_clear_in_morton_order_not_by_pitch() {
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    // An 8 by 4 swizzled surface (log2 3 and 2); the clip is 4 by 3 pixels, so
    // the clear rectangle covers 4 by 3 of its 32 pixels. The pitch register
    // (24 bytes here) means nothing for it.
    issue(
        &mut graph,
        &mut memory,
        method::SURFACE_FORMAT,
        0x200 | COLOR_ARGB8888 | (ZETA_Z24S8 << 4) | (3 << 16) | (2 << 24),
    );
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x12345678,
    );
    issue(
        &mut graph,
        &mut memory,
        method::ZSTENCIL_CLEAR_VALUE,
        0xaabbccdd,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf3),
        Effect::Clear {
            color_pixels: 12,
            zeta_pixels: 12
        }
    );
    for (base, offset, value) in [
        (COLOR, COLOR_OFFSET, 0x12345678),
        (ZETA, ZETA_OFFSET, 0xaabbccdd),
    ] {
        let cleared: Vec<u32> = (0..3)
            .flat_map(|y| (0..4).map(move |x| swizzled_8x4(x, y)))
            .collect();
        for pixel in 0..32 {
            let expected = if cleared.contains(&pixel) {
                value
            } else {
                0xaaaaaaaa
            };
            assert_eq!(
                memory.read_physical32(base + offset + pixel * 4),
                Ok(expected),
                "pixel offset {pixel}"
            );
        }
        // Nothing past the surface's 128 bytes.
        assert_eq!(memory.read_physical32(base + offset + 128), Ok(0xaaaaaaaa));
    }
    // A clip wider than the surface is refused before anything is written.
    issue(&mut graph, &mut memory, method::CLIP_HORIZONTAL, 9 << 16);
    assert!(matches!(
        graph.execute(&command(method::CLEAR_SURFACE, 0xf0), &mut memory),
        Err(Error::InvalidGeometry(_))
    ));
}

#[test]
fn a_non_square_swizzled_surface_puts_the_longer_sides_bits_last() {
    // 2 by 8 pixels (log2 1 and 3): x and y alternate for one bit each, then
    // the two remaining y bits follow at the top: (x, y) -> x | (y & 1) << 1 | (y >> 1) << 2.
    let (mut graph, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    issue(
        &mut graph,
        &mut memory,
        method::SURFACE_FORMAT,
        0x200 | COLOR_ARGB8888 | (1 << 16) | (3 << 24),
    );
    issue(&mut graph, &mut memory, method::CLIP_HORIZONTAL, 2 << 16);
    issue(&mut graph, &mut memory, method::CLIP_VERTICAL, 8 << 16);
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_HORIZONTAL,
        1 << 16,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_VERTICAL,
        7 << 16,
    );
    issue(
        &mut graph,
        &mut memory,
        method::COLOR_CLEAR_VALUE,
        0x01020304,
    );
    // Clear only the pixels with x = 1, y = 5: a rectangle of one pixel.
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_HORIZONTAL,
        (1 << 16) | 1,
    );
    issue(
        &mut graph,
        &mut memory,
        method::CLEAR_RECT_VERTICAL,
        (5 << 16) | 5,
    );
    assert_eq!(
        issue(&mut graph, &mut memory, method::CLEAR_SURFACE, 0xf0),
        Effect::Clear {
            color_pixels: 1,
            zeta_pixels: 0
        }
    );
    let offset = 1 | (5 & 1) << 1 | (5 >> 1) << 2;
    assert_eq!(offset, 11);
    for pixel in 0..16 {
        let expected = if pixel == offset {
            0x01020304
        } else {
            0xaaaaaaaa
        };
        assert_eq!(
            memory.read_physical32(COLOR + COLOR_OFFSET + pixel * 4),
            Ok(expected),
            "pixel offset {pixel}"
        );
    }
}

fn survey() -> (Pgraph, Memory) {
    let (mut graph, memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    graph.set_survey(true);
    (graph, memory)
}

#[test]
fn a_survey_counts_the_vertices_of_each_way_to_submit_them() {
    use xbox::pgraph::{DrawRecord, path};
    let (mut graph, mut memory) = survey();
    // Immediate vertices: SET_VERTEX3F completes on its z, SET_VERTEX4F on its w, and the
    // vertex-data methods of attribute 0 on their last word; other attributes only latch.
    issue(&mut graph, &mut memory, 0x17fc, 5);
    for method in [0x1500u16, 0x1504, 0x1508, 0x1518, 0x151c, 0x1520, 0x1524] {
        issue(&mut graph, &mut memory, method, 0x3f80_0000);
    }
    issue(&mut graph, &mut memory, 0x1a00, 0); // 4F_M attribute 0, x
    issue(&mut graph, &mut memory, 0x1a0c, 0); // ... w: a vertex
    issue(&mut graph, &mut memory, 0x1a10, 0); // 4F_M attribute 1: not a position
    issue(&mut graph, &mut memory, 0x1900, 0); // 2S attribute 0: a vertex
    assert_eq!(
        issue(&mut graph, &mut memory, 0x17fc, 0),
        Effect::Draw { primitive: 5, vertices: 4, pixels: 0 }
    );
    // Index lists, array ranges: two 16-bit indices a word, one 32-bit index a word, DRAW_ARRAYS'
    // count in the top byte is one less.
    issue(&mut graph, &mut memory, 0x17fc, 6);
    issue(&mut graph, &mut memory, 0x1800, 0x0001_0000);
    issue(&mut graph, &mut memory, 0x1800, 0x0003_0002);
    issue(&mut graph, &mut memory, 0x1808, 7);
    issue(&mut graph, &mut memory, 0x1810, 0x0900_0000);
    assert_eq!(
        issue(&mut graph, &mut memory, 0x17fc, 0),
        Effect::Draw { primitive: 6, vertices: 15, pixels: 0 }
    );
    // Inline arrays: words over the words one vertex takes (position: 3 floats, diffuse: 4 bytes,
    // texcoord: 2 floats = 6 words).
    issue(&mut graph, &mut memory, 0x1760, 0x32 | (12 << 8)); // position: F, 3 floats
    issue(&mut graph, &mut memory, 0x176c, 0x40); // diffuse: UB_D3D, 4 bytes
    issue(&mut graph, &mut memory, 0x1784, 0x22 | (8 << 8)); // texcoord0: F, 2 floats
    issue(&mut graph, &mut memory, 0x17fc, 5);
    for _ in 0..18 {
        issue(&mut graph, &mut memory, 0x1818, 0);
    }
    assert_eq!(
        issue(&mut graph, &mut memory, 0x17fc, 0),
        Effect::Draw { primitive: 5, vertices: 3, pixels: 0 }
    );
    let log = graph.draw_log();
    assert_eq!(log.len(), 3);
    assert_eq!(
        log[0],
        DrawRecord { primitive: 5, vertices: 4, paths: path::IMMEDIATE, arrays: 0, transform_mode: 0 }
    );
    assert_eq!(log[1].paths, path::ELEMENTS16 | path::ELEMENTS32 | path::ARRAYS);
    assert_eq!(log[2].paths, path::INLINE);
    assert_eq!(log[2].arrays, 1 | 1 << 3 | 1 << 9);
}

#[test]
fn a_survey_rejects_unbalanced_draws() {
    let (mut graph, mut memory) = survey();
    for method in [0x1800, 0x1808, 0x1810, 0x1818] {
        assert_eq!(
            graph.execute(&command(method, 0), &mut memory),
            Err(Error::InvalidGeometry("vertices outside begin/end"))
        );
    }
    assert_eq!(
        graph.execute(&command(0x17fc, 0), &mut memory),
        Err(Error::InvalidGeometry("end without begin"))
    );
    assert_eq!(
        graph.execute(&command(0x17fc, 11), &mut memory),
        Err(Error::InvalidGeometry("unknown primitive type"))
    );
    issue(&mut graph, &mut memory, 0x17fc, 4);
    assert_eq!(
        graph.execute(&command(0x17fc, 4), &mut memory),
        Err(Error::InvalidGeometry("begin inside a draw"))
    );
    // Without the survey every one of these stops the run, as before.
    let (mut strict, mut memory) = setup(COLOR_ARGB8888, ZETA_Z24S8);
    assert_eq!(
        strict.execute(&command(0x17fc, 4), &mut memory),
        Err(Error::UnsupportedMethod { method: 0x17fc })
    );
}
