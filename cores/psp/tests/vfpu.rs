use psp::vfpu::{Vfpu, VfpuError};

fn instruction(base: u32, destination: u8, source: u8, target: u8, lanes: usize) -> u32 {
    let size = lanes as u32 - 1;
    base | u32::from(destination)
        | (u32::from(source) << 8)
        | (u32::from(target) << 16)
        | ((size & 1) << 7)
        | ((size & 2) << 14)
}

fn put(vfpu: &mut Vfpu, register: u8, values: &[f32]) {
    let mut bits = [0; 4];
    for (index, value) in values.iter().enumerate() {
        bits[index] = value.to_bits();
    }
    vfpu.write_vector(register, values.len(), bits).unwrap();
}

fn get(vfpu: &Vfpu, register: u8, lanes: usize) -> Vec<f32> {
    vfpu.read_vector(register, lanes).unwrap()[..lanes]
        .iter()
        .copied()
        .map(f32::from_bits)
        .collect()
}

#[test]
fn vcst_loads_exact_constants_for_every_vector_width_and_ignores_source_prefixes() {
    let mut vfpu = Vfpu::default();
    // The first word is encountered in Battlefront II's startup code.
    vfpu.execute(0xd065_0020).unwrap();
    assert_eq!(vfpu.read_scalar(32).unwrap(), 0x3f22_f983); // 2 / pi.
    for (index, expected) in [
        (0, 0),
        (1, 0x7f7f_ffff),
        (2, 0x3fb5_04f3),
        (9, 0x4049_0fdb),
        (19, 0x3f5d_b3d7),
        (31, 0),
    ] {
        for lanes in 1..=4 {
            vfpu.execute(0xdc0f_ffff).unwrap();
            vfpu.execute(0xdd0f_ffff).unwrap();
            vfpu.execute(instruction(0xd060_0000, 4, 0, index, lanes))
                .unwrap();
            assert_eq!(
                &vfpu.read_vector(4, lanes).unwrap()[..lanes],
                vec![expected; lanes]
            );
            assert_eq!(vfpu.control[..3], [0xe4, 0xe4, 0]);
        }
    }
}

#[test]
fn vcst_applies_destination_masks_and_saturation_without_touching_other_lanes() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 4, &[-5., -6., -7., -8.]);
    vfpu.execute(0xde00_0000 | 1 | (1 << 9) | (3 << 4)).unwrap();
    vfpu.execute(instruction(0xd060_0000, 4, 0, 9, 3)).unwrap();
    assert_eq!(get(&vfpu, 4, 4), [1., -6., 1., -8.]);
}

#[test]
fn every_vector_encoding_reads_the_right_scalars_and_zeroes_inactive_lanes() {
    let mut vfpu = Vfpu::default();
    for scalar in 0..128 {
        vfpu.write_scalar(scalar, u32::from(scalar) + 1).unwrap();
    }
    for width in 1..=4 {
        for encoded in 0..128 {
            let group = (encoded / 4) % 8;
            let fixed = encoded % 4;
            let start = match width {
                1 => encoded / 32,
                3 => encoded / 64,
                _ => 2 * (encoded / 64),
            };
            let actual = vfpu.read_vector(encoded, width).unwrap();
            let aliases = Vfpu::vector_registers(encoded, width).unwrap();
            for lane in 0..4 {
                if lane >= width {
                    assert_eq!((actual[lane], aliases[lane]), (0, 0));
                    continue;
                }
                let index = (start + lane as u8) % 4;
                let (row, column) = if width > 1 && encoded & 32 != 0 {
                    (fixed, index)
                } else {
                    (index, fixed)
                };
                let scalar = 32 * row + 4 * group + column;
                assert_eq!(aliases[lane], usize::from(scalar));
                assert_eq!(actual[lane], u32::from(scalar) + 1);
            }
        }
    }
}

#[test]
fn scalar_row_column_and_wrapping_vector_aliases_share_registers() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[1.0, 2.0, 3.0, 4.0]); // C000.
    assert_eq!(vfpu.read_scalar(32).unwrap(), 2.0_f32.to_bits()); // S001.
    put(&mut vfpu, 32, &[5.0, 6.0, 7.0, 8.0]); // R000.
    assert_eq!(get(&vfpu, 0, 4), [5.0, 2.0, 3.0, 4.0]);
    assert_eq!(Vfpu::vector_registers(64, 4).unwrap(), [64, 96, 0, 32]);
    assert_eq!(Vfpu::vector_registers(67, 2).unwrap(), [67, 99, 0, 0]);
    assert_eq!(Vfpu::vector_registers(64, 3).unwrap(), [32, 64, 96, 0]);
    assert!(matches!(
        vfpu.write_scalar(128, 0),
        Err(VfpuError::InvalidRegister { .. })
    ));
    assert!(matches!(
        vfpu.read_vector(0, 0),
        Err(VfpuError::InvalidVectorSize { .. })
    ));
}

#[test]
fn control_writes_mask_prefixes_flags_and_random_state() {
    let mut vfpu = Vfpu::default();
    assert_eq!(vfpu.control[..3], [0xe4, 0xe4, 0]);
    for (index, expected) in [
        (0, 0x000f_ffff),
        (1, 0x000f_ffff),
        (2, 0x0fff),
        (3, 0x3f),
        (4, u32::MAX),
        (7, 0x7772_ceab),
        (8, 0x3f8f_ffff),
    ] {
        vfpu.write_control(index, u32::MAX).unwrap();
        assert_eq!(vfpu.read_control(index).unwrap(), expected);
    }
    assert!(vfpu.read_control(16).is_err());
    assert!(vfpu.condition(5));
    assert!(!vfpu.condition(6));
}

#[test]
fn vector_arithmetic_reads_sources_before_overlapping_destination_writes() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[1.0, 2.0, 3.0, 4.0]);
    put(&mut vfpu, 4, &[10.0, 20.0, 30.0, 40.0]);
    vfpu.execute(instruction(0x6000_0000, 0, 0, 4, 4)).unwrap();
    assert_eq!(get(&vfpu, 0, 4), [11.0, 22.0, 33.0, 44.0]);
    vfpu.execute(instruction(0x6080_0000, 8, 0, 4, 4)).unwrap();
    assert_eq!(get(&vfpu, 8, 4), [1.0, 2.0, 3.0, 4.0]);
    vfpu.execute(instruction(0x6400_0000, 12, 8, 4, 4)).unwrap();
    assert_eq!(get(&vfpu, 12, 4), [10.0, 40.0, 90.0, 160.0]);
}

#[test]
fn source_prefix_constants_swizzles_absolute_and_negate_are_bit_operations() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[-8.0, 4.0, 6.0, 2.0]);
    let prefix = 2
        | (1 << 2)
        | (3 << 6)
        | (1 << 9)
        | (1 << 10)
        | (1 << 12)
        | (1 << 13)
        | (1 << 15)
        | (1 << 18)
        | (1 << 19);
    vfpu.execute(0xdc00_0000 | prefix).unwrap();
    vfpu.execute(instruction(0xd000_0000, 4, 0, 0, 4)).unwrap();
    assert_eq!(get(&vfpu, 4, 4), [2.0, 1.0 / 3.0, -8.0, -0.5]);
    assert_eq!(vfpu.control[..3], [0xe4, 0xe4, 0]);
}

#[test]
fn destination_masks_preserve_values_and_saturation_applies_per_lane() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[-2.0, 5.0, 2.0, 0.5]);
    put(&mut vfpu, 4, &[-99.0; 4]);
    vfpu.execute(0xde00_0000 | 1 | (1 << 9) | (3 << 4)).unwrap();
    vfpu.execute(instruction(0xd000_0000, 4, 0, 0, 4)).unwrap();
    assert_eq!(get(&vfpu, 4, 4), [0.0, -99.0, 1.0, 0.5]);
}

#[test]
fn unsupported_instructions_leave_registers_and_pending_prefixes_intact() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[1.0, 2.0, 3.0, 4.0]);
    vfpu.execute(0xdc00_001b).unwrap();
    let before = vfpu.clone();
    assert_eq!(
        vfpu.execute(0xd008_0000),
        Err(VfpuError::Unsupported {
            instruction: 0xd008_0000
        })
    );
    assert_eq!(vfpu, before);
}

#[test]
fn comparison_preserves_unused_lane_flags_and_updates_any_all() {
    let mut vfpu = Vfpu::default();
    vfpu.control[3] = 0x0c;
    put(&mut vfpu, 0, &[1.0, 3.0]);
    put(&mut vfpu, 4, &[2.0, 2.0]);
    vfpu.execute(instruction(0x6c00_0000, 2, 0, 4, 2)).unwrap(); // LT.
    assert_eq!(vfpu.control[3], 0x1d);
    vfpu.write_scalar(0, 0x7f80_0001).unwrap();
    vfpu.execute(instruction(0x6c00_0000, 9, 0, 0, 1)).unwrap(); // EN.
    assert!(vfpu.condition(0));
    assert!(vfpu.condition(4));
    assert!(vfpu.condition(5));
}

#[test]
fn minmax_uses_psp_nan_order_and_returns_second_operand_for_zero_ties() {
    let mut vfpu = Vfpu::default();
    vfpu.write_vector(0, 4, [0, 0x8000_0000, 0x7f80_0001, 0xff80_0001])
        .unwrap();
    vfpu.write_vector(4, 4, [0x8000_0000, 0, 0x7f80_0000, 0xff80_0000])
        .unwrap();
    vfpu.execute(instruction(0x6d00_0000, 8, 0, 4, 4)).unwrap();
    assert_eq!(
        vfpu.read_vector(8, 4).unwrap(),
        [0x8000_0000, 0, 0x7f80_0000, 0xff80_0001]
    );
    vfpu.execute(instruction(0x6d80_0000, 8, 0, 4, 4)).unwrap();
    assert_eq!(
        vfpu.read_vector(8, 4).unwrap(),
        [0x8000_0000, 0, 0x7f80_0001, 0xff80_0000]
    );
}

#[test]
fn arithmetic_flushes_subnormal_inputs_and_outputs() {
    let mut vfpu = Vfpu::default();
    vfpu.write_scalar(0, 1).unwrap();
    put(&mut vfpu, 4, &[1.0]);
    vfpu.execute(instruction(0x6000_0000, 8, 0, 4, 1)).unwrap();
    assert_eq!(vfpu.read_scalar(8).unwrap(), 1.0_f32.to_bits());
    vfpu.write_scalar(0, 0x8080_0000).unwrap();
    put(&mut vfpu, 4, &[0.5]);
    vfpu.execute(instruction(0x6400_0000, 8, 0, 4, 1)).unwrap();
    assert_eq!(vfpu.read_scalar(8).unwrap(), 0x8000_0000);
}

#[test]
fn dot_accumulator_keeps_guard_bits_across_cancellation() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[16_777_216.0, 1.0, 1.0, -16_777_216.0]);
    put(&mut vfpu, 4, &[1.0; 4]);
    vfpu.execute(instruction(0x6480_0000, 8, 0, 4, 4)).unwrap();
    assert_eq!(get(&vfpu, 8, 1), [2.0]);
    put(&mut vfpu, 0, &[1.0, 2.0, 3.0, 4.0]);
    put(&mut vfpu, 4, &[5.0, 6.0, 7.0, 8.0]);
    vfpu.execute(instruction(0x6480_0000, 8, 0, 4, 4)).unwrap();
    assert_eq!(get(&vfpu, 8, 1), [70.0]);
}

#[test]
fn float_integer_conversions_scale_round_ties_even_and_saturate() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[1.5, 2.5, -1.5, -2.5]);
    for (base, expected) in [
        (0xd200_0000, [2_i32, 2, -2, -2]),
        (0xd220_0000, [1, 2, -1, -2]),
        (0xd240_0000, [2, 3, -1, -2]),
        (0xd260_0000, [1, 2, -2, -3]),
    ] {
        vfpu.execute(instruction(base, 4, 0, 0, 4)).unwrap();
        assert_eq!(vfpu.read_vector(4, 4).unwrap(), expected.map(|v| v as u32));
    }
    vfpu.execute(instruction(0xd200_0000, 4, 0, 1, 4)).unwrap();
    assert_eq!(
        vfpu.read_vector(4, 4).unwrap(),
        [3, 5, (-3_i32) as u32, (-5_i32) as u32]
    );
    vfpu.write_vector(
        0,
        4,
        [
            f32::INFINITY.to_bits(),
            f32::NEG_INFINITY.to_bits(),
            0x7f80_0001,
            0x4f00_0000,
        ],
    )
    .unwrap();
    vfpu.execute(instruction(0xd200_0000, 4, 0, 0, 4)).unwrap();
    assert_eq!(
        vfpu.read_vector(4, 4).unwrap(),
        [
            i32::MAX as u32,
            i32::MIN as u32,
            i32::MAX as u32,
            i32::MAX as u32
        ]
    );
}

#[test]
fn division_prefixes_affect_only_the_final_lane() {
    let mut vfpu = Vfpu::default();
    put(&mut vfpu, 0, &[2.0, 4.0, 8.0, 16.0]);
    put(&mut vfpu, 4, &[2.0; 4]);
    put(&mut vfpu, 8, &[99.0; 4]);
    vfpu.execute(0xdc01_00e4).unwrap(); // Negate x (the final division lane).
    vfpu.execute(0xde00_0100).unwrap(); // Mask x (the final division lane).
    vfpu.execute(instruction(0x6380_0000, 8, 0, 4, 4)).unwrap();
    assert_eq!(get(&vfpu, 8, 4), [1.0, 2.0, 4.0, 99.0]);
    assert_eq!(vfpu.control[..3], [0xe4, 0xe4, 0]);
}

#[test]
fn identity_initializers_and_immediate_half_values_use_real_encodings() {
    let mut vfpu = Vfpu::default();
    vfpu.execute(instruction(0xd003_0000, 2, 0, 0, 4)).unwrap();
    assert_eq!(get(&vfpu, 2, 4), [0.0, 0.0, 1.0, 0.0]);
    vfpu.execute(0xdf00_0000 | (4 << 16) | 0xffff).unwrap();
    assert_eq!(get(&vfpu, 4, 1), [-1.0]);
    vfpu.execute(0xdf80_0000 | (4 << 16) | 0x3c00).unwrap();
    assert_eq!(get(&vfpu, 4, 1), [1.0]);
    vfpu.execute(0xdf80_0000 | (4 << 16) | 1).unwrap();
    // Physical VFIM output flushes half subnormals to signed zero.
    assert_eq!(vfpu.read_scalar(4).unwrap(), 0);
}

#[test]
fn cloned_context_preserves_vector_prefix_and_condition_state() {
    let mut first = Vfpu::default();
    put(&mut first, 0, &[1.0, 2.0, 3.0, 4.0]);
    first.execute(0xdc00_001b).unwrap();
    first.control[3] = 0x25;
    let mut second = first.clone();
    second
        .execute(instruction(0xd000_0000, 4, 0, 0, 4))
        .unwrap();
    assert_eq!(get(&second, 4, 4), [4.0, 3.0, 2.0, 1.0]);
    assert_eq!(first.control[0], 0x1b);
    assert_eq!(second.control[0], 0xe4);
    assert_eq!(second.control[3], 0x25);
}

#[test]
fn matrix_initializers_and_transposed_aliases_share_scalar_storage() {
    let mut vfpu = Vfpu::default();
    vfpu.execute(instruction(0xf383_0000, 0, 0, 0, 4)).unwrap();
    let identity = vfpu.read_matrix(0, 4).unwrap();
    for column in 0..4 {
        for row in 0..4 {
            assert_eq!(
                identity[column * 4 + row],
                if column == row { 1.0_f32.to_bits() } else { 0 }
            );
        }
    }
    let mut values = [0; 16];
    for (index, value) in [(0, 1.0_f32), (1, 3.0), (4, 2.0), (5, 4.0)] {
        values[index] = value.to_bits();
    }
    vfpu.write_matrix(0, 2, values).unwrap();
    let transposed = vfpu.read_matrix(32, 2).unwrap();
    assert_eq!(
        [transposed[0], transposed[1], transposed[4], transposed[5]],
        [1.0_f32, 2.0, 3.0, 4.0].map(f32::to_bits)
    );
}

#[test]
fn matrix_multiply_uses_encoded_transpose_and_preserves_sources() {
    let mut vfpu = Vfpu::default();
    let mut a = [0; 16];
    let mut b = [0; 16];
    for (index, x, y) in [
        (0, 1.0_f32, 5.0_f32),
        (1, 3.0, 7.0),
        (4, 2.0, 6.0),
        (5, 4.0, 8.0),
    ] {
        a[index] = x.to_bits();
        b[index] = y.to_bits();
    }
    vfpu.write_matrix(0, 2, a).unwrap();
    vfpu.write_matrix(4, 2, b).unwrap();
    // The assembler transposes the first operand's encoded matrix view.
    vfpu.execute(instruction(0xf000_0000, 8, 32, 4, 2)).unwrap();
    let product = vfpu.read_matrix(8, 2).unwrap();
    assert_eq!(
        [product[0], product[1], product[4], product[5]],
        [19.0_f32, 43.0, 22.0, 50.0].map(f32::to_bits)
    );
    assert_eq!(vfpu.read_matrix(0, 2).unwrap(), a);
    assert_eq!(vfpu.read_matrix(4, 2).unwrap(), b);
    let before = vfpu.clone();
    assert!(vfpu.execute(instruction(0xf000_0000, 0, 32, 4, 2)).is_err());
    assert_eq!(vfpu, before);
}

#[test]
fn matrix_move_applies_destination_mask_only_to_final_column() {
    let mut vfpu = Vfpu::default();
    let mut source = [0; 16];
    let mut destination = [0; 16];
    for (index, value) in [(0, 1.0_f32), (1, 3.0), (4, 2.0), (5, 4.0)] {
        source[index] = value.to_bits();
        destination[index] = (-99.0_f32).to_bits();
    }
    vfpu.write_matrix(0, 2, source).unwrap();
    vfpu.write_matrix(4, 2, destination).unwrap();
    vfpu.execute(0xde00_0100).unwrap();
    vfpu.execute(instruction(0xf380_0000, 4, 0, 0, 2)).unwrap();
    let moved = vfpu.read_matrix(4, 2).unwrap();
    assert_eq!(
        [moved[0], moved[1], moved[4], moved[5]],
        [1.0_f32, 3.0, -99.0, 4.0].map(f32::to_bits)
    );
}

fn unary_bits(operation: u32, input: [u32; 4]) -> [u32; 4] {
    let mut v = Vfpu::default();
    v.write_vector(0, 4, input).unwrap();
    v.execute(instruction(operation, 4, 0, 0, 4)).unwrap();
    v.read_vector(4, 4).unwrap()
}

#[test]
fn special_unary_functions_execute_for_all_vector_widths_with_functional_precision() {
    // Mathematical reference values; PSP SFU mantissa approximation is explicitly
    // not bit-exact. Keep tolerance separate from the exact hardware edge vectors.
    for (operation, input, expected) in [
        (0xd010_0000, [1.0, 2.0, 4.0, 8.0], [1.0, 0.5, 0.25, 0.125]),
        (0xd011_0000, [1.0, 4.0, 16.0, 64.0], [1.0, 0.5, 0.25, 0.125]),
        (
            0xd012_0000,
            [0.0, 0.5, 1.0, 1.5],
            [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                1.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
        ),
        (
            0xd013_0000,
            [0.0, 0.5, 1.0, 1.5],
            [
                1.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                -std::f32::consts::FRAC_1_SQRT_2,
            ],
        ),
        (0xd014_0000, [-2.0, -1.0, 0.0, 2.0], [0.25, 0.5, 1.0, 4.0]),
        (0xd015_0000, [0.25, 0.5, 1.0, 4.0], [-2.0, -1.0, 0.0, 2.0]),
        (0xd016_0000, [1.0, 4.0, 16.0, 64.0], [1.0, 2.0, 4.0, 8.0]),
        (
            0xd017_0000,
            [-1.0, -0.5, 0.5, 1.0],
            [-1.0, -1.0 / 3.0, 1.0 / 3.0, 1.0],
        ),
        (
            0xd018_0000,
            [1.0, 2.0, 4.0, 8.0],
            [-1.0, -0.5, -0.25, -0.125],
        ),
        (
            0xd01a_0000,
            [0.0, 0.5, 1.0, 1.5],
            [
                0.0,
                -std::f32::consts::FRAC_1_SQRT_2,
                -1.0,
                -std::f32::consts::FRAC_1_SQRT_2,
            ],
        ),
        (0xd01c_0000, [-2.0, -1.0, 0.0, 2.0], [4.0, 2.0, 1.0, 0.25]),
    ] {
        for lanes in 1..=4 {
            let mut v = Vfpu::default();
            put(&mut v, 0, &input[..lanes]);
            put(&mut v, 4, &[99.0; 4]);
            v.execute(instruction(operation, 4, 0, 0, lanes)).unwrap();
            let actual = get(&v, 4, 4);
            for lane in 0..lanes {
                assert!(
                    (actual[lane] - expected[lane]).abs() < 1e-6,
                    "op{operation:x} lanes{lanes} lane{lane}: {:?}",
                    actual
                );
            }
            assert_eq!(&actual[lanes..], &[99.0; 4][lanes..]);
        }
    }
}

#[test]
fn special_unary_hardware_nan_infinity_and_signed_zero_vectors() {
    // Exact vectors from pspautotests/cpu/vfpu/nan_gen.expected.
    const INF: u32 = 0x7f80_0000;
    const NEG_INF: u32 = 0xff80_0000;
    const NAN: u32 = 0x7f80_0001;
    const NEG_NAN: u32 = 0xff80_0001;
    for (op, input, expected) in [
        (
            0xd016_0000,
            [0xbf80_0000, NEG_INF, 0x8080_0000, 0x8000_0000],
            [NAN, NAN, NAN, 0],
        ),
        (
            0xd011_0000,
            [0xbf80_0000, NEG_INF, 0x8000_0000, 0],
            [NEG_NAN, NEG_NAN, NEG_INF, INF],
        ),
        (
            0xd010_0000,
            [0, 0x8000_0000, INF, NEG_INF],
            [INF, NEG_INF, 0, 0x8000_0000],
        ),
        (
            0xd018_0000,
            [0, 0x8000_0000, INF, NEG_INF],
            [NEG_INF, INF, 0x8000_0000, 0],
        ),
        (
            0xd015_0000,
            [0xbf80_0000, NEG_INF, 0, 0x8000_0000],
            [NAN, NAN, NEG_INF, NEG_INF],
        ),
        (
            0xd014_0000,
            [INF, NEG_INF, 0x4300_0000, 0xc2fc_0000],
            [INF, 0, INF, 0],
        ),
        (
            0xd01c_0000,
            [INF, NEG_INF, 0, 0x8000_0000],
            [0, INF, 0x3f80_0000, 0x3f80_0000],
        ),
        (0xd012_0000, [INF, NEG_INF, 0, 0], [NAN, NEG_NAN, 0, 0]),
        (
            0xd013_0000,
            [INF, NEG_INF, 0, 0],
            [NAN, NAN, 0x3f80_0000, 0x3f80_0000],
        ),
        (
            0xd01a_0000,
            [INF, NEG_INF, 0, 0],
            [NEG_NAN, NAN, 0x8000_0000, 0x8000_0000],
        ),
        (
            0xd017_0000,
            [0x4000_0000, 0xc000_0000, INF, NEG_INF],
            [NAN, NEG_NAN, NAN, NEG_NAN],
        ),
    ] {
        assert_eq!(unary_bits(op, input), expected, "op{op:x}");
    }
    let nan = [0x7f80_0001, 0xff81_2345, 0x7fc5_4321, 0xffe1_2345];
    for op in [0xd010_0000, 0xd011_0000, 0xd012_0000, 0xd017_0000] {
        assert_eq!(unary_bits(op, nan), [NAN, NEG_NAN, NAN, NEG_NAN]);
    }
    for op in [
        0xd013_0000,
        0xd014_0000,
        0xd015_0000,
        0xd016_0000,
        0xd01c_0000,
    ] {
        assert_eq!(unary_bits(op, nan), [NAN; 4]);
    }
}

#[test]
fn special_unary_inputs_and_outputs_flush_subnormals_with_operation_specific_signs() {
    let denormals = [1, 0x8000_0001, 0x007f_ffff, 0x807f_ffff];
    for op in [0xd010_0000, 0xd011_0000] {
        assert_eq!(
            unary_bits(op, denormals),
            [0x7f80_0000, 0xff80_0000, 0x7f80_0000, 0xff80_0000]
        );
    }
    for op in [0xd012_0000, 0xd017_0000] {
        assert_eq!(unary_bits(op, denormals), [0, 0x8000_0000, 0, 0x8000_0000]);
    }
    assert_eq!(unary_bits(0xd016_0000, denormals), [0; 4]);
    assert_eq!(unary_bits(0xd015_0000, denormals), [0xff80_0000; 4]);
    for op in [0xd013_0000, 0xd014_0000, 0xd01c_0000] {
        assert_eq!(unary_bits(op, denormals), [1.0f32.to_bits(); 4]);
    }
    assert_eq!(
        unary_bits(
            0xd010_0000,
            [0x7f7f_ffff, 0xff7f_ffff, 0x7f00_0000, 0xff00_0000]
        ),
        [0, 0x8000_0000, 0, 0x8000_0000]
    );
    assert_eq!(
        unary_bits(
            0xd014_0000,
            [-126.0f32, -127.0, -128.0, -149.0].map(f32::to_bits)
        ),
        [0; 4]
    );
}

#[test]
fn quarter_turn_trig_has_exact_units_and_signed_zero_at_axes() {
    assert_eq!(
        unary_bits(0xd012_0000, [0.0f32, 1.0, 2.0, 3.0].map(f32::to_bits)),
        [0, 0x3f80_0000, 0x8000_0000, 0xbf80_0000]
    );
    assert_eq!(
        unary_bits(0xd013_0000, [0.0f32, 1.0, 2.0, 3.0].map(f32::to_bits)),
        [0x3f80_0000, 0x8000_0000, 0xbf80_0000, 0]
    );
    assert_eq!(
        unary_bits(0xd012_0000, [-0.0f32, -1.0, -2.0, -3.0].map(f32::to_bits)),
        [0x8000_0000, 0xbf80_0000, 0, 0x3f80_0000]
    );
    assert_eq!(
        unary_bits(0xd013_0000, [-0.0f32, -1.0, -2.0, -3.0].map(f32::to_bits)),
        [0x3f80_0000, 0x8000_0000, 0xbf80_0000, 0]
    );
}

#[test]
fn serialized_unary_prefixes_modify_only_last_lane_using_prefix_position_x() {
    for lanes in 1..=4 {
        let mut v = Vfpu::default();
        put(&mut v, 0, &[2.0, 4.0, 8.0, 16.0][..lanes]);
        put(&mut v, 4, &[99.0; 4]);
        v.execute(0xdc00_10e6).unwrap(); // Constant2 in x, ordinary y/z/w.
        v.execute(0xdd00_f000).unwrap(); // T ignored, but consumed.
        v.execute(instruction(0xd010_0000, 4, 0, 0, lanes)).unwrap();
        let mut expected = [0.5, 0.25, 0.125, 0.0625];
        expected[lanes - 1] = 0.5;
        assert_eq!(&get(&v, 4, 4)[..lanes], &expected[..lanes]);
        assert_eq!(v.control[..3], [0xe4, 0xe4, 0]);
        put(&mut v, 4, &[99.0; 4]);
        v.execute(0xde00_0100).unwrap();
        v.execute(instruction(0xd010_0000, 4, 0, 0, lanes)).unwrap();
        assert_eq!(get(&v, 4, 4)[lanes - 1], 99.0);
    }
    let mut v = Vfpu::default();
    put(&mut v, 0, &[-2.0, -4.0, -8.0, -16.0]);
    v.execute(0xde00_0001).unwrap();
    v.execute(instruction(0xd010_0000, 4, 0, 0, 4)).unwrap();
    assert_eq!(get(&v, 4, 4), [-0.5, -0.25, -0.125, 0.0]);
    // Masking w has no effect: the SFU uses mask x for its final scalar op.
    v.execute(0xde00_0800).unwrap();
    v.execute(instruction(0xd010_0000, 4, 0, 0, 4)).unwrap();
    assert_eq!(get(&v, 4, 4), [-0.5, -0.25, -0.125, -0.0625]);
}

#[test]
fn invalid_sfu_swizzles_write_zero_and_negative_variants_ignore_source_negation() {
    for op in [
        0xd010_0000,
        0xd011_0000,
        0xd012_0000,
        0xd013_0000,
        0xd014_0000,
        0xd015_0000,
        0xd016_0000,
        0xd017_0000,
        0xd018_0000,
        0xd01a_0000,
        0xd01c_0000,
    ] {
        let mut v = Vfpu::default();
        put(&mut v, 0, &[0.5; 4]);
        put(&mut v, 4, &[99.0; 4]);
        v.execute(0xdc00_00e5).unwrap(); // x selects invalid scalar y.
        v.execute(instruction(op, 4, 0, 0, 4)).unwrap();
        assert_eq!(v.read_vector(4, 4).unwrap()[3], 0, "op{op:x}");
    }
    for (op, x, expected) in [
        (0xd018_0000, 2.0, -0.5),
        (0xd01a_0000, 1.0, -1.0),
        (0xd01c_0000, 2.0, 0.25),
    ] {
        let mut v = Vfpu::default();
        put(&mut v, 0, &[x]);
        v.execute(0xdc01_00e4).unwrap();
        v.execute(instruction(op, 4, 0, 0, 1)).unwrap();
        assert_eq!(get(&v, 4, 1), [expected]);
    }
}

#[test]
fn serialized_unary_invalid_overlap_and_unknown_opcodes_fail_without_consuming_prefixes() {
    let mut v = Vfpu::default();
    put(&mut v, 0, &[1.0, 2.0, 3.0, 4.0]);
    v.execute(0xdc00_00e4).unwrap();
    let before = v.clone();
    for word in [
        instruction(0xd011_0000, 32, 0, 0, 4),
        0xd019_0000,
        0xd01b_0000,
        0xd01d_0000,
    ] {
        assert_eq!(
            v.execute(word),
            Err(VfpuError::Unsupported { instruction: word })
        );
        assert_eq!(v, before);
    }
    v.execute(instruction(0xd011_0000, 0, 0, 0, 4)).unwrap(); // Identical overlap is legal.
    assert_eq!(get(&v, 0, 4)[0], 1.0);
}

#[test]
fn real_patapon_vrsq_and_star_wars_vsin_words_execute_through_cpu() {
    let mut memory = psp::Memory::new();
    let entry = 0x0880_4000;
    memory.write_u32(entry, 0xd011_0808).unwrap();
    memory.write_u32(entry + 4, 0xd012_0000).unwrap();
    let mut cpu = psp::Cpu::new(entry);
    cpu.vfpu.write_scalar(8, 4.0f32.to_bits()).unwrap();
    cpu.vfpu.write_scalar(0, 1.0f32.to_bits()).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.vfpu.read_scalar(8).unwrap(), 0.5f32.to_bits());
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.vfpu.read_scalar(0).unwrap(), 1.0f32.to_bits());
}

#[test]
fn vscmp_results_take_the_destination_prefix_saturation() {
    // Metal Gear Solid: Peace Walker turns signed bytes into unsigned ones with VPFXD [0:1] x4 and
    // VSCMP.Q C000, C230, C030 (0x6e838b80): sign(0 - x) clamped, so only negative lanes add 256.
    let mut v = psp::vfpu::Vfpu::default();
    v.write_vector(0x03, 4, [127.0_f32, -128.0, 0.0, 5.0].map(f32::to_bits)).unwrap();
    v.write_vector(0x0b, 4, [0; 4]).unwrap();
    v.execute(0xde00_0055).unwrap();
    v.execute(0x6e83_8b80).unwrap();
    assert_eq!(v.read_vector(0x00, 4).unwrap().map(f32::from_bits), [0.0, 1.0, 0.0, 0.0]);
    // Without a prefix the signs stand; [-1:1] saturation keeps them too.
    v.execute(0x6e83_8b80).unwrap();
    assert_eq!(v.read_vector(0x00, 4).unwrap().map(f32::from_bits), [-1.0, 1.0, 0.0, -1.0]);
    v.execute(0xde00_00ff).unwrap();
    v.execute(0x6e83_8b80).unwrap();
    assert_eq!(v.read_vector(0x00, 4).unwrap().map(f32::from_bits), [-1.0, 1.0, 0.0, -1.0]);
    // A NaN difference ranks NaN and infinity beyond every number, by signed magnitude.
    let nan = f32::from_bits(0x7fc0_0000);
    v.write_vector(0x03, 4, [f32::INFINITY, nan, -nan, 1.0].map(f32::to_bits)).unwrap();
    v.write_vector(0x0b, 4, [f32::INFINITY, 1.0e30, 3.0, f32::NEG_INFINITY].map(f32::to_bits)).unwrap();
    v.execute(0x6e83_8b80).unwrap();
    // inf - inf and 1e30 - NaN and 3 + NaN are NaN; -inf - 1 is not, and compares as usual.
    assert_eq!(v.read_vector(0x00, 4).unwrap().map(f32::from_bits), [0.0, -1.0, 1.0, -1.0]);
}
