//! The renderer on strips built by hand: flat and Gouraud triangles, the depth test, culling, textures, alpha
//! blending, and the frame buffer going out in its formats and coming back through the video registers.

use dreamcast::cpu::Bus;
use dreamcast::pvr::twiddle;
use dreamcast::ta::{Header, Strip, Vertex, Volume};
use dreamcast::Machine;

const FB_X_CLIP: u32 = 0xA05F_8068;
const FB_Y_CLIP: u32 = 0xA05F_806C;
const FB_W_CTRL: u32 = 0xA05F_8048;
const FB_W_LINESTRIDE: u32 = 0xA05F_804C;
const FB_W_SOF1: u32 = 0xA05F_8060;
const FB_R_CTRL: u32 = 0xA05F_8044;
const FB_R_SIZE: u32 = 0xA05F_805C;
const FB_R_SOF1: u32 = 0xA05F_8050;
const ISP_BACKGND_D: u32 = 0xA05F_8088;

/// Where the frame buffer is: in the 32-bit view of video RAM, past the background plane's words at the start.
const FB: u32 = 0x10_0000;

/// A machine with a 32x16 frame buffer in 32-bit colour.
fn machine() -> Machine {
    let mut m = Machine::new();
    m.write32(FB_X_CLIP, 31 << 16).unwrap();
    m.write32(FB_Y_CLIP, 15 << 16).unwrap();
    m.write32(FB_W_CTRL, 6).unwrap(); // ARGB8888
    m.write32(FB_W_SOF1, FB).unwrap();
    m.write32(FB_W_LINESTRIDE, 32 * 4 / 8).unwrap();
    m.write32(FB_R_CTRL, 3 << 2 | 1).unwrap(); // 32-bit, on
    m.write32(FB_R_SIZE, 31 | 15 << 10).unwrap(); // 32 words of one pixel, 16 lines
    m.write32(FB_R_SOF1, FB).unwrap();
    m.write32(ISP_BACKGND_D, 0).unwrap();
    m
}

fn vertex(x: f32, y: f32, z: f32, color: [f32; 4]) -> Vertex {
    Vertex { x, y, z, base: color, ..Vertex::default() }
}

/// Opaque, untextured, Gouraud, depth "greater or equal", no culling.
fn header() -> Header {
    Header { pcw: 0x8000_0002, isp: 6 << 29 | 1 << 23, tsp: 0, ..Header::default() }
}

fn strip(header: Header, v: Vec<Vertex>) -> Strip {
    Strip { header, vertices: v, sprite: false }
}

fn render(m: &mut Machine, lists: [Vec<Strip>; 5]) -> Vec<u32> {
    let Machine { pvr, vram, holly, .. } = m;
    pvr.render(vram, holly, &lists, &[]);
    // Read the 32x16 picture back from the frame buffer.
    (0..32 * 16).map(|i| m.read32(0xA500_0000 + FB + 4 * i).unwrap()).collect()
}

fn render_with_volumes(m: &mut Machine, lists: [Vec<Strip>; 5], volumes: &[Volume]) -> Vec<u32> {
    let Machine { pvr, vram, holly, .. } = m;
    pvr.render(vram, holly, &lists, volumes);
    (0..32 * 16).map(|i| m.read32(0xA500_0000 + FB + 4 * i).unwrap()).collect()
}

fn lists(opaque: Vec<Strip>) -> [Vec<Strip>; 5] {
    [opaque, vec![], vec![], vec![], vec![]]
}

const RED: [f32; 4] = [1.0, 1.0, 0.0, 0.0];
const BLUE: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

#[test]
fn a_flat_triangle_fills_its_pixels_and_leaves_the_background() {
    let mut m = machine();
    let t = strip(header(), vec![vertex(2.0, 2.0, 1.0, RED), vertex(12.0, 2.0, 1.0, RED), vertex(2.0, 12.0, 1.0, RED)]);
    let px = render(&mut m, lists(vec![t]));
    assert_eq!(px[4 * 32 + 4], 0xFFFF_0000, "inside");
    assert_eq!(px[3 * 32 + 20] & 0xFF_FFFF, 0, "outside: the background is black");
    assert_eq!(px[14 * 32 + 14] & 0xFF_FFFF, 0);
    assert!(m.pvr.pixels > 30 && m.pvr.triangles == 1);
}

#[test]
fn the_depth_test_keeps_the_nearer_surface_whatever_the_order() {
    let mut m = machine();
    let near = strip(header(), vec![vertex(0.0, 0.0, 2.0, BLUE), vertex(31.0, 0.0, 2.0, BLUE), vertex(0.0, 15.0, 2.0, BLUE)]);
    let far = strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(31.0, 0.0, 1.0, RED), vertex(0.0, 15.0, 1.0, RED)]);
    let first = render(&mut m, lists(vec![near.clone(), far.clone()]));
    let second = render(&mut m, lists(vec![far, near]));
    assert_eq!(first[2 * 32 + 2], 0xFF00_00FF);
    assert_eq!(first, second);
}

#[test]
fn gouraud_shading_blends_the_vertex_colours() {
    let mut m = machine();
    let t = strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(32.0, 0.0, 1.0, BLUE), vertex(0.0, 16.0, 1.0, RED)]);
    let px = render(&mut m, lists(vec![t]));
    let (left, right) = (px[0], px[28]);
    assert!((left >> 16 & 255) > 200 && (left & 255) < 30, "{left:#x}");
    assert!((right & 255) > 180 && (right >> 16 & 255) < 70, "{right:#x}");
}

#[test]
fn culling_drops_one_winding() {
    let mut m = machine();
    let tri = vec![vertex(2.0, 2.0, 1.0, RED), vertex(12.0, 2.0, 1.0, RED), vertex(2.0, 12.0, 1.0, RED)];
    let drawn = |m: &mut Machine, cull: u32, tri: Vec<Vertex>| {
        let mut h = header();
        h.isp |= cull << 27;
        render(m, lists(vec![strip(h, tri)]))[4 * 32 + 4] == 0xFFFF_0000
    };
    let mut flipped = tri.clone();
    flipped.swap(1, 2);
    assert!(drawn(&mut m, 0, tri.clone()) && drawn(&mut m, 0, flipped.clone()), "no culling draws both");
    // Exactly one of the two windings survives each culling mode, and the modes keep opposite ones.
    let (a2, b2) = (drawn(&mut m, 2, tri.clone()), drawn(&mut m, 2, flipped.clone()));
    let (a3, b3) = (drawn(&mut m, 3, tri), drawn(&mut m, 3, flipped));
    assert_ne!(a2, b2);
    assert_ne!(a3, b3);
    assert_ne!(a2, a3);
}

#[test]
fn a_texture_in_twiddled_order_is_sampled_by_its_coordinates() {
    let mut m = machine();
    // An 8x8 RGB565 texture at 0x1000: the texel (x, y) is red if x < 4 and blue otherwise, stored twiddled.
    for y in 0..8u32 {
        for x in 0..8u32 {
            let v: u16 = if x < 4 { 0xF800 } else { 0x001F };
            let at = 0x1000 + 2 * twiddle(x, y, 8, 8);
            m.vram[at as usize..at as usize + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    let h = Header { pcw: 0x8000_0008 | 2, isp: 6 << 29 | 1 << 25, tsp: 1 << 6, tcw: 1 << 27 | (0x1000 / 8), ..Header::default() };
    let mk = |x: f32, y: f32, u: f32, v: f32| Vertex { x, y, z: 1.0, u, v, base: [1.0; 4], ..Vertex::default() };
    // A quad over the whole picture, u from 0 to 1 across it.
    let quad = strip(h, vec![mk(0.0, 0.0, 0.0, 0.0), mk(32.0, 0.0, 1.0, 0.0), mk(0.0, 16.0, 0.0, 1.0), mk(32.0, 16.0, 1.0, 1.0)]);
    let px = render(&mut m, lists(vec![quad]));
    assert_eq!(px[8 * 32 + 3], 0xFFFF_0000, "left half red");
    assert_eq!(px[8 * 32 + 28], 0xFF00_00FF, "right half blue");
}

#[test]
fn punch_through_holes_are_cut_by_the_texture_alpha_even_when_the_polygon_does_not_use_alpha() {
    let mut m = machine();
    m.write32(0xA05F_811C, 0x80).unwrap(); // PT_ALPHA_REF
    // An 8x8 ARGB1555 texture: transparent on the left half, opaque green on the right.
    for y in 0..8u32 {
        for x in 0..8u32 {
            let v: u16 = if x < 4 { 0x7C00 } else { 0x83E0 };
            let at = 0x1000 + 2 * twiddle(x, y, 8, 8);
            m.vram[at as usize..at as usize + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    // Modulate, "use alpha" clear.
    let h = Header { pcw: 0x8000_0008 | 2, isp: 6 << 29 | 1 << 25, tsp: 1 << 6, tcw: 0x1000 / 8, ..Header::default() };
    let mk = |x: f32, y: f32, u: f32, v: f32| Vertex { x, y, z: 1.0, u, v, base: [1.0; 4], ..Vertex::default() };
    let quad = strip(h, vec![mk(0.0, 0.0, 0.0, 0.0), mk(32.0, 0.0, 1.0, 0.0), mk(0.0, 16.0, 0.0, 1.0), mk(32.0, 16.0, 1.0, 1.0)]);
    let px = render(&mut m, [vec![], vec![], vec![], vec![], vec![quad]]);
    assert_eq!(px[8 * 32 + 3], 0, "the hole shows the background");
    assert_eq!(px[8 * 32 + 28], 0xFF00_FF00, "the rest is drawn");
}

#[test]
fn clearing_use_alpha_drops_the_vertex_alpha_but_not_the_textures() {
    let mut m = machine();
    // The same texture: transparent on the left half, opaque green on the right.
    for y in 0..8u32 {
        for x in 0..8u32 {
            let v: u16 = if x < 4 { 0x7C00 } else { 0x83E0 };
            let at = 0x1000 + 2 * twiddle(x, y, 8, 8);
            m.vram[at as usize..at as usize + 2].copy_from_slice(&v.to_le_bytes());
        }
    }
    // Translucent list, source alpha over inverse source alpha, modulate, "use alpha" clear, a vertex alpha of 0.5.
    let h = Header { pcw: 0x8200_0008 | 2, isp: 6 << 29 | 1 << 25 | 1 << 26, tsp: 4 << 29 | 5 << 26 | 1 << 6, tcw: 0x1000 / 8, ..Header::default() };
    let mk = |x: f32, y: f32, u: f32, v: f32| Vertex { x, y, z: 1.0, u, v, base: [0.5, 1.0, 1.0, 1.0], ..Vertex::default() };
    let quad = strip(h, vec![mk(0.0, 0.0, 0.0, 0.0), mk(32.0, 0.0, 1.0, 0.0), mk(0.0, 16.0, 0.0, 1.0), mk(32.0, 16.0, 1.0, 1.0)]);
    let px = render(&mut m, [vec![], vec![], vec![quad], vec![], vec![]]);
    assert_eq!(px[8 * 32 + 3], 0, "the texture's transparent half shows what is behind");
    assert_eq!(px[8 * 32 + 28], 0xFF00_FF00, "the vertex alpha of one half does not thin the opaque half");
}

#[test]
fn translucent_polygons_blend_with_what_is_behind_them() {
    let mut m = machine();
    let back = strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(32.0, 0.0, 1.0, RED), vertex(0.0, 16.0, 1.0, RED)]);
    // Source alpha over inverse source alpha, with use-alpha set: 50% blue over red.
    let mut h = header();
    h.tsp = 4 << 29 | 5 << 26 | 1 << 20;
    h.isp |= 1 << 26; // no depth write
    let front = strip(h, vec![vertex(0.0, 0.0, 2.0, [0.5, 0.0, 0.0, 1.0]), vertex(32.0, 0.0, 2.0, [0.5, 0.0, 0.0, 1.0]), vertex(0.0, 16.0, 2.0, [0.5, 0.0, 0.0, 1.0])]);
    let px = render(&mut m, [vec![back], vec![], vec![front], vec![], vec![]]);
    let p = px[2 * 32 + 2];
    assert!((p >> 16 & 255).abs_diff(128) < 3 && (p & 255).abs_diff(128) < 3, "{p:#x}");
}

/// An opaque green plane at depth 1 and two half-transparent polygons over it that cover the whole picture:
/// blue nearer (depth 3) and red farther (depth 2), the nearer one sent first.
fn two_translucent_layers() -> [Vec<Strip>; 5] {
    let plane = |z: f32, c: [f32; 4], h: Header| strip(h, vec![vertex(0.0, 0.0, z, c), vertex(64.0, 0.0, z, c), vertex(0.0, 32.0, z, c)]);
    let green = plane(1.0, [1.0, 0.0, 1.0, 0.0], header());
    let mut h = header();
    h.tsp = 4 << 29 | 5 << 26 | 1 << 20;
    h.isp |= 1 << 26;
    let blue = plane(3.0, [0.5, 0.0, 0.0, 1.0], h.clone());
    let red = plane(2.0, [0.5, 1.0, 0.0, 0.0], h);
    [vec![green], vec![], vec![blue, red], vec![], vec![]]
}

#[test]
fn translucent_polygons_are_blended_farthest_first_whatever_the_order_they_were_sent_in() {
    // ISP_FEED_CFG bit 0 clear: the chip sorts them at each pixel. Red over green first, then blue over that.
    let mut m = machine();
    let p = render(&mut m, two_translucent_layers())[2 * 32 + 2];
    let (r, g, b) = (p >> 16 & 255, p >> 8 & 255, p & 255);
    assert!(r.abs_diff(64) < 3 && g.abs_diff(64) < 3 && b.abs_diff(128) < 3, "{p:#x}");
}

#[test]
fn pre_sorted_translucent_polygons_are_blended_in_the_order_they_were_sent() {
    // ISP_FEED_CFG bit 0 set: the program sorted them. Blue over green first, then red over that.
    let mut m = machine();
    m.write32(0xA05F_8098, 1).unwrap();
    let p = render(&mut m, two_translucent_layers())[2 * 32 + 2];
    let (r, g, b) = (p >> 16 & 255, p >> 8 & 255, p & 255);
    assert!(r.abs_diff(128) < 3 && g.abs_diff(64) < 3 && b.abs_diff(64) < 3, "{p:#x}");
}

#[test]
fn a_translucent_polygon_behind_an_opaque_one_is_hidden() {
    let mut m = machine();
    let plane = |z: f32, c: [f32; 4], h: Header| strip(h, vec![vertex(0.0, 0.0, z, c), vertex(64.0, 0.0, z, c), vertex(0.0, 32.0, z, c)]);
    let opaque = plane(2.0, [1.0, 0.0, 1.0, 0.0], header());
    let mut h = header();
    h.tsp = 4 << 29 | 5 << 26 | 1 << 20;
    h.isp |= 1 << 26;
    let behind = plane(1.0, [1.0, 0.0, 0.0, 1.0], h);
    let p = render(&mut m, [vec![opaque], vec![], vec![behind], vec![], vec![]])[2 * 32 + 2];
    assert_eq!(p & 0x00FF_FFFF, 0x0000_FF00, "{p:#x}");
}

/// A white opaque plane at depth 1 that can be shadowed, over the whole picture.
fn shadable_plane() -> Strip {
    let h = Header { pcw: 0x8000_0002 | 1 << 7, ..header() };
    let white = [1.0; 4];
    strip(h, vec![vertex(0.0, 0.0, 1.0, white), vertex(64.0, 0.0, 1.0, white), vertex(0.0, 32.0, 1.0, white), vertex(64.0, 32.0, 1.0, white)])
}

fn triangle(x0: f32, y0: f32, x1: f32, y1: f32, x2: f32, y2: f32, z: f32) -> [[f32; 3]; 3] {
    [[x0, y0, z], [x1, y1, z], [x2, y2, z]]
}

#[test]
fn a_volume_ended_by_inside_last_polygon_darkens_what_it_covers_in_front_of_the_surface() {
    let mut m = machine();
    m.write32(0xA05F_8074, 0x80).unwrap(); // FPU_SHAD_SCALE: half
    // A triangle in front of the plane over the left of the picture, then the "last polygon" behind the plane over
    // a patch on the right: only the first one toggles the volume bit, and both are covered at the end.
    let left = Volume { isp: 0, last: false, triangles: vec![triangle(0.0, 0.0, 16.0, 0.0, 0.0, 16.0, 2.0), triangle(16.0, 0.0, 16.0, 16.0, 0.0, 16.0, 2.0)] };
    let patch = Volume { isp: 1 << 29, last: true, triangles: vec![triangle(24.0, 0.0, 32.0, 0.0, 24.0, 16.0, 0.5)] };
    let px = render_with_volumes(&mut m, lists(vec![shadable_plane()]), &[left, patch]);
    assert_eq!(px[8 * 32 + 4] & 0x00FF_FFFF, 0x0080_8080, "shadowed: half the white");
    assert_eq!(px[8 * 32 + 28], 0xFFFF_FFFF, "covered by the last polygon but behind the surface: untouched");
    assert_eq!(px[8 * 32 + 20], 0xFFFF_FFFF, "not covered at all");
}

#[test]
fn a_volume_with_no_closing_instruction_and_a_polygon_without_the_shadow_bit_are_left_alone() {
    let mut m = machine();
    m.write32(0xA05F_8074, 0x80).unwrap();
    let open = Volume { isp: 0, last: false, triangles: vec![triangle(0.0, 0.0, 16.0, 0.0, 0.0, 16.0, 2.0)] };
    let px = render_with_volumes(&mut m, lists(vec![shadable_plane()]), &[open]);
    assert_eq!(px[4 * 32 + 2], 0xFFFF_FFFF, "never folded into a result");
    // The same volume, closed, over a plane that cannot be shadowed.
    let h = Header { pcw: 0x8000_0002, ..header() };
    let plain = strip(h, vec![vertex(0.0, 0.0, 1.0, [1.0; 4]), vertex(64.0, 0.0, 1.0, [1.0; 4]), vertex(0.0, 32.0, 1.0, [1.0; 4])]);
    let closed = Volume { isp: 1 << 29, last: true, triangles: vec![triangle(0.0, 0.0, 16.0, 0.0, 0.0, 16.0, 2.0)] };
    let px = render_with_volumes(&mut m, lists(vec![plain]), &[closed]);
    assert_eq!(px[4 * 32 + 2], 0xFFFF_FFFF, "no shadow bit, no shadow");
}

#[test]
fn drawing_on_several_threads_gives_the_same_picture_as_one() {
    // Opaque overlap, two translucent layers sent nearer first, and a shadow, over a picture of two bands.
    let scene = || {
        let plane = |z: f32, c: [f32; 4], h: Header| strip(h, vec![vertex(0.0, 0.0, z, c), vertex(64.0, 0.0, z, c), vertex(0.0, 32.0, z, c)]);
        let mut shadable = header();
        shadable.pcw |= 1 << 7;
        let mut translucent = header();
        translucent.tsp = 4 << 29 | 5 << 26 | 1 << 20;
        translucent.isp |= 1 << 26;
        let opaque = vec![plane(1.0, [1.0, 0.9, 0.8, 0.7], shadable), strip(header(), vec![vertex(4.0, 3.0, 1.5, RED), vertex(30.0, 6.0, 1.5, RED), vertex(10.0, 14.0, 1.5, RED)])];
        let layers = vec![plane(3.0, [0.5, 0.0, 0.0, 1.0], translucent.clone()), plane(2.0, [0.5, 1.0, 0.0, 0.0], translucent)];
        [opaque, vec![], layers, vec![], vec![]]
    };
    let volumes = vec![
        Volume { isp: 0, last: false, triangles: vec![triangle(0.0, 0.0, 20.0, 0.0, 0.0, 12.0, 2.0)] },
        Volume { isp: 1 << 29, last: true, triangles: vec![triangle(26.0, 0.0, 32.0, 0.0, 26.0, 8.0, 0.5)] },
    ];
    let draw = |threads: usize| {
        let mut m = machine();
        m.write32(0xA05F_8074, 0x80).unwrap();
        m.pvr.threads = threads;
        let picture = render_with_volumes(&mut m, scene(), &volumes);
        (picture, m.pvr.triangles, m.pvr.pixels)
    };
    let one = draw(1);
    assert!(one.0.iter().any(|&p| p != one.0[0]), "the scene draws something");
    assert_eq!(draw(4), one);
    assert_eq!(draw(0), one);
}

#[test]
fn an_asynchronous_render_gives_the_same_picture_and_the_interrupts_come_when_the_chip_would_be_done() {
    let scene = || strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(32.0, 0.0, 1.0, RED), vertex(0.0, 16.0, 1.0, RED), vertex(32.0, 16.0, 1.0, RED)]);
    let mut sync = machine();
    sync.ta.strips[0].push(scene());
    sync.write32(0xA05F_8014, 0).unwrap(); // STARTRENDER
    let wanted = sync.picture();
    assert!(wanted.pixels.iter().any(|&p| p != 0));

    let mut m = machine();
    m.async_render = true;
    m.pvr.threads = 2;
    m.ta.strips[0].push(scene());
    m.write32(0xA05F_8014, 0).unwrap();
    assert_eq!(m.renders, 1);
    assert_eq!(m.read32(0xA500_0000 + FB + 4 * (2 * 32 + 2)).unwrap(), 0, "not in video RAM until the render is joined");
    // The chip takes longer than the synchronous 20,000 cycles for what was drawn.
    m.cycles += 20_000;
    m.tick();
    assert_eq!(m.holly.istnrm & 7, 0, "still drawing");
    m.cycles += 100_000;
    m.tick();
    assert_eq!(m.holly.istnrm & 7, 7, "the ISP, TSP and video ends of the render");
    assert_eq!(m.picture(), wanted);
    assert_eq!(m.pvr.pixels, sync.pvr.pixels, "the renderer is back with its numbers");
    assert!(m.pvr.threads >= 1);
}

#[test]
fn async_render_preserves_padding_and_refreshes_texture_pages_on_the_next_draw() {
    let mut m = machine();
    m.async_render = true;
    m.write32(FB_W_LINESTRIDE, 17).unwrap(); // 128 active bytes, 8 bytes of padding.
    let h = Header { pcw: 0x8000_000a, isp: 6 << 29 | 1 << 25, tsp: 1 << 6, tcw: 1 << 27 | 0x200, ..Header::default() };
    let white = [1.0; 4];
    m.ta.strips[0].push(strip(h, vec![
        vertex(0.0, 0.0, 1.0, white),
        vertex(32.0, 0.0, 1.0, white),
        vertex(0.0, 16.0, 1.0, white),
    ]));
    let pixel = 0xA500_0000 + FB;
    m.write16(0xA400_1000, 0xf800).unwrap();
    m.write32(0xA05F_8014, 0).unwrap();
    m.write32(pixel + 128, 0x1234_5678).unwrap();
    // Same texture, using the interleaved window while the first draw is in flight.
    m.write16(0xA500_0800, 0x001f).unwrap();
    m.finish_render();
    assert_eq!(m.read32(pixel).unwrap(), 0xffff_0000);
    assert_eq!(m.read32(pixel + 128).unwrap(), 0x1234_5678);
    m.write32(0xA05F_8014, 0).unwrap();
    m.finish_render();
    assert_eq!(m.read32(pixel).unwrap(), 0xff00_00ff);
    m.vram[0x1000..0x1002].copy_from_slice(&0x07e0u16.to_le_bytes());
    m.write32(0xA05F_8014, 0).unwrap();
    m.finish_render();
    assert_eq!(m.read32(pixel).unwrap(), 0xff00_ff00);
}

#[test]
fn the_frame_buffer_goes_out_in_565_and_is_scanned_back() {
    let mut m = machine();
    m.write32(FB_W_CTRL, 1).unwrap(); // RGB565
    m.write32(FB_W_LINESTRIDE, 32 * 2 / 8).unwrap();
    m.write32(FB_R_CTRL, 1 << 2 | 1).unwrap();
    m.write32(FB_R_SIZE, 15 | 15 << 10).unwrap(); // 16 words of two pixels = 32 pixels, 16 lines
    let t = strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(32.0, 0.0, 1.0, RED), vertex(0.0, 16.0, 1.0, RED)]);
    let Machine { pvr, vram, holly, .. } = &mut m;
    pvr.render(vram, holly, &lists(vec![t]), &[]);
    // A red pixel is 0xF800 in the frame buffer, and a pixel nothing drew is black.
    assert_eq!(m.read16(0xA500_0000 + FB + 2 * 2).unwrap(), 0xF800);
    let picture = m.picture();
    assert_eq!((picture.width, picture.height), (32, 16));
    assert_eq!(picture.pixels[2 * 32 + 2], 0xFFFF_0000);
    assert_eq!(picture.pixels[15 * 32 + 30] & 0xFF_FFFF, 0);
}

#[test]
fn twiddling_interleaves_the_bits_with_y_low() {
    // The first four texels of a twiddled texture are (0,0), (0,1), (1,0), (1,1).
    assert_eq!([(0, 0), (0, 1), (1, 0), (1, 1)].map(|(x, y)| twiddle(x, y, 8, 8)), [0, 1, 2, 3]);
    assert_eq!(twiddle(0, 2, 8, 8), 4, "y's second bit is bit 2");
    assert_eq!(twiddle(2, 0, 8, 8), 8, "x's is bit 3");
    // A wide texture continues linearly along x after the square part.
    assert_eq!(twiddle(8, 0, 16, 8), 64);
}

#[test]
fn the_frame_buffer_is_in_the_32_bit_view_and_leaves_textures_in_the_64_bit_one_alone() {
    let mut m = machine();
    // The frame buffer at 32-bit address FB takes every other word of the 64-bit area from FB * 2: the words in
    // between belong to the other bank. A texture word there must survive a render.
    // Words of texture data at 64-bit offsets 4 mod 8 inside the frame buffer's range of the 64-bit area.
    let marker_at = |i: u32| FB * 2 + 8 * i + 8 * 64 + 4;
    for i in 0..32u32 {
        m.vram[marker_at(i) as usize..][..4].copy_from_slice(&(0xAB00 + i).to_le_bytes());
    }
    let t = strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(32.0, 0.0, 1.0, RED), vertex(0.0, 16.0, 1.0, RED)]);
    render(&mut m, lists(vec![t]));
    // The first pixel went to 32-bit address FB, which is the 64-bit offset FB * 2, and the word after it in
    // the 64-bit area (the other bank's) is not touched.
    assert_eq!(m.vram[(FB * 2) as usize..][..4], 0xFFFF_0000u32.to_le_bytes());
    assert_eq!(m.vram[(FB * 2 + 4) as usize..][..4], [0; 4], "the other bank's word is not touched");
    for i in 0..4u32 {
        assert_eq!(m.vram[(marker_at(i)) as usize..][..4], (0xAB00 + i).to_le_bytes());
    }
}

#[test]
fn host_scanout_matches_argb_with_padding_and_bank_crossings() {
    let mut m = machine();
    let mut out = vec![0xaaaa; 2048];
    for base in [0x3f_fff8, 0x7f_fff8] {
        m.write32(FB_R_SOF1, base).unwrap();
        m.write32(FB_R_SIZE, 31 | 7 << 10 | 3 << 20).unwrap();
        for i in 0..280u32 {
            m.write32(0xa500_0000 | ((base + i * 4) & 0x7f_ffff), i.wrapping_mul(0x87ab_cdef)).unwrap();
        }
        for format in 0..4 {
            m.write32(FB_R_CTRL, format << 2 | 1).unwrap();
            let picture = m.picture();
            assert_eq!(m.scan_rgb565(&mut out), Some((picture.width, picture.height)));
            let expected: Vec<_> = picture.pixels.iter().map(|p| {
                ((p >> 8 & 0xf800) | (p >> 5 & 0x7e0) | (p >> 3 & 31)) as u16
            }).collect();
            assert_eq!(out, expected);
        }
    }
}

#[test]
fn render_timing_bounds_opaque_overdraw_but_counts_blended_layers() {
    use dreamcast::pvr::Pvr;
    let m = machine();
    let t = strip(header(), vec![vertex(0.0, 0.0, 1.0, RED), vertex(32.0, 0.0, 1.0, RED), vertex(0.0, 16.0, 1.0, RED)]);
    let mut scene = lists(vec![t.clone(); 10]);
    assert_eq!(Pvr::estimate_pixels(&m.holly, &scene), 512);
    scene[2].push(t.clone());
    scene[4].push(t);
    assert_eq!(Pvr::estimate_pixels(&m.holly, &scene), 1024);
}
