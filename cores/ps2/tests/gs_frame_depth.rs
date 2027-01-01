//! Original drawing vectors for the FRAME/ZBUF swizzle exchange. Primary
//! PCSX2 GSState.cpp GIFRegHandlerFRAME/ZBUF records console-tested behavior:
//! https://github.com/PCSX2/pcsx2/blob/master/pcsx2/GS/GSState.cpp
//! Expected VRAM offsets below are fixed layout goldens, never pixel_address.
use ps2::gs::Gs;

const PAGE: u32 = 8192;
const Z_BASE: u32 = 32 * PAGE;
const A: u32 = 0x8078_5028;
const B: u32 = 0x80a8_d068;
const C: u32 = 0x0020_38b0;
const Z_XOR: u32 = 24 * 256;

#[derive(Clone, Copy, Debug)]
struct Format {
    colour: u8,
    depth: u8,
    storage_mask: u32,
    packed: [u32; 3],
    // CT layout byte offsets at (0,0), (32,0), (0,32), buffer width64.
    offsets: [u32; 3],
}
const FORMATS: [Format; 4] = [
    Format {
        colour: 0,
        depth: 0x30,
        storage_mask: u32::MAX,
        packed: [A, B, C],
        offsets: [0, 4096, 8192],
    },
    Format {
        colour: 1,
        depth: 0x31,
        storage_mask: 0x00ff_ffff,
        packed: [0x0078_5028, 0x00a8_d068, 0x0020_38b0],
        offsets: [0, 4096, 8192],
    },
    Format {
        colour: 2,
        depth: 0x32,
        storage_mask: 0xffff,
        packed: [0xbd45, 0xd74d, 0x10f6],
        offsets: [0, 2048, 4096],
    },
    Format {
        colour: 0xa,
        depth: 0x3a,
        storage_mask: 0xffff,
        packed: [0xbd45, 0xd74d, 0x10f6],
        offsets: [0, 4096, 1024],
    },
];
fn frame(base: u32, psm: u8, mask: u32) -> u64 {
    u64::from(base / PAGE) | (1 << 16) | (u64::from(psm) << 24) | (u64::from(mask) << 32)
}
fn zbuf(base: u32, psm: u8, masked: bool) -> u64 {
    u64::from(base / PAGE) | (u64::from(psm & 15) << 24) | (u64::from(masked) << 32)
}
fn scissor(gs: &mut Gs, context: usize) {
    gs.write_register(0x40 + context as u8, (63 << 16) | (63 << 48))
        .unwrap();
}
fn point(gs: &mut Gs, context: usize, x: u32, y: u32, z: u32, colour: u32) {
    gs.write_register(0, (context as u64) << 9).unwrap();
    gs.write_register(1, u64::from(colour)).unwrap();
    gs.write_register(
        5,
        u64::from(x * 16) | (u64::from(y * 16) << 16) | (u64::from(z) << 32),
    )
    .unwrap();
}
fn raw(gs: &Gs, address: u32) -> u32 {
    let at = address as usize;
    u32::from_le_bytes(gs.vram()[at..at + 4].try_into().unwrap())
}
fn seed(gs: &mut Gs, address: u32, value: u32) {
    // Every test seed is block-aligned. Transfer pixel (0,0) of PSMCT32 is
    // exactly its base, independently of the renderer's selected FRAME/ZBUF.
    assert_eq!(address & 255, 0);
    gs.write_pixel(address, 64, 0, 0, 0, value).unwrap();
    assert_eq!(raw(gs, address), value);
}
fn stored(initial: u32, format: Format, colour: usize) -> u32 {
    (initial & !format.storage_mask) | format.packed[colour]
}

#[test]
fn all_psmz_frame_formats_draw_colour_at_fixed_xor24_vram_goldens() {
    let full = [
        (0, 0, 0),
        (1, 0, 4),
        (8, 0, 256),
        (0, 8, 512),
        (32, 0, 4096),
        (0, 16, 2048),
        (0, 32, 8192),
    ];
    let short = [
        (0, 0, 0),
        (1, 0, 4),
        (8, 0, 2),
        (16, 0, 512),
        (0, 8, 256),
        (32, 0, 2048),
        (0, 32, 4096),
    ];
    let short_s = [
        (0, 0, 0),
        (1, 0, 4),
        (8, 0, 2),
        (16, 0, 512),
        (0, 8, 256),
        (32, 0, 4096),
        (0, 32, 1024),
    ];
    for f in FORMATS {
        let goldens = match f.colour {
            2 => short,
            0xa => short_s,
            _ => full,
        };
        for (x, y, ct) in goldens {
            let mut gs = Gs::new();
            gs.write_register(0x4c, frame(0, f.depth, 0)).unwrap();
            scissor(&mut gs, 0);
            gs.write_register(0x4e, zbuf(Z_BASE, f.depth, true))
                .unwrap();
            point(&mut gs, 0, x, y, 0, A);
            let address = (ct ^ Z_XOR) as usize;
            let bytes = if f.storage_mask == 0xffff { 2 } else { 4 };
            assert_eq!(
                &gs.vram()[address..address + bytes],
                &f.packed[0].to_le_bytes()[..bytes],
                "{f:?} at {x},{y}"
            );
            assert_eq!(gs.read_pixel(0, 64, f.depth, x, y).unwrap(), f.packed[0]);
            // The unswapped colour location is a separate untouched address.
            assert_eq!(
                &gs.vram()[ct as usize..ct as usize + bytes],
                &[0; 4][..bytes]
            );
            assert_eq!(gs.draws(), 1);
        }
    }
}

#[test]
fn colour_and_depth_formats_compare_and_write_at_their_independent_swizzles() {
    for frame_z in [false, true] {
        for colour in FORMATS {
            for depth in FORMATS {
                for (index, (x, y)) in [(0, 0), (32, 0), (0, 32)].into_iter().enumerate() {
                    let mut gs = Gs::new();
                    let psm = if frame_z { colour.depth } else { colour.colour };
                    gs.write_register(0x4c, frame(0, psm, 0)).unwrap();
                    gs.write_register(0x4e, zbuf(Z_BASE, depth.depth, false))
                        .unwrap();
                    scissor(&mut gs, 0);
                    gs.write_register(0x47, (1 << 16) | (2 << 17)).unwrap(); // GEQUAL.
                    let colour_at = colour.offsets[index] ^ if frame_z { Z_XOR } else { 0 };
                    let depth_at =
                        Z_BASE + (depth.offsets[index] ^ if frame_z { 0 } else { Z_XOR });
                    let initial_colour = 0xa512_3456;
                    let initial_depth = (0xcafe_0000 & !depth.storage_mask) | 10;
                    seed(&mut gs, colour_at, initial_colour);
                    seed(&mut gs, colour_at ^ Z_XOR, 0xdead_beef);
                    seed(&mut gs, depth_at, initial_depth);
                    seed(&mut gs, depth_at ^ Z_XOR, 0x7654_3210);
                    point(&mut gs, 0, x, y, 9, A);
                    assert_eq!(raw(&gs, colour_at), initial_colour);
                    assert_eq!(raw(&gs, depth_at), initial_depth);
                    point(&mut gs, 0, x, y, 10, A);
                    assert_eq!(
                        raw(&gs, colour_at),
                        stored(initial_colour, colour, 0),
                        "FRAME {psm:x}, ZBUF {:x}, {x},{y}",
                        depth.depth
                    );
                    assert_eq!(raw(&gs, depth_at), initial_depth);
                    gs.write_register(0x47, (1 << 16) | (3 << 17)).unwrap(); // GREATER.
                    point(&mut gs, 0, x, y, 10, B);
                    assert_eq!(raw(&gs, colour_at), stored(initial_colour, colour, 0));
                    point(&mut gs, 0, x, y, 11, B);
                    assert_eq!(raw(&gs, colour_at), stored(initial_colour, colour, 1));
                    assert_eq!(
                        raw(&gs, depth_at),
                        (initial_depth & !depth.storage_mask) | 11
                    );
                    gs.write_register(0x4e, zbuf(Z_BASE, depth.depth, true))
                        .unwrap();
                    point(&mut gs, 0, x, y, 12, C);
                    assert_eq!(raw(&gs, colour_at), stored(initial_colour, colour, 2));
                    assert_eq!(
                        raw(&gs, depth_at),
                        (initial_depth & !depth.storage_mask) | 11,
                        "ZMSK must not disable the colour write"
                    );
                    assert_eq!(raw(&gs, colour_at ^ Z_XOR), 0xdead_beef);
                    assert_eq!(raw(&gs, depth_at ^ Z_XOR), 0x7654_3210);
                }
            }
        }
    }
}

#[test]
fn fbmsk_and_storage_lanes_apply_to_z_formatted_colour_without_touching_neighbours() {
    for f in FORMATS {
        let mut gs = Gs::new();
        let (initial, mask, input, expected) = if f.storage_mask == 0xffff {
            // Preserve alpha and green. Packed RGB5 source is (5,10,15).
            (0xcafe_9c7e, 0x8000_ff00, A & 0x7fff_ffff, 0xcafe_bc65)
        } else if f.colour == 1 {
            (0xa544_3322, 0x00ff_00ff, 0x9078_5028, 0xa544_5022)
        } else {
            (0xa544_3322, 0x00ff_00ff, 0x9078_5028, 0x9044_5022)
        };
        seed(&mut gs, Z_XOR, initial);
        gs.write_register(0x4c, frame(0, f.depth, mask)).unwrap();
        gs.write_register(0x4e, zbuf(Z_BASE, f.depth, true))
            .unwrap();
        scissor(&mut gs, 0);
        point(&mut gs, 0, 0, 0, 0, input);
        assert_eq!(raw(&gs, Z_XOR), expected, "{f:?}");
        assert_eq!(raw(&gs, Z_XOR + 4), 0);
        assert_eq!(
            raw(&gs, 0),
            0,
            "ordinary colour-swizzled block stayed untouched"
        );
    }
}

#[test]
fn frame_changes_recompute_zbuf_swizzle_without_rewriting_zbuf_and_keep_contexts_separate() {
    let mut gs = Gs::new();
    for context in 0..2 {
        scissor(&mut gs, context);
        gs.write_register(0x47 + context as u8, (1 << 16) | (2 << 17))
            .unwrap();
    }
    // ZBUF is written first: later FRAME writes must still select its mapping.
    gs.write_register(0x4e, zbuf(Z_BASE, 0x30, false)).unwrap();
    gs.write_register(0x4c, frame(0, 0x30, 0)).unwrap();
    gs.write_register(0x4f, zbuf(36 * PAGE, 0x30, false))
        .unwrap();
    gs.write_register(0x4d, frame(4 * PAGE, 0, 0)).unwrap();
    point(&mut gs, 0, 0, 0, 5, A);
    point(&mut gs, 1, 0, 0, 7, B);
    assert_eq!(raw(&gs, Z_XOR), A);
    assert_eq!(raw(&gs, Z_BASE), 5);
    assert_eq!(raw(&gs, 4 * PAGE), B);
    assert_eq!(raw(&gs, 36 * PAGE + Z_XOR), 7);
    seed(&mut gs, Z_BASE + Z_XOR, 7);
    gs.write_register(0x4c, frame(0, 0, 0)).unwrap(); // No ZBUF rewrite.
    point(&mut gs, 0, 0, 0, 6, C);
    assert_eq!(
        raw(&gs, 0),
        0,
        "comparison read the newly selected Z layout"
    );
    point(&mut gs, 0, 0, 0, 8, C);
    assert_eq!(raw(&gs, 0), C);
    assert_eq!(raw(&gs, Z_BASE + Z_XOR), 8);
    assert_eq!(raw(&gs, Z_BASE), 5);
    gs.write_register(0x4c, frame(0, 0x30, 0)).unwrap(); // And back, still no ZBUF.
    point(&mut gs, 0, 0, 0, 4, B);
    assert_eq!(raw(&gs, Z_XOR), A);
    point(&mut gs, 0, 0, 0, 6, B);
    assert_eq!(raw(&gs, Z_XOR), B);
    assert_eq!(raw(&gs, Z_BASE), 6);
    assert_eq!(raw(&gs, Z_BASE + Z_XOR), 8);
    assert_eq!(raw(&gs, 4 * PAGE), B);
    assert_eq!(raw(&gs, 36 * PAGE + Z_XOR), 7);
}
