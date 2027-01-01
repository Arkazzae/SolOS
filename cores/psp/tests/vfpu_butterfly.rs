use psp::vfpu::{Vfpu, VfpuError};
use psp::{Cpu, Memory, StepOutcome};

fn word(kind: u32, lanes: usize, destination: u8, source: u8) -> u32 {
    let size = lanes as u32 - 1;
    (kind << 16)
        | u32::from(destination)
        | (u32::from(source) << 8)
        | ((size & 1) << 7)
        | ((size & 2) << 14)
}

fn run(kind: u32, lanes: usize, input: [u32; 4], prefixes: [u32; 3]) -> Vfpu {
    let mut v = Vfpu::default();
    v.write_vector(0, 4, [99.0_f32, 98.0, 97.0, 96.0].map(f32::to_bits))
        .unwrap();
    v.write_vector(4, 4, input).unwrap();
    for (index, prefix) in prefixes.into_iter().enumerate() {
        v.write_control(index as u8, prefix).unwrap();
    }
    v.execute(word(kind, lanes, 0, 4)).unwrap();
    assert_eq!(&v.control[..3], &[0xe4, 0xe4, 0]);
    v
}

#[test]
fn butterfly_family_matches_fifteen_psp_hardware_vectors() {
    // Each expected word comes from the measured vector.expected fixture.
    let inputs = [
        [1.0_f32, 2.0, 3.0, 4.0],
        [5.0, 6.0, -7.0, -8.0],
        [-1.0, -2.0, -3.0, -4.0],
        [-4.0, -5.0, 6.0, 7.0],
        [-0.1, 1000.0, f32::INFINITY, 0.0],
    ];
    let mut count = 0;
    for line in include_str!("fixtures/vfpu-butterfly.expected").lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        let (kind, lanes) = match fields[0] {
            "vbfy1_p" => (0xd042, 2),
            "vbfy1_q" => (0xd042, 4),
            "vbfy2_q" => (0xd043, 4),
            other => panic!("unexpected fixture instruction {other}"),
        };
        let input = inputs[fields[1].parse::<usize>().unwrap()].map(f32::to_bits);
        let mut v = Vfpu::default();
        v.write_vector(0, 4, [-1.0_f32; 4].map(f32::to_bits))
            .unwrap();
        v.write_vector(4, 4, input).unwrap();
        v.execute(word(kind, lanes, 0, 4)).unwrap();
        let expected: Vec<_> = fields[2..]
            .iter()
            .map(|value| u32::from_str_radix(value, 16).unwrap())
            .collect();
        assert_eq!(v.read_vector(0, 4).unwrap().as_slice(), expected, "{line}");
        count += 1;
    }
    assert_eq!(count, 15);
}

#[test]
fn real_ffiv_word_performs_in_place_quad_butterfly_through_cpu_decode() {
    let mut c = Cpu::new(0x0880_4000);
    let mut m = Memory::new();
    m.write_u32(c.pc, 0xd042_8080).unwrap(); // VBFY1.q C000, C000.
    c.vfpu
        .write_vector(0, 4, [1.0_f32, 2.0, 3.0, 4.0].map(f32::to_bits))
        .unwrap();
    assert_eq!(c.step(&mut m).unwrap(), StepOutcome::Executed);
    assert_eq!(c.pc, 0x0880_4004);
    assert_eq!(
        c.vfpu.read_vector(0, 4).unwrap().map(f32::from_bits),
        [3.0, -1.0, 7.0, -1.0]
    );
}

#[test]
fn combined_prefix_results_and_consumption_match_psp_hardware() {
    // Exact prefix_consume.expected lines39..40: S[-y,-x,-w,-z],
    // T[1,1/2,3,0], D[0:1 x4] affect each butterfly through its forced wiring.
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/prefix_consume.expected#L39
    for kind in [0xd042, 0xd043] {
        let v = run(
            kind,
            4,
            [1.5_f32, -2.5, 3.5, -4.5].map(f32::to_bits),
            [0x000f_00b1, 0x0000_f40d, 0x55],
        );
        assert_eq!(
            v.read_vector(0, 4).unwrap(),
            [0x3f80_0000, 0, 0x3f80_0000, 0]
        );
    }
}

#[test]
fn forced_source_signs_and_target_swizzle_retain_other_prefix_flags() {
    // Additional reference-interpreter crosschecks: mandatory S negation is
    // ORed, not XORed; only T swizzle is replaced, so T constants still apply.
    for (kind, s, t, expected) in [
        (0xd042, 0x000f_00e4, 0xe4, [1.0_f32, -1.0, 2.0, -2.0]),
        (0xd042, 0x1b, 0xe4, [10.0, -3.0, 10.0, 3.0]),
        (0xd042, 0xe4, 0xff, [5.0, -1.0, 12.0, -2.0]),
        (0xd042, 0xe4, 0x000f_00e4, [-1.0, -5.0, -2.0, -12.0]),
        (0xd042, 0x0000_f0e4, 0xe4, [3.0, 1.0, 9.0, 4.5]),
        (0xd042, 0xe4, 0x0000_f0e4, [3.0, -3.0, 5.5, -5.0]),
        (0xd043, 0xe4, 0x0000_f0e4, [4.0, 3.5, -5.0, -6.0]),
    ] {
        let v = run(
            kind,
            4,
            [2.0_f32, 3.0, 5.0, 7.0].map(f32::to_bits),
            [s, t, 0],
        );
        assert_eq!(v.read_vector(0, 4).unwrap().map(f32::from_bits), expected);
    }
    let v = run(
        0xd042,
        4,
        [-2.0_f32, -3.0, -5.0, -7.0].map(f32::to_bits),
        [0x0000_0fe4, 0xe4, 0],
    );
    assert_eq!(
        v.read_vector(0, 4).unwrap().map(f32::from_bits),
        [-1.0, -5.0, -2.0, -12.0]
    );
}

#[test]
fn destination_prefix_masks_and_saturates_each_written_lane() {
    // PSP-3000 prefix_compat verifies D masks and saturation on all three forms.
    for (kind, lanes, expected) in [
        (0xd042, 2, [0.0_f32, 98.0, 97.0, 96.0]),
        (0xd042, 4, [0.0, 98.0, -1.0, 1.0]),
        (0xd043, 4, [1.0, 98.0, -1.0, 1.0]),
    ] {
        let v = run(
            kind,
            lanes,
            [2.0_f32, -3.0, 5.0, -7.0].map(f32::to_bits),
            [0xe4, 0xe4, 0x271],
        );
        assert_eq!(v.read_vector(0, 4).unwrap().map(f32::from_bits), expected);
    }
}

#[test]
fn butterfly_nan_infinity_signed_zero_and_ftz_follow_existing_addition_rules() {
    let v = run(
        0xd042,
        4,
        [0x8000_0000, 0, 0x7f80_0000, 0xff80_0000],
        [0xe4, 0xe4, 0],
    );
    let values = v.read_vector(0, 4).unwrap();
    assert_eq!(&values[..2], &[0, 0x8000_0000]);
    assert_eq!(values[2] & 0x7fff_ffff, 0x7f80_0001);
    assert_eq!(values[3], 0x7f80_0000);
    let v = run(
        0xd043,
        4,
        [0x8000_0000, 0, 0x7f80_0000, 0xff80_0000],
        [0xe4, 0xe4, 0],
    );
    assert_eq!(
        v.read_vector(0, 4).unwrap(),
        [0x7f80_0000, 0xff80_0000, 0xff80_0000, 0x7f80_0000]
    );
    let v = run(0xd042, 4, [0x8000_0001, 1, 0x8000_0000, 0], [0xe4, 0xe4, 0]);
    assert_eq!(
        v.read_vector(0, 4).unwrap(),
        [0, 0x8000_0000, 0, 0x8000_0000]
    );
    let v = run(0xd042, 2, [0x0080_0001, 0x0080_0000, 0, 0], [0xe4, 0xe4, 0]);
    assert_eq!(v.read_vector(0, 2).unwrap()[1], 0);
}

#[test]
fn all_source_destination_aliases_read_inputs_before_overlapping_writes() {
    // PSP-3000 reg_compat establishes [ALL-REGS] for each supported form.
    // overlap.expected also measures C000->C000 and C000->R000 explicitly.
    for (kind, lanes, result) in [
        (0xd042, 2, [3.0_f32, -1.0, 0.0, 0.0]),
        (0xd042, 4, [3.0, -1.0, 7.0, -1.0]),
        (0xd043, 4, [4.0, 6.0, -2.0, -2.0]),
    ] {
        for source in 0..128 {
            for destination in 0..128 {
                let mut v = Vfpu::default();
                v.registers.fill(0x1234_5678);
                v.write_vector(source, 4, [1.0_f32, 2.0, 3.0, 4.0].map(f32::to_bits))
                    .unwrap();
                let mut expected = v.registers;
                let outputs = Vfpu::vector_registers(destination, lanes).unwrap();
                for lane in 0..lanes {
                    expected[outputs[lane]] = result[lane].to_bits();
                }
                v.execute(word(kind, lanes, destination, source)).unwrap();
                assert_eq!(
                    v.registers, expected,
                    "{kind:x} width{lanes} src{source} dst{destination}"
                );
            }
        }
    }
}

#[test]
fn unsupported_butterfly_widths_preserve_all_registers_and_pending_prefixes() {
    for (kind, lanes) in [
        (0xd042, 1),
        (0xd042, 3),
        (0xd043, 1),
        (0xd043, 2),
        (0xd043, 3),
    ] {
        let mut v = Vfpu::default();
        v.registers.fill(0x1122_3344);
        v.write_control(0, 0xf00e4).unwrap();
        v.write_control(1, 0xf000).unwrap();
        v.write_control(2, 0x555).unwrap();
        let before = v.clone();
        let instruction = word(kind, lanes, 0, 4);
        assert_eq!(
            v.execute(instruction),
            Err(VfpuError::Unsupported { instruction })
        );
        assert_eq!(v, before);
    }
}
