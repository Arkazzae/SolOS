// fmath: musl-derived transcendental functions against correctly rounded
// values worked offline in high precision (Python's decimal module), IEEE
// special cases, and a golden hash of many results that native and ARM builds
// must both reproduce. Nothing here calls the host's libm.
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, PI as PI_F, SQRT_2, TAU};
use xbox::fmath;

const PI: u64 = 0x4009_21fb_5444_2d18;
const PI_2: u64 = 0x3ff9_21fb_5444_2d18;
const PI_4: u64 = 0x3fe9_21fb_5444_2d18;
const PI_3_4: u64 = 0x4002_d97c_7f33_21d2;
const DEFAULT_NAN: u64 = 0xfff8_0000_0000_0000;
const NEG: u64 = 1 << 63;

fn f(bits: u64) -> f64 {
    f64::from_bits(bits)
}

/// Distance between two doubles in representable steps.
fn ulps(a: u64, b: u64) -> u64 {
    fn ordered(x: u64) -> i128 {
        if x & NEG != 0 {
            -((x & !NEG) as i128)
        } else {
            x as i128
        }
    }
    (ordered(a) - ordered(b)).unsigned_abs() as u64
}

fn within_one_ulp(name: &str, table: &[(f64, u64)], func: fn(f64) -> f64) {
    for &(x, want) in table {
        let got = func(x).to_bits();
        assert!(
            ulps(got, want) <= 1,
            "{name}({x:e}) = {got:#018x}, want {want:#018x}"
        );
    }
}

/// Exact results, NaNs included.
fn exactly(name: &str, table: &[(f64, u64)], func: fn(f64) -> f64) {
    for &(x, want) in table {
        let got = func(x).to_bits();
        assert_eq!(got, want, "{name}({x:e}) = {got:#018x}, want {want:#018x}");
    }
}

// Correctly rounded results; the implementation is within 1 ulp of each.
const SIN: &[(f64, u64)] = &[
    (1e-05, 0x3ee4_f8b5_88e1_e8a2),
    (0.5, 0x3fde_aee8_744b_05f0),
    (FRAC_PI_4, 0x3fe6_a09e_667f_3bcc),
    (0.8, 0x3fe6_f494_c2bf_fecd),
    (1.0, 0x3fea_ed54_8f09_0cee),
    (-1.0, 0xbfea_ed54_8f09_0cee),
    (2.0, 0x3fed_18f6_ead1_b446),
    (3.0, 0x3fc2_1038_6db6_d55b),
    (PI_F, 0x3ca1_a626_3314_5c07),
    (-FRAC_PI_2, 0xbff0_0000_0000_0000),
    (4.71238898038469, 0xbff0_0000_0000_0000),
    (TAU, 0xbcb1_a626_3314_5c07),
    (10.0, 0xbfe1_689e_f5f3_4f52),
    (-100.0, 0x3fe0_3425_b78c_4db8),
    (12345.678, 0xbfe6_87d5_8909_74a5),
    (1647099.3291652855, 0xbdd1_a626_3314_5c07),
    (1647099.3291652857, 0x3de7_2cec_e675_d1fd),
    (1000000000000000.0, 0x3feb_76f8_8136_ceba),
    (1e+22, 0xbfeb_453a_b76b_f397),
    (-1e+22, 0x3feb_453a_b76b_f397),
    (8.98846567431158e+307, 0x3fe2_0524_8cbd_b760),
    (1.7976931348623157e+308, 0x3f74_52fc_98b3_4e97),
    (5.319372648326541e+255, 0x3ff0_0000_0000_0000),
];
const COS: &[(f64, u64)] = &[
    (1e-05, 0x3fef_ffff_fff9_20c8),
    (0.5, 0x3fec_1528_065b_7d50),
    (FRAC_PI_4, 0x3fe6_a09e_667f_3bcd),
    (0.8, 0x3fe6_4b6b_de71_9865),
    (1.0, 0x3fe1_4a28_0fb5_068c),
    (-1.0, 0x3fe1_4a28_0fb5_068c),
    (2.0, 0xbfda_a226_5753_7205),
    (3.0, 0xbfef_ae04_be85_e5d2),
    (PI_F, 0xbff0_0000_0000_0000),
    (-FRAC_PI_2, 0x3c91_a626_3314_5c07),
    (4.71238898038469, 0xbcaa_7939_4c9e_8a0a),
    (TAU, 0x3ff0_0000_0000_0000),
    (10.0, 0xbfea_d9ac_890c_6b1f),
    (-100.0, 0x3feb_981d_bf66_5fdf),
    (12345.678, 0x3fe6_b94c_3bbe_24b8),
    (1647099.3291652855, 0x3ff0_0000_0000_0000),
    (1647099.3291652857, 0x3ff0_0000_0000_0000),
    (1000000000000000.0, 0xbfe0_6c15_4609_d33f), // 1 ulp away: 0.52 ulp error
    (1e+22, 0x3fe0_be2c_ef01_c8f4),
    (-1e+22, 0x3fe0_be2c_ef01_c8f4),
    (8.98846567431158e+307, 0xbfea_719f_26c2_32bf),
    (1.7976931348623157e+308, 0xbfef_ffe6_2ecf_ab75),
    (5.319372648326541e+255, 0xbc21_4ae7_2e6b_a22f),
];
const TAN: &[(f64, u64)] = &[
    (1e-05, 0x3ee4_f8b5_88e6_698e),
    (0.5, 0x3fe1_7b4f_5bf3_474a),
    (FRAC_PI_4, 0x3fef_ffff_ffff_ffff),
    (0.8, 0x3ff0_7966_4793_b60b),
    (1.0, 0x3ff8_eb24_5cbe_e3a6),
    (-1.0, 0xbff8_eb24_5cbe_e3a6),
    (2.0, 0xc001_7af6_2e09_50f8),
    (3.0, 0xbfc2_3ef7_1254_b86f),
    (PI_F, 0xbca1_a626_3314_5c07),
    (-FRAC_PI_2, 0xc34d_0296_7c31_cdb5),
    (4.71238898038469, 0x4333_570e_fd76_8923),
    (TAU, 0xbcb1_a626_3314_5c07),
    (10.0, 0x3fe4_bf5f_34be_3782),
    (-100.0, 0x3fe2_ca74_d62b_5d38),
    (12345.678, 0xbfef_ba58_3632_3a4e),
    (1647099.3291652855, 0xbdd1_a626_3314_5c07),
    (1647099.3291652857, 0x3de7_2cec_e675_d1fd),
    (1000000000000000.0, 0xbffa_c236_00a9_5be4),
    (1e+22, 0xbffa_0f79_c1b6_b257),  // 1 ulp away: 0.54 ulp error
    (-1e+22, 0x3ffa_0f79_c1b6_b257), // 1 ulp away: 0.54 ulp error
    (8.98846567431158e+307, 0xbfe5_ce6b_4c0d_02a3),
    (1.7976931348623157e+308, 0xbf74_530c_fe72_9484),
    (5.319372648326541e+255, 0xc3bd_9ba9_a797_5636),
    (1.57, 0x4093_9f0f_f737_e7f3),
    (0.6744, 0x3fe9_9505_4ea0_0c37),
    (-0.68, 0xbfe9_e08d_d1f8_d294),
];
const ATAN: &[(f64, u64)] = &[
    (1e-09, 0x3e11_2e0b_e826_d695),
    (0.1, 0x3fb9_83e2_82e2_cc4d),
    (0.4375, 0x3fda_64ee_c3cc_23fd),
    (0.5, 0x3fdd_ac67_0561_bb4f),
    (0.7, 0x3fe3_8b11_2d7b_d4ad),
    (1.0, 0x3fe9_21fb_5444_2d18),
    (1.2, 0x3fec_08aa_e496_efa6),
    (2.0, 0x3ff1_b6e1_92eb_be44),
    (2.4375, 0x3ff2_e757_2883_3a54),
    (-3.0, 0xbff3_fc17_6b7a_8560),
    (10.0, 0x3ff7_89bd_2c16_0054),
    (10000000000.0, 0x3ff9_21fb_543d_4de0),
    (1e+20, 0x3ff9_21fb_5444_2d18),
];
const ATAN2: &[(f64, f64, u64)] = &[
    (1.0, 1.0, 0x3fe9_21fb_5444_2d18),
    (1.0, -1.0, 0x4002_d97c_7f33_21d2),
    (-1.0, -1.0, 0xc002_d97c_7f33_21d2),
    (-1.0, 1.0, 0xbfe9_21fb_5444_2d18),
    (3.0, 4.0, 0x3fe4_978f_a326_9ee1),
    (-4.0, 3.0, 0xbfed_ac67_0561_bb4f),
    (2.0, 1.0, 0x3ff1_b6e1_92eb_be44),
    (0.5, 2.0, 0x3fcf_5b75_f92c_80dd),
    (1e-300, -1.0, 0x4009_21fb_5444_2d18),
    (1.0, 1e-300, 0x3ff9_21fb_5444_2d18),
    (1e+300, 1e-300, 0x3ff9_21fb_5444_2d18),
    (
        -1.7648595351740348,
        -0.8055762015079466,
        0xbfff_fbeb_9294_d673,
    ), // 1 ulp away: 1.02 ulp error
];
const EXPM1: &[(f64, u64)] = &[
    (1e-10, 0x3ddb_7cdf_d9dd_a4e3),
    (0.1, 0x3fba_ec7b_35a0_0d3a),
    (-0.1, 0xbfb8_5c93_3156_a62c),
    (0.5, 0x3fe4_c253_1c3c_0d38),
    (1.0, 0x3ffb_7e15_1628_aed3), // 1 ulp away: 0.65 ulp error
    (-1.0, 0xbfe4_3a54_e4e9_8864),
    (2.0, 0x4019_8e64_b8d4_ddae),
    (10.0, 0x40d5_825d_cf95_0560),
    (-10.0, 0xbfef_ffa0_ca19_2a6e),
    (-40.0, 0xbff0_0000_0000_0000),
    (700.0, 0x7f0d_945d_f4f8_ec8e),
];
const EXP2M1: &[(f64, u64)] = &[
    (5e-324, 0x0000_0000_0000_0001),
    (1e-300, 0x019d_b562_032d_3d19),
    (-1e-300, 0x819d_b562_032d_3d19),
    (1e-20, 0x3bc0_5dd1_4f56_aa62),
    (9.313225746154785e-10, 0x3e06_2e42_ff18_f9ad),
    (0.001, 0x3f46_b88e_3cd4_ac16),
    (0.1, 0x3fb2_5fbe_e250_6643),
    (-0.1, 0xbfb1_24bf_f742_a770),
    (0.25, 0x3fc8_37f0_518d_b8a9),
    (0.3, 0x3fcd_9623_dffc_1947),
    (0.5, 0x3fda_8279_99fc_ef32),
    (-0.5, 0xbfd2_bec3_3301_8867),
    (0.75, 0x3fe5_d13f_32b5_a75b),
    (0.7203680342823009, 0x3fe4_b928_6eac_749d), // 1 ulp away: 0.71 ulp error
    (0.9999999999999999, 0x3fef_ffff_ffff_ffff),
    (-0.9999999999999999, 0xbfdf_ffff_ffff_ffff),
    (1.5, 0x3ffd_413c_ccfe_7799),
    (10.5, 0x4096_9c9e_667f_3bcd), // 1 ulp away: 0.56 ulp error
    (-10.5, 0xbfef_fa57_d866_6031),
    (-60.5, 0xbff0_0000_0000_0000),
    (100.25, 0x4633_06fe_0a31_b715),
    (1023.5, 0x7fe6_a09e_667f_3bcd), // 1 ulp away: 0.56 ulp error
];
const LOG2: &[(f64, u64)] = &[
    (1.5e-323, 0xc090_c1a8_ff97_1811),
    (1e-300, 0xc08f_24a0_9f1a_8b89),
    (0.1, 0xc00a_934f_0979_a371),
    (FRAC_1_SQRT_2, 0xbfdf_ffff_ffff_fffe),
    (0.9999999999, 0xbde3_d408_46fc_c564),
    (1.0000000001, 0x3de3_d408_46f4_4141),
    (1.413945185498806, 0x3fdf_fb83_9118_4a77), // 1 ulp away: 0.67 ulp error
    (SQRT_2, 0x3fe0_0000_0000_0001),
    (3.0, 0x3ff9_5c01_a39f_bd68),
    (10.0, 0x400a_934f_0979_a371),
    (1e+300, 0x408f_24a0_9f1a_8b89),
    (1.7976931348623157e+308, 0x4090_0000_0000_0000),
];
const LOG1P: &[(f64, u64)] = &[
    (1e-10, 0x3ddb_7cdf_d9d1_d693),
    (0.1, 0x3fb8_663f_793c_46c7),
    (-0.1, 0xbfba_f8e8_210a_415e),
    (0.5, 0x3fd9_f323_ecbf_984c),
    (-0.5, 0xbfe6_2e42_fefa_39ef),
    (1.0, 0x3fe6_2e42_fefa_39ef),
    (10.0, 0x4003_2ee3_b77f_374c),
    (1e+300, 0x4085_9634_47f8_7fb5),
];
const LOG2_1P: &[(f64, u64)] = &[
    (9.732098687e-314, 0x0000_0006_9ddb_23b6), // 1 ulp away: 0.77 ulp error
    (1e-300, 0x01ae_eacd_d224_25a7),
    (-1e-300, 0x81ae_eacd_d224_25a7),
    (1e-20, 0x3bd1_0847_38e5_2ad9),
    (-1e-20, 0xbbd1_0847_38e5_2ad9),
    (1e-10, 0x3de3_d408_2b6d_f212),
    (0.001, 0x3f57_a013_faca_6c6b),
    (-0.001, 0xbf57_a621_0ffb_714b),
    (0.1, 0x3fc1_99b7_28cb_9d08),
    (-0.1, 0xbfc3_74d6_5d9e_608f),
    (0.2928, 0x3fd7_b641_dedc_e3c6),
    (-0.2928, 0xbfdf_fce2_53f3_17cf),
    (0.5, 0x3fe2_b803_473f_7ad1),
    (-0.5, 0xbff0_0000_0000_0000),
    (1.5, 0x3ff5_269e_12f3_46e3),
    (1e+300, 0x408f_24a0_9f1a_8b89),
];

#[test]
fn ordinary_values_are_within_one_ulp() {
    within_one_ulp("sin", SIN, fmath::sin);
    within_one_ulp("cos", COS, fmath::cos);
    within_one_ulp("tan", TAN, fmath::tan);
    within_one_ulp("atan", ATAN, fmath::atan);
    within_one_ulp("expm1", EXPM1, fmath::expm1);
    within_one_ulp("exp2m1", EXP2M1, fmath::exp2m1);
    within_one_ulp("log2", LOG2, fmath::log2);
    within_one_ulp("log1p", LOG1P, fmath::log1p);
    within_one_ulp("log2_1p", LOG2_1P, fmath::log2_1p);
    for &(y, x, want) in ATAN2 {
        let got = fmath::atan2(y, x).to_bits();
        assert!(
            ulps(got, want) <= 1,
            "atan2({y:e}, {x:e}) = {got:#018x}, want {want:#018x}"
        );
    }
}

#[test]
fn huge_arguments_are_reduced_exactly() {
    // Exact reduction (__rem_pio2_large, 1584 bits of 2/pi). A real x87
    // reduces with a 66-bit pi and gives other values here.
    assert_eq!(fmath::sin(1e22), -0.8522008497671888);
    assert_eq!(fmath::sin(-1e22), 0.8522008497671888);
    assert_eq!(
        fmath::sin(f(0x7fe0_0000_0000_0000)).to_bits(),
        0x3fe2_0524_8cbd_b760
    ); // 2^1023
    assert_eq!(fmath::sin(f64::MAX).to_bits(), 0x3f74_52fc_98b3_4e97);
    // The double nearest a multiple of pi/2: cos is -4.7e-19.
    assert_eq!(
        fmath::cos(6381956970095103.0 * f(0x71c0_0000_0000_0000)).to_bits(),
        0xbc21_4ae7_2e6b_a22f
    );
}

#[test]
fn trig_special_values() {
    let tiny = 1e-300;
    exactly(
        "sin",
        &[
            (0.0, 0),
            (-0.0, NEG),
            (tiny, tiny.to_bits()),
            (f64::INFINITY, DEFAULT_NAN),
        ],
        fmath::sin,
    );
    exactly(
        "sin",
        &[(f64::NEG_INFINITY, DEFAULT_NAN), (5e-324, 1)],
        fmath::sin,
    );
    exactly(
        "cos",
        &[
            (0.0, 1.0f64.to_bits()),
            (-0.0, 1.0f64.to_bits()),
            (tiny, 1.0f64.to_bits()),
        ],
        fmath::cos,
    );
    exactly(
        "cos",
        &[
            (f64::INFINITY, DEFAULT_NAN),
            (f64::NEG_INFINITY, DEFAULT_NAN),
        ],
        fmath::cos,
    );
    exactly(
        "tan",
        &[
            (0.0, 0),
            (-0.0, NEG),
            (-tiny, (-tiny).to_bits()),
            (f64::INFINITY, DEFAULT_NAN),
        ],
        fmath::tan,
    );
    exactly(
        "atan",
        &[
            (0.0, 0),
            (-0.0, NEG),
            (f64::INFINITY, PI_2),
            (f64::NEG_INFINITY, PI_2 | NEG),
        ],
        fmath::atan,
    );
    assert_eq!(fmath::sincos(-0.0).0.to_bits(), NEG);
    assert_eq!(fmath::sincos(-0.0).1, 1.0);
    let (s, c) = fmath::sincos(f64::INFINITY);
    assert_eq!((s.to_bits(), c.to_bits()), (DEFAULT_NAN, DEFAULT_NAN));
}

#[test]
fn nan_arguments_come_back_quieted_with_their_payload() {
    let snan = f(0x7ff0_0000_0000_0001);
    let quiet = 0x7ff8_0000_0000_0001;
    let neg = f(0xfff4_0000_0000_0abc);
    let all = [
        fmath::sin,
        fmath::cos,
        fmath::tan,
        fmath::atan,
        fmath::expm1,
        fmath::exp2m1,
        fmath::log2,
        fmath::log1p,
        fmath::log2_1p,
    ];
    for func in all {
        assert_eq!(func(snan).to_bits(), quiet);
        assert_eq!(func(neg).to_bits(), 0xfffc_0000_0000_0abc);
    }
    let (s, c) = fmath::sincos(snan);
    assert_eq!((s.to_bits(), c.to_bits()), (quiet, quiet));
    // atan2 prefers y's NaN.
    assert_eq!(fmath::atan2(snan, neg).to_bits(), quiet);
    assert_eq!(fmath::atan2(1.0, neg).to_bits(), 0xfffc_0000_0000_0abc);
    assert_eq!(
        fmath::atan2(neg, f64::INFINITY).to_bits(),
        0xfffc_0000_0000_0abc
    );
}

#[test]
fn atan2_follows_c_for_zeros_and_infinities() {
    let inf = f64::INFINITY;
    let table = [
        (0.0, 1.0, 0),
        (-0.0, 1.0, NEG),
        (0.0, -1.0, PI),
        (-0.0, -1.0, PI | NEG),
        (0.0, 0.0, 0),
        (-0.0, 0.0, NEG),
        (0.0, -0.0, PI),
        (-0.0, -0.0, PI | NEG),
        (0.0, inf, 0),
        (0.0, -inf, PI),
        (1.0, 0.0, PI_2),
        (1.0, -0.0, PI_2),
        (-1.0, 0.0, PI_2 | NEG),
        (inf, 0.0, PI_2),
        (inf, 1.0, PI_2),
        (-inf, -1.0, PI_2 | NEG),
        (inf, inf, PI_4),
        (-inf, inf, PI_4 | NEG),
        (inf, -inf, PI_3_4),
        (-inf, -inf, PI_3_4 | NEG),
        (1.0, inf, 0),
        (-1.0, inf, NEG),
        (1.0, -inf, PI),
        (-1.0, -inf, PI | NEG),
        // |y/x| beyond 2^64 and below 2^-64.
        (1e300, 1e-300, PI_2),
        (-1e-300, -1e300, PI | NEG),
        (1e-300, 1e300, 0), // y/x underflows
    ];
    for (y, x, want) in table {
        let got = fmath::atan2(y, x).to_bits();
        assert_eq!(
            got, want,
            "atan2({y:e}, {x:e}) = {got:#018x}, want {want:#018x}"
        );
    }
}

#[test]
fn exp2m1_is_exact_at_integers_and_saturates() {
    let table = [
        (0.0, 0),
        (-0.0, NEG),
        (1.0, 1.0f64.to_bits()),
        (-1.0, (-0.5f64).to_bits()),
        (f64::INFINITY, f64::INFINITY.to_bits()),
        (f64::NEG_INFINITY, (-1.0f64).to_bits()),
        (1024.0, f64::INFINITY.to_bits()),
        (1e300, f64::INFINITY.to_bits()),
        (-1100.0, (-1.0f64).to_bits()),
        (-54.0, (-1.0f64).to_bits()), // -1 + 2^-54 is a tie, to even
    ];
    exactly("exp2m1", &table, fmath::exp2m1);
    // 2^n - 1 rounded once: exact up to 2^53 - 1, then the power of two.
    let mut p = 1.0f64;
    for n in 1..=1023 {
        p *= 2.0;
        assert_eq!(fmath::exp2m1(n as f64), p - 1.0, "exp2m1({n})");
    }
    let mut p = 1.0f64;
    for n in 1..=60 {
        p *= 0.5;
        assert_eq!(fmath::exp2m1(-n as f64), p - 1.0, "exp2m1(-{n})");
    }
    // Just below the overflow threshold the result is finite.
    assert!(fmath::exp2m1(1023.9999999).is_finite());
}

#[test]
fn logs_of_powers_of_two_and_specials() {
    for k in -1074..=1023 {
        let x = if k >= -1022 {
            f(((k + 1023) as u64) << 52)
        } else {
            f(1 << (k + 1074))
        };
        assert_eq!(fmath::log2(x), k as f64, "log2(2^{k})");
    }
    let table = [
        (1.0, 0),
        (0.0, f64::NEG_INFINITY.to_bits()),
        (-0.0, f64::NEG_INFINITY.to_bits()),
        (-1.0, DEFAULT_NAN),
        (-5e-324, DEFAULT_NAN),
        (f64::NEG_INFINITY, DEFAULT_NAN),
        (f64::INFINITY, f64::INFINITY.to_bits()),
    ];
    exactly("log2", &table, fmath::log2);
    let table = [
        (0.0, 0),
        (-0.0, NEG),
        (1.0, 1.0f64.to_bits()),
        (3.0, 2.0f64.to_bits()),
        (-0.5, (-1.0f64).to_bits()),
        (-0.75, (-2.0f64).to_bits()),
        (-1.0, f64::NEG_INFINITY.to_bits()),
        (-1.5, DEFAULT_NAN),
        (f64::NEG_INFINITY, DEFAULT_NAN),
        (f64::INFINITY, f64::INFINITY.to_bits()),
    ];
    exactly("log2_1p", &table, fmath::log2_1p);
    let table = [
        (0.0, 0),
        (-0.0, NEG),
        (-1.0, f64::NEG_INFINITY.to_bits()),
        (-2.0, DEFAULT_NAN),
        (f64::INFINITY, f64::INFINITY.to_bits()),
    ];
    exactly("log1p", &table, fmath::log1p);
    exactly(
        "expm1",
        &[
            (-0.0, NEG),
            (f64::INFINITY, f64::INFINITY.to_bits()),
            (-800.0, (-1.0f64).to_bits()),
        ],
        fmath::expm1,
    );
}

/// xorshift64*: a fixed stream of inputs.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform in [lo, hi).
    fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * ((self.next() >> 11) as f64 * f(0x3ca0_0000_0000_0000))
    }

    /// Random sign and mantissa, exponent in [lo, hi] (normal numbers).
    fn binade(&mut self, lo: i32, hi: i32) -> f64 {
        let r = self.next();
        let e = lo + (r % (hi - lo + 1) as u64) as i32;
        f((r & NEG) | (((e + 1023) as u64) << 52) | (self.next() >> 12))
    }
}

/// Arguments for a function: any bit pattern, its main domain, a wide range.
fn arguments(seed: u64, lo: f64, hi: f64, elo: i32, ehi: i32) -> Vec<f64> {
    let mut rng = Rng(seed);
    let mut v: Vec<f64> = (0..2048).map(|_| f(rng.next())).collect();
    v.extend((0..2048).map(|_| rng.uniform(lo, hi)));
    v.extend((0..2048).map(|_| rng.binade(elo, ehi)));
    v
}

fn fnv(hash: u64, x: f64) -> u64 {
    x.to_bits()
        .to_le_bytes()
        .iter()
        .fold(hash, |h, &b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

#[test]
fn sincos_is_sin_and_cos_bit_for_bit() {
    for x in arguments(1, -10.0, 10.0, -1022, 1023) {
        let (s, c) = fmath::sincos(x);
        assert_eq!(s.to_bits(), fmath::sin(x).to_bits(), "sin({x:e})");
        assert_eq!(c.to_bits(), fmath::cos(x).to_bits(), "cos({x:e})");
    }
}

/// FNV-1a of 6144 results per function. The same values must come out on
/// every host: run this on the Pi (emu/tools/xbox-check.py --pi) as well as
/// natively. Any change to an algorithm or constant changes the hashes.
#[test]
fn golden_hash_is_the_same_on_every_host() {
    const BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    type Unary = fn(f64) -> f64;
    let unary: [(&str, Unary, f64, f64, i32, i32); 9] = [
        ("sin", fmath::sin, -10.0, 10.0, -1022, 1023),
        ("cos", fmath::cos, -10.0, 10.0, -1022, 1023),
        ("tan", fmath::tan, -10.0, 10.0, -1022, 1023),
        ("atan", fmath::atan, -4.0, 4.0, -1022, 1023),
        ("expm1", fmath::expm1, -2.0, 2.0, -60, 10),
        ("exp2m1", fmath::exp2m1, -1.0, 1.0, -1022, 10),
        ("log2", fmath::log2, 0.5, 2.0, -1022, 1023),
        ("log1p", fmath::log1p, -0.5, 1.0, -1022, 1023),
        ("log2_1p", fmath::log2_1p, -0.29, 0.29, -1022, 1023),
    ];
    let mut got: Vec<(&str, u64)> = Vec::new();
    for (i, &(name, func, lo, hi, elo, ehi)) in unary.iter().enumerate() {
        let hash = arguments(100 + i as u64, lo, hi, elo, ehi)
            .into_iter()
            .fold(BASIS, |h, x| fnv(h, func(x)));
        got.push((name, hash));
    }
    let sincos = arguments(109, -10.0, 10.0, -1022, 1023)
        .into_iter()
        .fold(BASIS, |h, x| {
            let (s, c) = fmath::sincos(x);
            fnv(fnv(h, s), c)
        });
    got.push(("sincos", sincos));
    let ys = arguments(200, -2.0, 2.0, -1022, 1023);
    let xs = arguments(201, -2.0, 2.0, -1022, 1023);
    got.push((
        "atan2",
        ys.iter()
            .zip(&xs)
            .fold(BASIS, |h, (&y, &x)| fnv(h, fmath::atan2(y, x))),
    ));
    let want: [(&str, u64); 11] = GOLDEN;
    assert_eq!(got, want);
}

const GOLDEN: [(&str, u64); 11] = [
    ("sin", 0xf8d9_e744_32e5_ec53),
    ("cos", 0xbd3b_ee8b_1025_d5e4),
    ("tan", 0x6dac_1788_5bc9_22d7),
    ("atan", 0xa0f4_0426_0f81_5bb0),
    ("expm1", 0xd848_dd8f_83c8_ce9d),
    ("exp2m1", 0x790a_147f_6485_cac7),
    ("log2", 0x87d0_d5ad_3ff9_e0b3),
    ("log1p", 0xae30_c7b6_c4d4_f792),
    ("log2_1p", 0xf341_8b7a_7233_101a),
    ("sincos", 0x0062_d416_c379_1b3a),
    ("atan2", 0x1408_b7e5_bebb_d85e),
];
