#[path = "../src/mmi.rs"]
mod mmi;

fn instruction(function: u32, sub: u32, rs: u32, rt: u32, rd: u32) -> u32 {
    28 << 26 | rs << 21 | rt << 16 | rd << 11 | sub << 6 | function
}

fn lanes(width: u32, values: &[u64]) -> u128 {
    let mask = u64::MAX >> (64 - width);
    values.iter().enumerate().fold(0, |v, (i, x)| {
        v | (u128::from(x & mask) << (i as u32 * width))
    })
}

fn words(values: [u32; 4]) -> u128 {
    lanes(32, &values.map(u64::from))
}

fn halves(values: [u16; 8]) -> u128 {
    lanes(16, &values.map(u64::from))
}

fn repeat(width: u32, value: i128) -> u128 {
    lanes(width, &vec![value as u64; (128 / width) as usize])
}

fn result(function: u32, sub: u32, a: u128, b: u128, sa: u32) -> u128 {
    let mut r = [0; 32];
    let (mut hi, mut lo) = (0, 0);
    r[1] = a;
    r[2] = b;
    r[3] = u128::MAX;
    assert!(mmi::execute(
        instruction(function, sub, 1, 2, 3),
        &mut r,
        &mut hi,
        &mut lo,
        sa
    ));
    r[3]
}

#[test]
fn wrapping_add_and_sub_do_not_carry_or_borrow_between_lanes() {
    for (width, sub) in [(32, 0), (16, 4), (8, 8)] {
        let max = (1i128 << width) - 1;
        for (x, y) in [(max, 1), (0, 1), (max, max), (1, max), (17, 9)] {
            let (a, b) = (repeat(width, x), repeat(width, y));
            assert_eq!(result(8, sub, a, b, 0), repeat(width, x + y));
            assert_eq!(result(8, sub + 1, a, b, 0), repeat(width, x - y));
        }
        let count = (128 / width) as usize;
        let a: Vec<_> = (0..count)
            .map(|i| if i & 1 == 0 { max as u64 } else { 0 })
            .collect();
        let b: Vec<_> = (0..count).map(|i| if i & 1 == 0 { 1 } else { 3 }).collect();
        let expected: Vec<_> = (0..count).map(|i| if i & 1 == 0 { 0 } else { 3 }).collect();
        assert_eq!(
            result(8, sub, lanes(width, &a), lanes(width, &b), 0),
            lanes(width, &expected)
        );
    }
}

#[test]
fn signed_saturation_clamps_both_limits_for_every_lane_width() {
    for (width, sub) in [(32, 16), (16, 20), (8, 24)] {
        let min = -(1i128 << (width - 1));
        let max = (1i128 << (width - 1)) - 1;
        for x in [min, min + 1, -1, 0, 1, max - 1, max] {
            for y in [min, -1, 0, 1, max] {
                let (a, b) = (repeat(width, x), repeat(width, y));
                assert_eq!(
                    result(8, sub, a, b, 0),
                    repeat(width, (x + y).clamp(min, max))
                );
                assert_eq!(
                    result(8, sub + 1, a, b, 0),
                    repeat(width, (x - y).clamp(min, max))
                );
            }
        }
    }
}

#[test]
fn unsigned_saturation_uses_unsigned_limits_and_zero_on_underflow() {
    for (width, sub) in [(32, 16), (16, 20), (8, 24)] {
        let max = (1i128 << width) - 1;
        for x in [0, 1, max / 2, max - 1, max] {
            for y in [0, 1, max / 2, max - 1, max] {
                let (a, b) = (repeat(width, x), repeat(width, y));
                assert_eq!(result(40, sub, a, b, 0), repeat(width, (x + y).min(max)));
                assert_eq!(result(40, sub + 1, a, b, 0), repeat(width, (x - y).max(0)));
            }
        }
    }
}

#[test]
fn comparison_masks_and_min_max_use_signed_lanes() {
    for (width, greater, equal, max_sub, min_sub) in [
        (32, 2, 2, Some(3), Some(3)),
        (16, 6, 6, Some(7), Some(7)),
        (8, 10, 10, None, None),
    ] {
        let min = -(1i128 << (width - 1));
        let max = (1i128 << (width - 1)) - 1;
        for x in [min, -1, 0, 1, max] {
            for y in [min, -1, 0, 1, max] {
                let (a, b) = (repeat(width, x), repeat(width, y));
                assert_eq!(
                    result(8, greater, a, b, 0),
                    if x > y { u128::MAX } else { 0 }
                );
                assert_eq!(
                    result(40, equal, a, b, 0),
                    if x == y { u128::MAX } else { 0 }
                );
                if let Some(sub) = max_sub {
                    assert_eq!(result(8, sub, a, b, 0), repeat(width, x.max(y)));
                }
                if let Some(sub) = min_sub {
                    assert_eq!(result(40, sub, a, b, 0), repeat(width, x.min(y)));
                }
            }
        }
    }
    assert_eq!(
        result(
            8,
            2,
            words([0, u32::MAX, 8, 4]),
            words([1, u32::MAX, 2, 9]),
            0
        ),
        words([0, 0, u32::MAX, 0])
    );
}

#[test]
fn absolute_minimum_saturates_and_padsbh_subtracts_low_adds_high() {
    assert_eq!(
        result(40, 1, 0, words([0x8000_0000, u32::MAX, 0, 0x7fff_ffff]), 0),
        words([0x7fff_ffff, 1, 0, 0x7fff_ffff])
    );
    assert_eq!(
        result(
            40,
            5,
            0,
            halves([0x8000, 0xffff, 0, 0x7fff, 0xfffe, 2, 0x8001, 3]),
            0
        ),
        halves([0x7fff, 1, 0, 0x7fff, 2, 2, 0x7fff, 3])
    );
    assert_eq!(
        result(
            40,
            4,
            halves([1, 5, 0, 0xffff, 1, 5, 0, 0xffff]),
            halves([2, 3, 1, 1, 2, 3, 1, 1]),
            0
        ),
        halves([0xffff, 2, 0xffff, 0xfffe, 3, 8, 1, 0])
    );
}

#[test]
fn extraction_interleaves_rt_then_rs_and_packing_selects_even_lanes() {
    for (width, sub) in [(32, 18), (16, 22), (8, 26)] {
        let count = (128 / width) as usize;
        let a: Vec<u64> = (0..count).map(|i| 0x40 + i as u64).collect();
        let b: Vec<u64> = (0..count).map(|i| 0x80 + i as u64).collect();
        let low: Vec<_> = (0..count / 2).flat_map(|i| [b[i], a[i]]).collect();
        let high: Vec<_> = (count / 2..count).flat_map(|i| [b[i], a[i]]).collect();
        let packed: Vec<_> = b
            .iter()
            .step_by(2)
            .chain(a.iter().step_by(2))
            .copied()
            .collect();
        assert_eq!(
            result(8, sub, lanes(width, &a), lanes(width, &b), 0),
            lanes(width, &low)
        );
        assert_eq!(
            result(40, sub, lanes(width, &a), lanes(width, &b), 0),
            lanes(width, &high)
        );
        assert_eq!(
            result(8, sub + 1, lanes(width, &a), lanes(width, &b), 0),
            lanes(width, &packed)
        );
    }
    let a = halves([0, 1, 2, 3, 4, 5, 6, 7]);
    let b = halves([10, 11, 12, 13, 14, 15, 16, 17]);
    assert_eq!(result(9, 10, a, b, 0), halves([10, 4, 11, 5, 12, 6, 13, 7]));
    assert_eq!(
        result(41, 10, a, b, 0),
        halves([10, 0, 12, 2, 14, 4, 16, 6])
    );
}

#[test]
fn permutations_have_explicit_halfword_and_word_lane_order() {
    let input = halves([10, 11, 12, 13, 14, 15, 16, 17]);
    for (function, sub, expected) in [
        (9, 26, [12, 11, 10, 13, 16, 15, 14, 17]),
        (9, 27, [13, 12, 11, 10, 17, 16, 15, 14]),
        (41, 26, [10, 12, 11, 13, 14, 16, 15, 17]),
        (41, 27, [10, 10, 10, 10, 14, 14, 14, 14]),
    ] {
        assert_eq!(result(function, sub, 0, input, 0), halves(expected));
    }
    let input = words([10, 11, 12, 13]);
    assert_eq!(result(9, 30, 0, input, 0), words([12, 11, 10, 13]));
    assert_eq!(result(9, 31, 0, input, 0), words([11, 12, 10, 13]));
    assert_eq!(result(41, 30, 0, input, 0), words([10, 12, 11, 13]));
}

#[test]
fn colour_pack_unpack_places_five_bit_channels_and_alpha() {
    let pixels = words([0xffff, 0x001f, 0x03e0, 0x7c00]);
    let expanded = words([0x80f8_f8f8, 0x0000_00f8, 0x0000_f800, 0x00f8_0000]);
    assert_eq!(result(8, 30, u128::MAX, pixels, 0), expanded);
    assert_eq!(result(8, 31, 0, expanded, 0), pixels);
    assert_eq!(
        result(
            8,
            31,
            0,
            words([0x7f07_0707, 0xffff_ffff, 0x8000_0000, 0x0000_0007]),
            0
        ),
        words([0, 0xffff, 0x8000, 0])
    );
}

#[test]
fn immediate_shifts_mask_counts_and_arithmetic_shifts_keep_sign() {
    for (width, base) in [(16, 52), (32, 60)] {
        let mask = (1u64 << width) - 1;
        let values: Vec<_> = (0..128 / width)
            .map(|i| [mask, 1 << (width - 1), 3, mask >> 1][i as usize % 4])
            .collect();
        let input = lanes(width, &values);
        for shift in 0..32 {
            let count = shift & (width - 1);
            let left: Vec<_> = values.iter().map(|v| v << count).collect();
            let right: Vec<_> = values.iter().map(|v| v >> count).collect();
            let arithmetic: Vec<_> = values
                .iter()
                .map(|v| {
                    let value = if v & (1 << (width - 1)) != 0 {
                        *v as i128 - (1i128 << width)
                    } else {
                        *v as i128
                    };
                    (value >> count) as u64
                })
                .collect();
            assert_eq!(result(base, shift, 0, input, 0), lanes(width, &left));
            assert_eq!(result(base + 2, shift, 0, input, 0), lanes(width, &right));
            assert_eq!(
                result(base + 3, shift, 0, input, 0),
                lanes(width, &arithmetic)
            );
        }
    }
}

#[test]
fn variable_word_shifts_use_even_lanes_and_sign_extend_each_doubleword() {
    let input = words([0x8000_0001, 0xaaaa_aaaa, 0x9234_5678, 0xbbbb_bbbb]);
    for count in 0..64 {
        let shifts = words([count, u32::MAX, 63 - count, u32::MAX]);
        let left = ((0x8000_0001u32 << (count & 31)) as i32 as i64 as u64 as u128)
            | (((0x9234_5678u32 << ((63 - count) & 31)) as i32 as i64 as u64 as u128) << 64);
        let right = ((0x8000_0001u32 >> (count & 31)) as i32 as i64 as u64 as u128)
            | (((0x9234_5678u32 >> ((63 - count) & 31)) as i32 as i64 as u64 as u128) << 64);
        let arithmetic = (((0x8000_0001u32 as i32 >> (count & 31)) as i64 as u64) as u128)
            | ((((0x9234_5678u32 as i32 >> ((63 - count) & 31)) as i64 as u64) as u128) << 64);
        assert_eq!(result(9, 2, shifts, input, 0), left);
        assert_eq!(result(9, 3, shifts, input, 0), right);
        assert_eq!(result(41, 3, shifts, input, 0), arithmetic);
    }
}

#[test]
fn qfsrv_selects_a_byte_window_from_rt_followed_by_rs() {
    let low: [u8; 16] = std::array::from_fn(|i| i as u8);
    let high: [u8; 16] = std::array::from_fn(|i| i as u8 + 16);
    let joined: Vec<_> = low.into_iter().chain(high).collect();
    for sa in (0..32).chain([255, u32::MAX]) {
        let offset = (sa & 15) as usize;
        let expected = u128::from_le_bytes(joined[offset..offset + 16].try_into().unwrap());
        assert_eq!(
            result(
                40,
                27,
                u128::from_le_bytes(high),
                u128::from_le_bytes(low),
                sa
            ),
            expected
        );
    }
}

#[test]
fn packed_word_multiplication_updates_both_hilo_banks_even_with_rd_zero() {
    let mut r = [0; 32];
    let (mut hi, mut lo) = (u128::MAX, u128::MAX);
    r[1] = words([u32::MAX, 0xdead_beef, 0x8000_0000, 0xdead_beef]);
    r[2] = words([2, 0xaaaa_aaaa, u32::MAX, 0xaaaa_aaaa]);
    assert!(mmi::execute(
        instruction(9, 12, 1, 2, 1),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(r[1], lanes(64, &[(-2i64) as u64, 0x8000_0000]));
    assert_eq!(lo, lanes(64, &[(-2i64) as u64, 0xffff_ffff_8000_0000]));
    assert_eq!(hi, lanes(64, &[u64::MAX, 0]));
    r[1] = u128::MAX;
    r[2] = u128::MAX;
    assert!(mmi::execute(
        instruction(41, 12, 1, 2, 0),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(r[0], 0);
    assert_eq!(lo, lanes(64, &[1, 1]));
    assert_eq!(hi, lanes(64, &[0xffff_ffff_ffff_fffe; 2]));
}

#[test]
fn unsigned_multiply_add_propagates_carry_and_wraps_64_bit_accumulators() {
    let mut r = [0; 32];
    r[1] = words([1, 0xdead_beef, 1, 0xdead_beef]);
    r[2] = r[1];
    let mut hi = words([0, 0x1234_5678, u32::MAX, 0]);
    let mut lo = words([u32::MAX, 0x1234_5678, u32::MAX, 0]);
    assert!(mmi::execute(
        instruction(41, 0, 1, 2, 3),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(r[3], lanes(64, &[0x0000_0001_0000_0000, 0]));
    assert_eq!(lo, 0);
    assert_eq!(hi, 1);
}

#[test]
fn signed_word_accumulation_matches_both_banks_of_the_console() {
    // ps2autotests ee_simd/muldiv.expected, C_P_S32_A and C_P_S32_B.
    let a = words([0x8000_0000, u32::MAX, 0x1234_5678, 0x7fff_ffff]);
    let b = words([u32::MAX, 0x8000_0000, 0x7fff_ffff, 0x1234_5678]);
    let hi = 0x2345_6789_abcd_ef01_0123_4567_89ab_cdef;
    let lo = 0x4567_89ab_cdef_0123_1234_5678_9abc_def0;
    for (sub, upper, lower) in [
        (0, 0xb4e8_1a3d_bbba_aaab, 0x89ab_cdf0_1abc_def0),
        (4, 0xa2b3_c3c5_e023_579b, 0x89ab_cdef_1abc_def0),
    ] {
        let (rd, h, l) = with_hilo(9, sub, a, b, hi, lo);
        assert_eq!(rd, lanes(64, &[lower, upper]));
        let signed = |v: u64| v as i32 as i64 as u64;
        assert_eq!(h, lanes(64, &[signed(lower >> 32), signed(upper >> 32)]));
        assert_eq!(l, lanes(64, &[signed(lower), signed(upper)]));
    }
}

#[test]
fn packed_division_handles_zero_signed_overflow_and_signed_halfword_divisor() {
    let mut r = [0; 32];
    r[1] = words([0x8000_0000, 99, (-7i32) as u32, 99]);
    r[2] = words([u32::MAX, 99, 0, 99]);
    r[3] = 0xfeed;
    let (mut hi, mut lo) = (0, 0);
    assert!(mmi::execute(
        instruction(9, 13, 1, 2, 3),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(lo, lanes(64, &[0xffff_ffff_8000_0000, 1]));
    assert_eq!(hi, lanes(64, &[0, (-7i64) as u64]));
    assert_eq!(r[3], 0xfeed); // PDIV does not write rd.
    r[1] = words([u32::MAX, 0, 0x8000_0000, 0]);
    r[2] = words([1, 0, 0, 0]);
    assert!(mmi::execute(
        instruction(41, 13, 1, 2, 3),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(lo, u128::MAX);
    assert_eq!(hi, lanes(64, &[0, 0xffff_ffff_8000_0000]));
    r[1] = words([7, (-7i32) as u32, 0x8000_0000, 0]);
    r[2] = 0xffff;
    assert!(mmi::execute(
        instruction(9, 29, 1, 2, 3),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(lo, words([(-7i32) as u32, 7, 0x8000_0000, 0]));
    assert_eq!(hi, 0);
}

#[test]
fn hilo_packed_formats_preserve_lane_order_and_saturate() {
    let mut r = [0; 32];
    let mut hi = words([1, 0xffff_0000, u32::MAX, 0x7fff]);
    let mut lo = words([2, 0x1234_5678, 0, 0xffff_8000]);
    for (sub, expected) in [
        (0, words([2, 1, 0, u32::MAX])),
        (1, words([0x1234_5678, 0xffff_0000, 0xffff_8000, 0x7fff])),
        (2, lanes(64, &[0x7fff_ffff, 0xffff_ffff_8000_0000])),
        (3, halves([2, 0x5678, 1, 0, 0, 0x8000, 0xffff, 0x7fff])),
        (4, halves([2, 0x7fff, 1, 0x8000, 0, 0x8000, 0xffff, 0x7fff])),
    ] {
        assert!(mmi::execute(
            instruction(48, sub, 0, 0, 3),
            &mut r,
            &mut hi,
            &mut lo,
            0
        ));
        assert_eq!(r[3], expected, "PMFHL mode {sub}");
    }
    r[1] = words([10, 11, 12, 13]);
    assert!(mmi::execute(
        instruction(49, 0, 1, 0, 0),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!(lo, words([10, 0x1234_5678, 12, 0xffff_8000]));
    assert_eq!(hi, words([11, 0xffff_0000, 13, 0x7fff]));
}

#[test]
fn all_pure_operations_snapshot_sources_before_destination_aliasing_and_ignore_zero_storage() {
    let operations = [
        (8, 0),
        (8, 1),
        (8, 2),
        (8, 3),
        (8, 4),
        (8, 5),
        (8, 6),
        (8, 7),
        (8, 8),
        (8, 9),
        (8, 10),
        (8, 16),
        (8, 17),
        (8, 18),
        (8, 19),
        (8, 20),
        (8, 21),
        (8, 22),
        (8, 23),
        (8, 24),
        (8, 25),
        (8, 26),
        (8, 27),
        (8, 30),
        (8, 31),
        (40, 1),
        (40, 2),
        (40, 3),
        (40, 4),
        (40, 5),
        (40, 6),
        (40, 7),
        (40, 10),
        (40, 16),
        (40, 17),
        (40, 18),
        (40, 20),
        (40, 21),
        (40, 22),
        (40, 24),
        (40, 25),
        (40, 26),
        (40, 27),
        (9, 2),
        (9, 3),
        (9, 8),
        (9, 9),
        (9, 10),
        (9, 14),
        (9, 18),
        (9, 19),
        (9, 26),
        (9, 27),
        (9, 30),
        (9, 31),
        (41, 3),
        (41, 10),
        (41, 14),
        (41, 18),
        (41, 19),
        (41, 26),
        (41, 27),
        (41, 30),
        (48, 0),
        (48, 1),
        (48, 2),
        (48, 3),
        (48, 4),
        (52, 31),
        (54, 31),
        (55, 31),
        (60, 31),
        (62, 31),
        (63, 31),
    ];
    let (h, l) = (
        0x0001_0002_0003_0004_0005_0006_0007_0008,
        0x8000_7fff_8000_7fff_8000_7fff_8000_7fff,
    );
    for (function, sub) in operations {
        for rs in [0, 1, 2] {
            for rt in [0, 1, 2] {
                let mut original = [0; 32];
                original[0] = u128::MAX; // Host corruption must not become a guest source.
                original[1] = 0x0011_2233_4455_6677_8899_aabb_ccdd_eeff;
                original[2] = 0xffee_ddcc_bbaa_9988_7766_5544_3322_1100;
                let mut expected = original;
                let (mut hi, mut lo) = (h, l);
                assert!(mmi::execute(
                    instruction(function, sub, rs, rt, 3),
                    &mut expected,
                    &mut hi,
                    &mut lo,
                    7
                ));
                assert_eq!((hi, lo), (h, l));
                for rd in [0, 1, 2] {
                    let mut actual = original;
                    assert!(mmi::execute(
                        instruction(function, sub, rs, rt, rd),
                        &mut actual,
                        &mut hi,
                        &mut lo,
                        7
                    ));
                    assert_eq!(
                        actual[rd as usize],
                        if rd == 0 { 0 } else { expected[3] },
                        "{function}/{sub}, rs={rs},rt={rt},rd={rd}"
                    );
                    assert_eq!((hi, lo), (h, l));
                    assert_eq!(actual[0], 0);
                }
            }
        }
    }
}

#[test]
fn hilo_transfers_and_logic_use_all_128_bits() {
    let (a, b) = (
        0x0123_4567_89ab_cdef_fedc_ba98_7654_3210,
        0xfedc_ba98_7654_3210_0123_4567_89ab_cdef,
    );
    assert_eq!(
        result(9, 14, a, b, 0),
        0xfedc_ba98_7654_3210_0123_4567_89ab_cdef
    );
    assert_eq!(
        result(41, 14, a, b, 0),
        0xfedc_ba98_7654_3210_0123_4567_89ab_cdef
    );
    assert_eq!(result(9, 18, a, b, 0), a & b);
    assert_eq!(result(9, 19, a, b, 0), a ^ b);
    assert_eq!(result(41, 18, a, b, 0), a | b);
    assert_eq!(result(41, 19, a, b, 0), !(a | b));
    let mut r = [0; 32];
    r[1] = a;
    let (mut hi, mut lo) = (0, b);
    assert!(mmi::execute(
        instruction(41, 8, 1, 0, 0),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!((hi, lo), (a, b));
    assert!(mmi::execute(
        instruction(41, 9, 0, 0, 0),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    assert_eq!((hi, lo), (a, 0));
}

#[test]
fn unsupported_encodings_leave_every_register_including_zero_unchanged() {
    let original = std::array::from_fn(|i| (i as u128 + 1) * 0x1234_5678_9abc_def0);
    for (function, sub) in [
        (8, 11),
        (8, 28),
        (40, 0),
        (40, 19),
        (9, 1),
        (9, 5),
        (9, 22),
        (41, 2),
        (41, 16),
        (48, 5),
        (49, 1),
        (53, 0),
        (0, 0),
    ] {
        let mut r = original;
        let (mut hi, mut lo) = (0xdead_beef, 0xfeed_face);
        assert!(!mmi::execute(
            instruction(function, sub, 1, 2, 3),
            &mut r,
            &mut hi,
            &mut lo,
            u32::MAX
        ));
        assert_eq!(r, original);
        assert_eq!((hi, lo), (0xdead_beef, 0xfeed_face));
    }
    let mut r = original;
    let (mut hi, mut lo) = (0, 0);
    assert!(!mmi::execute(0, &mut r, &mut hi, &mut lo, 0));
    assert_eq!(r, original);
}

fn with_hilo(function: u32, sub: u32, a: u128, b: u128, hi: u128, lo: u128) -> (u128, u128, u128) {
    let mut r = [0; 32];
    let (mut hi, mut lo) = (hi, lo);
    r[1] = a;
    r[2] = b;
    r[3] = u128::MAX;
    assert!(mmi::execute(
        instruction(function, sub, 1, 2, 3),
        &mut r,
        &mut hi,
        &mut lo,
        0
    ));
    (r[3], hi, lo)
}

fn signed_halves(values: [i16; 8]) -> u128 {
    halves(values.map(|v| v as u16))
}

#[test]
fn halfword_multiplies_put_product_n_in_lo0_lo1_hi0_hi1_lo2_lo3_hi2_hi3_and_rd_takes_lo0_hi0_lo2_hi2()
 {
    let a = signed_halves([1, -2, 3, -4, 5, 6, -7, 300]);
    let b = signed_halves([10, 20, -30, 40, 50, -60, 70, 80]);
    // p0..p7 = 10, -40, -90, -160, 250, -360, -490, 24000
    let p = [10i32, -40, -90, -160, 250, -360, -490, 24000];
    // PMULTH replaces every word of HI and LO.
    let (rd, hi, lo) = with_hilo(9, 28, a, b, repeat(32, 0x1111), repeat(32, 0x2222));
    assert_eq!(
        lo,
        words([p[0] as u32, p[1] as u32, p[4] as u32, p[5] as u32])
    );
    assert_eq!(
        hi,
        words([p[2] as u32, p[3] as u32, p[6] as u32, p[7] as u32])
    );
    assert_eq!(
        rd,
        words([p[0] as u32, p[2] as u32, p[4] as u32, p[6] as u32])
    );
    // PMADDH adds each product to the word it lands in, PMSUBH subtracts it (both wrap at 32 bits).
    let (old_hi, old_lo) = (
        words([100, 200, 300, u32::MAX]),
        words([1000, 2000, 3000, 4000]),
    );
    let (rd, hi, lo) = with_hilo(9, 16, a, b, old_hi, old_lo);
    assert_eq!(
        lo,
        words([
            (1000 + p[0]) as u32,
            (2000 + p[1]) as u32,
            (3000 + p[4]) as u32,
            (4000 + p[5]) as u32
        ])
    );
    assert_eq!(
        hi,
        words([
            (100 + p[2]) as u32,
            (200 + p[3]) as u32,
            (300 + p[6]) as u32,
            u32::MAX.wrapping_add(p[7] as u32)
        ])
    );
    assert_eq!(
        rd,
        words([
            (1000 + p[0]) as u32,
            (100 + p[2]) as u32,
            (3000 + p[4]) as u32,
            (300 + p[6]) as u32
        ])
    );
    let (rd, hi, lo) = with_hilo(9, 20, a, b, old_hi, old_lo);
    assert_eq!(
        lo,
        words([
            (1000 - p[0]) as u32,
            (2000 - p[1]) as u32,
            (3000 - p[4]) as u32,
            (4000 - p[5]) as u32
        ])
    );
    assert_eq!(
        hi,
        words([
            (100 - p[2]) as u32,
            (200 - p[3]) as u32,
            (300 - p[6]) as u32,
            u32::MAX.wrapping_sub(p[7] as u32)
        ])
    );
    assert_eq!(
        rd,
        words([
            (1000 - p[0]) as u32,
            (100 - p[2]) as u32,
            (3000 - p[4]) as u32,
            (300 - p[6]) as u32
        ])
    );
}

#[test]
fn horizontal_halfword_multiplies_pair_the_products_and_the_msb_form_complements_the_odd_one() {
    let a = signed_halves([1, -2, 3, -4, 5, 6, -7, 300]);
    let b = signed_halves([10, 20, -30, 40, 50, -60, 70, 80]);
    let p = [10i32, -40, -90, -160, 250, -360, -490, 24000];
    // PHMADH: (odd + even, odd) for the pairs (0,1) (2,3) (4,5) (6,7) into LO0-1, HI0-1, LO2-3, HI2-3.
    let (rd, hi, lo) = with_hilo(9, 17, a, b, repeat(32, 0x7777), repeat(32, 0x5555));
    let w = |n: usize| p[n] as u32;
    assert_eq!(
        lo,
        words([w(1).wrapping_add(w(0)), w(1), w(5).wrapping_add(w(4)), w(5)])
    );
    assert_eq!(
        hi,
        words([w(3).wrapping_add(w(2)), w(3), w(7).wrapping_add(w(6)), w(7)])
    );
    assert_eq!(
        rd,
        words([
            w(1).wrapping_add(w(0)),
            w(3).wrapping_add(w(2)),
            w(5).wrapping_add(w(4)),
            w(7).wrapping_add(w(6))
        ])
    );
    // PHMSBH: (odd - even, !odd).
    let (rd, hi, lo) = with_hilo(9, 21, a, b, 0, 0);
    assert_eq!(
        lo,
        words([
            w(1).wrapping_sub(w(0)),
            !w(1),
            w(5).wrapping_sub(w(4)),
            !w(5)
        ])
    );
    assert_eq!(
        hi,
        words([
            w(3).wrapping_sub(w(2)),
            !w(3),
            w(7).wrapping_sub(w(6)),
            !w(7)
        ])
    );
    assert_eq!(
        rd,
        words([
            w(1).wrapping_sub(w(0)),
            w(3).wrapping_sub(w(2)),
            w(5).wrapping_sub(w(4)),
            w(7).wrapping_sub(w(6))
        ])
    );
}
