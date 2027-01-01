//! Deterministic double-precision transcendental functions for the x87's
//! FSIN, FCOS, FSINCOS, FPTAN, FPATAN, F2XM1, FYL2X and FYL2XP1.
//!
//! The host's libm differs in the last bits between glibc (native builds) and
//! musl (the Pi), so nothing here calls it: only IEEE `+ - * /`, bit
//! manipulation and the exact `floor`. Rust never contracts `a * b + c` into a
//! fused multiply-add, so every expression rounds the same way on x86_64 and
//! ARMv7. The host must round to nearest, as both targets do.
//!
//! NaNs are deterministic too, where the hardware's are not (x86 and ARM
//! disagree on the default NaN): a NaN argument comes back quieted with its
//! payload (atan2 prefers `y`'s), and a NaN raised by an invalid operation,
//! such as sin(inf) or log2(-1), is the x86 default NaN 0xfff8000000000000.
//!
//! The algorithms and constants are ported from musl libc (MIT licence,
//! Copyright 2005-2020 Rich Felker et al.), whose code comes from FreeBSD's
//! msun: `__rem_pio2` (optimised by Bruce D. Evans), `__rem_pio2_large`,
//! `__sin`, `__cos`, `__tan`, `sin`, `cos`, `sincos`, `tan`, `atan`, `atan2`,
//! `expm1` and `log1p`; `log2` is FreeBSD's `e_log2.c`, which musl used before
//! it adopted ARM's table-driven version. `exp2m1` and `log2_1p` are built here
//! from the expm1 and log1p kernels, with ln 2 split so that tiny arguments
//! stay accurate. The msun code carries this notice:
//!
//! Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
//! Developed at SunPro, a Sun Microsystems, Inc. business. Permission to use,
//! copy, modify, and distribute this software is freely granted, provided that
//! this notice is preserved.

/// The x86 default NaN, for results of invalid operations.
const DEFAULT_NAN: f64 = f64::from_bits(0xfff8_0000_0000_0000);

const X1P24: f64 = f64::from_bits(0x4170_0000_0000_0000); // 2^24
const X1P_24: f64 = f64::from_bits(0x3e70_0000_0000_0000); // 2^-24
/// 1.5 / DBL_EPSILON: adding and subtracting it rounds to an integer.
const TO_INT: f64 = f64::from_bits(0x4338_0000_0000_0000);

fn high_word(x: f64) -> u32 {
    (x.to_bits() >> 32) as u32
}

fn zero_low_word(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0xffff_ffff_0000_0000)
}

fn quiet(x: f64) -> f64 {
    f64::from_bits(x.to_bits() | 0x0008_0000_0000_0000)
}

fn quiet_if_nan(x: f64) -> f64 {
    if x.is_nan() { quiet(x) } else { x }
}

/// What `x - x` gives for an infinite or NaN `x`, without the host's NaN.
fn nan_from(x: f64) -> f64 {
    if x.is_nan() { quiet(x) } else { DEFAULT_NAN }
}

/// x * 2^n, musl's `scalbn`.
fn scalbn(x: f64, mut n: i32) -> f64 {
    let x1p1023 = f64::from_bits(0x7fe0_0000_0000_0000);
    let x1p53 = f64::from_bits(0x4340_0000_0000_0000);
    let x1p_1022 = f64::from_bits(0x0010_0000_0000_0000);
    let mut y = x;
    if n > 1023 {
        y *= x1p1023;
        n -= 1023;
        if n > 1023 {
            y *= x1p1023;
            n -= 1023;
            if n > 1023 {
                n = 1023;
            }
        }
    } else if n < -1022 {
        // Keep the final n below -53 to avoid double rounding in the
        // subnormal range.
        y *= x1p_1022 * x1p53;
        n += 1022 - 53;
        if n < -1022 {
            y *= x1p_1022 * x1p53;
            n += 1022 - 53;
            if n < -1022 {
                n = -1022;
            }
        }
    }
    y * f64::from_bits(((0x3ff + n) as u64) << 52)
}

// ---- Argument reduction: __rem_pio2 and __rem_pio2_large ----

const INV_PIO2: f64 = f64::from_bits(0x3fe4_5f30_6dc9_c883); // 53 bits of 2/pi
const PIO2_1: f64 = f64::from_bits(0x3ff9_21fb_5440_0000); // first 33 bits of pi/2
const PIO2_1T: f64 = f64::from_bits(0x3dd0_b461_1a62_6331); // pi/2 - PIO2_1
const PIO2_2: f64 = f64::from_bits(0x3dd0_b461_1a60_0000); // second 33 bits of pi/2
const PIO2_2T: f64 = f64::from_bits(0x3ba3_198a_2e03_7073); // pi/2 - (PIO2_1 + PIO2_2)
const PIO2_3: f64 = f64::from_bits(0x3ba3_198a_2e00_0000); // third 33 bits of pi/2
const PIO2_3T: f64 = f64::from_bits(0x397b_839a_2520_49c1); // pi/2 - (PIO2_1 + PIO2_2 + PIO2_3)
const PIO4: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);

/// 2/pi in 24-bit chunks: ipio2[i] * 2^(-24(i+1)). musl's table for double
/// precision (LDBL_MAX_EXP == 1024), enough for exponents up to 1023.
const IPIO2: [i32; 66] = [
    0xA2F983, 0x6E4E44, 0x1529FC, 0x2757D1, 0xF534DD, 0xC0DB62, 0x95993C, 0x439041, 0xFE5163,
    0xABDEBB, 0xC561B7, 0x246E3A, 0x424DD2, 0xE00649, 0x2EEA09, 0xD1921C, 0xFE1DEB, 0x1CB129,
    0xA73EE8, 0x8235F5, 0x2EBB44, 0x84E99C, 0x7026B4, 0x5F7E41, 0x3991D6, 0x398353, 0x39F49C,
    0x845F8B, 0xBDF928, 0x3B1FF8, 0x97FFDE, 0x05980F, 0xEF2F11, 0x8B5A0A, 0x6D1F6D, 0x367ECF,
    0x27CB09, 0xB74F46, 0x3F669E, 0x5FEA2D, 0x7527BA, 0xC7EBE5, 0xF17B3D, 0x0739F7, 0x8A5292,
    0xEA6BFB, 0x5FB11F, 0x8D5D08, 0x560330, 0x46FC7B, 0x6BABF0, 0xCFBC20, 0x9AF436, 0x1DA9E3,
    0x91615E, 0xE61B08, 0x659985, 0x5F14A0, 0x68408D, 0xFFD880, 0x4D7327, 0x310606, 0x1556CA,
    0x73A8C9, 0x60E27B, 0xC08C6B,
];

/// pi/2 cut into 24-bit chunks.
const PIO2: [f64; 8] = [
    f64::from_bits(0x3ff9_21fb_4000_0000),
    f64::from_bits(0x3e74_442d_0000_0000),
    f64::from_bits(0x3cf8_4698_8000_0000),
    f64::from_bits(0x3b78_cc51_6000_0000),
    f64::from_bits(0x39f0_1b83_8000_0000),
    f64::from_bits(0x387a_2520_4000_0000),
    f64::from_bits(0x36e3_8222_8000_0000),
    f64::from_bits(0x3569_f31d_0000_0000),
];

/// musl's `__rem_pio2_large` for double precision (prec 1): `x` holds the
/// positive argument as 24-bit integers, x[0] scaled by 2^e0. Returns the
/// low three bits of n and y[0] + y[1] = x - n * pi/2, |y| <= pi/4.
#[allow(clippy::needless_range_loop)] // index loops mirror musl
fn rem_pio2_large(x: &[f64], y: &mut [f64; 2], e0: i32) -> i32 {
    const JK: usize = 4; // init_jk[1]
    const JP: usize = JK;

    let mut f = [0.0f64; 20];
    let mut fq = [0.0f64; 20];
    let mut q = [0.0f64; 20];
    let mut iq = [0i32; 20];

    // Determine jx, jv, q0; note that 3 > q0.
    let jx = x.len() - 1;
    let jv = ((e0 - 3) / 24).max(0);
    let mut q0 = e0 - 24 * (jv + 1);
    let jv = jv as usize;

    // Set up f[0] to f[jx + jk] where f[jx + jk] = ipio2[jv + jk].
    let mut j = jv as isize - jx as isize;
    for i in 0..=jx + JK {
        f[i] = if j < 0 { 0.0 } else { IPIO2[j as usize] as f64 };
        j += 1;
    }

    // Compute q[0], q[1], ... q[jk].
    for i in 0..=JK {
        let mut fw = 0.0;
        for j in 0..=jx {
            fw += x[j] * f[jx + i - j];
        }
        q[i] = fw;
    }

    let mut jz = JK;
    let mut z;
    let mut n;
    let mut ih;
    loop {
        // Distill q[] into iq[] reversingly.
        z = q[jz];
        for (i, j) in (1..=jz).rev().enumerate() {
            let fw = (X1P_24 * z) as i32 as f64;
            iq[i] = (z - X1P24 * fw) as i32;
            z = q[j - 1] + fw;
        }

        // Compute n.
        z = scalbn(z, q0); // actual value of z
        z -= 8.0 * (z * 0.125).floor(); // trim off integer >= 8
        n = z as i32;
        z -= n as f64;
        ih = 0;
        if q0 > 0 {
            // Need iq[jz - 1] to determine n.
            let i = iq[jz - 1] >> (24 - q0);
            n += i;
            iq[jz - 1] -= i << (24 - q0);
            ih = iq[jz - 1] >> (23 - q0);
        } else if q0 == 0 {
            ih = iq[jz - 1] >> 23;
        } else if z >= 0.5 {
            ih = 2;
        }

        if ih > 0 {
            // q > 0.5: compute 1 - q.
            n += 1;
            let mut carry = 0;
            for i in 0..jz {
                let j = iq[i];
                if carry == 0 {
                    if j != 0 {
                        carry = 1;
                        iq[i] = 0x100_0000 - j;
                    }
                } else {
                    iq[i] = 0xff_ffff - j;
                }
            }
            // Rare case: chance is 1 in 12.
            match q0 {
                1 => iq[jz - 1] &= 0x7f_ffff,
                2 => iq[jz - 1] &= 0x3f_ffff,
                _ => {}
            }
            if ih == 2 {
                z = 1.0 - z;
                if carry != 0 {
                    z -= scalbn(1.0, q0);
                }
            }
        }

        // Check if recomputation is needed.
        if z == 0.0 {
            let mut j = 0;
            for i in (JK..jz).rev() {
                j |= iq[i];
            }
            if j == 0 {
                // k = number of terms needed.
                let mut k = 1;
                while iq[JK - k] == 0 {
                    k += 1;
                }
                // Add q[jz + 1] to q[jz + k].
                for i in jz + 1..=jz + k {
                    f[jx + i] = IPIO2[jv + i] as f64;
                    let mut fw = 0.0;
                    for j in 0..=jx {
                        fw += x[j] * f[jx + i - j];
                    }
                    q[i] = fw;
                }
                jz += k;
                continue;
            }
        }
        break;
    }

    // Chop off zero terms.
    if z == 0.0 {
        jz -= 1;
        q0 -= 24;
        while iq[jz] == 0 {
            jz -= 1;
            q0 -= 24;
        }
    } else {
        // Break z into 24-bit if necessary.
        z = scalbn(z, -q0);
        if z >= X1P24 {
            let fw = (X1P_24 * z) as i32 as f64;
            iq[jz] = (z - X1P24 * fw) as i32;
            jz += 1;
            q0 += 24;
            iq[jz] = fw as i32;
        } else {
            iq[jz] = z as i32;
        }
    }

    // Convert integer "bit" chunk to floating-point value.
    let mut fw = scalbn(1.0, q0);
    for i in (0..=jz).rev() {
        q[i] = fw * iq[i] as f64;
        fw *= X1P_24;
    }

    // Compute PIo2[0, ..., jp] * q[jz, ..., 0].
    for i in (0..=jz).rev() {
        let mut fw = 0.0;
        let mut k = 0;
        while k <= JP && k <= jz - i {
            fw += PIO2[k] * q[i + k];
            k += 1;
        }
        fq[jz - i] = fw;
    }

    // Compress fq[] into y[].
    let mut fw = 0.0;
    for i in (0..=jz).rev() {
        fw += fq[i];
    }
    y[0] = if ih == 0 { fw } else { -fw };
    fw = fq[0] - fw;
    for i in 1..=jz {
        fw += fq[i];
    }
    y[1] = if ih == 0 { fw } else { -fw };
    n & 7
}

/// musl's `__rem_pio2`: n and y0 + y1 = x - n * pi/2 with |y0 + y1| <= pi/4
/// (a little more near the cases' edges). The caller handles |x| <= pi/4 and
/// non-finite x.
fn rem_pio2(x: f64) -> (i32, f64, f64) {
    let sign = x.to_bits() >> 63 != 0;
    let ix = high_word(x) & 0x7fff_ffff;

    // One-, two- and three-step reductions by the n nearest to x * 2/pi.
    fn medium(x: f64, ix: u32) -> (i32, f64, f64) {
        // rint(x / (pi/2)), assuming round-to-nearest.
        let mut f_n = x * INV_PIO2 + TO_INT - TO_INT;
        let mut n = f_n as i32;
        let mut r = x - f_n * PIO2_1;
        let mut w = f_n * PIO2_1T; // 1st round, good to 85 bits
        // Matters with directed rounding.
        if r - w < -PIO4 {
            n -= 1;
            f_n -= 1.0;
            r = x - f_n * PIO2_1;
            w = f_n * PIO2_1T;
        } else if r - w > PIO4 {
            n += 1;
            f_n += 1.0;
            r = x - f_n * PIO2_1;
            w = f_n * PIO2_1T;
        }
        let mut y0 = r - w;
        let ex = (ix >> 20) as i32;
        let ey = (y0.to_bits() >> 52) as i32 & 0x7ff;
        if ex - ey > 16 {
            // 2nd round, good to 118 bits.
            let t = r;
            w = f_n * PIO2_2;
            r = t - w;
            w = f_n * PIO2_2T - ((t - r) - w);
            y0 = r - w;
            let ey = (y0.to_bits() >> 52) as i32 & 0x7ff;
            if ex - ey > 49 {
                // 3rd round, good to 151 bits, covers all cases.
                let t = r;
                w = f_n * PIO2_3;
                r = t - w;
                w = f_n * PIO2_3T - ((t - r) - w);
                y0 = r - w;
            }
        }
        let y1 = (r - y0) - w;
        (n, y0, y1)
    }

    // x - n * pi/2 for small n, one round good to 85 bits.
    fn by(x: f64, n: i32) -> (i32, f64, f64) {
        let k = n as f64;
        let z = x - k * PIO2_1;
        let y0 = z - k * PIO2_1T;
        let y1 = (z - y0) - k * PIO2_1T;
        (n, y0, y1)
    }
    let side = |n: i32| if sign { -n } else { n };

    if ix <= 0x400f_6a7a {
        // |x| ~<= 5pi/4
        if (ix & 0xf_ffff) == 0x9_21fb {
            // |x| ~= pi/2 or 2pi/2: cancellation, use the medium case.
            return medium(x, ix);
        }
        // |x| ~<= 3pi/4 or not
        return by(x, side(if ix <= 0x4002_d97c { 1 } else { 2 }));
    }
    if ix <= 0x401c_463b {
        // |x| ~<= 9pi/4
        if ix <= 0x4015_fdbc {
            // |x| ~<= 7pi/4
            if ix == 0x4012_d97c {
                // |x| ~= 3pi/2
                return medium(x, ix);
            }
            return by(x, side(3));
        }
        if ix == 0x4019_21fb {
            // |x| ~= 4pi/2
            return medium(x, ix);
        }
        return by(x, side(4));
    }
    if ix < 0x4139_21fb {
        // |x| ~< 2^20 * (pi/2), medium size
        return medium(x, ix);
    }

    // All other (large) arguments. Set z = scalbn(|x|, -ilogb(x) + 23).
    let mut z = f64::from_bits((x.to_bits() & (u64::MAX >> 12)) | ((0x3ff + 23) << 52));
    let mut tx = [0.0; 3];
    for t in tx.iter_mut().take(2) {
        *t = z as i32 as f64;
        z = (z - *t) * X1P24;
    }
    tx[2] = z;
    // Skip zero terms; the first term is non-zero.
    let mut i = 2;
    while tx[i] == 0.0 {
        i -= 1;
    }
    let mut ty = [0.0; 2];
    let n = rem_pio2_large(&tx[..=i], &mut ty, (ix >> 20) as i32 - (0x3ff + 23));
    if sign {
        (-n, -ty[0], -ty[1])
    } else {
        (n, ty[0], ty[1])
    }
}

// ---- Kernels on [-pi/4, pi/4]: __sin, __cos, __tan ----

const S1: f64 = f64::from_bits(0xbfc5_5555_5555_5549);
const S2: f64 = f64::from_bits(0x3f81_1111_1110_f8a6);
const S3: f64 = f64::from_bits(0xbf2a_01a0_19c1_61d5);
const S4: f64 = f64::from_bits(0x3ec7_1de3_57b1_fe7d);
const S5: f64 = f64::from_bits(0xbe5a_e5e6_8a2b_9ceb);
const S6: f64 = f64::from_bits(0x3de5_d93a_5acf_d57c);

/// sin(x + y) for |x| <= pi/4, y the tail of x; `iy` = 0 when y is zero.
fn k_sin(x: f64, y: f64, iy: i32) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = S2 + z * (S3 + z * S4) + z * w * (S5 + z * S6);
    let v = z * x;
    if iy == 0 {
        x + v * (S1 + z * r)
    } else {
        x - ((z * (0.5 * y - v * r) - y) - v * S1)
    }
}

const C1: f64 = f64::from_bits(0x3fa5_5555_5555_554c);
const C2: f64 = f64::from_bits(0xbf56_c16c_16c1_5177);
const C3: f64 = f64::from_bits(0x3efa_01a0_19cb_1590);
const C4: f64 = f64::from_bits(0xbe92_7e4f_809c_52ad);
const C5: f64 = f64::from_bits(0x3e21_ee9e_bdb4_b1c4);
const C6: f64 = f64::from_bits(0xbda8_fae9_be88_38d4);

/// cos(x + y) for |x| <= pi/4, y the tail of x.
fn k_cos(x: f64, y: f64) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = z * (C1 + z * (C2 + z * C3)) + w * w * (C4 + z * (C5 + z * C6));
    let hz = 0.5 * z;
    let w = 1.0 - hz;
    w + (((1.0 - w) - hz) + (z * r - x * y))
}

const T: [f64; 13] = [
    f64::from_bits(0x3fd5_5555_5555_5563),
    f64::from_bits(0x3fc1_1111_1110_fe7a),
    f64::from_bits(0x3fab_a1ba_1bb3_41fe),
    f64::from_bits(0x3f96_64f4_8406_d637),
    f64::from_bits(0x3f82_26e3_e96e_8493),
    f64::from_bits(0x3f6d_6d22_c956_0328),
    f64::from_bits(0x3f57_dbc8_fee0_8315),
    f64::from_bits(0x3f43_44d8_f2f2_6501),
    f64::from_bits(0x3f30_26f7_1a8d_1068),
    f64::from_bits(0x3f14_7e88_a037_92a6),
    f64::from_bits(0x3f12_b80f_32f0_a7e9),
    f64::from_bits(0xbef3_75cb_db60_5373),
    f64::from_bits(0x3efb_2a70_74bf_7ad4),
];
const PIO4_LO: f64 = f64::from_bits(0x3c81_a626_3314_5c07);

/// tan(x + y) for |x| <= pi/4, or -1/tan(x + y) when `odd` is 1.
fn k_tan(mut x: f64, mut y: f64, odd: i32) -> f64 {
    let hx = high_word(x);
    let big = (hx & 0x7fff_ffff) >= 0x3fe5_9428; // |x| >= 0.6744
    let sign = hx >> 31 != 0;
    if big {
        if sign {
            x = -x;
            y = -y;
        }
        x = (PIO4 - x) + (PIO4_LO - y);
        y = 0.0;
    }
    let z = x * x;
    let w = z * z;
    // Break x^5 * (T[1] + x^2 * T[2] + ...) into
    // x^5 * (T[1] + x^4 * T[3] + ... + x^20 * T[11]) +
    // x^5 * (x^2 * (T[2] + x^4 * T[4] + ... + x^22 * T[12])).
    let r = T[1] + w * (T[3] + w * (T[5] + w * (T[7] + w * (T[9] + w * T[11]))));
    let v = z * (T[2] + w * (T[4] + w * (T[6] + w * (T[8] + w * (T[10] + w * T[12])))));
    let s = z * x;
    let r = y + z * (s * (r + v) + y) + s * T[0];
    let w = x + r;
    if big {
        let s = (1 - 2 * odd) as f64;
        let v = s - 2.0 * (x + (r - w * w / (w + s)));
        return if sign { -v } else { v };
    }
    if odd == 0 {
        return w;
    }
    // -1.0 / (x + r) has up to 2 ulp error, so compute it accurately.
    let w0 = zero_low_word(w);
    let v = r - (w0 - x); // w0 + v = r + x
    let a = -1.0 / w;
    let a0 = zero_low_word(a);
    a0 + a * (1.0 + a0 * w0 + a0 * v)
}

// ---- sin, cos, sincos, tan ----

/// Sine of `x` radians, any finite `x`.
pub fn sin(x: f64) -> f64 {
    let ix = high_word(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        // |x| ~< pi/4
        if ix < 0x3e50_0000 {
            // |x| < 2^-26
            return x;
        }
        return k_sin(x, 0.0, 0);
    }
    if ix >= 0x7ff0_0000 {
        return nan_from(x);
    }
    let (n, y0, y1) = rem_pio2(x);
    match n & 3 {
        0 => k_sin(y0, y1, 1),
        1 => k_cos(y0, y1),
        2 => -k_sin(y0, y1, 1),
        _ => -k_cos(y0, y1),
    }
}

/// Cosine of `x` radians, any finite `x`.
pub fn cos(x: f64) -> f64 {
    let ix = high_word(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        // |x| ~< pi/4
        if ix < 0x3e46_a09e {
            // |x| < 2^-27 * sqrt(2)
            return 1.0;
        }
        return k_cos(x, 0.0);
    }
    if ix >= 0x7ff0_0000 {
        return nan_from(x);
    }
    let (n, y0, y1) = rem_pio2(x);
    match n & 3 {
        0 => k_cos(y0, y1),
        1 => -k_sin(y0, y1, 1),
        2 => -k_cos(y0, y1),
        _ => k_sin(y0, y1, 1),
    }
}

/// (sin x, cos x), bit for bit equal to `(sin(x), cos(x))`.
pub fn sincos(x: f64) -> (f64, f64) {
    let ix = high_word(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        // |x| ~< pi/4
        if ix < 0x3e46_a09e {
            // |x| < 2^-27 * sqrt(2)
            return (x, 1.0);
        }
        return (k_sin(x, 0.0, 0), k_cos(x, 0.0));
    }
    if ix >= 0x7ff0_0000 {
        let nan = nan_from(x);
        return (nan, nan);
    }
    let (n, y0, y1) = rem_pio2(x);
    let s = k_sin(y0, y1, 1);
    let c = k_cos(y0, y1);
    match n & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Tangent of `x` radians, any finite `x`.
pub fn tan(x: f64) -> f64 {
    let ix = high_word(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        // |x| ~< pi/4
        if ix < 0x3e40_0000 {
            // |x| < 2^-27
            return x;
        }
        return k_tan(x, 0.0, 0);
    }
    if ix >= 0x7ff0_0000 {
        return nan_from(x);
    }
    let (n, y0, y1) = rem_pio2(x);
    k_tan(y0, y1, n & 1)
}

// ---- atan, atan2 ----

const ATANHI: [f64; 4] = [
    f64::from_bits(0x3fdd_ac67_0561_bb4f), // atan(0.5) hi
    f64::from_bits(0x3fe9_21fb_5444_2d18), // atan(1.0) hi
    f64::from_bits(0x3fef_730b_d281_f69b), // atan(1.5) hi
    f64::from_bits(0x3ff9_21fb_5444_2d18), // atan(inf) hi
];
const ATANLO: [f64; 4] = [
    f64::from_bits(0x3c7a_2b7f_222f_65e2), // atan(0.5) lo
    f64::from_bits(0x3c81_a626_3314_5c07), // atan(1.0) lo
    f64::from_bits(0x3c70_0788_7af0_cbbd), // atan(1.5) lo
    f64::from_bits(0x3c91_a626_3314_5c07), // atan(inf) lo
];
const AT: [f64; 11] = [
    f64::from_bits(0x3fd5_5555_5555_550d),
    f64::from_bits(0xbfc9_9999_9998_ebc4),
    f64::from_bits(0x3fc2_4924_9200_83ff),
    f64::from_bits(0xbfbc_71c6_fe23_1671),
    f64::from_bits(0x3fb7_45cd_c54c_206e),
    f64::from_bits(0xbfb3_b0f2_af74_9a6d),
    f64::from_bits(0x3fb1_0d66_a0d0_3d51),
    f64::from_bits(0xbfad_de2d_52de_fd9a),
    f64::from_bits(0x3fa9_7b4b_2476_0deb),
    f64::from_bits(0xbfa2_b444_2c6a_6c2f),
    f64::from_bits(0x3f90_ad3a_e322_da11),
];

/// Arctangent in [-pi/2, pi/2].
pub fn atan(x: f64) -> f64 {
    let mut x = x;
    let hx = high_word(x);
    let sign = hx >> 31 != 0;
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x4410_0000 {
        // |x| >= 2^66
        if x.is_nan() {
            return quiet(x);
        }
        let z = ATANHI[3] + f64::from_bits(0x3870_0000_0000_0000); // + 2^-120
        return if sign { -z } else { z };
    }
    let id = if ix < 0x3fdc_0000 {
        // |x| < 0.4375
        if ix < 0x3e40_0000 {
            // |x| < 2^-27
            return x;
        }
        None
    } else {
        x = x.abs();
        if ix < 0x3ff3_0000 {
            // |x| < 1.1875
            if ix < 0x3fe6_0000 {
                // 7/16 <= |x| < 11/16
                x = (2.0 * x - 1.0) / (2.0 + x);
                Some(0)
            } else {
                // 11/16 <= |x| < 19/16
                x = (x - 1.0) / (x + 1.0);
                Some(1)
            }
        } else if ix < 0x4003_8000 {
            // |x| < 2.4375
            x = (x - 1.5) / (1.0 + 1.5 * x);
            Some(2)
        } else {
            // 2.4375 <= |x| < 2^66
            x = -1.0 / x;
            Some(3)
        }
    };
    let z = x * x;
    let w = z * z;
    // Break the sum of AT[i] * z^(i+1) into odd and even polynomials.
    let s1 = z * (AT[0] + w * (AT[2] + w * (AT[4] + w * (AT[6] + w * (AT[8] + w * AT[10])))));
    let s2 = w * (AT[1] + w * (AT[3] + w * (AT[5] + w * (AT[7] + w * AT[9]))));
    let Some(id) = id else {
        return x - x * (s1 + s2);
    };
    let z = ATANHI[id] - (x * (s1 + s2) - ATANLO[id] - x);
    if sign { -z } else { z }
}

const PI: f64 = f64::from_bits(0x4009_21fb_5444_2d18);
const PI_LO: f64 = f64::from_bits(0x3ca1_a626_3314_5c07);

/// The angle of the point (x, y) in [-pi, pi], with C's signed-zero and
/// infinity rules. With two NaN arguments the result is `y`, quieted.
pub fn atan2(y: f64, x: f64) -> f64 {
    if y.is_nan() {
        return quiet(y);
    }
    if x.is_nan() {
        return quiet(x);
    }
    let (mut ix, lx) = (high_word(x), x.to_bits() as u32);
    let (mut iy, ly) = (high_word(y), y.to_bits() as u32);
    if (ix.wrapping_sub(0x3ff0_0000) | lx) == 0 {
        // x = 1.0
        return atan(y);
    }
    let m = ((iy >> 31) & 1) | ((ix >> 30) & 2); // 2 * sign(x) + sign(y)
    ix &= 0x7fff_ffff;
    iy &= 0x7fff_ffff;

    if (iy | ly) == 0 {
        return match m {
            0 | 1 => y, // atan(+-0, +anything) = +-0
            2 => PI,    // atan(+0, -anything) = pi
            _ => -PI,   // atan(-0, -anything) = -pi
        };
    }
    if (ix | lx) == 0 {
        return if m & 1 != 0 { -PI / 2.0 } else { PI / 2.0 };
    }
    if ix == 0x7ff0_0000 {
        // x is infinite
        return if iy == 0x7ff0_0000 {
            match m {
                0 => PI / 4.0,        // atan(+inf, +inf)
                1 => -PI / 4.0,       // atan(-inf, +inf)
                2 => 3.0 * PI / 4.0,  // atan(+inf, -inf)
                _ => -3.0 * PI / 4.0, // atan(-inf, -inf)
            }
        } else {
            match m {
                0 => 0.0,  // atan(+..., +inf)
                1 => -0.0, // atan(-..., +inf)
                2 => PI,   // atan(+..., -inf)
                _ => -PI,  // atan(-..., -inf)
            }
        };
    }
    // |y/x| > 2^64
    if ix.wrapping_add(64 << 20) < iy || iy == 0x7ff0_0000 {
        return if m & 1 != 0 { -PI / 2.0 } else { PI / 2.0 };
    }
    // z = atan(|y/x|) without spurious underflow.
    let z = if m & 2 != 0 && iy.wrapping_add(64 << 20) < ix {
        // |y/x| < 2^-64, x < 0
        0.0
    } else {
        atan((y / x).abs())
    };
    match m {
        0 => z,                // atan(+, +)
        1 => -z,               // atan(-, +)
        2 => PI - (z - PI_LO), // atan(+, -)
        _ => (z - PI_LO) - PI, // atan(-, -)
    }
}

// ---- expm1, exp2m1 ----

const O_THRESHOLD: f64 = f64::from_bits(0x4086_2e42_fefa_39ef);
/// ln 2 in 32 bits: its product with 21 bits is exact.
const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
const INVLN2: f64 = f64::from_bits(0x3ff7_1547_652b_82fe);
// Scaled Q's: Qn_here = 2^n * Qn_above, for R(2z) where z = hxs = x * x / 2.
const Q1: f64 = f64::from_bits(0xbfa1_1111_1111_10f4);
const Q2: f64 = f64::from_bits(0x3f5a_01a0_19fe_5585);
const Q3: f64 = f64::from_bits(0xbf14_ce19_9eaa_dbb7);
const Q4: f64 = f64::from_bits(0x3ed0_cfca_86e6_5239);
const Q5: f64 = f64::from_bits(0xbe8a_fdb7_6e09_c32d);

/// e^x - 1, accurate for small x.
pub fn expm1(x: f64) -> f64 {
    let hx = high_word(x) & 0x7fff_ffff;
    let sign = x.to_bits() >> 63 != 0;

    // Filter out huge and non-finite arguments.
    if hx >= 0x4043_687a {
        // |x| >= 56 * ln2
        if x.is_nan() {
            return quiet(x);
        }
        if sign {
            return -1.0;
        }
        if x > O_THRESHOLD {
            return x * f64::from_bits(0x7fe0_0000_0000_0000);
        }
    }

    // Argument reduction.
    let (r, c, k);
    if hx > 0x3fd6_2e42 {
        // |x| > 0.5 ln2
        let (hi, lo);
        if hx < 0x3ff0_a2b2 {
            // and |x| < 1.5 ln2
            if sign {
                hi = x + LN2_HI;
                lo = -LN2_LO;
                k = -1;
            } else {
                hi = x - LN2_HI;
                lo = LN2_LO;
                k = 1;
            }
        } else {
            k = (INVLN2 * x + if sign { -0.5 } else { 0.5 }) as i32;
            let t = k as f64;
            hi = x - t * LN2_HI; // t * LN2_HI is exact here
            lo = t * LN2_LO;
        }
        r = hi - lo;
        c = (hi - r) - lo;
    } else if hx < 0x3c90_0000 {
        // |x| < 2^-54
        return x;
    } else {
        r = x;
        c = 0.0;
        k = 0;
    }
    expm1_reduced(r, c, k)
}

/// The end of musl's expm1: 2^k * (e^(r + c) - 1 + 1) - 1 for |r| <~ 0.5 ln2,
/// c the tail of r.
fn expm1_reduced(x: f64, c: f64, k: i32) -> f64 {
    let hfx = 0.5 * x;
    let hxs = x * hfx;
    let r1 = 1.0 + hxs * (Q1 + hxs * (Q2 + hxs * (Q3 + hxs * (Q4 + hxs * Q5))));
    let t = 3.0 - r1 * hfx;
    let mut e = hxs * ((r1 - t) / (6.0 - x * t));
    // musl returns x - (x * e - hxs) here when k == 0 and c is zero; the
    // general form below is bit for bit the same then.
    e = x * (e - c) - c;
    e -= hxs;
    // exp(x) ~ 2^k (x_reduced - e + 1)
    match k {
        0 => return x - e,
        -1 => return 0.5 * (x - e) - 0.5,
        1 => {
            if x < -0.25 {
                return -2.0 * (e - (x + 0.5));
            }
            return 1.0 + 2.0 * (x - e);
        }
        _ => {}
    }
    let twopk = f64::from_bits(((0x3ff + k) as u64) << 52); // 2^k
    if !(0..=56).contains(&k) {
        // Suffices to return exp(x) - 1.
        let mut y = x - e + 1.0;
        if k == 1024 {
            y = y * 2.0 * f64::from_bits(0x7fe0_0000_0000_0000);
        } else {
            y *= twopk;
        }
        return y - 1.0;
    }
    let uf = f64::from_bits(((0x3ff - k) as u64) << 52); // 2^-k
    if k < 20 {
        (x - e + (1.0 - uf)) * twopk
    } else {
        (x - (e + uf) + 1.0) * twopk
    }
}

/// 2^x - 1, accurate for small x: F2XM1's function (its domain is |x| <= 1).
///
/// Reduced exactly to x = k + r with integer k and |r| <= 1/2, then r * ln2 is
/// formed as hi + lo with an exact hi and handed to expm1's kernel with lo as
/// its correction term, so the result is rounded once. Integers give 2^k - 1
/// exactly rounded.
pub fn exp2m1(x: f64) -> f64 {
    if x.is_nan() {
        return quiet(x);
    }
    if x >= 1024.0 {
        return f64::INFINITY;
    }
    if x < -64.0 {
        // 2^x is less than 2^-64: gone beside the 1.
        return -1.0;
    }
    if x == 0.0 {
        return x;
    }
    let kf = x + TO_INT - TO_INT; // nearest integer, ties to even
    let k = kf as i32;
    let r = x - kf; // exact, |r| <= 1/2
    // r * ln2 = hi + lo: r's top 21 bits times LN2_HI's 32 bits are exact.
    let rh = zero_low_word(r);
    let hi = rh * LN2_HI;
    let lo = (r - rh) * LN2_HI + r * LN2_LO;
    let y = hi + lo;
    expm1_reduced(y, (hi - y) + lo, k)
}

// ---- log2, log1p, log2_1p ----

/// 1/ln2 in 32 bits plus the rest: its product with 21 bits is exact.
const IVLN2HI: f64 = f64::from_bits(0x3ff7_1547_6520_0000);
const IVLN2LO: f64 = f64::from_bits(0x3de7_05fc_2eef_a200);
const LG1: f64 = f64::from_bits(0x3fe5_5555_5555_5593);
const LG2: f64 = f64::from_bits(0x3fd9_9999_9997_fa04);
const LG3: f64 = f64::from_bits(0x3fd2_4924_9422_9359);
const LG4: f64 = f64::from_bits(0x3fcc_71c5_1d8e_78af);
const LG5: f64 = f64::from_bits(0x3fc7_4664_96cb_03de);
const LG6: f64 = f64::from_bits(0x3fc3_9a09_d078_c69f);
const LG7: f64 = f64::from_bits(0x3fc2_f112_df3e_5244);

/// log(1 + f) - f + f^2/2 as R in s * (f^2/2 + R), s = f / (2 + f).
fn log_poly(s: f64) -> f64 {
    let z = s * s;
    let w = z * z;
    let t1 = w * (LG2 + w * (LG4 + w * LG6));
    let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
    t2 + t1
}

/// k + (hi + lo) / ln2 in extra precision, `hi` with its low word zero: the
/// end of FreeBSD's log2.
fn log2_combine(k: i32, hi: f64, lo: f64) -> f64 {
    let val_hi = hi * IVLN2HI;
    let mut val_lo = (lo + hi) * IVLN2LO + lo * IVLN2HI;
    // spadd(val_hi, val_lo, y), except for not using double_t
    let y = k as f64;
    let w = y + val_hi;
    val_lo += (y - w) + val_hi;
    val_lo + w
}

/// Base 2 logarithm. log2(+-0) = -inf, negative arguments give NaN.
pub fn log2(x: f64) -> f64 {
    let mut x = x;
    let mut ui = x.to_bits();
    let mut hx = (ui >> 32) as u32;
    let mut k = 0;
    if hx < 0x0010_0000 || hx >> 31 != 0 {
        if ui << 1 == 0 {
            return f64::NEG_INFINITY; // log(+-0) = -inf
        }
        if hx >> 31 != 0 {
            return nan_from(x); // log(-#) = NaN
        }
        // Subnormal: scale x up.
        k -= 54;
        x *= f64::from_bits(0x4350_0000_0000_0000); // 2^54
        ui = x.to_bits();
        hx = (ui >> 32) as u32;
    } else if hx >= 0x7ff0_0000 {
        return quiet_if_nan(x); // +inf or NaN
    } else if hx == 0x3ff0_0000 && ui << 32 == 0 {
        return 0.0;
    }

    // Reduce x into [sqrt(2)/2, sqrt(2)].
    hx += 0x3ff0_0000 - 0x3fe6_a09e;
    k += (hx >> 20) as i32 - 0x3ff;
    hx = (hx & 0x000f_ffff) + 0x3fe6_a09e;
    x = f64::from_bits(((hx as u64) << 32) | (ui & 0xffff_ffff));

    let f = x - 1.0;
    let hfsq = 0.5 * f * f;
    let s = f / (2.0 + f);
    let r = log_poly(s);
    // hi + lo = f - hfsq + s * (hfsq + R) ~ log(1 + f)
    let hi = zero_low_word(f - hfsq);
    let lo = f - hi - hfsq + s * (hfsq + r);
    log2_combine(k, hi, lo)
}

/// musl's log1p reduction: 1 + x = 2^k * (1 + f) with sqrt(2)/2 < 1 + f <
/// sqrt(2), and c ~ log(1 + x) - log(u) for u = 1 + x rounded.
fn log1p_reduce(x: f64) -> (i32, f64, f64) {
    let ui = (1.0 + x).to_bits();
    let mut hu = (ui >> 32) as u32;
    hu += 0x3ff0_0000 - 0x3fe6_a09e;
    let k = (hu >> 20) as i32 - 0x3ff;
    // Correction term ~ log(1 + x) - log(u), avoid underflow in c/u.
    let c = if k < 54 {
        let u = f64::from_bits(ui);
        let c = if k >= 2 { 1.0 - (u - x) } else { x - (u - 1.0) };
        c / u
    } else {
        0.0
    };
    // Reduce u into [sqrt(2)/2, sqrt(2)].
    hu = (hu & 0x000f_ffff) + 0x3fe6_a09e;
    let f = f64::from_bits(((hu as u64) << 32) | (ui & 0xffff_ffff)) - 1.0;
    (k, f, c)
}

/// log(1 + x), accurate for small x.
pub fn log1p(x: f64) -> f64 {
    let hx = high_word(x);
    let (k, f, c);
    if hx < 0x3fda_827a || hx >> 31 != 0 {
        // 1 + x < sqrt(2)+
        if hx >= 0xbff0_0000 {
            // x <= -1.0
            if x == -1.0 {
                return f64::NEG_INFINITY; // log1p(-1) = -inf
            }
            return nan_from(x); // log1p(x < -1) = NaN
        }
        if hx << 1 < 0x3ca0_0000 << 1 {
            // |x| < 2^-53
            return x;
        }
        if hx <= 0xbfd2_bec4 {
            // sqrt(2)/2- <= 1 + x < sqrt(2)+
            (k, f, c) = (0, x, 0.0);
        } else {
            (k, f, c) = log1p_reduce(x);
        }
    } else if hx >= 0x7ff0_0000 {
        return quiet_if_nan(x); // +inf or NaN
    } else {
        (k, f, c) = log1p_reduce(x);
    }
    let hfsq = 0.5 * f * f;
    let s = f / (2.0 + f);
    let r = log_poly(s);
    let dk = k as f64;
    s * (hfsq + r) + (dk * LN2_LO + c) - hfsq + f + dk * LN2_HI
}

/// log2(1 + x), accurate for small x: FYL2XP1's function (its domain is
/// |x| < 1 - sqrt(2)/2). log1p's reduction, then log2's extra-precise
/// scaling by 1/ln2 with log1p's correction term in the low part.
pub fn log2_1p(x: f64) -> f64 {
    let hx = high_word(x);
    let (k, f, c);
    if hx < 0x3fda_827a || hx >> 31 != 0 {
        // 1 + x < sqrt(2)+
        if hx >= 0xbff0_0000 {
            // x <= -1.0
            if x == -1.0 {
                return f64::NEG_INFINITY;
            }
            return nan_from(x);
        }
        if hx << 1 < 0x3ca0_0000 << 1 {
            // |x| < 2^-53: log2(1 + x) = x / ln2.
            if x == 0.0 {
                return x;
            }
            let hi = zero_low_word(x);
            return log2_combine(0, hi, x - hi);
        }
        if hx <= 0xbfd2_bec4 {
            // sqrt(2)/2- <= 1 + x < sqrt(2)+
            (k, f, c) = (0, x, 0.0);
        } else {
            (k, f, c) = log1p_reduce(x);
        }
    } else if hx >= 0x7ff0_0000 {
        return quiet_if_nan(x); // +inf or NaN
    } else {
        (k, f, c) = log1p_reduce(x);
    }
    let hfsq = 0.5 * f * f;
    let s = f / (2.0 + f);
    let r = log_poly(s);
    let hi = zero_low_word(f - hfsq);
    let lo = (f - hi) - hfsq + s * (hfsq + r) + c;
    log2_combine(k, hi, lo)
}
