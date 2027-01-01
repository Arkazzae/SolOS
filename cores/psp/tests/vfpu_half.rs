use psp::vfpu::{Vfpu, VfpuError};
use psp::{Cpu, Memory, StepOutcome};

fn instruction(destination: u8, source: u8, lanes: usize) -> u32 {
    0xd033_0000
        | u32::from(destination)
        | (u32::from(source) << 8)
        | (((lanes as u32 - 1) & 1) << 7)
        | (((lanes as u32 - 1) & 2) << 14)
}

#[test]
fn vh2f_matches_all_four_exact_psp_convert_captures() {
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/convert.expected#L100
    let mut cases = 0;
    for line in include_str!("fixtures/vfpu-vh2f.expected").lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let bits: Vec<u32> = line
            .split_whitespace()
            .map(|s| u32::from_str_radix(s, 16).unwrap())
            .collect();
        let mut v = Vfpu::default();
        v.write_vector(4, 4, bits[..4].try_into().unwrap()).unwrap();
        v.execute(instruction(8, 4, 2)).unwrap();
        assert_eq!(v.read_vector(8, 4).unwrap(), bits[4..8]);
        cases += 1;
    }
    assert_eq!(cases, 4);
}

#[test]
fn half_special_values_match_psp_vfim_and_vh2f_hardware_conversion() {
    // VFIM's physical outputs and the PSP-3000 VH2F functional reference
    // establish flush-to-signed-zero and unshifted NaN payloads.
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/vfim.expected
    // https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/psp-tests/functional/autogen-test-vh2f.c
    for (half, expected) in [
        (0x0000, 0x0000_0000),
        (0x8000, 0x8000_0000),
        (0x0001, 0x0000_0000),
        (0x0090, 0x0000_0000),
        (0x03ff, 0x0000_0000),
        (0x8090, 0x8000_0000),
        (0x0400, 0x3880_0000),
        (0x3c00, 0x3f80_0000),
        (0x7bff, 0x477f_e000),
        (0x7c00, 0x7f80_0000),
        (0xfc00, 0xff80_0000),
        (0x7c01, 0x7f80_0001),
        (0x7e00, 0x7f80_0200),
        (0xfdff, 0xff80_01ff),
    ] {
        let mut v = Vfpu::default();
        v.write_scalar(4, half | (0x3555 << 16)).unwrap();
        v.execute(instruction(0, 4, 1)).unwrap();
        assert_eq!(v.read_vector(0, 2).unwrap(), [expected, 0x3eaa_a000, 0, 0]);
        v.execute(0xdf88_0000 | half).unwrap();
        assert_eq!(v.read_scalar(8).unwrap(), expected);
    }
}

#[test]
fn actual_ffiv_word_expands_in_place_through_cpu_without_losing_second_input() {
    let mut c = Cpu::new(0x0880_4000);
    let mut m = Memory::new();
    m.write_u32(c.pc, 0xd033_0080).unwrap();
    c.vfpu
        .write_vector(0, 2, [0x3c00_c000, 0x7c00_7c01, 0, 0])
        .unwrap();
    assert_eq!(c.step(&mut m).unwrap(), StepOutcome::Executed);
    assert_eq!(c.pc, 0x0880_4004);
    assert_eq!(
        c.vfpu.read_vector(0, 4).unwrap(),
        [0xc000_0000, 0x3f80_0000, 0x7f80_0001, 0x7f80_0000]
    );
}

#[test]
fn source_prefix_changes_packed_words_before_half_expansion() {
    // All these S features are measured by PSP-3000 prefix_compat.txt.
    // Negation/absolute modify bit31, hence only the upper half's sign.
    for (prefix, expected) in [
        (0xe4, [0xc000_0000, 0x3f80_0000, 0x4040_0000, 0xc080_0000]),
        (0xe1, [0x4040_0000, 0xc080_0000, 0xc000_0000, 0x3f80_0000]),
        (
            0x0003_00e4,
            [0xc000_0000, 0xbf80_0000, 0x4040_0000, 0x4080_0000],
        ),
        (
            0x0000_03e4,
            [0xc000_0000, 0x3f80_0000, 0x4040_0000, 0x4080_0000],
        ),
        (0x0000_f4a7, [0, 0x3fe0_0000, 0, 0x3ff0_0000]),
    ] {
        let mut v = Vfpu::default();
        v.write_vector(4, 2, [0x3c00_c000, 0xc400_4200, 0, 0])
            .unwrap();
        v.write_control(0, prefix).unwrap();
        v.execute(instruction(0, 4, 2)).unwrap();
        assert_eq!(v.read_vector(0, 4).unwrap(), expected, "prefix {prefix:x}");
    }
}

#[test]
fn exact_hardware_prefix_consumption_case_ignores_t_and_applies_d_to_four_outputs() {
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/prefix_consume.expected#L47
    let mut v = Vfpu::default();
    v.write_vector(4, 4, [1.5_f32, -2.5, 3.5, -4.5].map(f32::to_bits))
        .unwrap();
    v.write_control(0, 0x000f_00b1).unwrap();
    v.write_control(1, 0x0000_f40d).unwrap();
    v.write_control(2, 0x55).unwrap();
    v.execute(instruction(0, 4, 2)).unwrap();
    assert_eq!(v.read_vector(0, 4).unwrap(), [0, 0x3f80_0000, 0, 0]);
    assert_eq!(&v.control[..3], &[0xe4, 0xe4, 0]);
    v.write_vector(8, 4, [0.25_f32, 0.5, 0.75, 1.25].map(f32::to_bits))
        .unwrap();
    v.write_vector(12, 4, [100_f32, 200., 300., 400.].map(f32::to_bits))
        .unwrap();
    v.execute(0x6000_8081 | (8 << 8) | (12 << 16)).unwrap();
    assert_eq!(
        v.read_vector(1, 4).unwrap(),
        [0x42c8_8000, 0x4348_8000, 0x4396_6000, 0x43c8_a000]
    );
}

#[test]
fn destination_masks_cover_expanded_lanes_and_scalar_input_preserves_other_lanes() {
    let mut v = Vfpu::default();
    v.write_vector(0, 4, [11, 22, 33, 44]).unwrap();
    v.write_scalar(4, 0x4000_c000).unwrap();
    v.write_control(2, 1 | (0x100 << 1)).unwrap();
    v.execute(instruction(0, 4, 1)).unwrap();
    assert_eq!(v.read_vector(0, 4).unwrap(), [0, 22, 33, 44]);
    v.write_vector(4, 2, [0x4000_c000, 0x7e00_8000, 0, 0])
        .unwrap();
    v.write_control(2, 3 | (1 << 2) | (0x100 << 2)).unwrap();
    v.execute(instruction(0, 4, 2)).unwrap();
    assert_eq!(
        v.read_vector(0, 4).unwrap(),
        [0xbf80_0000, 0x3f80_0000, 33, 0x7f80_0200]
    );
}

#[test]
fn all_hardware_compatible_source_destination_aliases_read_before_writing() {
    // PSP-3000 reg_compat reports ALL-REGS for VH2F.s and VH2F.p.
    for lanes in 1..=2 {
        for source in 0..128 {
            for destination in 0..128 {
                let mut v = Vfpu::default();
                v.write_vector(source, lanes, [0x3c00_c000, 0x4400_4200, 0, 0])
                    .unwrap();
                let expected = if lanes == 1 {
                    [0xc000_0000, 0x3f80_0000, 0, 0]
                } else {
                    [0xc000_0000, 0x3f80_0000, 0x4040_0000, 0x4080_0000]
                };
                v.execute(instruction(destination, source, lanes)).unwrap();
                assert_eq!(v.read_vector(destination, lanes * 2).unwrap(), expected);
            }
        }
    }
}

#[test]
fn unverified_sizes_and_invalid_source_swizzles_fail_without_mutation() {
    for (lanes, prefix) in [(3, 0xe4), (4, 0xe4), (1, 0xe5), (2, 0xee)] {
        let mut v = Vfpu::default();
        v.registers.fill(0xabcdef01);
        v.write_control(0, prefix).unwrap();
        v.write_control(1, 0xf40d).unwrap();
        v.write_control(2, 0x155).unwrap();
        let before = v.clone();
        let word = instruction(0, 4, lanes);
        assert_eq!(
            v.execute(word),
            Err(VfpuError::Unsupported { instruction: word })
        );
        assert_eq!(v, before);
    }
}
