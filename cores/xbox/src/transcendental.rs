//! The x87 transcendental instructions on Ext80 operands: FSIN, FCOS,
//! FSINCOS, FPTAN, FPATAN, F2XM1, FYL2X and FYL2XP1.
//!
//! Special values, ranges and flags follow the Intel SDM's instruction pages.
//! The values come from `fmath`'s deterministic double-precision functions,
//! with the operand split into a double and its exact remainder (hi + lo) so
//! the 11 bits Ext80 has beyond a double still move the result. Results are
//! therefore accurate to about a double's precision, not to the Pentium III's
//! 64 bits, and the reduction is exact where the x87 uses a 66-bit pi: values
//! near multiples of pi/2 or with large arguments differ from the hardware,
//! and others can differ in the last bit of a stored float. They are returned
//! unrounded by PC, which does not apply to these instructions, and always
//! report PE when inexact.

use crate::fmath;
use crate::fpu::{Control, DE, Ext80, FpuError, IE, Outcome, PE, Precision, Rounding, ZE};

/// A result, or `None` for an operand out of range (|x| >= 2^63): C2 set
/// and ST(0) unchanged.
pub type Ranged = Option<Outcome<Ext80>>;

/// FSINCOS's (sine, cosine), or `None` out of range.
pub type RangedPair = Option<(Outcome<Ext80>, Outcome<Ext80>)>;

const BIAS: i32 = 16383;

#[derive(Clone, Copy)]
enum Kind {
    Zero,
    Finite { exponent: i32, denormal: bool },
    Infinity,
    Nan { signaling: bool },
}

fn kind(x: Ext80) -> Result<Kind, FpuError> {
    let exponent = i32::from(x.sign_exponent & 0x7fff);
    let integer = x.significand >> 63 != 0;
    match exponent {
        0 if x.significand == 0 => Ok(Kind::Zero),
        0 if integer => Err(FpuError::UnsupportedFormat(x)),
        0 => Ok(Kind::Finite {
            exponent: 1 - BIAS - x.significand.leading_zeros() as i32,
            denormal: true,
        }),
        _ if !integer => Err(FpuError::UnsupportedFormat(x)),
        0x7fff if x.significand << 1 == 0 => Ok(Kind::Infinity),
        0x7fff => Ok(Kind::Nan {
            signaling: x.significand & (1 << 62) == 0,
        }),
        _ => Ok(Kind::Finite {
            exponent: exponent - BIAS,
            denormal: false,
        }),
    }
}

const NEAREST: Control = Control {
    precision: Precision::Extended64,
    rounding: Rounding::NearestEven,
    exception_mask: 0x3f,
};

/// x as hi + lo in doubles, exactly (hi the nearest double, lo the rest).
/// Only for exponents within the double range.
fn split(x: Ext80) -> (f64, f64) {
    let hi_bits = x.to_f64_bits(NEAREST).map(|o| o.value).unwrap_or(0);
    let hi = f64::from_bits(hi_bits);
    let rest = x
        .add(Ext80::from_f64_bits(hi_bits).value, true, NEAREST)
        .map(|o| o.value)
        .unwrap_or(Ext80::zero(false));
    let lo = f64::from_bits(rest.to_f64_bits(NEAREST).map(|o| o.value).unwrap_or(0));
    (hi, lo)
}

fn from_f64(value: f64, exceptions: u16) -> Outcome<Ext80> {
    let mut outcome = Ext80::from_f64_bits(value.to_bits());
    outcome.exceptions = exceptions | PE;
    outcome.rounded_up = false;
    outcome
}

fn quiet(x: Ext80, signaling: bool) -> Outcome<Ext80> {
    Outcome {
        value: Ext80 {
            significand: x.significand | (1 << 62),
            ..x
        },
        exceptions: if signaling { IE } else { 0 },
        rounded_up: false,
    }
}

fn indefinite() -> Outcome<Ext80> {
    Outcome {
        value: Ext80::INDEFINITE,
        exceptions: IE,
        rounded_up: false,
    }
}

fn exact(value: Ext80, exceptions: u16) -> Outcome<Ext80> {
    Outcome {
        value,
        exceptions,
        rounded_up: false,
    }
}

/// Sine and cosine of one operand, both from a single reduction.
fn sin_cos(x: Ext80) -> Result<RangedPair, FpuError> {
    match kind(x)? {
        Kind::Nan { signaling } => Ok(Some((quiet(x, signaling), quiet(x, signaling)))),
        Kind::Infinity => Ok(Some((indefinite(), indefinite()))),
        Kind::Zero => Ok(Some((exact(x, 0), exact(Ext80::ONE, 0)))),
        Kind::Finite { exponent, .. } if exponent >= 63 => Ok(None),
        Kind::Finite { exponent, denormal } => {
            let flags = if denormal { DE } else { 0 };
            if exponent < -33 {
                // sin x = x and cos x = 1 to 64 bits.
                return Ok(Some((exact(x, flags | PE), exact(Ext80::ONE, flags | PE))));
            }
            let (hi, lo) = split(x);
            let (s, c) = fmath::sincos(hi);
            // sin(hi + lo) = sin hi + lo cos hi, cos(hi + lo) = cos hi - lo sin hi.
            Ok(Some((
                from_f64(s + lo * c, flags),
                from_f64(c - lo * s, flags),
            )))
        }
    }
}

pub fn sin(x: Ext80) -> Result<Ranged, FpuError> {
    Ok(sin_cos(x)?.map(|(s, _)| s))
}

pub fn cos(x: Ext80) -> Result<Ranged, FpuError> {
    Ok(sin_cos(x)?.map(|(_, c)| c))
}

/// FSINCOS: (sine, cosine).
pub fn sincos(x: Ext80) -> Result<RangedPair, FpuError> {
    sin_cos(x)
}

/// FPTAN's tangent (the instruction then pushes 1.0).
pub fn tan(x: Ext80) -> Result<Ranged, FpuError> {
    match kind(x)? {
        Kind::Nan { signaling } => Ok(Some(quiet(x, signaling))),
        Kind::Infinity => Ok(Some(indefinite())),
        Kind::Zero => Ok(Some(exact(x, 0))),
        Kind::Finite { exponent, .. } if exponent >= 63 => Ok(None),
        Kind::Finite { exponent, denormal } => {
            let flags = if denormal { DE } else { 0 };
            if exponent < -33 {
                return Ok(Some(exact(x, flags | PE)));
            }
            let (hi, lo) = split(x);
            let t = fmath::tan(hi);
            // tan(hi + lo) = tan hi + lo (1 + tan^2 hi).
            Ok(Some(from_f64(t + lo * (1.0 + t * t), flags)))
        }
    }
}

/// FPATAN: atan2(y, x) with ST(1) = y, ST(0) = x.
pub fn atan2(y: Ext80, x: Ext80) -> Result<Outcome<Ext80>, FpuError> {
    let (ky, kx) = (kind(y)?, kind(x)?);
    if let Kind::Nan { .. } = ky {
        return Ok(nan_pair(y, x, ky, kx));
    }
    if let Kind::Nan { .. } = kx {
        return Ok(nan_pair(y, x, ky, kx));
    }
    let flags = denormals(&[ky, kx]);
    let value = |e: Kind, v: Ext80| -> f64 {
        match e {
            Kind::Zero => {
                if v.negative() {
                    -0.0
                } else {
                    0.0
                }
            }
            Kind::Infinity => {
                if v.negative() {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }
            }
            _ => 0.0,
        }
    };
    match (ky, kx) {
        (Kind::Finite { exponent: ey, .. }, Kind::Finite { exponent: ex, .. }) => {
            // atan2 is unchanged by scaling both by one power of two: bring the
            // larger into the double range around 1.
            let shift = ey.max(ex);
            let scale = |v: Ext80| -> f64 {
                let scaled = v
                    .scale(Ext80::from_i64(-i64::from(shift)), NEAREST)
                    .map(|o| o.value)
                    .unwrap_or(v);
                let (hi, lo) = split(scaled);
                hi + lo
            };
            let (sy, sx) = (scale(y), scale(x));
            Ok(from_f64(fmath::atan2(sy, sx), flags))
        }
        (Kind::Finite { .. }, _) => {
            let sy = if y.negative() { -1.0 } else { 1.0 };
            Ok(from_f64(fmath::atan2(sy, value(kx, x)), flags))
        }
        (_, Kind::Finite { .. }) => {
            let sx = if x.negative() { -1.0 } else { 1.0 };
            let r = fmath::atan2(value(ky, y), sx);
            Ok(if r == 0.0 {
                exact(Ext80::from_f64_bits(r.to_bits()).value, flags)
            } else {
                from_f64(r, flags)
            })
        }
        _ => {
            let r = fmath::atan2(value(ky, y), value(kx, x));
            Ok(if r == 0.0 {
                exact(Ext80::from_f64_bits(r.to_bits()).value, flags)
            } else {
                from_f64(r, flags)
            })
        }
    }
}

/// F2XM1: 2^x - 1 for -1 <= x <= 1 (other operands are undefined on the
/// hardware; they are computed the same way here).
pub fn exp2m1(x: Ext80) -> Result<Outcome<Ext80>, FpuError> {
    match kind(x)? {
        Kind::Nan { signaling } => Ok(quiet(x, signaling)),
        Kind::Zero => Ok(exact(x, 0)),
        Kind::Infinity => Ok(exact(if x.negative() { Ext80::from_i64(-1) } else { x }, 0)),
        Kind::Finite { exponent, denormal } => {
            let flags = if denormal { DE } else { 0 };
            if exponent < -1022 {
                // 2^x - 1 = x ln 2 for a tiny x.
                return Ext80::constant(5, Rounding::NearestEven)
                    .mul(x, NEAREST)
                    .map(|o| exact(o.value, flags | PE | o.exceptions));
            }
            let (hi, lo) = split(x);
            let e = fmath::exp2m1(hi);
            Ok(from_f64(e + (e + 1.0) * lo * std::f64::consts::LN_2, flags))
        }
    }
}

/// log2 of a finite positive operand as an Ext80, from its exponent and a
/// double log2 of its significand in [1, 2).
fn log2_positive(x: Ext80, exponent: i32) -> Ext80 {
    let significand = Ext80 {
        sign_exponent: BIAS as u16,
        significand: x.significand << x.significand.leading_zeros(),
    };
    let (hi, lo) = split(significand);
    let fraction = fmath::log2(hi) + lo / (hi * std::f64::consts::LN_2);
    let fraction = Ext80::from_f64_bits(fraction.to_bits()).value;
    Ext80::from_i64(i64::from(exponent))
        .add(fraction, false, NEAREST)
        .map(|o| o.value)
        .unwrap_or(fraction)
}

/// FYL2X: y * log2(x), ST(1) = y, ST(0) = x.
pub fn y_log2_x(y: Ext80, x: Ext80, control: Control) -> Result<Outcome<Ext80>, FpuError> {
    let (ky, kx) = (kind(y)?, kind(x)?);
    if matches!(ky, Kind::Nan { .. }) || matches!(kx, Kind::Nan { .. }) {
        return Ok(nan_pair(y, x, ky, kx));
    }
    let flags = denormals(&[ky, kx]);
    let full = Control {
        precision: Precision::Extended64,
        ..control
    };
    if x.negative() && !matches!(kx, Kind::Zero) {
        return Ok(indefinite());
    }
    match kx {
        Kind::Zero => match ky {
            Kind::Zero => Ok(indefinite()),
            _ => Ok(exact(Ext80::infinity(!y.negative()), flags | ZE)),
        },
        Kind::Infinity => match ky {
            Kind::Zero => Ok(indefinite()),
            _ => Ok(exact(Ext80::infinity(y.negative()), flags)),
        },
        Kind::Finite { exponent, .. } => {
            if x == Ext80::ONE {
                return match ky {
                    Kind::Infinity => Ok(indefinite()),
                    _ => Ok(exact(Ext80::zero(y.negative()), flags)),
                };
            }
            let log = log2_positive(x, exponent);
            let product = y.mul(log, full)?;
            Ok(Outcome {
                exceptions: product.exceptions | flags | PE,
                ..product
            })
        }
        Kind::Nan { .. } => unreachable!(),
    }
}

/// FYL2XP1: y * log2(x + 1) for |x| < 1 - sqrt(2)/2.
pub fn y_log2_1p_x(y: Ext80, x: Ext80, control: Control) -> Result<Outcome<Ext80>, FpuError> {
    let (ky, kx) = (kind(y)?, kind(x)?);
    if matches!(ky, Kind::Nan { .. }) || matches!(kx, Kind::Nan { .. }) {
        return Ok(nan_pair(y, x, ky, kx));
    }
    let flags = denormals(&[ky, kx]);
    let full = Control {
        precision: Precision::Extended64,
        ..control
    };
    match (ky, kx) {
        (Kind::Infinity, Kind::Zero) => Ok(indefinite()),
        (_, Kind::Zero) => Ok(exact(Ext80::zero(x.negative() ^ y.negative()), flags)),
        (_, Kind::Infinity) => Ok(indefinite()),
        (_, Kind::Finite { exponent, .. }) => {
            let log = if exponent < -1022 {
                // log2(1 + x) = x / ln 2 for a tiny x.
                Ext80::constant(2, Rounding::NearestEven)
                    .mul(x, NEAREST)?
                    .value
            } else {
                let (hi, lo) = split(x);
                let l = fmath::log2_1p(hi) + lo / ((1.0 + hi) * std::f64::consts::LN_2);
                Ext80::from_f64_bits(l.to_bits()).value
            };
            let product = y.mul(log, full)?;
            Ok(Outcome {
                exceptions: product.exceptions | flags | PE,
                ..product
            })
        }
        (_, Kind::Nan { .. }) => unreachable!(),
    }
}

fn denormals(kinds: &[Kind]) -> u16 {
    if kinds
        .iter()
        .any(|k| matches!(k, Kind::Finite { denormal: true, .. }))
    {
        DE
    } else {
        0
    }
}

/// Two-operand NaN propagation as the arithmetic does: a QNaN beats an
/// SNaN, two of a kind give the larger significand.
fn nan_pair(a: Ext80, b: Ext80, ka: Kind, kb: Kind) -> Outcome<Ext80> {
    let signaling =
        matches!(ka, Kind::Nan { signaling: true }) || matches!(kb, Kind::Nan { signaling: true });
    let selected = match (ka, kb) {
        (Kind::Nan { signaling: false }, Kind::Nan { signaling: true }) => a,
        (Kind::Nan { signaling: true }, Kind::Nan { signaling: false }) => b,
        (Kind::Nan { .. }, Kind::Nan { .. }) => {
            if a.significand > b.significand
                || (a.significand == b.significand && a.sign_exponent < b.sign_exponent)
            {
                a
            } else {
                b
            }
        }
        (Kind::Nan { .. }, _) => a,
        _ => b,
    };
    quiet(selected, signaling)
}
