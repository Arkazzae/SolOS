//! Draws through `Pgraph` in render mode onto a small surface: a vertex program that passes the
//! position and the diffuse color through, inline vertex arrays, and the pixel pipeline.

use xbox::memory::Memory;
use xbox::nv2a::{Method, ObjectBinding, PRAMIN_BASE};
use xbox::pgraph::{Effect, Error, Pgraph};

const GRAPHICS: u32 = 0x300;
const COLOR_DMA: u32 = 0x400;
const ZETA_DMA: u32 = 0x410;
const TEXTURE_DMA: u32 = 0x420;
const COLOR: u32 = 0x2000;
const ZETA: u32 = 0x4000;
const TEXTURE: u32 = 0x6000;
const WIDTH: u32 = 8;
const HEIGHT: u32 = 8;

struct Rig {
    graph: Pgraph,
    memory: Memory,
}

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

fn dma(memory: &mut Memory, instance: u32, base: u32, limit: u32) {
    for (offset, value) in [(0, 0xb03d), (4, limit), (8, base | 3)] {
        memory.write32(PRAMIN_BASE + instance + offset, value).unwrap();
    }
}

fn float(value: f32) -> u32 {
    value.to_bits()
}

impl Rig {
    /// A render-mode Kelvin object with an 8x8 A8R8G8B8 color surface cleared to `clear`, a
    /// Z24S8 depth surface of zeros, and the pass-through program (`MOV oPos, v0; MOV oD0, v3;
    /// MOV oT0, v9`).
    fn new(clear: u32) -> Self {
        let mut memory = Memory::new();
        memory.enable_nv2a();
        for base in [COLOR, ZETA, TEXTURE] {
            memory.map_zeroed(0x8000_0000 + base, 4096).unwrap();
        }
        dma(&mut memory, COLOR_DMA, COLOR, 4095);
        dma(&mut memory, ZETA_DMA, ZETA, 4095);
        dma(&mut memory, TEXTURE_DMA, TEXTURE, 4095);
        let mut rig = Self { graph: Pgraph::new(), memory };
        rig.graph.set_render(true);
        rig.send(0, 0xa097);
        for (method, instance) in [(0x0194u16, COLOR_DMA), (0x0198, ZETA_DMA), (0x0188, TEXTURE_DMA)] {
            let mut cmd = command(method, 0xa000 + instance);
            cmd.resolved_parameter = Some(instance);
            rig.graph.execute(&cmd, &mut rig.memory).unwrap();
        }
        // pitch layout (1), color 8 (A8R8G8B8), zeta 2 (Z24S8)
        rig.send(0x0208, 0x100 | 8 | 2 << 4);
        rig.send(0x0200, WIDTH << 16);
        rig.send(0x0204, HEIGHT << 16);
        rig.send(0x020c, ((WIDTH * 4) << 16) | (WIDTH * 4));
        rig.send(0x0210, 0);
        rig.send(0x0214, 0);
        for i in 0..(WIDTH * HEIGHT) {
            rig.memory.write32(0x8000_0000 + COLOR + 4 * i, clear).unwrap();
        }
        // The program: MOV oPos,v0 / MOV oD0,v3 / MOV oT0,v9 (last).
        rig.send(0x1e9c, 0);
        for (slot, (input, output)) in [(0u32, 0u32), (3, 3), (9, 9)].into_iter().enumerate() {
            let last = u32::from(slot == 2);
            let words = [
                0,
                1 << 21 | input << 9 | 0x1b,
                2 << 26,
                0xf << 12 | 1 << 11 | output << 3 | last,
            ];
            for (word, value) in words.into_iter().enumerate() {
                rig.send(0x0b00 + 4 * word as u16, value);
            }
        }
        rig.send(0x1e94, 6);
        rig.send(0x1ea0, 0);
        // Vertex formats: position four floats, diffuse a Direct3D color, texcoord two floats.
        rig.send(0x1760, 0x42);
        rig.send(0x176c, 0x40);
        rig.send(0x1784, 0x22);
        // One combiner stage: diffuse (v0) as the color and the alpha (r0 = v0 * 1).
        rig.send(0x1e60, 1);
        rig.send(0x0ac0, 0x04200000);
        rig.send(0x0260, 0x14200000);
        rig.send(0x1e40, 0x0c00);
        rig.send(0x0aa0, 0x0c00);
        rig.send(0x0288, 0x0c);
        rig.send(0x028c, 0x1c00);
        rig.send(0x0358, 0x0101_0101);
        // The depth range Direct3D sets for a 24-bit buffer.
        rig.send(0x0394, 0);
        rig.send(0x0398, float(16_777_215.0));
        rig
    }

    fn send(&mut self, method: u16, value: u32) -> Effect {
        self.graph.execute(&command(method, value), &mut self.memory).unwrap()
    }

    /// An inline-array triangle strip of (x, y, z, w, 0xAARRGGBB, u, v) vertices.
    fn strip(&mut self, vertices: &[[f32; 7]], colors: &[u32]) -> Result<Effect, Error> {
        self.draw(6, vertices, colors)
    }

    fn draw(&mut self, primitive: u32, vertices: &[[f32; 7]], colors: &[u32]) -> Result<Effect, Error> {
        self.graph.execute(&command(0x17fc, primitive), &mut self.memory)?;
        for (vertex, &color) in vertices.iter().zip(colors) {
            for word in [vertex[0], vertex[1], vertex[2], vertex[3]] {
                self.graph.execute(&command(0x1818, float(word)), &mut self.memory)?;
            }
            self.graph.execute(&command(0x1818, color), &mut self.memory)?;
            for word in [vertex[5], vertex[6]] {
                self.graph.execute(&command(0x1818, float(word)), &mut self.memory)?;
            }
        }
        self.graph.execute(&command(0x17fc, 0), &mut self.memory)
    }

    fn pixel(&self, x: u32, y: u32) -> u32 {
        self.memory.read_physical32(COLOR + 4 * (y * WIDTH + x)).unwrap()
    }

    fn depth(&self, x: u32, y: u32) -> u32 {
        self.memory.read_physical32(ZETA + 4 * (y * WIDTH + x)).unwrap() >> 8
    }
}

/// A quad as a four-vertex strip covering [x0, x1) x [y0, y1) at depth z.
fn quad(x0: f32, y0: f32, x1: f32, y1: f32, z: f32) -> [[f32; 7]; 4] {
    [
        [x0, y0, z, 1.0, 0.0, 0.0, 0.0],
        [x1, y0, z, 1.0, 0.0, 1.0, 0.0],
        [x0, y1, z, 1.0, 0.0, 0.0, 1.0],
        [x1, y1, z, 1.0, 0.0, 1.0, 1.0],
    ]
}

#[test]
fn a_strip_of_two_triangles_fills_its_rectangle_with_the_diffuse_color() {
    let mut rig = Rig::new(0xff00_0000);
    let effect = rig.strip(&quad(2.0, 1.0, 6.0, 4.0, 0.0), &[0xffff_8040; 4]).unwrap();
    assert_eq!(effect, Effect::Draw { primitive: 6, vertices: 4, pixels: 12 });
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let inside = (2..6).contains(&x) && (1..4).contains(&y);
            assert_eq!(rig.pixel(x, y), if inside { 0xffff_8040 } else { 0xff00_0000 }, "{x},{y}");
        }
    }
}

#[test]
fn the_color_mask_keeps_the_channels_it_turns_off() {
    let mut rig = Rig::new(0xff10_2030);
    // Write red and alpha only (blue is bit 0, green bit 8, red bit 16, alpha bit 24).
    rig.send(0x0358, 0x0101_0000);
    rig.strip(&quad(0.0, 0.0, 8.0, 8.0, 0.0), &[0x80ff_ffff; 4]).unwrap();
    assert_eq!(rig.pixel(3, 3), 0x80ff_2030);
}

#[test]
fn rgb565_packs_each_channel_after_the_eight_bit_alpha_test() {
    let mut rig = Rig::new(0);
    rig.send(0x0208, 0x100 | 3 | 2 << 4);
    rig.send(0x020c, (WIDTH * 4) << 16 | WIDTH * 2);
    rig.send(0x0300, 1);
    rig.send(0x033c, 0x206); // greater than or equal
    rig.send(0x0340, 128);
    let rect = quad(0.0, 0.0, 2.0, 2.0, 0.0);
    rig.strip(&rect, &[0x7f80_4020; 4]).unwrap();
    assert_eq!(rig.memory.read_physical32(COLOR).unwrap(), 0);
    rig.strip(&rect, &[0x8080_4020; 4]).unwrap();
    // 128, 64, 32 in RGB888 round to 16, 16, 4 in RGB565.
    let pixel = 16 << 11 | 16 << 5 | 4;
    assert_eq!(rig.memory.read_physical32(COLOR).unwrap(), pixel << 16 | pixel);
}

#[test]
fn alpha_blending_mixes_the_source_over_the_destination() {
    let mut rig = Rig::new(0xff00_00ff);
    // source alpha, one minus source alpha, add
    rig.send(0x0304, 1);
    rig.send(0x0344, 0x0302);
    rig.send(0x0348, 0x0303);
    rig.send(0x0350, 0x8006);
    rig.strip(&quad(0.0, 0.0, 8.0, 8.0, 0.0), &[0x80ff_0000; 4]).unwrap();
    // red 0x80/255 over blue: red 128, blue 127 (the factors are 128/255 and 127/255).
    assert_eq!(rig.pixel(4, 4) & 0x00ff_ffff, 0x0080_007f);
}

#[test]
fn the_depth_test_keeps_the_nearer_of_two_overlapping_quads() {
    let mut rig = Rig::new(0xff00_0000);
    rig.send(0x030c, 1);
    // less than or equal; write on
    rig.send(0x0354, 0x203);
    rig.send(0x035c, 1);
    // The buffer starts at 0, so the nearer-is-smaller test needs it cleared to far first.
    for i in 0..(WIDTH * HEIGHT) {
        rig.memory.write32(0x8000_0000 + ZETA + 4 * i, 0xffff_ff00).unwrap();
    }
    rig.strip(&quad(0.0, 0.0, 6.0, 6.0, 200.0), &[0xffff_0000; 4]).unwrap();
    rig.strip(&quad(2.0, 2.0, 8.0, 8.0, 100.0), &[0xff00_ff00; 4]).unwrap();
    // A farther quad over both does not change them.
    rig.strip(&quad(0.0, 0.0, 8.0, 8.0, 300.0), &[0xff00_00ff; 4]).unwrap();
    assert_eq!(rig.pixel(1, 1), 0xffff_0000);
    assert_eq!(rig.pixel(4, 4), 0xff00_ff00);
    assert_eq!(rig.pixel(7, 7), 0xff00_ff00);
    assert_eq!(rig.pixel(7, 0), 0xff00_00ff);
    assert_eq!((rig.depth(1, 1), rig.depth(4, 4), rig.depth(7, 0)), (200, 100, 300));
}

#[test]
fn triangle_lists_fans_and_quads_cover_what_a_strip_does() {
    let q = quad(1.0, 1.0, 5.0, 5.0, 0.0);
    let cases: [(u32, Vec<[f32; 7]>); 4] = [
        // TRIANGLES: (0 1 2) (3 2 1)
        (5, vec![q[0], q[1], q[2], q[1], q[3], q[2]]),
        // TRIANGLE_FAN: 0 1 3 2 around vertex 0
        (7, vec![q[0], q[1], q[3], q[2]]),
        // QUADS: 0 1 3 2
        (8, vec![q[0], q[1], q[3], q[2]]),
        // QUAD_STRIP: pairs (0 1) (2 3)
        (9, vec![q[0], q[1], q[2], q[3]]),
    ];
    for (primitive, vertices) in cases {
        let mut rig = Rig::new(0xff00_0000);
        let colors = vec![0xffff_ffff; vertices.len()];
        let effect = rig.draw(primitive, &vertices, &colors).unwrap();
        assert_eq!(
            effect,
            Effect::Draw { primitive, vertices: vertices.len() as u64, pixels: 16 },
            "primitive {primitive}"
        );
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let inside = (1..5).contains(&x) && (1..5).contains(&y);
                assert_eq!(rig.pixel(x, y) & 0xff, if inside { 0xff } else { 0 }, "{primitive}: {x},{y}");
            }
        }
    }
}

#[test]
fn depth_rejection_respects_texture_faults_and_aliased_depth_writes() {
    let mut rig = texture_rig([0; 4]);
    let vertices = quad(0., 0., 1., 1., 1.);
    rig.send(0x1b04, 0x0221_0c22); // 4x4 DXT1
    rig.send(0x030c, 1);
    rig.send(0x0354, 0x200); // NEVER
    dma(&mut rig.memory, TEXTURE_DMA, TEXTURE + 4096, 4095);
    assert!(matches!(rig.strip(&vertices, &[u32::MAX; 4]), Err(Error::Memory(_))));

    let mut rig = texture_rig([0; 4]);
    dma(&mut rig.memory, TEXTURE_DMA, ZETA, 4095);
    rig.send(0x1b04, 0x0221_0c22);
    rig.send(0x030c, 1);
    rig.send(0x0354, 0x207); // ALWAYS
    rig.send(0x035c, 1);
    // The first colour endpoint occupies the same word as the target depth.
    rig.memory.write_physical(ZETA, &0xf800u32.to_le_bytes()).unwrap();
    rig.strip(&vertices, &[u32::MAX; 4]).unwrap();
    assert_eq!(rig.pixel(0, 0), 0xffff_0000);
    assert_eq!(rig.depth(0, 0), 1);
}

/// Sets texture stage 0 to a 2x2 linear A8R8G8B8 texture of `texels`, sampled nearest, and the
/// combiner to diffuse times texture.
fn texture_rig(texels: [u32; 4]) -> Rig {
    let mut rig = Rig::new(0xff00_0000);
    for (i, texel) in texels.into_iter().enumerate() {
        rig.memory.write32(0x8000_0000 + TEXTURE + 4 * i as u32, texel).unwrap();
    }
    // Texture DMA object B, 2D, format 0x12 (linear A8R8G8B8), clamp, nearest filters.
    rig.send(0x1b00, 0);
    rig.send(0x1b04, 2 | 2 << 4 | 0x12 << 8 | 1 << 16);
    rig.send(0x1b08, 0x0001_0303);
    rig.send(0x1b0c, 1 << 30);
    rig.send(0x1b10, 8 << 16);
    rig.send(0x1b14, 0x0101_0000);
    rig.send(0x1b1c, 2 << 16 | 2);
    rig.send(0x1e70, 1);
    rig.send(0x0ac0, 0x08040000);
    rig.send(0x0260, 0x18140000);
    rig
}

#[test]
fn point_sprites_replace_t3_and_clip_without_stretching() {
    let texels = [0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff];
    let mut rig = texture_rig(texels);
    rig.send(0x1b0c, 0);
    rig.send(0x1bc0, 0);
    rig.send(0x1bc4, 0x0111_0622); // 2x2 swizzled ARGB, DMA B
    rig.send(0x1bc8, 0x0001_0303);
    rig.send(0x1bcc, 1 << 30);
    rig.send(0x1bd4, 0x0101_0000);
    rig.send(0x1e70, 1 << 15);
    rig.send(0x0ac0, 0x0b04_0000);
    rig.send(0x0260, 0x1b14_0000);
    rig.send(0x031c, 1);
    rig.send(0x043c, 4 * 8);
    rig.send(0x0308, 1); // Polygon culling does not apply.
    rig.send(0x039c, 0x0408);
    let point = [1.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    let effect = rig.draw(1, &[point], &[u32::MAX]).unwrap();
    assert_eq!(effect, Effect::Draw { primitive: 1, vertices: 1, pixels: 12 });
    for (x, y, i) in [(0, 1, 0), (1, 1, 1), (0, 2, 2), (2, 3, 3)] {
        assert_eq!(rig.pixel(x, y), texels[i]);
    }
    assert_eq!(rig.pixel(3, 2), 0xff00_0000);
}

#[test]
fn projected_shadow_map_compares_depth_after_dividing_by_q() {
    // The depths straddle the reference, with one exactly equal. A nonzero
    // stencil byte must not make the first depth greater than 42.
    let mut rig = texture_rig([42 << 8 | 255, 43 << 8, 41 << 8, 44 << 8]);
    rig.send(0x1b04, 0x0001_2e22); // linear X8Y24, DMA B
    rig.send(0x1e70, 2); // PROJECT3D
    rig.send(0x1784, 0x42); // S, T, R, Q
    for (function, expected) in [(6, [1, 1, 0, 1]), (4, [0, 1, 0, 1]), (1, [0, 0, 1, 0])] {
        rig.send(0x1e6c, function);
        rig.send(0x17fc, 6);
        for [x, y, z, w, _, u, v] in quad(2.0, 2.0, 6.0, 6.0, 0.0) {
            for value in [x, y, z, w] {
                rig.send(0x1818, float(value));
            }
            rig.send(0x1818, 0xffff_ffff);
            for value in [4.0 * u, 4.0 * v, 84.0, 2.0] {
                rig.send(0x1818, float(value));
            }
        }
        rig.send(0x17fc, 0);
        let pixels = [(3, 3), (4, 3), (3, 4), (4, 4)].map(|(x, y)| rig.pixel(x, y));
        assert_eq!(pixels, expected.map(|lit| if lit == 1 { u32::MAX } else { 0 }));
    }
}

#[test]
fn a_textured_quad_shows_each_texel_where_the_coordinates_put_it() {
    let texels = [0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff];
    let mut rig = texture_rig(texels);
    // Linear textures take coordinates in texels: the quad's 4x4 pixels are 2x2 texels, two
    // pixels each.
    let mut vertices = quad(2.0, 2.0, 6.0, 6.0, 0.0);
    for v in &mut vertices {
        v[5] *= 2.0;
        v[6] *= 2.0;
    }
    rig.strip(&vertices, &[0xffff_ffff; 4]).unwrap();
    assert_eq!(rig.pixel(2, 2), texels[0]);
    assert_eq!(rig.pixel(3, 3), texels[0]);
    assert_eq!(rig.pixel(4, 2), texels[1]);
    assert_eq!(rig.pixel(2, 4), texels[2]);
    assert_eq!(rig.pixel(5, 5), texels[3]);
    // The diffuse color modulates the texture.
    let mut rig = texture_rig(texels);
    rig.strip(&vertices, &[0xff80_8080; 4]).unwrap();
    assert_eq!(rig.pixel(5, 5), 0xff80_8080);
}

#[test]
fn a_palette_texture_looks_its_bytes_up_in_the_palette() {
    let mut rig = Rig::new(0xff00_0000);
    // A 2x2 swizzled I8 texture at the start of the DMA object, its palette 0x100 bytes on.
    let order = [0u8, 1, 2, 3];
    for (i, index) in order.into_iter().enumerate() {
        rig.memory.write8(0x8000_0000 + TEXTURE + i as u32, index).unwrap();
    }
    let palette = [0xffaa_0000u32, 0xff00_bb00, 0xff00_00cc, 0x80dd_dddd];
    for (i, color) in palette.into_iter().enumerate() {
        rig.memory.write32(0x8000_0000 + TEXTURE + 0x100 + 4 * i as u32, color).unwrap();
    }
    rig.send(0x1b00, 0);
    // format 0x0b: swizzled palette; sizes 2^1 x 2^1
    rig.send(0x1b04, 2 | 2 << 4 | 0x0b << 8 | 1 << 16 | 1 << 20 | 1 << 24);
    rig.send(0x1b08, 0x0001_0303);
    rig.send(0x1b0c, 1 << 30);
    rig.send(0x1b14, 0x0101_0000);
    // palette at +0x100 in DMA object A... the rig bound the texture object as B (slot 2): select B.
    rig.send(0x1b20, 0x100 | 1);
    rig.send(0x1e70, 1);
    rig.send(0x0ac0, 0x08040000);
    rig.send(0x0260, 0x18140000);
    // DMA A is the texture object as well, for the palette select 0.
    let mut cmd = command(0x0184, 0xa000 + TEXTURE_DMA);
    cmd.resolved_parameter = Some(TEXTURE_DMA);
    rig.graph.execute(&cmd, &mut rig.memory).unwrap();
    let vertices = quad(0.0, 0.0, 4.0, 4.0, 0.0);
    // normalised coordinates for a swizzled texture: the quad maps to 0..1
    rig.strip(&vertices, &[0xffff_ffff; 4]).unwrap();
    // Morton order of a 2x2: (0,0) (1,0) (0,1) (1,1) = bytes 0 1 2 3.
    assert_eq!(rig.pixel(0, 0), palette[0]);
    assert_eq!(rig.pixel(3, 0), palette[1]);
    assert_eq!(rig.pixel(0, 3), palette[2]);
    // The last palette entry has alpha 0x80: written unblended.
    assert_eq!(rig.pixel(3, 3), palette[3]);
}

#[test]
fn what_is_not_modelled_stops_the_draw_instead_of_drawing_it_wrong() {
    for (method, value, what) in [
        (0x032cu16, 1u32, "stencil comparison"),
        (0x17bc, 1, "logic op"),
        (0x02a4, 1, "fog mode"),
    ] {
        let mut rig = Rig::new(0xff00_0000);
        rig.send(method, value);
        assert_eq!(
            rig.strip(&quad(0.0, 0.0, 4.0, 4.0, 0.0), &[0xffff_ffff; 4]),
            Err(Error::Unsupported(what))
        );
    }
    // A fixed-function draw must have a complete composite matrix.
    let mut rig = Rig::new(0xff00_0000);
    rig.send(0x1e94, 0);
    assert_eq!(
        rig.strip(&quad(0.0, 0.0, 4.0, 4.0, 0.0), &[0xffff_ffff; 4]),
        Err(Error::MissingState("composite matrix"))
    );
    // Lines are not drawn yet.
    let mut rig = Rig::new(0xff00_0000);
    assert_eq!(
        rig.draw(2, &quad(0.0, 0.0, 4.0, 4.0, 0.0), &[0xffff_ffff; 4]),
        Err(Error::Unsupported("line primitives"))
    );
}

#[test]
fn immediate_mode_vertices_take_the_current_attributes_when_the_position_completes_them() {
    let mut rig = Rig::new(0xff00_0000);
    rig.send(0x17fc, 6);
    // One color for all four vertices, set once before the first; then positions with SET_VERTEX4F.
    rig.send(0x156c, 0xff00_80ff);
    for [x, y] in [[1.0f32, 1.0], [5.0, 1.0], [1.0, 4.0], [5.0, 4.0]] {
        for (offset, value) in [(0u16, x), (4, y), (8, 0.0), (12, 1.0)] {
            rig.send(0x1518 + offset, float(value));
        }
    }
    assert_eq!(
        rig.send(0x17fc, 0),
        Effect::Draw { primitive: 6, vertices: 4, pixels: 12 }
    );
    // 4UB's lowest byte is the first component (red): 0xff, green 0x80, blue 0, alpha 0xff.
    assert_eq!(rig.pixel(2, 2), 0xffff_8000);
    assert_eq!(rig.pixel(0, 0), 0xff00_0000);
}

#[test]
fn an_attribute_without_an_array_reads_its_current_value() {
    // The rig's vertices have arrays for position, diffuse and texcoord; drop the diffuse array
    // and set the current diffuse color instead.
    let mut rig = Rig::new(0xff00_0000);
    rig.send(0x176c, 0);
    rig.send(0x1760, 0x32);
    rig.send(0x1784, 0);
    rig.send(0x1550, float(0.0));
    rig.send(0x1554, float(1.0));
    rig.send(0x1558, float(0.0));
    rig.send(0x155c, float(1.0));
    rig.send(0x17fc, 6);
    for [x, y] in [[0.0f32, 0.0], [4.0, 0.0], [0.0, 4.0], [4.0, 4.0]] {
        for value in [x, y, 0.0] {
            rig.send(0x1818, float(value));
        }
    }
    rig.send(0x17fc, 0);
    assert_eq!(rig.pixel(1, 1), 0xff00_ff00);
}

#[test]
fn vertex_fog_reaches_the_final_combiner_after_interpolation() {
    let mut rig = Rig::new(0);
    // Replace the last instruction with MOV oFog, v0.zzzz.
    rig.send(0x1e9c, 2);
    for (i, word) in [0, (1 << 21) | 0xaa, 2 << 26, 0xf000 | 0x800 | (5 << 3) | 1].into_iter().enumerate() {
        rig.send(0x0b00 + 4 * i as u16, word);
    }
    rig.send(0x029c, 0x2601);
    rig.send(0x02a4, 1);
    rig.send(0x02a8, 0x00ff_0000); // blue in Kelvin's ABGR order
    rig.send(0x09c0, float(2.0));
    rig.send(0x09c4, float(-0.25));
    // fog.a * diffuse + (1 - fog.a) * fog.rgb, and fog.a as alpha.
    rig.send(0x0288, 0x1304_0300);
    rig.send(0x028c, 0x1300);
    let mut rect = quad(0.0, 0.0, 4.0, 2.0, 0.0);
    rect[1][2] = 8.0;
    rect[3][2] = 8.0;
    rig.strip(&rect, &[0xffff_0000; 4]).unwrap();
    // Endpoint factors 1 and -1. Clamping before interpolation would
    // leave red in the right half of the strip.
    for y in 0..2 {
        assert_eq!(rig.pixel(0, y), 0xbfbf_0040);
        assert_eq!(rig.pixel(1, y), 0x4040_00bf);
        assert_eq!(rig.pixel(2, y), 0x0000_00ff);
        assert_eq!(rig.pixel(3, y), 0x0000_00ff);
    }
    rig.send(0x02a4, 0);
    rig.strip(&rect, &[0xffff_0000; 4]).unwrap();
    assert_eq!(rig.pixel(3, 1), 0xffff_0000);
}

#[path = "draw/fixed.rs"]
mod fixed;
#[path = "draw/stencil.rs"]
mod stencil;

#[test]
fn depth_only_pass_never_touches_unbacked_color_pages() {
    for format in [3, 8] {
        let mut rig = Rig::new(0);
        // DMA range is valid but no page backs the unused color target.
        dma(&mut rig.memory, COLOR_DMA, 0x9000, 4095);
        rig.send(0x0208, 0x120 | format);
        rig.send(0x0358, 0);
        rig.send(0x030c, 1);
        rig.send(0x0354, 0x207);
        rig.send(0x035c, 1);
        let rect = quad(0., 0., 4., 4., 32.);
        rig.strip(&rect, &[0; 4]).unwrap();
        assert_eq!(rig.depth(2, 2), 32);
        rig.send(0x0358, 1);
        assert!(matches!(rig.strip(&rect, &[0; 4]), Err(Error::Memory(_))));
    }
}

#[test]
fn rgb565_masks_packed_channels_and_preserves_the_adjacent_pixel() {
    for (enabled, bits) in [(0x10000, 0xf800), (0x100, 0x07e0), (1, 0x001f), (0x1000000, 0)] {
        let mut rig = Rig::new(0x5555_5555);
        rig.send(0x0208, 0x123);
        rig.send(0x020c, (WIDTH * 4) << 16 | WIDTH * 2);
        rig.send(0x0358, enabled);
        rig.strip(&quad(1., 0., 2., 1., 0.), &[0xffff_ffff; 4]).unwrap();
        assert_eq!(rig.memory.read_physical32(COLOR).unwrap(), 0x5555_5555 | (bits << 16));
    }
}
