use psp::vfpu::{Vfpu, VfpuError};
use psp::{Cpu, Memory, StepOutcome};

fn word(destination: u8, source: u8) -> u32 {
    0xd03c_8080 | u32::from(destination) | (u32::from(source) << 8)
}

#[test]
fn vi2uc_matches_four_exact_psp_convert_fixture_cases() {
    // Inputs and measured results are preserved together in the fixture.
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/convert.expected#L35
    let mut cases = 0;
    for line in include_str!("fixtures/vfpu-vi2uc.expected").lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let fields: Vec<u32> = line
            .split_whitespace()
            .map(|value| u32::from_str_radix(value, 16).unwrap())
            .collect();
        assert_eq!(fields.len(), 5);
        let mut v = Vfpu::default();
        v.write_vector(0, 4, fields[..4].try_into().unwrap())
            .unwrap();
        v.execute(word(1, 0)).unwrap();
        assert_eq!(v.read_vector(1, 4).unwrap(), [fields[4], 0, 0, 0]);
        cases += 1;
    }
    assert_eq!(cases, 4);
}

#[test]
fn real_ffii_instruction_packs_in_place_through_the_cpu_decoder() {
    let mut c = Cpu::new(0x0880_4000);
    let mut m = Memory::new();
    m.write_u32(c.pc, 0xd03c_8080).unwrap(); // VI2UC.q S000, C000.
    let input = [0, 0x3fff_ffff, 0x7fff_ffff, 0x8000_0000];
    c.vfpu.write_vector(0, 4, input).unwrap();
    assert_eq!(c.step(&mut m).unwrap(), StepOutcome::Executed);
    assert_eq!(c.pc, 0x0880_4004);
    assert_eq!(
        c.vfpu.read_vector(0, 4).unwrap(),
        [0x00ff_7f00, input[1], input[2], input[3]]
    );
}

#[test]
fn source_prefix_swizzle_sign_abs_and_constants_apply_to_raw_integer_bits() {
    // PSP-3000 prefix_compat.txt verifies all four source-prefix features,
    // including abs/negate/constants despite the integer interpretation.
    // https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/prefix_compat.txt#L242
    for (prefix, expected) in [
        (0xe4, 0x0000_00ff),
        (0x1b, 0xff00_0000),
        (0x000f_00e4, 0x0000_ff00),
        (0x0000_0fe4, 0x0000_ffff),
        (0x0000_f039, 0x007e_807f), // [1, 2, 1/2, 0] float bit constants.
    ] {
        let mut v = Vfpu::default();
        v.write_vector(4, 4, [0x7f80_0000, 0xff80_0000, 1, 0x8000_0001])
            .unwrap();
        v.write_control(0, prefix).unwrap();
        v.execute(word(0, 4)).unwrap();
        assert_eq!(v.read_scalar(0).unwrap(), expected, "prefix {prefix:x}");
    }
}

#[test]
fn all_three_prefixes_are_consumed_and_target_is_ignored_per_hardware_fixture() {
    // Exact hardware fixture: S[-y,-x,-w,-z], T[1,1/2,3,0], D[0:1 x4].
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/prefix_consume.expected#L52
    let mut v = Vfpu::default();
    v.write_vector(4, 4, [1.5_f32, -2.5, 3.5, -4.5].map(f32::to_bits))
        .unwrap();
    v.write_control(0, 0x000f_00b1).unwrap();
    v.write_control(1, 0x0000_f40d).unwrap();
    v.write_control(2, 0x55).unwrap();
    v.execute(word(0, 4)).unwrap();
    assert_eq!(v.read_vector(0, 4).unwrap(), [0x0081_0080, 0, 0, 0]);
    assert_eq!(&v.control[..3], &[0xe4, 0xe4, 0]);
}

#[test]
fn destination_prefix_masks_and_saturates_the_single_packed_word_as_float_bits() {
    // PSP-3000 prefix_compat.txt establishes both destination features.
    // Packed data is reinterpreted as fp32 only by D saturation; the integer
    // conversion itself never canonicalizes NaNs or flushes subnormals.
    for (input, prefix, expected) in [
        ([0, 0, 0, 0x2000_0000], 1, 0x3f80_0000), // packed +2 -> +1.
        ([0, 0, 0, 0x6000_0000], 1, 0),           // packed -2 -> 0.
        ([0, 0, 0, 0x6000_0000], 3, 0xbf80_0000), // packed -2 -> -1.
        ([0x0080_0000, 0, 0, 0], 1, 1),           // Preserve a subnormal payload.
        ([0x0080_0000, 0, 0x4000_0000, 0x3f80_0000], 1, 0x7f80_0001),
        ([0, 0, 0, 0x2000_0000], 0x100, 0x1234_5678),
        ([0, 0, 0, 0x2000_0000], 0xefc, 0x4000_0000), // Other D lanes ignored.
    ] {
        let mut v = Vfpu::default();
        v.write_vector(4, 4, input).unwrap();
        v.write_scalar(0, 0x1234_5678).unwrap();
        v.write_control(2, prefix).unwrap();
        v.execute(word(0, 4)).unwrap();
        assert_eq!(v.read_scalar(0).unwrap(), expected, "prefix {prefix:x}");
    }
}

#[test]
fn all_scalar_destinations_and_vector_sources_allow_overlap() {
    // The PSP-3000 register-compatibility result is [OK] [ALL-REGS].
    // https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/reg_compat.txt#L200
    for source in 0..128 {
        for destination in 0..128 {
            let mut v = Vfpu::default();
            v.registers.fill(0xdead_beef);
            v.write_vector(source, 4, [0x0080_0000, 0x1000_0000, 0x7fff_ffff, u32::MAX])
                .unwrap();
            let mut expected = v.registers;
            expected[usize::from(destination)] = 0x00ff_2001;
            v.execute(word(destination, source)).unwrap();
            assert_eq!(v.registers, expected, "src{source} dst{destination}");
        }
    }
}

#[test]
fn unimplemented_widths_and_neighbor_pack_opcodes_remain_explicit_errors() {
    for instruction in [
        0xd03c_0000,
        0xd03c_0080,
        0xd03c_8000,
        0xd03d_0080,
        0xd03e_0000,
        0xd03b_8000,
        0xd03f_0000,
    ] {
        let mut v = Vfpu::default();
        v.registers.fill(0x7fff_ffff);
        v.write_control(0, 0xf00e4).unwrap();
        v.write_control(1, 0xf000).unwrap();
        v.write_control(2, 0x555).unwrap();
        let before = v.clone();
        assert_eq!(
            v.execute(instruction),
            Err(VfpuError::Unsupported { instruction })
        );
        assert_eq!(v, before);
    }
}

#[test]
fn vi2s_packs_the_upper_halves_of_each_pair_low_first() {
    // Tekken 6's VI2S.q C100, C100 (0xd03f8484): four integers in place to two words.
    let mut v = Vfpu::default();
    v.write_vector(4, 4, [0x1234_5678, 0x9abc_def0, 0x8000_ffff, 0x7fff_0001]).unwrap();
    v.execute(0xd03f_8484).unwrap();
    assert_eq!(&v.read_vector(4, 4).unwrap()[..2], [0x9abc_1234, 0x7fff_8000]);
    let mut v = Vfpu::default();
    v.write_vector(0, 2, [0xffff_0000, 0x0001_ffff, 0, 0]).unwrap();
    v.execute(0xd03f_0080 | 0x10).unwrap(); // VI2S.p into S100.
    assert_eq!(v.read_vector(0x10, 1).unwrap()[0], 0x0001_ffff);
}

#[test]
fn vs2i_and_vus2i_unpack_each_words_halves_low_first_into_the_top_of_two_integers() {
    // Gran Turismo's VS2I.p C020, C100 (0xd03b0482): two words to four integers.
    let mut v = Vfpu::default();
    v.write_vector(4, 2, [0x9abc_1234, 0x7fff_8000, 0, 0]).unwrap();
    v.execute(0xd03b_0482).unwrap();
    assert_eq!(v.read_vector(2, 4).unwrap(), [0x1234_0000, 0x9abc_0000, 0x8000_0000, 0x7fff_0000]);
    let mut v = Vfpu::default();
    v.write_vector(4, 1, [0xffff_0001, 0, 0, 0]).unwrap();
    v.execute(0xd03a_0402).unwrap(); // VUS2I.s S100 to C020.p.
    assert_eq!(&v.read_vector(2, 2).unwrap()[..2], [0x0000_8000, 0x7fff_8000]);
}

#[test]
fn vi2c_and_vi2us_pack_the_top_byte_or_unsigned_half_of_each_integer() {
    let mut v = Vfpu::default();
    v.write_vector(4, 4, [0x1234_5678, 0x80ff_ffff, 0xff00_0000, 0x7f00_0000]).unwrap();
    v.execute(0xd03d_8480).unwrap(); // VI2C.q C100 to S000.
    assert_eq!(v.read_scalar(0).unwrap(), 0x7fff_8012);
    v.execute(0xd03e_8480).unwrap(); // VI2US.q C100 to C000.p.
    assert_eq!(&v.read_vector(0, 2).unwrap()[..2], [0x0000_2468, 0xfe00_0000]);
}

#[test]
fn colour_packing_turns_four_rgba8888_colours_into_16_bit_ones_lowest_first() {
    let colours = [0x8040_20ff, 0x00ff_0080, 0xffff_ffff, 0x1234_5678];
    for (unary, expected) in [
        // VT4444: a>>4, b>>4, g>>4, r>>4.
        (0xd059_u32, [0x0f08_842f, 0x1357_ffff]),
        // VT5551: a>>7, b>>3, g>>3, r>>3.
        (0xd05a, [0x7c10_a09f, 0x194f_ffff]),
        // VT5650: b>>3, g>>2, r>>3.
        (0xd05b, [0xf810_411f, 0x32af_ffff]),
    ] {
        let mut v = Vfpu::default();
        v.write_vector(0x0a, 4, colours).unwrap();
        // As Battlefront II's VT4444.Q (0xd0598a8b): vd 0x0b, vs 0x0a.
        v.execute(unary << 16 | 0x8a8b).unwrap();
        assert_eq!(&v.read_vector(0x0b, 2).unwrap()[..2], expected, "{unary:x}");
    }
}
