use psp::vfpu::{Vfpu, VfpuError};

fn instruction(destination: u8, source: u8, target: u8, lanes: usize) -> u32 {
    let size = lanes as u32 - 1;
    0xf280_0000
        | (u32::from(target) << 16)
        | (u32::from(source) << 8)
        | u32::from(destination)
        | ((size & 1) << 7)
        | ((size & 2) << 14)
}
fn load(v: &mut Vfpu, register: u8, values: [f32; 4]) {
    v.write_vector(register, 4, values.map(f32::to_bits))
        .unwrap();
}
fn run(a: [f32; 4], b: [f32; 4], lanes: usize, s: u32, t: u32, d: u32) -> [u32; 4] {
    let mut v = Vfpu::default();
    load(&mut v, 0, [99.0; 4]);
    load(&mut v, 4, a);
    load(&mut v, 8, b);
    v.write_control(0, s).unwrap();
    v.write_control(1, t).unwrap();
    v.write_control(2, d).unwrap();
    v.execute(instruction(0, 4, 8, lanes)).unwrap();
    assert_eq!(v.control[..3], [0xe4, 0xe4, 0]);
    v.read_vector(0, 4).unwrap()
}

#[test]
fn cross_and_quaternion_match_thirty_two_finite_hardware_vectors() {
    // vector.expected's old Inf cases disagree with the more precise nan_gen
    // fixture. Use its finite vectors here; exact Inf/NaN are checked below.
    let inputs = [
        [1.0, 2.0, 3.0, 4.0],
        [5.0, 6.0, -7.0, -8.0],
        [-1.0, -2.0, -3.0, -4.0],
        [-4.0, -5.0, 6.0, 7.0],
    ];
    let mut checked = 0;
    for line in include_str!("fixtures/vfpu-cross.expected")
        .lines()
        .filter(|line| !line.starts_with('#'))
    {
        let fields: Vec<_> = line.split_whitespace().collect();
        let i: usize = fields[1].parse().unwrap();
        let j: usize = fields[2].parse().unwrap();
        let lanes = if fields[0] == "vcrsp_t" { 3 } else { 4 };
        let expected: Vec<f32> = fields[3]
            .split(',')
            .map(|value| value.parse().unwrap())
            .collect();
        let actual = run(inputs[i], inputs[j], lanes, 0xe4, 0xe4, 0);
        for lane in 0..lanes {
            assert_eq!(
                f32::from_bits(actual[lane]),
                expected[lane],
                "{} {i} {j} lane{lane}",
                fields[0]
            );
        }
        if lanes == 3 {
            assert_eq!(actual[3], 99.0f32.to_bits());
        }
        checked += 1;
    }
    assert_eq!(checked, 32);
}

#[test]
fn cross_product_orientation_and_quaternion_identity_have_correct_operand_order() {
    let a = [1.0, 2.0, 3.0, 4.0];
    let b = [5.0, 7.0, 11.0, 13.0];
    assert_eq!(
        run(a, b, 3, 0xe4, 0xe4, 0).map(f32::from_bits),
        [1.0, 4.0, -3.0, 99.0]
    );
    assert_eq!(
        run(b, a, 3, 0xe4, 0xe4, 0).map(f32::from_bits),
        [-1.0, -4.0, 3.0, 99.0]
    );
    assert_eq!(
        run(a, b, 4, 0xe4, 0xe4, 0).map(f32::from_bits),
        [34.0, 58.0, 80.0, 0.0]
    );
    for identity_first in [true, false] {
        let identity = [0.0, 0.0, 0.0, 1.0];
        let (x, y) = if identity_first {
            (identity, a)
        } else {
            (a, identity)
        };
        assert_eq!(run(x, y, 4, 0xe4, 0xe4, 0).map(f32::from_bits), a);
    }
}

#[test]
fn source_and_forced_target_prefixes_reach_only_the_final_dot_product() {
    let a = [1.0, 2.0, 3.0, 4.0];
    let b = [5.0, 7.0, 11.0, 13.0];
    assert_eq!(
        run(a, b, 3, 0x100e4, 0xe4, 0).map(f32::from_bits),
        [1.0, 4.0, -17.0, 99.0]
    );
    assert_eq!(
        run(a, b, 4, 0x100e4, 0xe4, 0).map(f32::from_bits),
        [34.0, 58.0, 80.0, 10.0]
    );
    // T's swizzle and negate fields are replaced by the cross/quaternion wiring.
    for lanes in [3, 4] {
        assert_eq!(
            run(a, b, lanes, 0xe4, 0xf001b, 0),
            run(a, b, lanes, 0xe4, 0xe4, 0)
        );
    }
    assert_eq!(
        run(a, [-5.0, -7.0, -11.0, 0.0], 3, 0xe4, 0x1e4, 0).map(f32::from_bits),
        [-1.0, -4.0, 17.0, 99.0]
    );
}

#[test]
fn triple_prefix_constants_in_the_fourth_dot_lane_are_not_discarded() {
    let a = [1.0, 2.0, 3.0, 99.0];
    let b = [5.0, 7.0, 11.0, 99.0];
    // S.w=1 and T.w forced constant2 inject +2 into the final dot product.
    assert_eq!(
        run(a, b, 3, 0x8064, 0x80e4, 0).map(f32::from_bits),
        [1.0, 4.0, -1.0, 99.0]
    );
}

#[test]
fn destination_prefix_uses_position_x_for_only_the_final_component() {
    let a = [2.0, 3.0, 5.0, 0.0];
    let b = [7.0, 11.0, 13.0, 0.0];
    assert_eq!(
        run(a, b, 3, 0xe4, 0xe4, 0x55).map(f32::from_bits),
        [-16.0, 9.0, 1.0, 99.0]
    );
    assert_eq!(
        run(a, b, 3, 0xe4, 0xe4, 0x100).map(f32::from_bits),
        [-16.0, 9.0, 99.0, 99.0]
    );
    assert_eq!(
        run(a, b, 3, 0xe4, 0xe4, 0x400).map(f32::from_bits),
        [-16.0, 9.0, 1.0, 99.0]
    );
    assert_eq!(
        run(
            [1.0, 2.0, 3.0, 4.0],
            [5.0, 7.0, 11.0, 13.0],
            4,
            0xe4,
            0xe4,
            0x100
        )
        .map(f32::from_bits),
        [34.0, 58.0, 80.0, 99.0]
    );
}

#[test]
fn hardware_dot_nan_generation_signed_zero_and_denormal_rules_are_retained() {
    // pspautotests/cpu/vfpu/nan_gen.expected requires +NaN, including an
    // infinity in a nominally unused zero-multiplied cross-product term.
    for lanes in [3, 4] {
        let actual = run([f32::INFINITY; 4], [0.0; 4], lanes, 0xe4, 0xe4, 0);
        assert_eq!(&actual[..lanes], &[0x7f80_0001; 4][..lanes]);
        for a in [
            [-0.0; 4],
            [f32::from_bits(1); 4],
            [f32::from_bits(0x8000_0001); 4],
        ] {
            assert_eq!(
                &run(a, [1.0; 4], lanes, 0xe4, 0xe4, 0)[..lanes],
                &[0; 4][..lanes]
            );
        }
    }
    let actual = run(
        [1.0, 2.0, f32::INFINITY, 0.0],
        [5.0, 7.0, 11.0, 0.0],
        3,
        0xe4,
        0xe4,
        0,
    );
    assert_eq!(
        actual,
        [0xff80_0000, 0x7f80_0000, 0x7f80_0001, 99.0f32.to_bits()]
    );
}

#[test]
fn destructive_overlap_and_unestablished_widths_fail_without_state_changes() {
    let mut v = Vfpu::default();
    load(&mut v, 0, [1.0, 2.0, 3.0, 4.0]);
    load(&mut v, 4, [5.0, 7.0, 11.0, 13.0]);
    v.write_control(0, 0x100e4).unwrap();
    v.write_control(2, 0x100).unwrap();
    let before = v.clone();
    // overlap_vcrsp.expected proves this isn't a read-all-then-write operation.
    for word in [
        0xf284_8000,
        instruction(4, 0, 4, 4),
        instruction(8, 0, 4, 1),
        instruction(8, 0, 4, 2),
    ] {
        assert_eq!(
            v.execute(word),
            Err(VfpuError::Unsupported { instruction: word })
        );
        assert_eq!(v, before);
    }
}

#[test]
fn real_patapon_and_tekken_cross_words_execute_through_cpu_with_register_aliases() {
    let entry = 0x0880_4000;
    let mut m = psp::Memory::new();
    m.write_u32(entry, 0xf2a6_8224).unwrap();
    m.write_u32(entry + 4, 0xf29d_9c1a).unwrap();
    let mut c = psp::Cpu::new(entry);
    c.vfpu
        .write_vector(2, 3, [1.0f32, 2.0, 3.0, 0.0].map(f32::to_bits))
        .unwrap();
    c.vfpu
        .write_vector(38, 3, [5.0f32, 7.0, 11.0, 0.0].map(f32::to_bits))
        .unwrap();
    c.vfpu
        .write_vector(28, 3, [1.0f32, 2.0, 3.0, 0.0].map(f32::to_bits))
        .unwrap();
    c.vfpu
        .write_vector(29, 3, [5.0f32, 7.0, 11.0, 0.0].map(f32::to_bits))
        .unwrap();
    for destination in [36, 26] {
        c.step(&mut m).unwrap();
        assert_eq!(
            &c.vfpu.read_vector(destination, 3).unwrap()[..3],
            &[1.0f32, 4.0, -3.0].map(f32::to_bits)
        );
    }
}
