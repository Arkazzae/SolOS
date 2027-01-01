use gamecube::fpu::Fpu;
use gamecube::{Cpu, CpuError, Memory};

fn instruction(op: u32, xo: u32, d: usize, a: usize, b: usize, c: usize) -> u32 {
    op << 26 | (d as u32) << 21 | (a as u32) << 16 | (b as u32) << 11 | (c as u32) << 6 | xo << 1
}

fn set(fpu: &mut Fpu, register: usize, values: [f64; 2]) {
    fpu.registers[register] = values.map(f64::to_bits);
}

fn values(fpu: &Fpu, register: usize) -> [f64; 2] {
    fpu.registers[register].map(f64::from_bits)
}

#[test]
fn double_arithmetic_preserves_ps1_and_single_arithmetic_broadcasts() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 1, [1.25, 3.0]);
    set(&mut fpu, 2, [2.5, 4.0]);
    set(&mut fpu, 3, [9.0, 99.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 21, 3, 1, 2, 0))
        .unwrap();
    assert_eq!(values(&fpu, 3), [3.75, 99.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(59, 21, 3, 1, 2, 0))
        .unwrap();
    assert_eq!(values(&fpu, 3), [3.75, 3.75]);
    assert_eq!(cpu.pc, 0);
}

#[test]
fn fused_multiply_add_and_select_use_the_c_operand() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 1, [2.0, 0.0]);
    set(&mut fpu, 2, [3.0, 0.0]);
    set(&mut fpu, 3, [4.0, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 29, 4, 1, 2, 3))
        .unwrap();
    assert_eq!(values(&fpu, 4)[0], 11.0);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 28, 4, 1, 2, 3))
        .unwrap();
    assert_eq!(values(&fpu, 4)[0], 5.0);
    set(&mut fpu, 1, [-0.0, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 23, 4, 1, 2, 3))
        .unwrap();
    assert_eq!(values(&fpu, 4)[0], 4.0);
    set(&mut fpu, 1, [f64::NAN, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 23, 4, 1, 2, 3))
        .unwrap();
    assert_eq!(values(&fpu, 4)[0], 3.0);
}

/// fnmsub and fnmadd negate the rounded result, so an exact zero comes out negative: 0.5 * 0 - 0
/// is +0, its negation -0 (32-bit ARM builds once folded the negation into the fused operation
/// and gave +0, unlike the PC).
#[test]
fn negated_fused_forms_negate_an_exact_zero() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 2, [0.5, 0.5]);
    for (op, xo) in [(63, 30), (59, 30), (4, 30)] {
        fpu.execute(&mut cpu, &mut mem, instruction(op, xo, 14, 2, 17, 9)).unwrap();
        assert_eq!(fpu.registers[14][0], (-0.0f64).to_bits(), "op {op}");
        // FPRF: a negative zero.
        assert_eq!((fpu.fpscr >> 12) & 31, 0x12, "op {op}");
    }
    set(&mut fpu, 3, [1.0, 1.0]);
    set(&mut fpu, 4, [-1.0, -1.0]);
    // -(1 * 1 + -1) = -0.
    fpu.execute(&mut cpu, &mut mem, instruction(63, 31, 5, 3, 4, 3)).unwrap();
    assert_eq!(fpu.registers[5][0], (-0.0f64).to_bits());
}

#[test]
fn single_rounding_modes_are_applied_to_frsp_and_arithmetic() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    let halfway = 1.0 + 2f64.powi(-24);
    set(&mut fpu, 1, [halfway, 0.0]);
    for (mode, expected) in [(0, 1.0), (1, 1.0), (2, (1f32.next_up()) as f64), (3, 1.0)] {
        fpu.fpscr = mode;
        fpu.execute(&mut cpu, &mut mem, instruction(63, 12, 2, 0, 1, 0))
            .unwrap();
        assert_eq!(values(&fpu, 2), [expected; 2]);
        assert_ne!(fpu.fpscr & 0x0200_0000, 0);
    }
}

#[test]
fn conversion_rounds_ties_to_even_truncates_and_saturates() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    for (input, xo, expected) in [
        (2.5, 14, 2i32),
        (-3.9, 15, -3),
        (1e30, 15, i32::MAX),
        (-1e30, 15, i32::MIN),
        (f64::NAN, 15, i32::MIN),
    ] {
        set(&mut fpu, 1, [input, 44.0]);
        fpu.execute(&mut cpu, &mut mem, instruction(63, xo, 2, 0, 1, 0))
            .unwrap();
        assert_eq!(fpu.registers[2][0] as u32, expected as u32);
    }
    cpu.gpr[1] = 0x100;
    fpu.execute(&mut cpu, &mut mem, instruction(31, 983, 2, 0, 1, 0))
        .unwrap();
    assert_eq!(mem.read_u32(0x100).unwrap(), i32::MIN as u32);
}

#[test]
fn unordered_compare_handles_nan_and_signaling_nan_flags() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    fpu.registers[1][0] = 0x7ff8_0000_0000_1234;
    set(&mut fpu, 2, [2.0, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 0, 12, 1, 2, 0))
        .unwrap(); // CR3
    assert_eq!((cpu.cr >> 16) & 15, 1);
    assert_eq!(fpu.fpscr & 0x2000_0000, 0);
    fpu.registers[1][0] = 0x7ff0_0000_0000_1234;
    fpu.execute(&mut cpu, &mut mem, instruction(63, 0, 12, 1, 2, 0))
        .unwrap();
    assert_ne!(fpu.fpscr & 0x2100_0000, 0);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 32, 12, 1, 2, 0))
        .unwrap();
    assert_ne!(fpu.fpscr & 0x0008_0000, 0);
}

#[test]
fn exceptions_are_sticky_and_rc_copies_fpscr_to_cr1() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 1, [1.0, 0.0]);
    set(&mut fpu, 2, [0.0, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 18, 3, 1, 2, 0) | 1)
        .unwrap();
    assert!(values(&fpu, 3)[0].is_infinite());
    assert_ne!(fpu.fpscr & 0x0400_0000, 0);
    assert_eq!((cpu.cr >> 24) & 15, fpu.fpscr >> 28);
    set(&mut fpu, 1, [0.0, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 18, 3, 1, 2, 0) | 1)
        .unwrap();
    assert!(values(&fpu, 3)[0].is_nan());
    assert_ne!(fpu.fpscr & 0x2020_0000, 0);
    assert_ne!(fpu.fpscr & 0x0400_0000, 0);
}

#[test]
fn lfs_broadcasts_lfd_preserves_ps1_and_update_fault_is_atomic() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    cpu.gpr[1] = 0x200;
    mem.write_u32(0x204, 1.5f32.to_bits()).unwrap();
    fpu.execute(&mut cpu, &mut mem, 48 << 26 | 2 << 21 | 1 << 16 | 4)
        .unwrap();
    assert_eq!(values(&fpu, 2), [1.5; 2]);
    mem.write_u64(0x208, 9.0f64.to_bits()).unwrap();
    fpu.execute(&mut cpu, &mut mem, 50 << 26 | 2 << 21 | 1 << 16 | 8)
        .unwrap();
    assert_eq!(values(&fpu, 2), [9.0, 1.5]);
    cpu.gpr[1] = 0x9000_0000;
    let before = fpu.clone();
    assert!(
        fpu.execute(&mut cpu, &mut mem, 49 << 26 | 2 << 21 | 1 << 16 | 4)
            .is_err()
    );
    assert_eq!(fpu, before);
    assert_eq!(cpu.gpr[1], 0x9000_0000);
}

#[test]
fn load_single_retains_signaling_nan_payload_until_arithmetic() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    mem.write_u32(0x100, 0x7f80_1234).unwrap();
    fpu.execute(&mut cpu, &mut mem, 48 << 26 | 1 << 21 | 0x100)
        .unwrap();
    assert_eq!(fpu.registers[1][0], 0x7ff0_0246_8000_0000);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 21, 2, 1, 0, 0))
        .unwrap();
    assert_ne!(fpu.fpscr & 0x0100_0000, 0);
    assert_eq!(fpu.registers[2][0], 0x7ff8_0246_8000_0000);
}

#[test]
fn paired_arithmetic_preserves_lane_order_and_scalar_multiplier() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 1, [2.0, 3.0]);
    set(&mut fpu, 2, [5.0, 7.0]);
    set(&mut fpu, 3, [11.0, 13.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(4, 21, 4, 1, 2, 0))
        .unwrap();
    assert_eq!(values(&fpu, 4), [7.0, 10.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(4, 13, 4, 1, 0, 3))
        .unwrap(); // ps_muls1
    assert_eq!(values(&fpu, 4), [26.0, 39.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(4, 14, 4, 1, 2, 3))
        .unwrap(); // ps_madds0
    assert_eq!(values(&fpu, 4), [27.0, 40.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(4, 10, 4, 1, 2, 3))
        .unwrap();
    assert_eq!(values(&fpu, 4), [9.0, 13.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(4, 11, 4, 1, 2, 3))
        .unwrap();
    assert_eq!(values(&fpu, 4), [11.0, 9.0]);
}

#[test]
fn paired_merge_variants_and_moves_preserve_nan_bits() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 1, [2.0, 3.0]);
    set(&mut fpu, 2, [5.0, 7.0]);
    for (xo, expected) in [
        (528, [2.0, 5.0]),
        (560, [2.0, 7.0]),
        (592, [3.0, 5.0]),
        (624, [3.0, 7.0]),
    ] {
        fpu.execute(&mut cpu, &mut mem, instruction(4, xo, 3, 1, 2, 0))
            .unwrap();
        assert_eq!(values(&fpu, 3), expected);
    }
    fpu.registers[1] = [0x7ff0_0000_0000_0123, 0xfff8_0000_0000_1234];
    fpu.execute(&mut cpu, &mut mem, instruction(4, 72, 2, 0, 1, 0))
        .unwrap();
    assert_eq!(fpu.registers[2], fpu.registers[1]);
    assert_eq!(fpu.fpscr, 0);
}

#[test]
fn quantized_load_scales_signed_types_and_one_element_sets_ps1_to_one() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    cpu.gpr[1] = 0x300;
    cpu.spr[913] = 7 << 16 | 1 << 24; // signed16, scale1
    mem.write_bytes(0x300, &[0xff, 0xf9, 0, 12]).unwrap();
    fpu.execute(&mut cpu, &mut mem, 56 << 26 | 2 << 21 | 1 << 16 | 1 << 12)
        .unwrap();
    assert_eq!(values(&fpu, 2), [-3.5, 6.0]);
    fpu.execute(
        &mut cpu,
        &mut mem,
        56 << 26 | 2 << 21 | 1 << 16 | 1 << 15 | 1 << 12,
    )
    .unwrap();
    assert_eq!(values(&fpu, 2), [-3.5, 1.0]);
    cpu.spr[913] = 4 << 16 | 63 << 24; // unsigned8, scale -1
    mem.write_bytes(0x300, &[5, 7]).unwrap();
    fpu.execute(&mut cpu, &mut mem, 56 << 26 | 2 << 21 | 1 << 16 | 1 << 12)
        .unwrap();
    assert_eq!(values(&fpu, 2), [10.0, 14.0]);
}

#[test]
fn quantized_store_truncates_saturates_and_nan_uses_positive_limit() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    cpu.gpr[1] = 0x300;
    cpu.spr[914] = 6 | 1 << 8; // signed8, scale1
    set(&mut fpu, 2, [-2.75, 100.0]);
    fpu.execute(&mut cpu, &mut mem, 60 << 26 | 2 << 21 | 1 << 16 | 2 << 12)
        .unwrap();
    assert_eq!(mem.read_bytes(0x300, 2).unwrap(), &[251, 127]);
    set(&mut fpu, 2, [f64::NAN, f64::NEG_INFINITY]);
    cpu.spr[914] = 5;
    fpu.execute(&mut cpu, &mut mem, 60 << 26 | 2 << 21 | 1 << 16 | 2 << 12)
        .unwrap();
    assert_eq!(mem.read_bytes(0x300, 4).unwrap(), &[255, 255, 0, 0]);
}

#[test]
fn quantized_pair_fault_cannot_partially_store_or_update_base() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    cpu.gpr[1] = 0x017f_fffc;
    set(&mut fpu, 2, [3.0, 4.0]);
    mem.write_u32(0x017f_fffc, 0x1234_5678).unwrap();
    let result = fpu.execute(&mut cpu, &mut mem, 61 << 26 | 2 << 21 | 1 << 16);
    assert!(matches!(result, Err(CpuError::Memory { .. })));
    assert_eq!(mem.read_u32(0x017f_fffc).unwrap(), 0x1234_5678);
    assert_eq!(cpu.gpr[1], 0x017f_fffc);
}

#[test]
fn fpscr_field_move_restores_rounding_and_mcrfs_clears_exception_bits() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    fpu.registers[1][0] = 0xfff8_0000_0000_0003;
    fpu.execute(&mut cpu, &mut mem, 63 << 26 | 1 << 17 | 1 << 11 | 711 << 1)
        .unwrap(); // last field
    assert_eq!(fpu.fpscr & 15, 3);
    fpu.fpscr = 0x9000_0000;
    fpu.execute(&mut cpu, &mut mem, 63 << 26 | 2 << 23 | 64 << 1)
        .unwrap();
    assert_eq!((cpu.cr >> 20) & 15, 9);
    assert_eq!(fpu.fpscr & 0x9000_0000, 0);
}

#[test]
fn indexed_quantized_load_uses_w_and_gqr_bits_without_aliasing_the_opcode() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    cpu.gpr[1] = 0x300;
    cpu.gpr[2] = 4;
    cpu.spr[919] = 4 << 16;
    mem.write_bytes(0x304, &[9, 12]).unwrap();
    // psq_lux f3,r1,r2,W=1,I=7.
    let word = 4 << 26 | 3 << 21 | 1 << 16 | 2 << 11 | 1 << 10 | 7 << 7 | 38 << 1;
    fpu.execute(&mut cpu, &mut mem, word).unwrap();
    assert_eq!(values(&fpu, 3), [9.0, 1.0]);
    assert_eq!(cpu.gpr[1], 0x304);
}

#[test]
fn quantized_displacement_is_signed_twelve_bits_and_float_stores_flush_denormals() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    cpu.gpr[1] = 0x304;
    set(&mut fpu, 2, [f32::from_bits(1) as f64, -1.0]);
    // psq_st f2,-4(r1),W=0,I=0.
    fpu.execute(&mut cpu, &mut mem, 60 << 26 | 2 << 21 | 1 << 16 | 0xffc)
        .unwrap();
    assert_eq!(mem.read_u32(0x300).unwrap(), 0);
    assert_eq!(mem.read_u32(0x304).unwrap(), (-1.0f32).to_bits());
}

#[test]
fn mtfsb1_sets_exception_summary_and_exact_frsp_clears_rounding_indicators() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    // Set VXSNAN, bit7 in IBM numbering.
    fpu.execute(&mut cpu, &mut mem, instruction(63, 38, 7, 0, 0, 0))
        .unwrap();
    assert_eq!(fpu.fpscr & 0xa100_0000, 0xa100_0000);
    fpu.fpscr |= 0x0006_0000;
    set(&mut fpu, 1, [2.0, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(63, 12, 2, 0, 1, 0))
        .unwrap();
    assert_eq!(fpu.fpscr & 0x0006_0000, 0);
}

#[test]
fn single_subnormal_result_is_classified_in_single_precision() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    set(&mut fpu, 1, [f32::MIN_POSITIVE as f64, 0.0]);
    set(&mut fpu, 2, [0.5, 0.0]);
    fpu.execute(&mut cpu, &mut mem, instruction(59, 25, 3, 1, 0, 2))
        .unwrap();
    assert_eq!((fpu.fpscr >> 12) & 31, 0x14);
    assert_eq!(values(&fpu, 3), [(f32::MIN_POSITIVE / 2.0) as f64; 2]);
}

#[test]
fn dcbz_l_zeroes_one_aligned_cache_line() {
    let (mut fpu, mut cpu, mut mem) = (Fpu::default(), Cpu::default(), Memory::new());
    mem.fill(0x300, 96, 0xff).unwrap();
    cpu.gpr[1] = 0x300;
    cpu.gpr[2] = 63;
    fpu.execute(&mut cpu, &mut mem, instruction(4, 1014, 0, 1, 2, 0))
        .unwrap();
    assert_eq!(mem.read_u8(0x31f).unwrap(), 255);
    assert_eq!(mem.read_bytes(0x320, 32).unwrap(), &[0; 32]);
    assert_eq!(mem.read_u8(0x340).unwrap(), 255);
}
