use psp::vfpu::{Vfpu, VfpuError};

fn word(side: usize, input_lanes: usize, destination: u8, matrix: u8, vector: u8) -> u32 {
    let size = input_lanes as u32 - 1;
    0xf000_0000
        | (((side - 1) as u32) << 23)
        | (u32::from(vector) << 16)
        | (u32::from(matrix) << 8)
        | u32::from(destination)
        | ((size & 1) << 7)
        | ((size & 2) << 14)
}
fn put(v: &mut Vfpu, register: u8, values: [f32; 4]) {
    v.write_vector(register, 4, values.map(f32::to_bits))
        .unwrap();
}
fn get(v: &Vfpu, register: u8) -> [f32; 4] {
    v.read_vector(register, 4).unwrap().map(f32::from_bits)
}
fn matrix2() -> Vfpu {
    let mut v = Vfpu::default();
    for (register, value) in [(0, 1.0f32), (1, 4.0), (32, -3.0), (33, 1.5)] {
        v.write_scalar(register, value.to_bits()).unwrap();
    }
    put(&mut v, 36, [1.25, -3.5, 99.0, 99.0]);
    put(&mut v, 8, [99.0; 4]);
    v
}

#[test]
fn matrix_transform_family_matches_four_psp_matrix_fixture_results() {
    // pspautotests/cpu/vfpu/matrix.c loads successive rows R700..R703,
    // with alternating signs. Output values are from matrix.expected.
    for (side, homogeneous, expected) in [
        (3, false, [-10271.0, 12362.0, -14453.0, 99.0]),
        (4, false, [-9751.0, 11802.0, -13853.0, 15904.0]),
        (3, true, [-10559.0, 12682.0, -14805.0, 99.0]),
        (4, true, [-10258.0, 12348.0, -14438.0, 16528.0]),
    ] {
        let mut v = Vfpu::default();
        for row in 0..4 {
            let values = std::array::from_fn(|column| {
                let x = (row * 4 + column + 1) as f32;
                if column & 1 != 0 { -x } else { x }
            });
            put(&mut v, 60 + row as u8, values);
        }
        put(&mut v, 56, [-13.0, -2111.0, 33.0, 40.0]);
        put(&mut v, 36, [99.0; 4]);
        v.execute(word(side, side - usize::from(homogeneous), 36, 28, 56))
            .unwrap();
        assert_eq!(get(&v, 36), expected, "side{side} homogeneous{homogeneous}");
    }
}

#[test]
fn pair_and_triple_transforms_match_independent_psp_manual_vectors() {
    // pspdev/vfpu-docs/psp-tests/manual/vfpu-bugs.c establishes both
    // ordinary results and homogeneous inputs independently of our matrix API.
    let mut v = matrix2();
    v.execute(word(2, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, -0.25, 99.0, 99.0]);
    v.execute(word(2, 1, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [-1.75, 6.5, 99.0, 99.0]);
    let mut v = Vfpu::default();
    for (register, value) in [
        (0, 1.0f32),
        (1, 4.0),
        (2, 0.1875),
        (32, -3.0),
        (33, 1.5),
        (34, -2.0),
        (64, 2.0),
        (65, 0.125),
        (66, -0.625),
    ] {
        v.write_scalar(register, value.to_bits()).unwrap();
    }
    put(&mut v, 36, [1.25, -2.75, 1.125, 99.0]);
    put(&mut v, 8, [99.0; 4]);
    v.execute(word(3, 3, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, 1.015625, 5.03125, 99.0]);
    v.execute(word(3, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.5, 1.0, 5.109375, 99.0]);
}

#[test]
fn homogeneous_destinations_preserve_the_psp_shift_and_wrap_erratum() {
    for transposed in [false, true] {
        let mut v = matrix2();
        let base = if transposed { 52 } else { 20 };
        put(&mut v, base, [0.0; 4]);
        v.execute(word(2, 1, base | 64, 0, 36)).unwrap();
        assert_eq!(get(&v, base), [0.0, -1.75, 6.5, 0.0]);
        let mut v = Vfpu::default();
        for (register, value) in [
            (0, 1.0f32),
            (1, 4.0),
            (2, 0.1875),
            (32, -3.0),
            (33, 1.5),
            (34, -2.0),
            (64, 2.0),
            (65, 0.125),
            (66, -0.625),
        ] {
            v.write_scalar(register, value.to_bits()).unwrap();
        }
        put(&mut v, 36, [1.25, -2.75, 1.125, 99.0]);
        put(&mut v, base, [0.0; 4]);
        v.execute(word(3, 2, base | 64, 0, 36)).unwrap();
        assert_eq!(get(&v, base), [5.109375, 0.0, 11.5, 1.0]);
    }
}

#[test]
fn transform_prefixes_only_modify_final_output_using_position_x_mask_and_saturation() {
    let mut v = matrix2();
    v.write_control(0, 0x100e4).unwrap();
    v.execute(word(2, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, -10.25, 99.0, 99.0]);
    assert_eq!(v.control[..3], [0xe4, 0xe4, 0]);
    let mut v = matrix2();
    v.write_control(1, 0x100e4).unwrap();
    v.execute(word(2, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, -10.25, 99.0, 99.0]);
    let mut v = matrix2();
    v.write_control(2, 0x100).unwrap();
    v.execute(word(2, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, 99.0, 99.0, 99.0]);
    let mut v = matrix2();
    v.write_control(2, 0x200).unwrap();
    v.execute(word(2, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, -0.25, 99.0, 99.0]);
    let mut v = matrix2();
    v.write_control(2, 1).unwrap();
    v.execute(word(2, 1, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [-1.75, 1.0, 99.0, 99.0]);
}

#[test]
fn forced_zero_one_target_components_retain_abs_negate_and_unused_source_constants() {
    let mut v = matrix2();
    v.write_control(0, 0x40e4).unwrap();
    v.write_control(1, 0x4e4).unwrap();
    // S.z constant2 multiplied by forced T.z zero's abs variant constant3.
    v.execute(word(2, 2, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [11.75, 5.75, 99.0, 99.0]);
    let mut v = matrix2();
    v.write_control(1, 0x200e4).unwrap();
    // Homogeneous T.y=1 still honors its negate bit, only for final row.
    v.execute(word(2, 1, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [-1.75, 3.5, 99.0, 99.0]);
    let mut v = matrix2();
    v.write_control(1, 0x2e4).unwrap();
    // Its absolute flag selects 1/3 instead of 1 in the constant bank.
    v.execute(word(2, 1, 8, 0, 36)).unwrap();
    assert_eq!(get(&v, 8), [-1.75, 5.5, 99.0, 99.0]);
}

#[test]
fn encoded_matrix_transpose_changes_transform_orientation_without_mutating_inputs() {
    let mut v = Vfpu::default();
    let mut matrix = [0; 16];
    for (index, value) in [(0, 1.0f32), (1, 3.0), (4, 2.0), (5, 4.0)] {
        matrix[index] = value.to_bits();
    }
    v.write_matrix(4, 2, matrix).unwrap();
    put(&mut v, 8, [5.0, 7.0, 0.0, 0.0]);
    v.execute(word(2, 2, 0, 4, 8)).unwrap();
    assert_eq!(&get(&v, 0)[..2], &[26.0, 38.0]);
    v.execute(word(2, 2, 0, 36, 8)).unwrap();
    assert_eq!(&get(&v, 0)[..2], &[19.0, 43.0]);
    assert_eq!(v.read_matrix(4, 2).unwrap(), matrix);
    assert_eq!(get(&v, 8), [5.0, 7.0, 0.0, 0.0]);
}

#[test]
fn invalid_overlap_and_unimplemented_dimension_combinations_preserve_state() {
    let mut v = matrix2();
    v.write_control(0, 0x100e4).unwrap();
    v.write_control(2, 0x100).unwrap();
    let before = v.clone();
    for instruction in [
        word(2, 2, 0, 0, 36),
        word(2, 1, 36, 0, 36),
        word(2, 4, 8, 0, 36),
        word(3, 1, 8, 0, 36),
        word(4, 2, 8, 0, 36),
    ] {
        assert_eq!(
            v.execute(instruction),
            Err(VfpuError::Unsupported { instruction })
        );
        assert_eq!(v, before);
    }
}

#[test]
fn real_ffii_transform_word_executes_through_cpu() {
    let entry = 0x0880_4000;
    let mut m = psp::Memory::new();
    m.write_u32(entry, 0xf188_a480).unwrap();
    let mut c = psp::Cpu::new(entry);
    c.vfpu
        .write_matrix(
            36,
            4,
            std::array::from_fn(|index| (index as f32 + 1.0).to_bits()),
        )
        .unwrap();
    put(&mut c.vfpu, 8, [2.0, 3.0, 5.0, 7.0]);
    c.step(&mut m).unwrap();
    assert_eq!(get(&c.vfpu, 0), [51.0, 119.0, 187.0, 255.0]);
}
