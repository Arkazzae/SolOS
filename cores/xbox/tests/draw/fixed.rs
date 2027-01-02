use super::*;

#[test]
fn fixed_draw_maps_to_the_viewport_and_the_vertex_program_survives() {
    let mut rig = Rig::new(0);
    rig.send(0x1e94, 4);
    let composite = [
        [2.0, 0.0, 0.0, 1.0],
        [0.0, 2.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    for (i, &v) in composite.iter().flatten().enumerate() {
        rig.send(0x0680 + 4 * i as u16, float(v));
    }
    rig.send(0x0a20, float(1.0));
    let rect = quad(0.0, 0.0, 2.0, 2.0, 0.0);
    let effect = rig.strip(&rect, &[0xffff_8000; 4]).unwrap();
    assert_eq!(effect, Effect::Draw { primitive: 6, vertices: 4, pixels: 16 });
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let inside = (2..6).contains(&x) && (1..5).contains(&y);
            assert_eq!(rig.pixel(x, y), if inside { 0xffff_8000 } else { 0 });
        }
    }
    rig.send(0x1e94, 6);
    rig.strip(&rect, &[0xff00_ff00; 4]).unwrap();
    assert_eq!(rig.pixel(0, 0), 0xff00_ff00);
    assert_eq!(rig.pixel(2, 1), 0xffff_8000);
}
