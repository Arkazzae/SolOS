use psp::vfpu::{Vfpu, VfpuError};

const ONE: u32 = 0x3f80_0000;
const NAN: u32 = 0x7f80_0001;

fn vocp(destination: u8, source: u8, lanes: usize) -> u32 {
    let size = (lanes - 1) as u32;
    0xd044_0000
        | u32::from(destination)
        | (u32::from(source) << 8)
        | ((size & 1) << 7)
        | ((size & 2) << 14)
}

// Actual PSP bit patterns, not output obtained from a second emulator.
// Inputs and expected output: pspautotests f573fe8, specials.c/.expected,
// section "sorts, butterflies, sign, one's complement, average, sum".
// https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/cpu/vfpu/specials.expected
#[test]
fn hardware_special_values_match_for_every_width() {
    let vectors = [
        (
            [0x7fbf_ffff, ONE, 0xbf80_0000, 0xffbf_ffff],
            [NAN, 0, 0x4000_0000, NAN],
        ),
        ([0x8000_0000, 0, 0x8000_0000, 0], [ONE; 4]),
        (
            [0x7f80_0000, 0xff80_0000, 0x0001_16c2, 0x8001_16c2],
            [0xff80_0000, 0x7f80_0000, ONE, ONE],
        ),
        (
            [0x4040_0000, 0x7fbf_ffff, ONE, 0x4000_0000],
            [0xc000_0000, NAN, 0, 0xbf80_0000],
        ),
        ([0x8001_16c2, 0x0001_16c2, 0x8000_0000, 0], [ONE; 4]),
        (
            [0x4000_0000, 0x4000_0000, 0xc000_0000, 0xc000_0000],
            [0xbf80_0000, 0xbf80_0000, 0x4040_0000, 0x4040_0000],
        ),
    ];
    for lanes in 1..=4 {
        for (input, expected) in vectors {
            let mut vfpu = Vfpu::default();
            vfpu.write_vector(4, lanes, input).unwrap();
            vfpu.execute(vocp(0, 4, lanes)).unwrap();
            assert_eq!(
                &vfpu.read_vector(0, lanes).unwrap()[..lanes],
                &expected[..lanes],
                "lanes={lanes}, input={input:08x?}"
            );
            assert_eq!(&vfpu.control[..3], &[0xe4, 0xe4, 0]);
        }
    }
}

#[test]
fn tekken_word_is_scalar_in_place_and_preserves_other_registers() {
    let mut vfpu = Vfpu::default();
    vfpu.registers.fill(0x1122_3344);
    vfpu.write_scalar(0x60, 0.25_f32.to_bits()).unwrap();
    let mut expected = vfpu.registers;
    expected[0x60] = 0.75_f32.to_bits();
    let mut cpu = psp::Cpu::new(0x0880_0000);
    let mut memory = psp::Memory::new();
    memory.write_u32(cpu.pc, 0xd044_6060).unwrap();
    cpu.vfpu = vfpu;
    assert_eq!(cpu.step(&mut memory).unwrap(), psp::StepOutcome::Executed);
    assert_eq!(cpu.vfpu.registers, expected);
    assert_eq!(cpu.pc, 0x0880_0004);
}

// prefix_compat.txt was measured by davidgfnet on PSP-3000. VOCP supports
// S swizzle/abs/constants, but forces the negate used by its subtraction.
// https://github.com/pspdev/vfpu-docs/blob/f283bbb8d2ed39b6fa3414bd9f62632143b63e06/docs/reference-outputs/prefix_compat.txt#L157
#[test]
fn source_negation_is_ignored_while_swizzle_abs_and_constants_apply() {
    for negative in [0, 0x000f_0000] {
        let mut vfpu = Vfpu::default();
        vfpu.write_vector(4, 4, [-2.0_f32, 0.25, 4.0, -0.5].map(f32::to_bits))
            .unwrap();
        // [|w|, z, 1/2, x], optionally with every negate bit set.
        vfpu.write_control(0, 0x003b | (1 << 8) | (1 << 14) | negative)
            .unwrap();
        vfpu.execute(vocp(0, 4, 4)).unwrap();
        assert_eq!(
            vfpu.read_vector(0, 4).unwrap(),
            [0.5_f32, -3.0, 0.5, 3.0].map(f32::to_bits)
        );
        assert_eq!(&vfpu.control[..3], &[0xe4, 0xe4, 0]);
    }
}

#[test]
fn destination_masks_and_saturation_apply_after_complement() {
    let mut vfpu = Vfpu::default();
    vfpu.write_vector(4, 4, [2.0_f32, -2.0, 2.0, -2.0].map(f32::to_bits))
        .unwrap();
    vfpu.write_vector(0, 4, [0xdead_beef; 4]).unwrap();
    vfpu.write_control(2, 1 | (3 << 2) | (1 << 10) | (2 << 6))
        .unwrap();
    vfpu.execute(vocp(0, 4, 4)).unwrap();
    assert_eq!(
        vfpu.read_vector(0, 4).unwrap(),
        [0, ONE, 0xdead_beef, 3.0_f32.to_bits()]
    );
    assert_eq!(&vfpu.control[..3], &[0xe4, 0xe4, 0]);
}

// These are derived IEEE round-to-nearest-even checks, not additional hardware
// captures. VFPU arithmetic has fixed nearest rounding independent of FCR31.
#[test]
fn subtraction_rounds_to_nearest_even_and_keeps_cancellation_positive_zero() {
    let mut vfpu = Vfpu::default();
    vfpu.write_vector(
        4,
        4,
        [
            0x3380_0000, // 2^-24, exactly representable 1 - 2^-24.
            0xb380_0000, // -2^-24, a tie above 1 that rounds to even 1.
            0xb440_0000, // -3 * 2^-24, a tie above 1 that rounds up to even.
            ONE,
        ],
    )
    .unwrap();
    vfpu.execute(vocp(0, 4, 4)).unwrap();
    assert_eq!(
        vfpu.read_vector(0, 4).unwrap(),
        [0x3f7f_ffff, ONE, 0x3f80_0002, 0]
    );
}

// ALL-REGS is hardware-confirmed for VOCP s/p/t/q in reg_compat.txt.
// Iterating every encoded source/destination also exercises rows, columns,
// partial overlaps and wraparound without writing before all inputs are read.
#[test]
fn every_register_alias_reads_a_snapshot_before_writes() {
    for lanes in 1..=4 {
        for source in 0..128_u8 {
            for destination in 0..128_u8 {
                let mut vfpu = Vfpu {
                    registers: std::array::from_fn(|i| ((i as f32) / 8.0).to_bits()),
                    ..Vfpu::default()
                };
                let input = vfpu.read_vector(source, lanes).unwrap();
                let mut expected = vfpu.clone();
                expected
                    .write_vector(
                        destination,
                        lanes,
                        input.map(|bits| (1.0 - f32::from_bits(bits)).to_bits()),
                    )
                    .unwrap();
                vfpu.execute(vocp(destination, source, lanes)).unwrap();
                assert_eq!(vfpu, expected, "lanes={lanes}, S={source}, D={destination}");
            }
        }
    }
}

#[test]
fn unverified_t_prefix_fails_without_touching_any_vfpu_state() {
    let mut vfpu = Vfpu::default();
    vfpu.registers.fill(ONE);
    vfpu.write_control(0, 0x000f_00e4).unwrap();
    vfpu.write_control(1, 0x000f_f001).unwrap();
    vfpu.write_control(2, 0xf55).unwrap();
    let before = vfpu.clone();
    let instruction = vocp(0, 4, 4);
    assert_eq!(
        vfpu.execute(instruction),
        Err(VfpuError::Unsupported { instruction })
    );
    assert_eq!(vfpu, before);
}

#[test]
fn out_of_width_source_swizzles_fail_atomically_but_constants_remain_valid() {
    for lanes in 1..=3 {
        let instruction = vocp(0, 4, lanes);
        let mut vfpu = Vfpu::default();
        // Lane x asks for an absent lane; its behavior is not inferred from
        // another arithmetic instruction's invalid-swizzle behavior.
        let prefix = (0xe4 & !3) | lanes as u32;
        vfpu.write_control(0, prefix).unwrap();
        let before = vfpu.clone();
        assert_eq!(
            vfpu.execute(instruction),
            Err(VfpuError::Unsupported { instruction })
        );
        assert_eq!(vfpu, before);
        // The same selector names an actual constant when its constant bit
        // is set, so it is within the implemented, documented prefix subset.
        vfpu.write_control(0, prefix | (1 << 12)).unwrap();
        vfpu.execute(instruction).unwrap();
    }
}

#[test]
fn saturated_complement_remains_explicitly_unsupported() {
    for instruction in [0xd045_0000, 0xd045_8080] {
        let mut vfpu = Vfpu::default();
        vfpu.registers.fill(ONE);
        let before = vfpu.clone();
        assert_eq!(
            vfpu.execute(instruction),
            Err(VfpuError::Unsupported { instruction })
        );
        assert_eq!(vfpu, before);
    }
}
