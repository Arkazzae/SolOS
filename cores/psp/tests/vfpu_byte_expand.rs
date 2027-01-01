use psp::vfpu::{Vfpu, VfpuError};
use psp::{Cpu, Memory, StepOutcome};

const VUC2I: u32 = 0xd038_0000;
const VC2I: u32 = 0xd039_0000;

fn word(operation: u32, destination: u8, source: u8, lanes: usize) -> u32 {
    operation
        | u32::from(destination)
        | (u32::from(source) << 8)
        | (((lanes as u32 - 1) & 1) << 7)
        | (((lanes as u32 - 1) & 2) << 14)
}

#[test]
fn both_byte_expansions_match_eight_exact_psp_captures() {
    // Pinned primary input/physical-output pairs, not computed expectations.
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/convert.expected#L2
    let mut cases = 0;
    for line in include_str!("fixtures/vfpu-byte-expand.expected").lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bits: Vec<u32> = line
            .split_whitespace()
            .map(|s| u32::from_str_radix(s, 16).unwrap())
            .collect();
        assert_eq!(bits.len(), 6);
        let mut v = Vfpu::default();
        v.write_scalar(4, bits[1]).unwrap();
        v.execute(word(bits[0], 8, 4, 1)).unwrap();
        assert_eq!(v.read_vector(8, 4).unwrap(), bits[2..6]);
        cases += 1;
    }
    assert_eq!(cases, 8);
}

#[test]
fn game_byte_expand_encodings_execute_in_place_through_cpu() {
    for (instruction, expected) in [
        (
            0xd038_0101,
            [0x33b3_b3b3, 0x22a2_a2a2, 0x1191_9191, 0x0080_8080],
        ),
        (
            0xd039_0202,
            [0x6700_0000, 0x4500_0000, 0x2300_0000, 0x0100_0000],
        ),
    ] {
        let mut c = Cpu::new(0x0880_4000);
        let mut m = Memory::new();
        m.write_u32(c.pc, instruction).unwrap();
        let source = ((instruction >> 8) & 127) as u8;
        let destination = (instruction & 127) as u8;
        c.vfpu.write_scalar(source, 0x0123_4567).unwrap();
        assert_eq!(c.step(&mut m).unwrap(), StepOutcome::Executed);
        assert_eq!(c.pc, 0x0880_4004);
        assert_eq!(c.vfpu.read_vector(destination, 4).unwrap(), expected);
    }
}

#[test]
fn source_sign_absolute_and_constants_modify_raw_packed_bits() {
    // PSP-3000 measured prefix compatibility: S abs/negate/constants work
    // before unpacking. These are distinct from per-byte arithmetic signs.
    // https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/prefix_compat.txt#L254
    for (operation, prefix, expected) in [
        (
            VC2I,
            0xe4,
            [0x2100_0000, 0x4300_0000, 0x6500_0000, 0x8700_0000],
        ),
        (
            VC2I,
            0x1_00e4,
            [0x2100_0000, 0x4300_0000, 0x6500_0000, 0x0700_0000],
        ),
        (
            VC2I,
            0x01e4,
            [0x2100_0000, 0x4300_0000, 0x6500_0000, 0x0700_0000],
        ),
        (
            VC2I,
            0x1_01e4,
            [0x2100_0000, 0x4300_0000, 0x6500_0000, 0x8700_0000],
        ),
        (
            VUC2I,
            0xe4,
            [0x1090_9090, 0x21a1_a1a1, 0x32b2_b2b2, 0x43c3_c3c3],
        ),
        (
            VUC2I,
            0x1_00e4,
            [0x1090_9090, 0x21a1_a1a1, 0x32b2_b2b2, 0x0383_8383],
        ),
        (
            VUC2I,
            0x01e4,
            [0x1090_9090, 0x21a1_a1a1, 0x32b2_b2b2, 0x0383_8383],
        ),
        (VC2I, 0x10e5, [0, 0, 0x8000_0000, 0x3f00_0000]), // +1 bits.
        (VUC2I, 0x10e5, [0, 0, 0x4040_4040, 0x1f9f_9f9f]),
        (VC2I, 0x11e4, [0, 0, 0x4000_0000, 0x4000_0000]), // +3 bits.
        (VUC2I, 0x11e4, [0, 0, 0x2020_2020, 0x2020_2020]),
    ] {
        let mut v = Vfpu::default();
        v.write_scalar(4, 0x8765_4321).unwrap();
        v.write_control(0, prefix).unwrap();
        v.execute(word(operation, 0, 4, 1)).unwrap();
        assert_eq!(
            v.read_vector(0, 4).unwrap(),
            expected,
            "op{operation:x} S{prefix:x}"
        );
    }
}

#[test]
fn exact_hardware_prefix_case_reads_only_scalar_s_ignores_t_and_consumes_all() {
    // Hardware S[-y,-x,-w,-z], T[1,1/2,3,0], D[0:1 x4]. The out-of-width
    // scalar S.y produces zero, not the neighboring vector register's value.
    // Both operations have exact all-zero output and reset S/T/D afterward.
    // https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/prefix_consume.expected#L50
    for operation in [VC2I, VUC2I] {
        let mut v = Vfpu::default();
        v.write_vector(4, 4, [1.5_f32, -2.5, 3.5, -4.5].map(f32::to_bits))
            .unwrap();
        v.write_control(0, 0xf_00b1).unwrap();
        v.write_control(1, 0xf40d).unwrap();
        v.write_control(2, 0x55).unwrap();
        v.execute(word(operation, 0, 4, 1)).unwrap();
        assert_eq!(v.read_vector(0, 4).unwrap(), [0; 4]);
        assert_eq!(&v.control[..3], &[0xe4, 0xe4, 0]);
    }
}

#[test]
fn unused_source_lanes_and_target_prefix_do_not_change_scalar_unpack() {
    for operation in [VC2I, VUC2I] {
        let mut v = Vfpu::default();
        v.write_scalar(4, 0xfedc_ba89).unwrap();
        let mut plain = v.clone();
        plain.execute(word(operation, 0, 4, 1)).unwrap();
        v.write_control(0, 0xe_eee4).unwrap(); // Keep S.x identity.
        v.write_control(1, 0xf_ffff).unwrap();
        v.execute(word(operation, 0, 4, 1)).unwrap();
        assert_eq!(v, plain);
    }
}

#[test]
fn destination_saturation_operates_on_all_four_expanded_raw_words() {
    for (operation, input, prefix, expected) in [
        (
            VC2I,
            0xc080_403f,
            0xd5,
            [0x3f00_0000, 0x3f80_0000, 0, 0xbf80_0000],
        ),
        // The unsigned ff endpoint is raw 7fffffff (NaN), not numeric i32max.
        // Ordinary D saturation preserves its payload, as for integer pack.
        (
            VUC2I,
            0xfeff_8000,
            0x55,
            [0, 0x3f80_0000, 0x7fff_ffff, 0x3f80_0000],
        ),
    ] {
        let mut v = Vfpu::default();
        v.write_scalar(4, input).unwrap();
        v.write_control(2, prefix).unwrap();
        v.execute(word(operation, 0, 4, 1)).unwrap();
        assert_eq!(v.read_vector(0, 4).unwrap(), expected);
    }
}

#[test]
fn every_destination_mask_preserves_the_correct_expanded_lanes() {
    for operation in [VC2I, VUC2I] {
        for mask in 0..16 {
            let mut v = Vfpu::default();
            v.write_scalar(4, 0x0123_4567).unwrap();
            v.write_vector(0, 4, [11, 22, 33, 44]).unwrap();
            let mut plain = v.clone();
            plain.execute(word(operation, 0, 4, 1)).unwrap();
            let result = plain.read_vector(0, 4).unwrap();
            let mut expected = [11, 22, 33, 44];
            for lane in 0..4 {
                if mask & (1 << lane) == 0 {
                    expected[lane] = result[lane];
                }
            }
            v.write_control(2, mask << 8).unwrap();
            v.execute(word(operation, 0, 4, 1)).unwrap();
            assert_eq!(v.read_vector(0, 4).unwrap(), expected, "mask{mask:x}");
        }
    }
}

#[test]
fn all_scalar_sources_and_quad_destinations_allow_overlap_without_lost_input() {
    // Physical PSP-3000 reg_compat.txt reports [OK] [ALL-REGS] for both.
    for (operation, expected) in [
        (VC2I, [0x8900_0000, 0xba00_0000, 0xdc00_0000, 0xfe00_0000]),
        (VUC2I, [0x44c4_c4c4, 0x5d5d_5d5d, 0x6e6e_6e6e, 0x7f7f_7f7f]),
    ] {
        for source in 0..128 {
            for destination in 0..128 {
                let mut v = Vfpu::default();
                v.registers.fill(0xdead_beef);
                v.write_scalar(source, 0xfedc_ba89).unwrap();
                let mut expected_registers = v.registers;
                let indices = Vfpu::vector_registers(destination, 4).unwrap();
                for lane in 0..4 {
                    expected_registers[indices[lane]] = expected[lane];
                }
                v.execute(word(operation, destination, source, 1)).unwrap();
                assert_eq!(
                    v.registers, expected_registers,
                    "src{source} dst{destination}"
                );
            }
        }
    }
}

#[test]
fn unsigned_unpack_then_pack_round_trips_every_byte_value_in_every_position() {
    // This round-trip invariant supplements the independent physical goldens;
    // it checks the boundary shared with the existing VI2UC.q implementation.
    for byte in 0..=255_u8 {
        let packed = u32::from_le_bytes([byte, byte ^ 0x80, byte.wrapping_add(37), !byte]);
        let mut v = Vfpu::default();
        v.write_scalar(4, packed).unwrap();
        v.execute(word(VUC2I, 0, 4, 1)).unwrap();
        v.execute(word(0xd03c_0000, 8, 0, 4)).unwrap();
        assert_eq!(v.read_scalar(8).unwrap(), packed, "input{packed:08x}");
    }
}

#[test]
fn invalid_vector_widths_and_unimplemented_neighbors_reject_without_mutation() {
    // VUS2I and VS2I take one or two words: their triple and quad forms are not instructions.
    let mut instructions = vec![0xd03a_8000, 0xd03b_8080];
    for operation in [VC2I, VUC2I] {
        for lanes in 2..=4 {
            instructions.push(word(operation, 0, 4, lanes));
        }
    }
    for instruction in instructions {
        let mut v = Vfpu::default();
        v.registers.fill(0x1234_5678);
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
