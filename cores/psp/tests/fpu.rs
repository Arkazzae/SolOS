use psp::fpu::{CONDITION, FCR0, FLUSH, Fpu, FpuError};
use psp::{Cpu, CpuError, Memory};

const ENTRY: u32 = 0x0880_4000;

fn op(format: u32, ft: u32, fs: u32, fd: u32, function: u32) -> u32 {
    (17 << 26) | (format << 21) | (ft << 16) | (fs << 11) | (fd << 6) | function
}

fn compute(fpu: &mut Fpu, function: u32, a: u32, b: u32) -> u32 {
    fpu.r[1] = a;
    fpu.r[2] = b;
    fpu.execute(op(16, 2, 1, 3, function)).unwrap();
    fpu.r[3]
}

#[test]
fn control_registers_preserve_only_allegrex_writable_bits() {
    let mut fpu = Fpu::default();
    assert_eq!(fpu.read_control(0).unwrap(), FCR0);
    fpu.write_control(0, 0).unwrap();
    assert_eq!(fpu.read_control(0).unwrap(), 0x3351);
    fpu.write_control(31, u32::MAX).unwrap();
    assert_eq!(fpu.read_control(31).unwrap(), 0x0181_ffff);
    assert!(fpu.condition());
    assert!(matches!(
        fpu.read_control(2),
        Err(FpuError::UnsupportedControl { register: 2 })
    ));
    assert!(fpu.write_control(2, 0).is_err());
}

#[test]
fn arithmetic_matches_psp_roundmode_reference_vectors() {
    // PSP reference: tests/cpu/fpu/roundmode.expected. Includes a tie, a
    // non-exact quotient, multiply and irrational square root in every mode.
    let mut fpu = Fpu::default();
    for (mode, add, divide, multiply, sqrt) in [
        (0, 0x3f80_0000, 0x3eaa_aaab, 0x3f9a_e148, 0x3fb5_04f3),
        (1, 0x3f80_0000, 0x3eaa_aaaa, 0x3f9a_e148, 0x3fb5_04f3),
        (2, 0x3f80_0001, 0x3eaa_aaab, 0x3f9a_e149, 0x3fb5_04f4),
        (3, 0x3f80_0000, 0x3eaa_aaaa, 0x3f9a_e148, 0x3fb5_04f3),
    ] {
        fpu.fcr31 = mode;
        assert_eq!(compute(&mut fpu, 0, 0x3f80_0000, 0x3380_0000), add);
        assert_eq!(compute(&mut fpu, 3, 0x3f80_0000, 0x4040_0000), divide);
        assert_eq!(compute(&mut fpu, 2, 0x3f8c_cccd, 0x3f8c_cccd), multiply);
        assert_eq!(compute(&mut fpu, 4, 0x4000_0000, 0), sqrt);
    }
}

#[test]
fn directed_addition_retains_sticky_bits_for_extremely_distant_operands() {
    let mut fpu = Fpu::default();
    for (mode, positive, negative) in [
        (0, 0x3f80_0000, 0xbf80_0000),
        (1, 0x3f80_0000, 0xbf7f_ffff),
        (2, 0x3f80_0001, 0xbf7f_ffff),
        (3, 0x3f80_0000, 0xbf80_0000),
    ] {
        fpu.fcr31 = mode;
        assert_eq!(compute(&mut fpu, 0, 0x3f80_0000, 0x0080_0000), positive);
        assert_eq!(compute(&mut fpu, 0, 0xbf80_0000, 0x0080_0000), negative);
    }
}

#[test]
fn conversion_rounding_ties_saturation_and_nan_match_psp_vectors() {
    let mut fpu = Fpu::default();
    for (input, expected) in [
        (0x3f00_0000, [0, 0, 1, 0]),
        (0x3fc0_0000, [2, 1, 2, 1]),
        (0x4020_0000, [2, 2, 3, 2]),
        (0xbfc0_0000, [0xffff_fffe, u32::MAX, u32::MAX, 0xffff_fffe]),
        (0x4f00_0000, [0x7fff_ffff; 4]),
        (0xcf00_0000, [0x8000_0000; 4]),
        (0x7fc0_0000, [0x7fff_ffff; 4]),
        (0xffc0_0000, [0x7fff_ffff; 4]),
    ] {
        for mode in 0..4 {
            fpu.fcr31 = mode;
            assert_eq!(compute(&mut fpu, 36, input, 0), expected[mode as usize]);
            for fixed_mode in 0..4 {
                assert_eq!(
                    compute(&mut fpu, 12 + fixed_mode, input, 0),
                    expected[fixed_mode as usize]
                );
            }
        }
    }
    for (mode, positive, negative) in [
        (0, 0x4b80_0000, 0xcb80_0000),
        (1, 0x4b80_0000, 0xcb80_0000),
        (2, 0x4b80_0001, 0xcb80_0000),
        (3, 0x4b80_0000, 0xcb80_0001),
    ] {
        fpu.fcr31 = mode;
        for (integer, expected) in [(16_777_217_i32, positive), (-16_777_217, negative)] {
            fpu.r[1] = integer as u32;
            fpu.execute(op(20, 0, 1, 3, 32)).unwrap();
            assert_eq!(fpu.r[3], expected);
        }
    }
}

#[test]
fn comparisons_handle_unordered_conditions_and_signaling_forms() {
    let mut fpu = Fpu::default();
    for (a, b, less, equal, unordered) in [
        (1.0_f32.to_bits(), 2.0_f32.to_bits(), true, false, false),
        (2.0_f32.to_bits(), 1.0_f32.to_bits(), false, false, false),
        (0x8000_0000, 0, false, true, false),
        (0x7fc0_0000, 0, false, false, true),
    ] {
        fpu.r[1] = a;
        fpu.r[2] = b;
        for condition in 0..16 {
            fpu.fcr31 = 0;
            fpu.execute(op(16, 2, 1, 0, 48 + condition)).unwrap();
            let expected = condition & 1 != 0 && unordered
                || condition & 2 != 0 && equal
                || condition & 4 != 0 && less;
            assert_eq!(fpu.condition(), expected, "condition {condition}");
            assert_eq!(fpu.fcr31 & (16 << 12) != 0, unordered && condition & 8 != 0);
        }
    }
}

#[test]
fn flush_mode_applies_to_arithmetic_and_conversion_but_not_raw_moves() {
    let mut fpu = Fpu::default();
    assert_eq!(compute(&mut fpu, 2, 0x0080_0000, 0x3f00_0000), 0x0040_0000);
    assert_eq!(compute(&mut fpu, 14, 1, 0), 1);
    fpu.fcr31 = FLUSH;
    assert_eq!(compute(&mut fpu, 2, 0x8080_0000, 0x3f00_0000), 0x8000_0000);
    assert_eq!(fpu.fcr31 & (3 << 12), 3 << 12);
    assert_eq!(compute(&mut fpu, 14, 1, 0), 0);
    assert_eq!(compute(&mut fpu, 6, 0x8000_0001, 0), 0x8000_0001);
    assert_eq!(compute(&mut fpu, 5, 0xff80_0001, 0), 0x7f80_0001);
    assert_eq!(compute(&mut fpu, 7, 0x7f80_0001, 0), 0xff80_0001);
}

#[test]
fn exceptions_update_cause_sticky_flags_and_preserve_destination_on_trap() {
    let mut fpu = Fpu::default();
    assert_eq!(compute(&mut fpu, 3, 0x3f80_0000, 0), 0x7f80_0000);
    assert_ne!(fpu.fcr31 & (8 << 12), 0);
    assert_ne!(fpu.fcr31 & (8 << 2), 0);
    compute(&mut fpu, 0, 0, 0);
    assert_eq!(fpu.fcr31 & (31 << 12), 0);
    assert_ne!(fpu.fcr31 & (8 << 2), 0);
    fpu.fcr31 = 8 << 7;
    fpu.r[1] = 0x3f80_0000;
    fpu.r[2] = 0;
    fpu.r[3] = 0x1234_5678;
    assert_eq!(
        fpu.execute(op(16, 2, 1, 3, 3)),
        Err(FpuError::Exception { cause: 8 })
    );
    assert_eq!(fpu.r[3], 0x1234_5678);
    assert_eq!(fpu.fcr31 & (31 << 2), 0);
    assert_ne!(fpu.fcr31 & (8 << 12), 0);
}

#[test]
fn nan_payloads_and_signed_zeros_are_preserved_where_required() {
    let mut fpu = Fpu::default();
    assert_eq!(compute(&mut fpu, 1, 0x3f80_0000, 0xffc0_0012), 0xffc0_0012);
    assert_eq!(compute(&mut fpu, 0, 0x7f80_0001, 0), 0x7fc0_0001);
    assert_eq!(compute(&mut fpu, 4, 0xbf80_0000, 0), 0x7fc0_0000);
    assert_eq!(compute(&mut fpu, 4, 0x8000_0000, 0), 0x8000_0000);
    assert_eq!(compute(&mut fpu, 3, 0x8000_0000, 0x3f80_0000), 0x8000_0000);
    fpu.fcr31 = 3;
    assert_eq!(compute(&mut fpu, 1, 0x3f80_0000, 0x3f80_0000), 0x8000_0000);
}

#[test]
fn nearest_arithmetic_agrees_with_independent_host_ieee_results() {
    let mut fpu = Fpu::default();
    let mut seed = 0x6c07_895f_u32;
    for _ in 0..10_000 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let a = seed;
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let b = seed;
        let af = f32::from_bits(a);
        let bf = f32::from_bits(b);
        if !af.is_finite() || !bf.is_finite() {
            continue;
        }
        for (operation, expected) in [
            (0, af + bf),
            (1, af - bf),
            (2, af * bf),
            (3, af / bf),
            (4, af.sqrt()),
        ] {
            let actual = compute(&mut fpu, operation, a, b);
            if expected.is_nan() {
                assert!(f32::from_bits(actual).is_nan());
            } else {
                assert_eq!(
                    actual,
                    expected.to_bits(),
                    "op={operation} a={a:#x} b={b:#x}"
                );
            }
        }
    }
}

#[test]
fn cpu_transfers_loads_stores_and_clones_scalar_state() {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    cpu.r[1] = 0x7f80_0001;
    for (index, instruction) in [
        op(4, 1, 5, 0, 0),
        op(0, 2, 5, 0, 0),
        (57 << 26) | (3 << 21) | (5 << 16),
        (49 << 26) | (3 << 21) | (6 << 16),
    ]
    .into_iter()
    .enumerate()
    {
        memory
            .write_u32(ENTRY + index as u32 * 4, instruction)
            .unwrap();
    }
    cpu.r[3] = ENTRY + 0x1000;
    for _ in 0..4 {
        cpu.step(&mut memory).unwrap();
    }
    assert_eq!(cpu.r[2], 0x7f80_0001);
    assert_eq!(cpu.fpu.r[6], 0x7f80_0001);
    let cloned = cpu.clone();
    assert_eq!(cloned.fpu, cpu.fpu);
    assert_eq!(memory.read_u32(cpu.r[3]).unwrap(), 0x7f80_0001);
}

#[test]
fn cop1_branches_use_condition_delay_slots_and_likely_annulment() {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory
        .write_u32(ENTRY, (17 << 26) | (8 << 21) | (1 << 16) | 2)
        .unwrap(); // BC1T
    memory.write_u32(ENTRY + 4, 0x2402_0007).unwrap();
    cpu.fpu.fcr31 = CONDITION;
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.pc, cpu.next_pc), (ENTRY + 4, ENTRY + 12));
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.pc, cpu.r[2]), (ENTRY + 12, 7));
    cpu.jump(ENTRY);
    cpu.fpu.fcr31 = 0;
    memory
        .write_u32(ENTRY, (17 << 26) | (8 << 21) | (3 << 16) | 2)
        .unwrap(); // BC1TL
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.pc, ENTRY + 8);
    cpu.jump(ENTRY);
    cpu.fpu.fcr31 = CONDITION;
    memory
        .write_u32(ENTRY + 4, (17 << 26) | (8 << 21) | 1)
        .unwrap();
    cpu.step(&mut memory).unwrap();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::BranchInDelaySlot { .. })
    ));
}
