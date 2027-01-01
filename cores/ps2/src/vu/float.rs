//! VU arithmetic on raw EE floating point words, sharing the integer FMAC and
//! SRT primitives with COP1. The units differ in flags and exceptional RSQRT.
use crate::fpu::{ResultBits, add, divide_bits, multiply, pack, sqrt_bits, to_integer};

pub(super) const SIGN: u32 = 0x8000_0000;
const EXP: u32 = 0x7f80_0000;
const MAX: u32 = 0x7fff_ffff;
const ONE: u32 = 0x3f80_0000;

#[derive(Clone, Copy)]
pub(super) enum Op {
    Add,
    Sub,
    Mul,
    Madd,
    Msub,
    Max,
    Min,
}

/// One lane's MAC nibble: Z, S, U, O. Underflow always asserts Z, including
/// ADD/SUB's exponent-zero results whose fraction bits remain nonzero.
pub(super) fn flags(value: ResultBits) -> u32 {
    u32::from(value.bits & !SIGN == 0 || value.underflow)
        | ((value.bits >> 31) << 1)
        | (u32::from(value.underflow) << 2)
        | (u32::from(value.overflow) << 3)
}

pub(super) fn arithmetic(op: Op, a: u32, b: u32, acc: u32) -> (ResultBits, u32) {
    let mut extra = 0;
    let result = match op {
        Op::Add => add(a, b),
        Op::Sub => add(a, b ^ SIGN),
        Op::Mul => multiply(a, b),
        Op::Madd | Op::Msub => {
            let product = multiply(a, b);
            extra = flags(product);
            let signed = product.bits ^ if matches!(op, Op::Msub) { SIGN } else { 0 };
            if product.overflow {
                ResultBits {
                    bits: signed,
                    ..product
                }
            } else {
                add(acc, signed)
            }
        }
        Op::Max | Op::Min => {
            // IEEE host comparisons cannot represent exponent-255 VU values.
            let less = if (a & b & SIGN) != 0 {
                a > b
            } else {
                (a as i32) < (b as i32)
            };
            let bits = if less == matches!(op, Op::Min) { a } else { b };
            ResultBits::plain(bits)
        }
    };
    (result, extra)
}

pub(super) fn itof(value: u32, scale: u32) -> u32 {
    pack(
        value & SIGN,
        (value as i32).unsigned_abs(),
        150 - scale as i32,
        23,
    )
}

pub(super) fn ftoi(value: u32, scale: u32) -> u32 {
    let exponent = (value >> 23) & 255;
    if exponent == 0 {
        return 0;
    }
    if exponent + scale > 157 {
        return if value & SIGN == 0 { 0x7fff_ffff } else { SIGN };
    }
    to_integer((value & 0x807f_ffff) | ((exponent + scale) << 23))
}

/// DIV/SQRT/RSQRT result and I/D status bits (4/5). The root observes the
/// radicand sign before flushing denormals; even -0 asserts I.
pub(super) fn quotient(op: u8, a: u32, b: u32) -> (u32, u32) {
    let sign = (a ^ b) & SIGN;
    let az = a & EXP == 0;
    let bz = b & EXP == 0;
    match op {
        0 => {
            if bz {
                (sign | MAX, if az { 16 } else { 32 })
            } else {
                (divide_bits(a, b), 0)
            }
        }
        1 => (sqrt_bits(b & !SIGN), if b & SIGN != 0 { 16 } else { 0 }),
        _ => {
            if bz {
                return (
                    (a & SIGN) | MAX,
                    if az { 16 } else { 32 } | if b & SIGN != 0 { 16 } else { 0 },
                );
            }
            (
                divide_bits(a, sqrt_bits(b & !SIGN)),
                if b & SIGN != 0 { 16 } else { 0 },
            )
        }
    }
}

fn mul(a: u32, b: u32) -> u32 {
    multiply(a, b).bits
}
fn plus(a: u32, b: u32) -> u32 {
    add(a, b).bits
}
fn minus(a: u32, b: u32) -> u32 {
    plus(a, b ^ SIGN)
}
fn reciprocal(a: u32) -> u32 {
    quotient(0, ONE, a).0
}
fn ratio(a: u32, b: u32) -> u32 {
    quotient(0, a, b).0
}
fn square_sum(v: [u32; 4]) -> u32 {
    plus(plus(mul(v[0], v[0]), mul(v[1], v[1])), mul(v[2], v[2]))
}

fn atan_reduced(z: u32) -> u32 {
    const C: [u32; 8] = [
        0x3f7ffff5, 0xbeaaa61c, 0x3e4c40a6, 0xbe0e6c63, 0x3dc577df, 0xbd6501c4, 0x3cb31652,
        0xbb84d7e7,
    ];
    let square = mul(z, z);
    let mut power = mul(square, z);
    let mut result = plus(mul(C[0], z), mul(power, C[1]));
    for (i, coefficient) in C.iter().enumerate().skip(2) {
        power = mul(power, square);
        if i == 7 {
            result = plus(result, 0x3f490fda);
        }
        result = plus(result, mul(power, *coefficient));
    }
    result
}

/// The documented EFU polynomial coefficients are encoded as VU words. Every
/// polynomial stage rounds through its own FMAC operation; host libm is unused.
pub(super) fn elementary(op: u8, v: [u32; 4], lane: usize) -> Option<(u32, u32)> {
    let x = v[lane];
    Some(match op {
        0x70 => (square_sum(v), 11),
        0x71 => (reciprocal(square_sum(v)), 18),
        0x72 => (sqrt_bits(square_sum(v) & !SIGN), 18),
        0x73 => (reciprocal(sqrt_bits(square_sum(v) & !SIGN)), 24),
        0x74 | 0x75 => {
            let b = v[if op == 0x74 { 1 } else { 2 }];
            (atan_reduced(ratio(minus(b, v[0]), plus(v[0], b))), 54)
        }
        0x76 => (plus(plus(plus(v[0], v[1]), v[2]), v[3]), 12),
        0x78 => (sqrt_bits(x & !SIGN), 12),
        0x79 => (reciprocal(sqrt_bits(x & !SIGN)), 18),
        0x7a => (reciprocal(x), 12),
        0x7c => {
            let square = mul(x, x);
            let mut power = mul(square, x);
            let mut result = plus(x, mul(power, 0xbe2aaaa4));
            for coefficient in [0x3c08873e, 0xb94fb21f, 0x362e9c14] {
                power = mul(power, square);
                result = plus(result, mul(power, coefficient));
            }
            (result, 29)
        }
        0x7d => (atan_reduced(ratio(minus(x, ONE), plus(x, ONE))), 54),
        0x7e => {
            const C: [u32; 6] = [
                0x3e7fffa8, 0x3d0007f4, 0x3b29d3ff, 0x3933e553, 0x36b63510, 0x353961ac,
            ];
            let mut result = mul(x, C[0]);
            let mut power = x;
            for (i, c) in C.iter().enumerate().skip(1) {
                power = mul(power, x);
                if i == 5 {
                    result = plus(result, ONE);
                }
                result = plus(result, mul(power, *c));
            }
            result = mul(result, result);
            result = mul(result, result);
            (reciprocal(result), 44)
        }
        _ => return None,
    })
}
