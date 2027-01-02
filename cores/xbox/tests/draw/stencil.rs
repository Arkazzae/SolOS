use super::*;

const KEEP: u32 = 0x1e00;
const REPLACE: u32 = 0x1e01;

fn setup(initial: u32) -> Rig {
    let mut r = Rig::new(0xff00_0000);
    r.memory.write32(0x8000_0000 + ZETA, initial).unwrap();
    r.send(0x032c, 1);
    r.send(0x0360, 0xff);
    r.send(0x0364, 0x207);
    r.send(0x0368, 0xfe);
    r.send(0x036c, 0xff);
    r.send(0x0370, KEEP);
    r.send(0x0374, KEEP);
    r.send(0x0378, REPLACE);
    r
}

fn read(r: &Rig) -> u32 {
    r.memory.read_physical32(ZETA).unwrap()
}

fn draw(r: &mut Rig, z: f32, expected_pixels: u64) {
    let effect = r.strip(&quad(0., 0., 1., 1., z), &[0xffff_ffff; 4]).unwrap();
    assert_eq!(effect, Effect::Draw { primitive: 6, vertices: 4, pixels: expected_pixels });
}

#[test]
fn masked_replace_keeps_depth_when_only_stencil_is_enabled() {
    let mut r = setup(0x1234_56a9);
    r.send(0x0360, 3);
    r.send(0x036c, 3);
    r.send(0x035c, 1); // Z writes have no effect without a depth test.
    draw(&mut r, 100., 1);
    assert_eq!(read(&r), 0x1234_56aa);
    assert_eq!(r.pixel(0, 0), 0xffff_ffff);
}

#[test]
fn fail_depth_fail_and_pass_choose_distinct_ops() {
    let mut r = setup(0x0000_6401);
    r.send(0x030c, 1);
    r.send(0x0354, 0x201); // z < stored z
    r.send(0x035c, 1);
    r.send(0x0368, 0xf2);
    r.send(0x036c, 0xf);
    r.send(0x0364, 0x201); // masked reference < masked stored value
    r.send(0x0370, 0x150a); // invert on stencil fail
    r.send(0x0374, 0x1e03); // decrement on depth fail
    draw(&mut r, 30., 0);
    assert_eq!(read(&r), 0x0000_64fe);
    draw(&mut r, 101., 0);
    assert_eq!(read(&r), 0x0000_64fd);
    assert_eq!(r.pixel(0, 0), 0xff00_0000);
    draw(&mut r, 30., 1);
    assert_eq!(read(&r), 0x0000_1ef2);
    assert_eq!(r.pixel(0, 0), 0xffff_ffff);
}

#[test]
fn alpha_rejection_precedes_stencil_and_the_color_mask_does_not_gate_it() {
    let mut r = setup(0xaabb_cc33);
    r.send(0x0300, 1);
    r.send(0x033c, 0x200);
    draw(&mut r, 1., 0);
    assert_eq!(read(&r), 0xaabb_cc33);
    r.send(0x0300, 0);
    r.send(0x0358, 0);
    draw(&mut r, 1., 1);
    assert_eq!(r.pixel(0, 0), 0xff00_0000);
    assert_eq!(read(&r), 0xaabb_ccfe);
}

#[test]
fn stencil_ops_handle_saturation_wrap_and_the_write_mask() {
    for (op, initial, expected) in [
        (0x1e02, 0xff, 0xff), (0x1e03, 0, 0),
        (0x8507, 0xff, 0), (0x8508, 0, 0xff),
        (0x1e00, 0x30, 0x30), (0, 0x99, 0), (0x150a, 0x3c, 0xc3),
    ] {
        let mut r = setup(initial);
        r.send(0x0378, op);
        draw(&mut r, 1., 1);
        assert_eq!(read(&r), expected, "op {op:x}");
    }
    let mut r = setup(0x0f);
    r.send(0x0360, 0xf0);
    r.send(0x0378, 0x8507);
    draw(&mut r, 0., 1);
    assert_eq!(read(&r), 0x1f);
}

#[test]
fn unsupported_stencil_state_is_rejected_before_writes() {
    let mut r = setup(0x0102_0304);
    r.send(0x0378, 0x1234);
    assert_eq!(r.strip(&quad(0., 0., 1., 1., 0.), &[0; 4]),
               Err(Error::Unsupported("stencil operation")));
    r.send(0x0378, KEEP);
    r.send(0x0208, 0x118); // Z16 has no stencil byte.
    assert_eq!(r.strip(&quad(0., 0., 1., 1., 0.), &[0; 4]),
               Err(Error::Unsupported("stencil requires Z24S8")));
    assert_eq!(read(&r), 0x0102_0304);
}
