//! Incomplete PRIM examples and auto-increasing vertex pointer are exercised by
//! PSP hardware gpu/primitives/{triangles,continue}.cpp. Our fixtures are synthetic.
use psp::{
    Memory,
    ge::{Ge, GeError, GeStop, ListStatus, framebuffer_rgba},
    memory::{USER_BASE, USER_END},
};
const LIST: u32 = USER_BASE + 0x4000;
const VERTICES: u32 = USER_BASE + 0x10000;
const INDICES: u32 = USER_BASE + 0x18000;
const THROUGH: u32 = (1 << 23) | (3 << 7) | (7 << 2);
fn cmd(op: u32, value: u32) -> u32 {
    op << 24 | value & 0xffffff
}
fn xy(x: u32, y: u32) -> u32 {
    x | (y << 10)
}
fn words(m: &mut Memory, a: u32, v: &[u32]) {
    m.load(
        a,
        &v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>(),
    )
    .unwrap();
}
fn base() -> Vec<u32> {
    vec![
        cmd(0x9c, 0),
        cmd(0x9d, 64),
        cmd(0xd2, 3),
        cmd(0x15, 0),
        cmd(0x16, xy(3, 3)),
        cmd(0xd4, 0),
        cmd(0xd5, xy(3, 3)),
        cmd(0x10, (VERTICES >> 8) & 0xf0000),
        cmd(0x01, VERTICES),
        cmd(0x12, THROUGH),
        cmd(0x1e, 1),
    ]
}
fn vertex(m: &mut Memory, index: u32, color: u32, x: f32, y: f32) {
    let mut v = color.to_le_bytes().to_vec();
    for f in [x, y, 0.0] {
        v.extend_from_slice(&f.to_le_bytes());
    }
    m.load(VERTICES + index * 16, &v).unwrap();
}
fn setup() -> (Ge, Memory) {
    let mut m = Memory::new();
    vertex(&mut m, 0, 0xff0000ff, 1.0, 1.0);
    vertex(&mut m, 1, 0xff00ff00, 2.0, 2.0);
    vertex(&mut m, 2, 0xffff0000, 3.0, 3.0);
    (Ge::new(), m)
}
fn run(g: &mut Ge, m: &mut Memory, mut code: Vec<u32>) -> Result<u32, GeError> {
    code.extend([cmd(0x0f, 7), cmd(0x0c, 0)]);
    words(m, LIST, &code);
    let id = g.enqueue(LIST, 0)?;
    assert_eq!(g.run(m, 1000)?.reason, GeStop::Finished { id, signal: 7 });
    assert_eq!(g.list_status(id)?, ListStatus::Done);
    Ok(id)
}
fn pixel(m: &Memory, x: usize, y: usize) -> [u8; 3] {
    let b = framebuffer_rgba(m, 0x04000000, 64, 4, 4, 3).unwrap();
    b[(y * 4 + x) * 4..(y * 4 + x) * 4 + 3].try_into().unwrap()
}
#[test]
fn incomplete_triangle_consumes_one_vertex_without_accessing_unused_zero_texture() {
    let (mut g, mut m) = setup();
    m.fill(0x04000000, 64 * 4 * 4, 0xa5).unwrap();
    let before = m.read_copy(0x04000000, 64 * 4 * 4).unwrap();
    let mut code = base();
    code.push(cmd(0x04, (3 << 16) | 1));
    run(&mut g, &mut m, code).unwrap();
    assert_eq!(m.read_copy(0x04000000, 64 * 4 * 4).unwrap(), before);
    assert_eq!(g.stats().draw_calls, 1);
    assert_eq!(g.stats().primitives, 0);
    assert_eq!(g.stats().pixels, 0);
}
#[test]
fn next_nonindexed_draw_uses_the_advanced_vaddr_without_setting_another_address() {
    let (mut g, mut m) = setup();
    let mut code = base();
    code.extend([cmd(0x04, (3 << 16) | 1), cmd(0x1e, 0), cmd(0x04, 1)]);
    run(&mut g, &mut m, code).unwrap();
    assert_eq!(pixel(&m, 2, 2), [0, 255, 0]);
    assert_eq!(pixel(&m, 1, 1), [0; 3]);
    assert_eq!(g.stats().draw_calls, 2);
    assert_eq!(g.stats().primitives, 1);
}
#[test]
fn indexed_incomplete_draw_advances_only_iaddr_for_all_supported_index_sizes() {
    for (kind, size) in [(1, 1usize), (2, 2), (3, 4)] {
        let (mut g, mut m) = setup();
        let mut data = Vec::new();
        for index in [2u32, 1] {
            data.extend_from_slice(&index.to_le_bytes()[..size]);
        }
        m.load(INDICES, &data).unwrap();
        let mut code = base();
        code.extend([
            cmd(0x02, INDICES),
            cmd(0x12, THROUGH | (kind << 11)),
            cmd(0x04, (3 << 16) | 1),
            cmd(0x1e, 0),
            cmd(0x04, 1),
            cmd(0x12, THROUGH),
            cmd(0x04, 1),
        ]);
        run(&mut g, &mut m, code).unwrap();
        assert_eq!(pixel(&m, 2, 2), [0, 255, 0], "index kind {kind}");
        assert_eq!(pixel(&m, 1, 1), [255, 0, 0]);
        assert_eq!(pixel(&m, 3, 3), [0; 3]);
        assert_eq!(g.stats().primitives, 2);
    }
}
#[test]
fn every_supported_incomplete_primitive_still_consumes_its_declared_vertices() {
    for (primitive, count) in [
        (1, 1),
        (2, 1),
        (3, 1),
        (3, 2),
        (4, 1),
        (4, 2),
        (5, 1),
        (5, 2),
        (6, 1),
    ] {
        let (mut g, mut m) = setup();
        let mut code = base();
        code.extend([
            cmd(0x04, (primitive << 16) | count),
            cmd(0x1e, 0),
            cmd(0x04, 1),
        ]);
        run(&mut g, &mut m, code).unwrap();
        let (position, color) = if count == 1 {
            (2, [0, 255, 0])
        } else {
            (3, [0, 0, 255])
        };
        assert_eq!(
            pixel(&m, position, position),
            color,
            "primitive {primitive}, count {count}"
        );
        assert_eq!(g.stats().primitives, 1);
    }
}
#[test]
fn full_geometry_with_invalid_texture_is_still_an_explicit_error() {
    for (primitive, count) in [(0, 1), (1, 2), (2, 2), (3, 3), (4, 3), (5, 3), (6, 2)] {
        let (mut g, mut m) = setup();
        let before = m.read_copy(0x04000000, 64 * 4 * 4).unwrap();
        let mut code = base();
        code.push(cmd(0x04, (primitive << 16) | count));
        assert_eq!(
            run(&mut g, &mut m, code),
            Err(GeError::Invalid("invalid texture stride"))
        );
        assert_eq!(g.stats().draw_calls, 0);
        assert_eq!(g.stats().pixels, 0);
        assert_eq!(m.read_copy(0x04000000, 64 * 4 * 4).unwrap(), before);
    }
}
#[test]
fn incomplete_geometry_does_not_hide_bad_submitted_vertex_or_index_reads() {
    for indexed in [false, true] {
        let (mut g, mut m) = setup();
        let mut code = base();
        code.push(cmd(0x10, ((USER_END - 1) >> 8) & 0xf0000));
        if indexed {
            code.extend([cmd(0x02, USER_END - 2), cmd(0x12, THROUGH | (3 << 11))]);
        } else {
            code.push(cmd(0x01, USER_END - 8));
        }
        code.push(cmd(0x04, (3 << 16) | 1));
        assert!(matches!(run(&mut g, &mut m, code), Err(GeError::Memory(_))));
        assert_eq!(g.stats().draw_calls, 0);
    }
}
#[test]
fn a_real_triangle_following_the_incomplete_command_still_rasterizes() {
    let (mut g, mut m) = setup();
    for (index, x, y) in [(1, 0.0, 0.0), (2, 0.0, 4.0), (3, 4.0, 0.0)] {
        vertex(&mut m, index, 0xff00ff00, x, y);
    }
    let mut code = base();
    code.extend([
        cmd(0x04, (3 << 16) | 1),
        cmd(0x1e, 0),
        cmd(0x04, (3 << 16) | 3),
    ]);
    run(&mut g, &mut m, code).unwrap();
    assert_eq!(g.stats().draw_calls, 2);
    assert_eq!(g.stats().primitives, 1);
    assert!(g.stats().pixels > 0);
    assert_eq!(pixel(&m, 0, 0), [0, 255, 0]);
}
#[test]
fn continue_primitive_is_not_silently_treated_as_incomplete_geometry() {
    let (mut g, mut m) = setup();
    let mut code = base();
    code.push(cmd(0x04, (7 << 16) | 1));
    assert!(matches!(
        run(&mut g, &mut m, code),
        Err(GeError::Unsupported {
            feature: "primitive type",
            ..
        })
    ));
    assert_eq!(g.stats().draw_calls, 0);
}
