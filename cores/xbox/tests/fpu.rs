use xbox::fpu::*;

fn control(pc: u16, rc: u16) -> Control {
    Control::from_word(0x007f | pc | (rc << 10)).unwrap()
}
fn normal(exponent: i32, significand: u64) -> Ext80 {
    Ext80 {
        sign_exponent: (exponent + 16383) as u16,
        significand,
    }
}

#[test]
fn fild_i64_is_exact_even_beyond_binary64_integer_precision() {
    assert_eq!(
        Ext80::from_i64(i64::MAX),
        Ext80 {
            sign_exponent: 0x403d,
            significand: 0xffff_ffff_ffff_fffe
        }
    );
    assert_eq!(
        Ext80::from_i64(i64::MIN),
        Ext80 {
            sign_exponent: 0xc03e,
            significand: 0x8000_0000_0000_0000
        }
    );
    assert_eq!(
        Ext80::from_i64((1i64 << 53) + 1),
        normal(53, 0x8000_0000_0000_0400)
    );
    let r = Ext80::from_i64(i64::MAX)
        .to_f64_bits(control(0x200, 0))
        .unwrap();
    assert_eq!(r.value, 0x43e0_0000_0000_0000);
    assert_eq!(r.exceptions, PE);
}

#[test]
fn fld_preserves_ieee_payload_and_subnormal_load_flags() {
    assert_eq!(
        Ext80::from_f32_bits(0x3fc0_0000).value,
        normal(0, 0xc000_0000_0000_0000)
    );
    assert_eq!(
        Ext80::from_f64_bits(0x3ff8_0000_0000_0000).value,
        normal(0, 0xc000_0000_0000_0000)
    );
    let tiny = Ext80::from_f64_bits(1);
    assert_eq!(tiny.value, normal(-1074, 1 << 63));
    assert_eq!(tiny.exceptions, DE);
    assert_eq!(Ext80::from_f32_bits(0x8000_0000).value, Ext80::zero(true));
    assert_eq!(
        Ext80::from_f64_bits(0xfff0_0000_0000_0000).value,
        Ext80::infinity(true)
    );
}

#[test]
fn arithmetic_precision_does_not_reduce_extended_exponent_range() {
    let a = normal(2000, 1 << 63);
    let b = normal(-2000, 1 << 63);
    for pc in [0, 0x200, 0x300] {
        let r = a.mul(b, control(pc, 0)).unwrap();
        assert_eq!(r.value, Ext80::ONE);
        assert_eq!(r.exceptions, 0);
    }
}

#[test]
fn multiply_uses_all_128_product_bits_for_pc64() {
    // (1+2^-63)^2 = 1+2^-62+2^-126; last term sets sticky/inexact.
    let a = normal(0, 0x8000_0000_0000_0001);
    let r = a.mul(a, control(0x300, 0)).unwrap();
    assert_eq!(r.value, normal(0, 0x8000_0000_0000_0002));
    assert_eq!(r.exceptions, PE);
    assert!(!r.rounded_up);
    let up = a.mul(a, control(0x300, 2)).unwrap();
    assert_eq!(up.value, normal(0, 0x8000_0000_0000_0003));
    assert!(up.rounded_up);
}

#[test]
fn pc24_halfway_and_directed_rounding_are_sign_sensitive() {
    let halfway = normal(0, 0x8000_0080_0000_0000); // 1+2^-24
    let next = normal(0, 0x8000_0100_0000_0000); // 1+2^-23
    for (rc, positive, negative) in [
        (
            0,
            Ext80::ONE,
            Ext80 {
                sign_exponent: 0xbfff,
                ..Ext80::ONE
            },
        ),
        (
            1,
            Ext80::ONE,
            Ext80 {
                sign_exponent: 0xbfff,
                ..next
            },
        ),
        (
            2,
            next,
            Ext80 {
                sign_exponent: 0xbfff,
                ..Ext80::ONE
            },
        ),
        (
            3,
            Ext80::ONE,
            Ext80 {
                sign_exponent: 0xbfff,
                ..Ext80::ONE
            },
        ),
    ] {
        assert_eq!(
            Ext80::ONE.mul(halfway, control(0, rc)).unwrap().value,
            positive
        );
        assert_eq!(
            Ext80 {
                sign_exponent: 0xbfff,
                ..Ext80::ONE
            }
            .mul(halfway, control(0, rc))
            .unwrap()
            .value,
            negative
        );
    }
    let odd = normal(0, 0x8000_0180_0000_0000); // 1+3*2^-24, tie above odd retained bit.
    assert_eq!(
        Ext80::ONE.mul(odd, control(0, 0)).unwrap().value,
        normal(0, 0x8000_0200_0000_0000)
    );
}

#[test]
fn pc53_ties_even_and_stores_ignore_pc() {
    let half = normal(0, 0x8000_0000_0000_0400);
    assert_eq!(
        Ext80::ONE.mul(half, control(0x200, 0)).unwrap().value,
        Ext80::ONE
    );
    assert_eq!(
        Ext80::ONE.mul(half, control(0x200, 2)).unwrap().value,
        normal(0, 0x8000_0000_0000_0800)
    );
    let precise = Ext80::from_f64_bits(0x3ff0_0000_0040_0000).value;
    assert_eq!(
        precise.to_f64_bits(control(0, 0)).unwrap().value,
        0x3ff0_0000_0040_0000
    );
    assert_eq!(precise.to_f64_bits(control(0, 0)).unwrap().exceptions, 0);
    assert_eq!(
        precise.to_f32_bits(control(0x300, 0)).unwrap().value,
        0x3f80_0000
    );
}

#[test]
fn range_overflow_obeys_four_rounding_modes_and_sign() {
    let big = normal(2000, 1 << 63);
    for (rc, pos, neg) in [
        (0, 0x7ff0_0000_0000_0000, 0xfff0_0000_0000_0000),
        (1, 0x7fef_ffff_ffff_ffff, 0xfff0_0000_0000_0000),
        (2, 0x7ff0_0000_0000_0000, 0xffef_ffff_ffff_ffff),
        (3, 0x7fef_ffff_ffff_ffff, 0xffef_ffff_ffff_ffff),
    ] {
        let r = big.to_f64_bits(control(0x300, rc)).unwrap();
        assert_eq!(r.value, pos);
        assert_eq!(r.exceptions, OE | PE);
        let r = Ext80 {
            sign_exponent: big.sign_exponent | 0x8000,
            ..big
        }
        .to_f64_bits(control(0x300, rc))
        .unwrap();
        assert_eq!(r.value, neg);
        assert_eq!(r.exceptions, OE | PE);
    }
    let max = normal(16383, u64::MAX);
    assert_eq!(
        max.mul(Ext80::from_i64(2), control(0x300, 0))
            .unwrap()
            .value,
        Ext80::infinity(false)
    );
    assert_eq!(
        max.mul(Ext80::from_i64(2), control(0x300, 3))
            .unwrap()
            .value,
        max
    );
}

#[test]
fn tiny_exact_and_inexact_stores_have_different_flags() {
    let exact = normal(-149, 1 << 63)
        .to_f32_bits(control(0x200, 0))
        .unwrap();
    assert_eq!(exact.value, 1);
    assert_eq!(exact.exceptions, 0);
    let half = normal(-150, 1 << 63);
    let r = half.to_f32_bits(control(0x200, 0)).unwrap();
    assert_eq!(r.value, 0);
    assert_eq!(r.exceptions, UE | PE);
    let r = half.to_f32_bits(control(0x200, 2)).unwrap();
    assert_eq!(r.value, 1);
    assert_eq!(r.exceptions, UE | PE);
    let negative = Ext80 {
        sign_exponent: half.sign_exponent | 0x8000,
        ..half
    };
    assert_eq!(
        negative.to_f32_bits(control(0x200, 0)).unwrap().value,
        0x8000_0000
    );
    assert_eq!(
        negative.to_f32_bits(control(0x200, 1)).unwrap().value,
        0x8000_0001
    );
}

#[test]
fn tininess_is_detected_after_unbounded_precision_rounding() {
    // Exact rational neighbors of the half-ULP boundary immediately below
    // the smallest normal destination. Both stores round to min-normal, but
    // the lower neighbor is still tiny at destination precision with an
    // unbounded exponent, and therefore raises UE as well as PE.
    // These hex vectors were independently confirmed by a local x87 oracle.
    let lower = normal(-127, 0xffff_ff7f_ffff_ffff)
        .to_f32_bits(control(0x300, 0))
        .unwrap();
    let tie = normal(-127, 0xffff_ff80_0000_0000)
        .to_f32_bits(control(0x300, 0))
        .unwrap();
    assert_eq!(lower.value, 0x0080_0000);
    assert_eq!(lower.exceptions, UE | PE);
    assert_eq!(tie.value, 0x0080_0000);
    assert_eq!(tie.exceptions, PE);
    let lower = normal(-1023, 0xffff_ffff_ffff_fbff)
        .to_f64_bits(control(0x300, 0))
        .unwrap();
    let tie = normal(-1023, 0xffff_ffff_ffff_fc00)
        .to_f64_bits(control(0x300, 0))
        .unwrap();
    assert_eq!(lower.value, 0x0010_0000_0000_0000);
    assert_eq!(lower.exceptions, UE | PE);
    assert_eq!(tie.value, 0x0010_0000_0000_0000);
    assert_eq!(tie.exceptions, PE);
}

#[test]
fn extended_denormals_keep_their_range_and_de_is_only_an_operand_flag() {
    let min_normal = normal(-16382, 1 << 63);
    let r = min_normal
        .mul(normal(-1, 1 << 63), control(0x300, 0))
        .unwrap();
    assert_eq!(
        r.value,
        Ext80 {
            sign_exponent: 0,
            significand: 1 << 62
        }
    );
    assert_eq!(r.exceptions, 0);
    let min_sub = Ext80 {
        sign_exponent: 0,
        significand: 1,
    };
    let r = min_sub.mul(Ext80::ONE, control(0x300, 0)).unwrap();
    assert_eq!(r.value, min_sub);
    assert_eq!(r.exceptions, DE);
    let r = min_sub.mul(Ext80::ONE, control(0, 0)).unwrap();
    assert_eq!(r.value, Ext80::zero(false));
    assert_eq!(r.exceptions, DE | UE | PE);
    assert_eq!(
        min_sub.to_f64_bits(control(0x300, 0)).unwrap().exceptions,
        UE | PE
    );
}

#[test]
fn nan_payloads_signaling_flags_and_invalid_multiplication() {
    let signal = Ext80::from_f32_bits(0x7f80_0123);
    assert_eq!(signal.exceptions, IE);
    assert_eq!(
        signal.value.to_f32_bits(control(0x200, 0)).unwrap().value,
        0x7fc0_0123
    );
    let q = Ext80::from_f64_bits(0xfff8_0123_4567_89ab);
    assert_eq!(q.exceptions, 0);
    assert_eq!(
        q.value.to_f64_bits(control(0x200, 0)).unwrap().value,
        0xfff8_0123_4567_89ab
    );
    let r = Ext80::zero(false)
        .mul(Ext80::infinity(false), control(0x200, 0))
        .unwrap();
    assert_eq!(r.value, Ext80::INDEFINITE);
    assert_eq!(r.exceptions, IE);
    let s = Ext80 {
        sign_exponent: 0x7fff,
        significand: 0x8000_0000_0000_0001,
    };
    let r = s.mul(q.value, control(0x200, 0)).unwrap();
    assert_eq!(r.value, q.value);
    assert_eq!(r.exceptions, IE);
}

#[test]
fn signed_zeros_and_infinities_propagate_without_rounding() {
    let r = Ext80::zero(true)
        .mul(Ext80::from_i64(2), control(0x300, 0))
        .unwrap();
    assert_eq!(r.value, Ext80::zero(true));
    assert_eq!(r.exceptions, 0);
    assert_eq!(
        Ext80::infinity(true)
            .mul(Ext80::from_i64(-2), control(0x200, 0))
            .unwrap()
            .value,
        Ext80::infinity(false)
    );
}

#[test]
fn unsupported_formats_and_unmasked_exceptions_stop_explicitly() {
    assert!(matches!(
        Control::from_word(0x017f),
        Err(FpuError::UnsupportedControlWord(0x017f))
    ));
    for bad in [
        Ext80 {
            sign_exponent: 1,
            significand: 1,
        },
        Ext80 {
            sign_exponent: 0x7fff,
            significand: 1,
        },
        Ext80 {
            sign_exponent: 0,
            significand: 1 << 63,
        },
    ] {
        assert!(matches!(
            bad.mul(Ext80::ONE, control(0x200, 0)),
            Err(FpuError::UnsupportedFormat(_))
        ));
    }
    let c = Control::from_word(0x0277).unwrap(); // unmask overflow.
    assert_eq!(
        normal(2000, 1 << 63).to_f64_bits(c),
        Err(FpuError::UnmaskedException { exceptions: OE })
    );
    let c = Control::from_word(0x026f).unwrap(); // unmask underflow, even for exact tiny stores.
    assert_eq!(
        normal(-149, 1 << 63).to_f32_bits(c),
        Err(FpuError::UnmaskedException { exceptions: UE })
    );
}

#[test]
fn normal_range_pc53_matches_independent_binary64_operations() {
    let mut seed = 0x1234_5678_9abc_def0u64;
    for _ in 0..2000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let a = 0x3ff0_0000_0000_0000 | (seed & 0x000f_ffff_ffff_ffff);
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let b = 0x3ff0_0000_0000_0000 | (seed & 0x000f_ffff_ffff_ffff);
        let expected = (f64::from_bits(a) * f64::from_bits(b)).to_bits();
        let got = Ext80::from_f64_bits(a)
            .value
            .mul(Ext80::from_f64_bits(b).value, control(0x200, 0))
            .unwrap()
            .value
            .to_f64_bits(control(0x200, 0))
            .unwrap()
            .value;
        assert_eq!(got, expected, "{a:016x} * {b:016x}");
    }
}

#[test]
fn normal_range_pc24_matches_independent_binary32_operations() {
    let mut seed = 0x1234_5678u32;
    for _ in 0..2000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let a = 0x3f80_0000 | (seed & 0x007f_ffff);
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let b = 0x3f80_0000 | (seed & 0x007f_ffff);
        let expected = (f32::from_bits(a) * f32::from_bits(b)).to_bits();
        let got = Ext80::from_f32_bits(a)
            .value
            .mul(Ext80::from_f32_bits(b).value, control(0, 0))
            .unwrap()
            .value
            .to_f32_bits(control(0, 0))
            .unwrap()
            .value;
        assert_eq!(got, expected, "{a:08x} * {b:08x}");
    }
}
