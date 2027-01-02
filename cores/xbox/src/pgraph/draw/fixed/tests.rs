//! Synthetic Kelvin fixed-function state tests.

use super::*;

const ID: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

fn put(state: &mut State, base: u16, values: &[f32]) {
    for (i, &v) in values.iter().enumerate() {
        state.latch.insert(base + i as u16 * 4, v.to_bits());
    }
}

fn init() -> State {
    let mut state = State::default();
    put(&mut state, 0x0680, ID.as_flattened());
    state
}

fn input(p: Vec4) -> [Vec4; 16] {
    let mut v = [[0.0, 0.0, 0.0, 1.0]; 16];
    v[0] = p;
    v[3] = [1.0; 4];
    v
}

fn one(state: &State, input: [Vec4; 16]) -> Vertex {
    transform(state, 5, &[input]).unwrap().1[0]
}

#[test]
fn fixed_points_use_eye_distance_and_clip_as_independent_vertices() {
    let mut s = init();
    put(&mut s, 0x0480, ID.as_flattened());
    s.latch.insert(0x0318, 1);
    s.latch.insert(0x1d78, 1);
    put(&mut s, 0x0394, &[0.0, 10.0]);
    put(&mut s, 0x0a30, &[0.0, 0.0, 1.0, 5.0, 5.0, 5.0, 0.0, 1.0]);
    let points = [
        input([0.0, 0.0, 0.0, 1.0]),
        input([0.0, 0.0, -1.0, 1.0]),
        input([2.0, 2.0, 4.0, 1.0]),
    ];
    let (primitive, v) = transform(&s, 1, &points).unwrap();
    assert_eq!(primitive, 1);
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].point_size, 6.0);
    assert_eq!(v[1].point_size, 2.0);
}

#[test]
fn composite_has_viewport_scale_but_bias_follows_perspective_division() {
    let mut s = init();
    let mut composite = ID;
    composite[0] = [2.0, 0.0, 0.0, 10.0];
    composite[1] = [0.0, -3.0, 0.0, 8.0];
    put(&mut s, 0x0680, composite.as_flattened());
    put(&mut s, 0x0a20, &[0.53125, 0.53125, 0.0, 0.0]);
    put(&mut s, 0x0af0, &[320.0, -240.0, 16777215.0, 0.0]);
    let v = one(&s, input([4.0, 6.0, 7.0, 2.0]));
    assert_eq!(v.position, [14.5, -0.4375, 3.5, 2.0]);
    assert_eq!(v.diffuse, [1.0; 4]);
    assert_eq!(v.specular, [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn generated_last_skin_weight_blends_position_and_inverse_normal() {
    let mut s = init();
    let mut second = ID;
    second[0][3] = 4.0;
    put(&mut s, 0x0480, ID.as_flattened());
    put(&mut s, 0x04c0, second.as_flattened());
    put(&mut s, 0x0580, ID[..3].as_flattened());
    put(&mut s, 0x05c0, ID[..3].as_flattened());
    put(&mut s, 0x05c0, &[0.0, 1.0, 0.0, 25.0]);
    s.latch.extend([(0x0328, 1), (0x03c0, 0x8511), (0x03c4, 0x8511)]);
    let mut a = input([1.0, 0.0, 1.0, 1.0]);
    a[1] = [0.25, 0.125, 0.0, 1.0];
    a[2] = [0.0, 1.0, 0.0, 1.0];
    let v = one(&s, a);
    assert_eq!(v.position, [4.0, 0.0, 1.0, 1.0]);
    assert_eq!(v.textures[0], [0.75, 1.0, 0.0, 1.0]);
    s.latch.insert(0x0328, 2);
    let v = one(&s, a);
    assert_eq!(v.position[3], 0.375);
    assert_eq!(v.textures[0], [0.125, 0.375, 0.0, 1.0]);
}

#[test]
fn texgen_blends_eye_object_and_input_then_applies_texture_matrix() {
    let mut s = init();
    let mut view = ID;
    view[0][3] = 4.0;
    put(&mut s, 0x0480, view.as_flattened());
    put(&mut s, 0x08c0, &ID[0]);
    put(&mut s, 0x08d0, &ID[0]);
    let mut texture = ID;
    texture[1][2] = 2.0;
    texture[3][0] = 0.5;
    put(&mut s, 0x0740, texture.as_flattened());
    s.latch.extend([(0x03e0, 0x2400), (0x03e4, 0x2401), (0x0428, 1)]);
    let mut a = input([2.0, 1.0, 0.0, 1.0]);
    a[11] = [1.0, 3.0, 7.0, 1.0];
    let v = one(&s, a);
    assert_eq!(v.position[0], 2.0);
    assert_eq!(v.textures[2], [6.0, 16.0, 7.0, 4.0]);
    assert_eq!(v.textures[0], a[9]);
}

#[test]
fn reflection_uses_transformed_unit_normal_and_viewer_mode() {
    let mut s = init();
    put(&mut s, 0x0480, ID.as_flattened());
    put(&mut s, 0x0580, ID[..3].as_flattened());
    s.latch.extend([(0x03a4, 1), (0x03d0, 0x8512), (0x03d4, 0x8512), (0x03d8, 0x8512)]);
    let mut a = input([3.0, 0.0, 4.0, 1.0]);
    a[2] = [0.0, 0.0, 2.0, 0.0];
    assert_eq!(one(&s, a).textures[1], [0.6, 0.0, -0.8, 1.0]);
    s.latch.insert(0x09cc, 1);
    assert_eq!(one(&s, a).textures[1], [0.0, 0.0, -1.0, 1.0]);
}

#[test]
fn directional_light_combines_material_and_vertex_sources() {
    let mut s = init();
    put(&mut s, 0x0580, ID[..3].as_flattened());
    put(&mut s, 0x0a10, &[0.0, 0.125, 0.0]);
    // Light 2. A non-unit direction is normalized, the half vector supplied.
    put(&mut s, 0x1100, &[0.125, 0.0, 0.0]);
    put(&mut s, 0x110c, &[1.0, 0.5, 2.0]);
    put(&mut s, 0x1118, &[0.25, 0.5, 0.0]);
    put(&mut s, 0x1128, &[0.0, 0.0, 1.0]);
    put(&mut s, 0x1134, &[0.0, 0.0, 2.0]);
    put(&mut s, 0x09e0, &[0.0, 0.0, 2.0]);
    s.latch.extend([(0x0314, 1), (0x03b8, 1), (0x03bc, 0x10), (0x0298, 0x10), (0x0294, 1)]);
    let mut a = input([1.0, 0.0, 1.0, 1.0]);
    a[2] = [0.0, 0.0, 1.0, 0.0];
    a[3] = [0.25, 0.5, 1.0, 0.125];
    a[4] = [0.0, 0.0, 0.0, 0.25];
    let v = one(&s, a);
    assert_eq!(v.diffuse, [0.375, 0.375, 1.0, 0.125]);
    assert_eq!(v.specular, [0.125, 0.25, 0.0, 1.0]);
    s.latch.insert(0x0294, 1 << 17);
    let v = one(&s, a);
    assert_eq!(v.diffuse, [0.5, 0.625, 1.0, 0.125]);
    assert_eq!(v.specular, a[4]);
    a[2][2] = -1.0;
    assert_eq!(one(&s, a).diffuse, [0.125, 0.125, 0.0, 0.125]);
}

#[test]
fn unlit_ambient_material_takes_vertex_color_and_constant_alpha() {
    let mut s = init();
    s.latch.extend([(0x0314, 1), (0x0298, 4)]);
    put(&mut s, 0x03a8, &[1.0, 0.5, 1.0, 0.75]);
    let mut a = input([1.0, 0.0, 1.0, 1.0]);
    a[3] = [0.125, 0.5, 1.0, 0.25];
    assert_eq!(one(&s, a).diffuse, [0.125, 0.25, 1.0, 0.75]);
}

#[test]
fn depth_clipping_cuts_the_strip_and_interpolates_varyings() {
    let mut s = init();
    s.latch.insert(0x1d78, 1);
    put(&mut s, 0x0394, &[0.0, 1.0]);
    let mut a = input([0.0, 0.0, -1.0, 1.0]);
    a[3] = [0.0; 4];
    let b = input([4.0, 0.0, 1.0, 1.0]);
    let c = input([0.0, 4.0, 1.0, 1.0]);
    let (mode, list) = transform(&s, 6, &[a, b, c]).unwrap();
    assert_eq!(mode, 5);
    assert_eq!(list.len(), 6);
    assert!(list.iter().all(|v| v.position[2] >= 0.0));
    let cut = list.iter().find(|v| v.position == [2.0, 0.0, 0.0, 1.0]).unwrap();
    assert_eq!(cut.diffuse, [0.5; 4]);
    assert!(transform(&s, 5, &[a; 3]).unwrap().1.is_empty());
    s.latch.insert(0x1d78, 0x11);
    let (mode, list) = transform(&s, 6, &[a, b, c]).unwrap();
    assert_eq!(mode, 6);
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].position[2], 0.0);
    assert_eq!(list[0].diffuse, [0.0; 4]);
}

#[test]
fn unsupported_or_incomplete_state_stops_before_drawing() {
    let mut s = init();
    let a = input([1.0, 1.0, 1.0, 1.0]);
    s.latch.insert(0x03cc, 0x8512);
    assert!(matches!(transform(&s, 5, &[a]), Err(Error::Unsupported("texture coordinate generation"))));
    s.latch.remove(&0x03cc);
    s.latch.insert(0x0328, 1);
    assert!(matches!(transform(&s, 5, &[a]), Err(Error::MissingState("model-view matrix"))));
    s.latch.insert(0x0328, 7);
    assert!(matches!(transform(&s, 5, &[a]), Err(Error::Unsupported("vertex skin mode"))));
    s.latch.insert(0x0328, 0);
    s.latch.extend([(0x0314, 1), (0x03bc, 2)]);
    assert!(matches!(transform(&s, 5, &[a]), Err(Error::Unsupported("positional vertex light"))));
}
