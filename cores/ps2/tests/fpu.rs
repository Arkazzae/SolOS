//! Bit vectors cross-checked against the PS2 hardware results in
//! https://github.com/unknownbrackets/ps2autotests/tree/master/tests/cpu/ee_fpu
//! and the console captures in ARMSX2 tests/ctest/core/recompilers. These
//! selected vectors do not establish complete equivalence for every input.

use ps2::fpu::*;

fn op(fmt: u32, function: u32, fs: u32, ft: u32, fd: u32) -> u32 {
    (17 << 26) | (fmt << 21) | (ft << 16) | (fs << 11) | (fd << 6) | function
}

fn compute(function: u32, a: u32, b: u32) -> (u32, u32) {
    let mut fpu = Fpu::default();
    fpu.r[1] = a;
    fpu.r[2] = b;
    fpu.execute(op(16, function, 1, 2, 3)).unwrap();
    (fpu.r[3], fpu.read_control(31).unwrap())
}

const INITIAL: u32 = 0x0100_0001;

#[test]
fn control_has_hardware_read_aliases_fixed_bits_and_writable_mask() {
    let mut fpu = Fpu::default();
    for i in 0..16 {
        assert_eq!(fpu.read_control(i), Some(0x2e30));
    }
    for i in 16..32 {
        assert_eq!(fpu.read_control(i), Some(INITIAL));
    }
    assert_eq!(fpu.read_control(32), None);
    assert!(fpu.write_control(31, u32::MAX));
    assert_eq!(fpu.read_control(31), Some(0x0183_c079));
    assert!(fpu.condition());
    for i in 0..31 {
        assert!(fpu.write_control(i, 0));
    }
    assert_eq!(fpu.read_control(31), Some(0x0183_c079));
    assert!(!fpu.write_control(32, 0));
    assert!(fpu.write_control(31, 3));
    assert_eq!(fpu.read_control(31), Some(INITIAL));
    assert!(!fpu.condition());
    for (write, read) in [
        (0x7c, 0x79),
        (0xf80, 1),
        (0x1f000, 0x1c001),
        (0x20000, 0x20001),
        (0x1c0000, 1),
    ] {
        fpu.write_control(31, write);
        assert_eq!(fpu.read_control(31), Some(0x0100_0000 | read));
    }
}

#[test]
fn extended_exponent_is_finite_for_add_sub_and_multiply() {
    for (function, a, b, result) in [
        (0, 0x7f80_0000, 0, 0x7f80_0000),
        (0, 0x7f80_0001, 0x3f80_0000, 0x7f80_0001),
        (0, 0x7fff_ffff, 0xffff_ffff, 0),
        (1, 0, 0x7f80_0000, 0xff80_0000),
        (1, 0x7f80_0000, 0x7f80_0000, 0),
        (2, 0x7f7f_ffff, 0x4000_0000, 0x7fff_ffff),
        (2, 0x7f80_0001, 0x3f80_0000, 0x7f80_0001),
    ] {
        let (actual, status) = compute(function, a, b);
        assert_eq!(actual, result, "function={function}, {a:08x}, {b:08x}");
        assert_eq!(status, INITIAL);
    }
}

#[test]
fn add_sub_use_ee_alignment_truncation_and_chop_result() {
    for (function, a, b, result) in [
        (0, 0x3fff_ffff, 0x3f80_0000, 0x403f_ffff),
        (1, 0x3fff_ffff, 0x3f80_0000, 0x3f7f_fffe),
        (0, 0x3f80_0000, 0x3300_0000, 0x3f80_0000), // +2^-25
        (1, 0x3f80_0000, 0x3300_0000, 0x3f80_0000), // smaller operand discarded
        (1, 0x3f80_0000, 0x3380_0000, 0x3f7f_ffff), // 2^-24 survives
        (0, 0x0080_0001, 0x8080_0000, 0),           // exact difference below minimum
    ] {
        assert_eq!(compute(function, a, b).0, result);
    }
}

#[test]
fn zero_signs_and_denormal_inputs_follow_ee_rules() {
    for (a, b, add, sub, mul, div) in [
        (0, 0, 0, 0, 0, 0x7fff_ffff),
        (0, 0x8000_0000, 0, 0, 0x8000_0000, 0xffff_ffff),
        (0x8000_0000, 0, 0, 0x8000_0000, 0x8000_0000, 0xffff_ffff),
        (0x8000_0000, 0x8000_0000, 0x8000_0000, 0, 0, 0x7fff_ffff),
    ] {
        assert_eq!(compute(0, a, b).0, add);
        assert_eq!(compute(1, a, b).0, sub);
        assert_eq!(compute(2, a, b).0, mul);
        assert_eq!(compute(3, a, b).0, div);
    }
    assert_eq!(compute(0, 0x007f_ffff, 0x3f80_0000), (0x3f80_0000, INITIAL));
    assert_eq!(compute(2, 0x8000_0001, 0x3f80_0000), (0x8000_0000, INITIAL));
    assert_eq!(compute(4, 0, 0x8000_0000), (0, INITIAL));
    assert_eq!(compute(4, 0, 0x8000_0001), (0, INITIAL));
}

#[test]
fn overflow_underflow_causes_clear_while_sticky_flags_accumulate() {
    let mut fpu = Fpu::default();
    fpu.r[1] = 0x7fff_ffff;
    fpu.r[2] = 0x4000_0000;
    fpu.execute(op(16, 2, 1, 2, 3)).unwrap();
    assert_eq!(fpu.r[3], 0x7fff_ffff);
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | OVERFLOW | STICKY_OVERFLOW)
    );
    fpu.r[1] = 0x0080_0000;
    fpu.r[2] = 0xbf00_0000;
    fpu.execute(op(16, 2, 1, 2, 3)).unwrap();
    assert_eq!(fpu.r[3], 0x8000_0000);
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | UNDERFLOW | STICKY_UNDERFLOW | STICKY_OVERFLOW)
    );
    fpu.r[1] = 0x3f80_0000;
    fpu.r[2] = 0x3f80_0000;
    fpu.execute(op(16, 0, 1, 2, 3)).unwrap();
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | STICKY_UNDERFLOW | STICKY_OVERFLOW)
    );
}

#[test]
fn division_uses_nearest_vectors_extended_range_and_signed_saturation() {
    for (a, b, result) in [
        (0x3f80_0000, 0x4040_0000, 0x3eaa_aaab),
        (0x3f80_0000, 0x3fc0_0000, 0x3f2a_aaab),
        (0x3f80_0000, 0x3fff_ffff, 0x3f00_0001),
        (0x7fff_ffff, 0x7fff_ffff, 0x3f80_0000),
        (0x7fff_ffff, 0xffff_ffff, 0xbf80_0000),
        (0x7f80_0000, 0x3f80_0000, 0x7f80_0000),
        (0x3f80_0000, 0x7f80_0001, 0),
        (0x3f80_0000, 0xffff_ffff, 0x8000_0000),
        (0xffff_ffff, 0x0080_0000, 0xffff_ffff),
    ] {
        assert_eq!(compute(3, a, b), (result, INITIAL), "{a:08x}/{b:08x}");
    }
}

#[test]
fn invalid_and_divide_flags_are_independent_of_overflow_underflow() {
    let mut fpu = Fpu::default();
    fpu.write_control(31, OVERFLOW | UNDERFLOW);
    fpu.r[1] = 0;
    fpu.r[2] = 0;
    fpu.execute(op(16, 3, 1, 2, 3)).unwrap();
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | OVERFLOW | UNDERFLOW | INVALID | STICKY_INVALID)
    );
    fpu.r[1] = 0x3f80_0000;
    fpu.execute(op(16, 3, 1, 2, 3)).unwrap();
    assert_eq!(
        fpu.read_control(31),
        Some(
            INITIAL
                | OVERFLOW
                | UNDERFLOW
                | DIVIDE_BY_ZERO
                | STICKY_DIVIDE_BY_ZERO
                | STICKY_INVALID
        )
    );
    fpu.r[2] = 0x3f80_0000;
    fpu.execute(op(16, 3, 1, 2, 3)).unwrap();
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | OVERFLOW | UNDERFLOW | STICKY_DIVIDE_BY_ZERO | STICKY_INVALID)
    );
    // The divide unit flushes its own underflow without changing O/U flags.
    fpu.write_control(31, 0);
    fpu.r[1] = 0x0080_0000;
    fpu.r[2] = 0x4040_0000;
    fpu.execute(op(16, 3, 1, 2, 3)).unwrap();
    assert_eq!((fpu.r[3], fpu.read_control(31)), (0, Some(INITIAL)));
}

#[test]
fn sqrt_uses_ft_positive_magnitude_and_nearest_hardware_vectors() {
    for (input, result) in [
        (0x3f80_0000, 0x3f80_0000),
        (0x3fc0_0000, 0x3f9c_c471),
        (0x3fff_ffff, 0x3fb5_04f3),
        (0x4000_0000, 0x3fb5_04f3),
        (0x4040_0000, 0x3fdd_b3d7),
        (0x7f80_0000, 0x5f80_0000),
        (0x7fff_ffff, 0x5fb5_04f3),
        (0xdead_beef, 0x4f15_2108),
    ] {
        let (actual, status) = compute(4, 0xffff_ffff, input);
        assert_eq!(actual, result, "sqrt {input:08x}");
        let flags = if input & 0x8000_0000 != 0 {
            INVALID | STICKY_INVALID
        } else {
            0
        };
        assert_eq!(status, INITIAL | flags);
    }
}

#[test]
fn rsqrt_matches_selected_hardware_vectors_after_integer_digit_recurrence() {
    for (a, b, result) in [
        (0x3f80_0000, 0x41c8_0000, 0x3e4c_cccd),
        (0x4040_0000, 0x4040_0000, 0x3fdd_b3d7),
        (0x3f80_0000, 0x7f80_0000, 0x1f80_0000),
        (0x7f80_0000, 0x7f80_0000, 0x5f80_0000),
        (0x7fff_ffff, 0x7fff_ffff, 0x5fb5_04f2),
    ] {
        let (actual, status) = compute(22, a, b);
        assert_eq!(actual, result, "rsqrt {a:08x}, {b:08x}");
        assert_eq!(status, INITIAL);
    }
    for a in [0, 0x8000_0000] {
        for b in [0, 0x8000_0000] {
            assert_eq!(
                compute(22, a, b),
                (a | 0x7fff_ffff, INITIAL | INVALID | STICKY_INVALID)
            );
        }
    }
    assert_eq!(
        compute(22, 0xbf80_0000, 0x8000_0000),
        (
            0xffff_ffff,
            INITIAL | DIVIDE_BY_ZERO | STICKY_DIVIDE_BY_ZERO
        )
    );
    assert_eq!(
        compute(22, 0x3f80_0000, 0xbf80_0000),
        (0x3f80_0000, INITIAL | INVALID | STICKY_INVALID)
    );
}

#[test]
fn conversions_truncate_saturate_and_leave_control_flags_untouched() {
    for (input, result) in [
        (0x3fc0_0000, 1),
        (0xbfc0_0000, u32::MAX),
        (0x4f00_0000, 0x7fff_ffff),
        (0xcf00_0000, 0x8000_0000),
        (0x4eff_ffff, 0x7fff_ff80),
        (0xceff_ffff, 0x8000_0080),
        (0x7fff_ffff, 0x7fff_ffff),
        (0xffff_ffff, 0x8000_0000),
        (0x8000_0001, 0),
    ] {
        let mut fpu = Fpu::default();
        fpu.write_control(31, u32::MAX);
        fpu.r[1] = input;
        fpu.execute(op(16, 36, 1, 0, 3)).unwrap();
        assert_eq!(fpu.r[3], result);
        assert_eq!(fpu.read_control(31), Some(0x0183_c079));
    }
    for (input, result) in [
        (0x7fff_ffff, 0x4eff_ffff),
        (0x8000_0000, 0xcf00_0000),
        (0xffff_ffff, 0xbf80_0000),
        (0x3fbe_b852, 0x4e7e_fae1),
        (0x3fc1_47ae, 0x4e7f_051e),
    ] {
        let mut fpu = Fpu::default();
        fpu.r[1] = input;
        fpu.execute(op(20, 32, 1, 0, 3)).unwrap();
        assert_eq!(fpu.r[3], result);
        assert_eq!(fpu.read_control(31), Some(INITIAL));
    }
}

#[test]
fn max_min_abs_neg_mov_preserve_raw_denormal_and_extended_bits() {
    for (function, a, b, expected) in [
        (5, 0xffff_ffff, 0, 0x7fff_ffff),
        (5, 0x8000_0001, 0, 1),
        (7, 1, 0, 0x8000_0001),
        (6, 0xff80_0001, 0, 0xff80_0001),
        (40, 0x8000_0000, 0, 0),
        (41, 0, 0x8000_0000, 0x8000_0000),
        (41, 0, 1, 0),
        (40, 0xffff_ffff, 0xff80_0000, 0xff80_0000),
        (41, 0xffff_ffff, 0xff80_0000, 0xffff_ffff),
    ] {
        let mut fpu = Fpu::default();
        fpu.r[1] = a;
        fpu.r[2] = b;
        fpu.write_control(31, u32::MAX);
        fpu.execute(op(16, function, 1, 2, 3)).unwrap();
        assert_eq!(fpu.r[3], expected);
        assert_eq!(
            fpu.read_control(31),
            Some(if function == 6 {
                0x0183_c079
            } else {
                0x0183_0079
            })
        );
    }
}

#[test]
fn comparisons_flush_subnormals_accept_exp255_and_only_update_condition() {
    for (a, b, eq, lt, le) in [
        (0, 0x8000_0000, true, false, true),
        (0, 1, true, false, true),
        (0, 0x8000_0001, true, false, true),
        (0x7f80_0000, 0x7f80_0001, false, true, true),
        (0xffff_ffff, 0x7fff_ffff, false, true, true),
        (0x7fff_ffff, 0x7fff_ffff, true, false, true),
    ] {
        for (function, expected) in [(48, false), (50, eq), (52, lt), (54, le)] {
            let mut fpu = Fpu::default();
            fpu.write_control(31, u32::MAX);
            fpu.r[1] = a;
            fpu.r[2] = b;
            fpu.execute(op(16, function, 1, 2, 0)).unwrap();
            assert_eq!(fpu.condition(), expected);
            assert_eq!(fpu.read_control(31).unwrap() & !CONDITION, 0x0103_c079);
        }
    }
}

#[test]
fn acc_operations_distinguish_register_and_accumulator_destinations() {
    let mut fpu = Fpu::default();
    fpu.r[1] = 0x4000_0000; // 2
    fpu.r[2] = 0x4040_0000; // 3
    fpu.execute(op(16, 26, 1, 2, 0)).unwrap(); // MULA: 6
    assert_eq!(fpu.acc, 0x40c0_0000);
    fpu.execute(op(16, 28, 1, 2, 3)).unwrap(); // MADD: 12, ACC remains 6
    assert_eq!((fpu.r[3], fpu.acc), (0x4140_0000, 0x40c0_0000));
    fpu.execute(op(16, 29, 1, 2, 3)).unwrap(); // MSUB: 0, ACC remains 6
    assert_eq!((fpu.r[3], fpu.acc), (0, 0x40c0_0000));
    fpu.execute(op(16, 30, 1, 2, 0)).unwrap(); // MADDA: 12
    assert_eq!(fpu.acc, 0x4140_0000);
    fpu.execute(op(16, 31, 1, 2, 0)).unwrap(); // MSUBA: 6
    assert_eq!(fpu.acc, 0x40c0_0000);
    fpu.execute(op(16, 24, 1, 2, 0)).unwrap(); // ADDA: 5
    assert_eq!(fpu.acc, 0x40a0_0000);
    fpu.execute(op(16, 25, 1, 2, 0)).unwrap(); // SUBA: -1
    assert_eq!(fpu.acc, 0xbf80_0000);
}

#[test]
fn multiply_accumulate_has_two_rounding_stages_and_product_saturation_priority() {
    let mut fpu = Fpu::default();
    fpu.set_acc(0xbf80_0000);
    fpu.r[1] = 0x3f80_0001;
    fpu.r[2] = 0x3f7f_fffe;
    // Exact product = 1 - 2^-46; truncating it before adding -1 gives -2^-24.
    fpu.execute(op(16, 28, 1, 2, 3)).unwrap();
    assert_eq!(fpu.r[3], 0xb380_0000);
    fpu.set_acc(0xffff_ffff);
    fpu.r[1] = 0x7fff_ffff;
    fpu.r[2] = 0x7fff_ffff;
    fpu.execute(op(16, 28, 1, 2, 3)).unwrap();
    assert_eq!(fpu.r[3], 0x7fff_ffff); // overflowed product wins over opposite ACC
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | OVERFLOW | STICKY_OVERFLOW)
    );
}

#[test]
fn underflowing_product_sets_sticky_before_accumulate_clears_cause() {
    let mut fpu = Fpu::default();
    fpu.set_acc(0x3f80_0000);
    fpu.r[1] = 0x0080_0000;
    fpu.r[2] = 0x3e80_0000;
    fpu.execute(op(16, 28, 1, 2, 3)).unwrap();
    assert_eq!(fpu.r[3], 0x3f80_0000);
    assert_eq!(fpu.read_control(31), Some(INITIAL | STICKY_UNDERFLOW));
    fpu.set_acc(0x0080_0003);
    fpu.r[2] = 0x3f80_0000;
    fpu.execute(op(16, 29, 1, 2, 3)).unwrap();
    assert_eq!(fpu.r[3], 0x0040_0000);
    assert_eq!(
        fpu.read_control(31),
        Some(INITIAL | UNDERFLOW | STICKY_UNDERFLOW)
    );
}

#[test]
fn source_destination_aliases_use_original_operands() {
    for fd in [1, 2] {
        let mut fpu = Fpu::default();
        fpu.r[1] = 0x3f80_0000;
        fpu.r[2] = 0x4040_0000;
        fpu.execute(op(16, 3, 1, 2, fd)).unwrap();
        assert_eq!(fpu.r[fd as usize], 0x3eaa_aaab);
    }
}

#[test]
fn unsupported_formats_functions_and_transfers_are_atomic() {
    for word in [
        op(17, 0, 1, 2, 3),
        op(16, 8, 1, 2, 3),
        op(16, 49, 1, 2, 3),
        op(20, 36, 1, 2, 3),
        op(0, 0, 1, 2, 3),
        0xffff_ffff,
    ] {
        let mut fpu = Fpu::default();
        fpu.r[1] = 0x7fff_ffff;
        fpu.r[2] = 0xffff_ffff;
        fpu.write_control(31, u32::MAX);
        let before = fpu.clone();
        assert_eq!(
            fpu.execute(word),
            Err(FpuError::UnsupportedInstruction { instruction: word })
        );
        assert_eq!(fpu, before);
    }
}

#[test]
fn booth_multiplier_is_asymmetric_and_reconstructs_lost_low_columns() {
    // Hardware vectors from ps2autotests/muldiv.expected. Only ft is Booth
    // recoded; swapping a power of two with a full significand changes bits.
    for (a, b, expected) in [
        (0x3f80_0000, 0x3fff_ffff, 0x3fff_fffe),
        (0x3fff_ffff, 0x3f80_0000, 0x3fff_ffff),
        (0x3f80_0000, 0x7fff_ffff, 0x7fff_fffe),
        (0x7fff_ffff, 0x3f80_0000, 0x7fff_ffff),
        (0x3f80_0000, 0xffff_ffff, 0xffff_fffe),
        (0x3fff_ffff, 0x3fff_ffff, 0x407f_fffe),
    ] {
        assert_eq!(compute(2, a, b), (expected, INITIAL));
        let mut fpu = Fpu::default();
        fpu.r[1] = a;
        fpu.r[2] = b;
        fpu.execute(op(16, 26, 1, 2, 0)).unwrap();
        assert_eq!(fpu.acc, expected);
    }
}

#[test]
fn booth_borrow_crosses_exponent_boundary_but_keeps_exact_range_flags() {
    // This 48-bit product exceeds 2^47 by less than column 15. The
    // multiplier loses that column after the range check. Vary only the
    // exponents to cover normal, minimum, saturated and flushed results.
    for (a, b, expected, flags) in [
        (0x3f80_07ff, 0x3fff_f003, 0x3fff_ffff, 0),
        (0x1f80_07ff, 0x207f_f003, 0x0080_0000, 0),
        (0x2000_07ff, 0x207f_f003, 0x00ff_ffff, 0),
        (
            0x3f80_07ff,
            0x7fff_f003,
            0x7fff_ffff,
            OVERFLOW | STICKY_OVERFLOW,
        ),
        (0x1f80_07ff, 0x1fff_f003, 0, UNDERFLOW | STICKY_UNDERFLOW),
    ] {
        for sign in [0, 0x8000_0000] {
            assert_eq!(compute(2, a | sign, b), (expected | sign, INITIAL | flags));
        }
    }
}

#[test]
fn srt_divide_and_root_follow_console_instead_of_ieee_nearest() {
    // SCPH-90000 captures, from ee_fpu_divunit_console_tests.cpp. Each row
    // contains fs, ft, sqrt(ft), fs/ft, fs/sqrt(ft), all read on the console.
    for (a, b, root, quotient, reciprocal_root) in [
        (
            0x4758_d617,
            0x45da_b6cd,
            0x42a7_5179,
            0x40fd_cd57,
            0x4425_e1ba,
        ),
        (
            0x3895_aec3,
            0x4938_608b,
            0x4459_41c1,
            0x2ecf_d404,
            0x33b0_6019,
        ),
        (
            0x3f14_4d9a,
            0x4660_1fed,
            0x42ef_8860,
            0x3829_651d,
            0x3b9e_7fa5,
        ),
        (
            0x482a_9322,
            0x3cfe_8f78,
            0x3e34_8278,
            0x4aab_8a13,
            0x4971_e906,
        ),
        (
            0x363f_2184,
            0x4440_3a4d,
            0x41dd_d57d,
            0x317e_8a10,
            0x33dc_9177,
        ),
        (
            0x3245_d98c,
            0x3764_5ebb,
            0x3b71_ca69,
            0x3a5d_c985,
            0x3651_7a13,
        ),
        (
            0x42c6_54f9,
            0x3c90_8e7b,
            0x3e08_06d0,
            0x45af_9dc4,
            0x443a_a0fa,
        ),
        (
            0x3dd2_0934,
            0x4837_4241,
            0x43d8_98d4,
            0x3512_b3f2,
            0x3978_3ed2,
        ),
    ] {
        assert_eq!(compute(4, a, b), (root, INITIAL));
        assert_eq!(compute(3, a, b), (quotient, INITIAL));
        assert_eq!(compute(22, a, b), (reciprocal_root, INITIAL));
    }
}

#[test]
fn adder_underflow_keeps_normalized_fraction_and_forces_exponent_to_zero() {
    // From the dedicated SCPH-90000 underflow capture; these raw words are
    // neither an IEEE denormal answer nor uniformly flushed zeros.
    for (a, b, expected) in [
        (0x0080_0003, 0x0080_0000, 0x0040_0000),
        (0x0080_0005, 0x0080_0000, 0x0020_0000),
        (0x0080_0007, 0x0080_0000, 0x0060_0000),
        (0x0080_000f, 0x0080_0000, 0x0070_0000),
        (0x8080_0003, 0x8080_0000, 0x8040_0000),
    ] {
        assert_eq!(
            compute(1, a, b),
            (expected, INITIAL | UNDERFLOW | STICKY_UNDERFLOW)
        );
        assert_eq!(
            compute(0, a, b ^ 0x8000_0000),
            (expected, INITIAL | UNDERFLOW | STICKY_UNDERFLOW)
        );
        // Feeding the raw result back into an arithmetic op flushes it.
        assert_eq!(compute(0, expected, 0x3f80_0000), (0x3f80_0000, INITIAL));
    }
}
