//! Single-precision SSE lane arithmetic of the Pentium III, with MXCSR's
//! exception flags.
//!
//! Results come from the host's IEEE f32 operations, which round to nearest
//! even exactly as SSE does in its default mode; everything IEEE leaves to the
//! implementation is decided here in x86's way, so native and ARM builds agree
//! bit for bit (Intel SDM vol. 1, 4.8.3 and 11.5): a NaN operand propagates as
//! the first NaN source, quieted; an invalid operation gives the QNaN
//! indefinite 0xffc00000; MIN/MAX return the second source for NaNs and equal
//! zeros. Exactness for PE comes from exact error terms in f64 (TwoSum for
//! add/subtract, exact products and residuals otherwise). Tininess for UE and
//! flush-to-zero is detected after rounding, as on x86. Directed rounding is
//! the caller's to refuse: these functions assume round-to-nearest.
//!
//! RCP and RSQRT give the correctly rounded reciprocal and reciprocal square
//! root, within Intel's 1.5 * 2^-12 bound but not bit-identical to the Pentium
//! III's own approximation tables.

pub const IE: u32 = 0x01;
pub const DE: u32 = 0x02;
pub const ZE: u32 = 0x04;
pub const OE: u32 = 0x08;
pub const UE: u32 = 0x10;
pub const PE: u32 = 0x20;
pub const QNAN_INDEFINITE: u32 = 0xffc0_0000;
/// The Coppermine's MXCSR_MASK: no denormals-are-zero bit (bit 6).
pub const MXCSR_WRITABLE: u32 = 0xffbf;
pub const FTZ: u32 = 0x8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Min,
    Max,
}

pub fn is_nan(x: u32) -> bool {
    x & 0x7fff_ffff > 0x7f80_0000
}

fn is_snan(x: u32) -> bool {
    is_nan(x) && x & 0x0040_0000 == 0
}

fn is_denormal(x: u32) -> bool {
    x & 0x7f80_0000 == 0 && x & 0x007f_ffff != 0
}

fn quiet(x: u32) -> u32 {
    x | 0x0040_0000
}

/// Exact a + b as an unevaluated f64 pair (Knuth's TwoSum); exact for any
/// two f32 values, whose f64 sum cannot overflow.
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let bb = s - a;
    (s, (a - (s - bb)) + (b - bb))
}

/// Overflow, underflow and flush-to-zero of a rounded finite-input result.
/// A masked underflow needs a tiny and inexact result; an unmasked one is
/// reported for any tiny result (the caller then faults).
fn finish(r: f32, inexact: bool, mxcsr: u32, mut flags: u32) -> (u32, u32) {
    if inexact {
        flags |= PE;
    }
    if r.is_infinite() {
        return (r.to_bits(), flags | OE | PE);
    }
    let tiny = (r != 0.0 && r.abs() < f32::MIN_POSITIVE) || (r == 0.0 && inexact);
    let masked = mxcsr & (UE << 7) != 0;
    if tiny && masked && mxcsr & FTZ != 0 {
        return (r.to_bits() & 0x8000_0000, flags | UE | PE);
    }
    if tiny && (inexact || !masked) {
        flags |= UE;
    }
    (r.to_bits(), flags)
}

/// One lane of ADD/SUB/MUL/DIV/MIN/MAX: the result and its exception flags.
pub fn arith(op: Arith, a: u32, b: u32, mxcsr: u32) -> (u32, u32) {
    if matches!(op, Arith::Min | Arith::Max) {
        if is_nan(a) || is_nan(b) {
            return (b, IE);
        }
        let flags = if is_denormal(a) || is_denormal(b) {
            DE
        } else {
            0
        };
        let (x, y) = (f32::from_bits(a), f32::from_bits(b));
        let first = if op == Arith::Min { x < y } else { x > y };
        return (if first { a } else { b }, flags);
    }
    if is_nan(a) || is_nan(b) {
        let flags = if is_snan(a) || is_snan(b) { IE } else { 0 };
        return (quiet(if is_nan(a) { a } else { b }), flags);
    }
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    let invalid = match op {
        Arith::Add => {
            x.is_infinite() && y.is_infinite() && x.is_sign_negative() != y.is_sign_negative()
        }
        Arith::Sub => {
            x.is_infinite() && y.is_infinite() && x.is_sign_negative() == y.is_sign_negative()
        }
        Arith::Mul => (x == 0.0 && y.is_infinite()) || (x.is_infinite() && y == 0.0),
        _ => (x == 0.0 && y == 0.0) || (x.is_infinite() && y.is_infinite()),
    };
    if invalid {
        return (QNAN_INDEFINITE, IE);
    }
    let flags = if is_denormal(a) || is_denormal(b) {
        DE
    } else {
        0
    };
    if op == Arith::Div && y == 0.0 && x.is_finite() {
        let sign = (a ^ b) & 0x8000_0000;
        return (sign | 0x7f80_0000, flags | ZE);
    }
    if x.is_infinite() || y.is_infinite() {
        let r = match op {
            Arith::Add => x + y,
            Arith::Sub => x - y,
            Arith::Mul => x * y,
            _ => x / y,
        };
        return (r.to_bits(), flags);
    }
    let (xd, yd) = (f64::from(x), f64::from(y));
    let (r, inexact) = match op {
        Arith::Add | Arith::Sub => {
            let r = if op == Arith::Add { x + y } else { x - y };
            let (s, e) = two_sum(xd, if op == Arith::Add { yd } else { -yd });
            (r, e != 0.0 || f64::from(s as f32) != s)
        }
        Arith::Mul => {
            let r = x * y;
            (r, f64::from(r) != xd * yd)
        }
        _ => {
            let r = x / y;
            // r * y is exact in f64 and so is the residual x - r * y.
            (r, r.is_infinite() || xd - f64::from(r) * yd != 0.0)
        }
    };
    finish(r, inexact, mxcsr, flags)
}

pub fn sqrt(a: u32) -> (u32, u32) {
    if is_nan(a) {
        return (quiet(a), if is_snan(a) { IE } else { 0 });
    }
    let x = f32::from_bits(a);
    if x < 0.0 {
        return (QNAN_INDEFINITE, IE);
    }
    let flags = if is_denormal(a) { DE } else { 0 };
    if x == 0.0 || x.is_infinite() {
        return (a, flags);
    }
    let r = x.sqrt();
    let inexact = f64::from(r) * f64::from(r) != f64::from(x);
    (r.to_bits(), flags | if inexact { PE } else { 0 })
}

/// RCPSS/RCPPS: no exceptions; zero and denormal inputs give infinity,
/// results below the normal range flush to zero.
pub fn reciprocal(a: u32) -> u32 {
    if is_nan(a) {
        return quiet(a);
    }
    let sign = a & 0x8000_0000;
    if a & 0x7f80_0000 == 0 {
        return sign | 0x7f80_0000;
    }
    let r = 1.0 / f32::from_bits(a);
    if r.abs() < f32::MIN_POSITIVE {
        sign
    } else {
        r.to_bits()
    }
}

/// RSQRTSS/RSQRTPS: no exceptions; negative inputs give the indefinite.
pub fn reciprocal_sqrt(a: u32) -> u32 {
    if is_nan(a) {
        return quiet(a);
    }
    let sign = a & 0x8000_0000;
    if a & 0x7f80_0000 == 0 {
        return sign | 0x7f80_0000;
    }
    if sign != 0 {
        return QNAN_INDEFINITE;
    }
    (1.0 / f32::from_bits(a).sqrt()).to_bits()
}

/// CMPPS/CMPSS predicate 0..7: EQ, LT, LE, UNORD, NEQ, NLT, NLE, ORD. The
/// ordered-less forms signal on QNaN operands too.
pub fn compare(predicate: u8, a: u32, b: u32) -> (bool, u32) {
    let unordered = is_nan(a) || is_nan(b);
    let signals = matches!(predicate & 7, 1 | 2 | 5 | 6);
    let mut flags = if (unordered && signals) || is_snan(a) || is_snan(b) {
        IE
    } else {
        0
    };
    if !unordered && (is_denormal(a) || is_denormal(b)) {
        flags |= DE;
    }
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    let result = match predicate & 7 {
        0 => !unordered && x == y,
        1 => !unordered && x < y,
        2 => !unordered && x <= y,
        3 => unordered,
        4 => unordered || x != y,
        5 => unordered || x >= y,
        6 => unordered || x > y,
        _ => !unordered,
    };
    (result, flags)
}

/// COMISS (signalling on QNaN) and UCOMISS: ZF, PF, CF and the flags.
pub fn compare_scalar(a: u32, b: u32, signal_quiet: bool) -> ((bool, bool, bool), u32) {
    if is_nan(a) || is_nan(b) {
        let flags = if signal_quiet || is_snan(a) || is_snan(b) {
            IE
        } else {
            0
        };
        return ((true, true, true), flags);
    }
    let flags = if is_denormal(a) || is_denormal(b) {
        DE
    } else {
        0
    };
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    ((x == y, false, x < y), flags)
}

/// CVT(T)SS2SI and CVT(T)PS2PI: NaN and out-of-range values give the
/// integer indefinite 0x80000000 with IE; `truncate` or nearest-even.
pub fn to_i32(a: u32, truncate: bool) -> (u32, u32) {
    if is_nan(a) {
        return (0x8000_0000, IE);
    }
    let x = f64::from(f32::from_bits(a));
    let rounded = if truncate {
        x.trunc()
    } else {
        x.round_ties_even()
    };
    if !(-2_147_483_648.0..2_147_483_648.0).contains(&rounded) {
        return (0x8000_0000, IE);
    }
    (rounded as i32 as u32, if rounded != x { PE } else { 0 })
}

/// CVTSI2SS and CVTPI2PS, rounding to nearest even.
pub fn from_i32(value: u32) -> (u32, u32) {
    let r = value as i32 as f32;
    let inexact = f64::from(r) != f64::from(value as i32);
    (r.to_bits(), if inexact { PE } else { 0 })
}

pub fn lanes(value: u128) -> [u32; 4] {
    [
        value as u32,
        (value >> 32) as u32,
        (value >> 64) as u32,
        (value >> 96) as u32,
    ]
}

pub fn pack(lanes: [u32; 4]) -> u128 {
    lanes
        .iter()
        .rev()
        .fold(0, |acc, &lane| (acc << 32) | u128::from(lane))
}
