//! EE COP1 integer model. Register transfers preserve the original bits;
//! exponent 255 is finite, and denormal operands are signed zeros.
//!
//! ADD/SUB truncate during alignment. MUL evaluates the low columns of the
//! asymmetric Booth/carry-save array. DIV and SQRT run 24 signed-digit SRT
//! iterations, without a host rounding step; RSQRT is SQRT32 followed by DIV.
//! Underflowing add/sub results retain normalized fraction bits with exponent
//! zero; multiply/divide results flush. No host floating-point arithmetic is
//! used. Selected hardware vectors and larger local differential samples
//! validate this model; they do not establish correctness for all bit patterns.
//!
//! Behaviour sources, used as references rather than incorporated code:
//! https://github.com/unknownbrackets/ps2autotests/tree/master/tests/cpu/ee_fpu
//! https://github.com/PCSX2/pcsx2/blob/master/pcsx2/FPU.cpp
//! https://github.com/PCSX2/pcsx2/blob/master/pcsx2/x86/iFPU.cpp
//! https://github.com/ARMSX2/ARMSX2/blob/master/pcsx2/FPU.cpp
//! https://www.acsel-lab.com/arithmetic/arith12/papers/ARITH12_Prabhu.pdf
//! https://psi-rockin.github.io/ps2tek/index.html#eecop1floatingpointformat

use std::fmt;

const SIGN: u32 = 0x8000_0000;
const EXP: u32 = 0x7f80_0000;
const FRAC: u32 = 0x007f_ffff;
const MAX: u32 = 0x7fff_ffff;
const FIXED_CONTROL: u32 = 0x0100_0001;
const WRITABLE_CONTROL: u32 = 0x0083_c078;
pub const CONDITION: u32 = 1 << 23;
pub const INVALID: u32 = 1 << 17;
pub const DIVIDE_BY_ZERO: u32 = 1 << 16;
pub const OVERFLOW: u32 = 1 << 15;
pub const UNDERFLOW: u32 = 1 << 14;
pub const STICKY_INVALID: u32 = 1 << 6;
pub const STICKY_DIVIDE_BY_ZERO: u32 = 1 << 5;
pub const STICKY_OVERFLOW: u32 = 1 << 4;
pub const STICKY_UNDERFLOW: u32 = 1 << 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpuError {
    UnsupportedInstruction { instruction: u32 },
}

impl fmt::Display for FpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::UnsupportedInstruction { instruction } = self;
        write!(f, "unsupported EE COP1 instruction {instruction:#010x}")
    }
}

impl std::error::Error for FpuError {}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fpu {
    pub r: [u32; 32],
    pub acc: u32,
    control: u32,
}

impl Default for Fpu {
    fn default() -> Self {
        Self {
            r: [0; 32],
            acc: 0,
            control: FIXED_CONTROL,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ResultBits {
    pub(crate) bits: u32,
    pub(crate) overflow: bool,
    pub(crate) underflow: bool,
}

impl ResultBits {
    pub(crate) fn plain(bits: u32) -> Self {
        Self {
            bits,
            overflow: false,
            underflow: false,
        }
    }
}

fn flush(bits: u32) -> u32 {
    if bits & EXP == 0 { bits & SIGN } else { bits }
}

/// Pack an integer significand with its leading bit at `binary_point` and
/// a biased EE exponent. This path has no host floating-point rounding.
pub(crate) fn pack(sign: u32, significand: u32, exponent: i32, binary_point: u32) -> u32 {
    if significand == 0 {
        return sign;
    }
    let shift = significand.leading_zeros();
    let exponent = exponent + 31 - binary_point as i32 - shift as i32;
    if exponent > 255 {
        return sign | MAX;
    }
    if exponent <= 0 {
        return sign;
    }
    sign | ((exponent as u32) << 23) | ((significand << shift >> 8) & FRAC)
}

#[inline]
pub(crate) fn add(a: u32, b: u32) -> ResultBits {
    // The highest possible sum of two 24-bit values with a guard bit
    // fits in 26 bits. Align only the smaller operand and keep the sign
    // of the larger one unless the magnitudes cancel exactly.
    let (a, b) = if a & !SIGN >= b & !SIGN {
        (a, b)
    } else {
        (b, a)
    };
    let ea = (a & EXP) >> 23;
    let eb = (b & EXP) >> 23;
    if eb == 0 {
        return ResultBits::plain(if ea == 0 { a & b & SIGN } else { a });
    }
    let ma = ((a & FRAC) | (1 << 23)) << 1;
    let mb = (((b & FRAC) | (1 << 23)) << 1) >> (ea - eb).min(25);
    let sum = if (a ^ b) & SIGN == 0 {
        ma + mb
    } else {
        ma - mb
    };
    if sum == 0 {
        return ResultBits::plain(0);
    }
    let shift = sum.leading_zeros();
    let exponent = ea as i32 + 7 - shift as i32;
    let fraction = (sum << shift >> 8) & FRAC;
    let sign = a & SIGN;
    ResultBits {
        bits: sign
            | if exponent > 255 {
                MAX
            } else {
                ((exponent.max(0) as u32) << 23) | fraction
            },
        overflow: exponent > 255,
        underflow: exponent <= 0,
    }
}

#[inline]
pub(crate) fn multiply(a: u32, b: u32) -> ResultBits {
    let sign = (a ^ b) & SIGN;
    if a & EXP == 0 || b & EXP == 0 {
        return ResultBits::plain(sign);
    }
    let (ma, mb) = ((a & FRAC) | (1 << 23), (b & FRAC) | (1 << 23));
    let product = u64::from(ma) * u64::from(mb);
    // The product has exactly 47 or 48 significant bits.
    let high = (product >> 47) as u32;
    let exponent = ((a & EXP) >> 23) + ((b & EXP) >> 23) + high;
    let width = 23 + high;
    if !(128..=382).contains(&exponent) {
        return ResultBits {
            bits: sign | if exponent > 382 { MAX } else { 0 },
            overflow: exponent > 382,
            underflow: exponent < 128,
        };
    }
    // Add the implicit leading bit back into the biased exponent.
    let bits = ((exponent - 128) << 23) + (product >> width) as u32;
    // Column 15 can borrow at most one unit from the retained word,
    // including across an exponent boundary. The minimum normal result
    // is exempt. All eight Booth digits vanish when mb has 16 low zeros.
    let mut result = sign | bits;
    if product as u32 & ((1 << width) - 1) < 1 << 15 && mb & 0xffff != 0 && bits != 0x0080_0000 {
        result -= truncated_product_column(ma, mb, product) >> 15;
    }
    ResultBits::plain(result)
}

/// A full-adder bank: carry outputs retain their next-column weights.
fn compress(words: [u32; 3]) -> [u32; 2] {
    let [x, y, z] = words;
    [x ^ y ^ z, ((x & y) | (x & z) | (y & z)) << 1]
}

/// Reconstruct just the multiplier columns that can influence column 15.
/// Radix-4 Booth digits recode the SECOND operand. Negative partials are
/// one's-complement words; corrections for digits 0..4 are physically absent.
/// The wiring below records the surviving column routes, rather than replacing
/// them with a numerical rounding predicate over either operand.
#[inline(never)]
fn truncated_product_column(a: u32, b: u32, exact: u64) -> u32 {
    let mut partials = [0u32; 8];
    let mut correction = [0u32; 8];
    for index in 0..8 {
        let weight = index * 2;
        let window = ((b << 1) >> weight) & 7;
        const DIGITS: [i32; 8] = [0, 1, 1, 2, -2, -1, -1, 0];
        let digit = DIGITS[window as usize];
        correction[index] = u32::from(digit < 0) << weight;
        partials[index] = (a.wrapping_mul(digit as u32) << weight).wrapping_sub(correction[index]);
    }
    let low = compress([partials[1], partials[2], partials[3]]);
    let high = compress([
        partials[4] & (u32::MAX << 11),
        partials[5] & (u32::MAX << 12),
        partials[6],
    ]);
    let first = compress([partials[0], low[0], low[1]]);
    let second = compress([
        partials[7] | ((partials[5] & (1 << 10)) + correction[5]),
        high[0],
        high[1] | correction[6] | (partials[5] & (1 << 11)),
    ]);
    let merge = compress([first[1], second[0], second[1]]);
    let last = compress([first[0], merge[0], merge[1]]);
    let observed = (last[0] & (u32::MAX << 15))
        .wrapping_add(last[1].wrapping_add(correction[7]) & (u32::MAX << 15));
    (observed ^ exact as u32) & (1 << 15)
}

/// Redundant partial remainder. State and selection use different carry-save
/// decompositions when the current signed digit is zero.
struct Remainder {
    sum: u32,
    carry: u32,
}

/// Keep the signed estimate until use. Each stage can select its two
/// nonzero candidates independently, without a branch on a ternary digit.
#[derive(Clone, Copy)]
struct Selector(i32);

impl Selector {
    const ZERO_START: i32 = -(1 << 24);
    const POSITIVE_START: i32 = 1 << 23;
    const INITIAL: Self = Self(Self::POSITIVE_START);

    fn digit(self) -> i32 {
        i32::from(self.0 >= Self::POSITIVE_START) - i32::from(self.0 < Self::ZERO_START)
    }

    fn select(self, positive: u32, negative: u32) -> u32 {
        let p = if self.0 >= Self::POSITIVE_START {
            positive
        } else {
            0
        };
        let n = if self.0 < Self::ZERO_START {
            negative
        } else {
            0
        };
        p | n
    }
}

impl Remainder {
    fn estimate(&self) -> i32 {
        // The selector propagates carries only above bit 23, then restores
        // the low sum bits with OR. A full sum would select different digits.
        ((self.sum & 0xff00_0000).wrapping_add(self.carry) | (self.sum & 0x00ff_ffff)) as i32
    }

    fn advance(&mut self, selector: Selector, term: u32) -> Selector {
        // The previous left shift left bit zero free for the correction
        // to the positive digit's one's-complement term.
        let before = Remainder {
            sum: self.sum,
            carry: self.carry | u32::from(selector.0 >= Selector::POSITIVE_START),
        };
        let [sum, carry] = compress([before.sum, before.carry, term]);
        let after = Remainder { sum, carry };
        let estimate = if (Selector::ZERO_START..Selector::POSITIVE_START).contains(&selector.0) {
            before.estimate()
        } else {
            after.estimate()
        };
        self.sum = sum << 1;
        self.carry = carry << 1;
        Selector(estimate)
    }
}

pub(crate) fn divide_bits(a: u32, b: u32) -> u32 {
    let sign = (a ^ b) & SIGN;
    if a & EXP == 0 {
        return sign;
    }
    let divisor = ((b & FRAC) | (1 << 23)) << 2;
    let mut rem = Remainder {
        sum: ((a & FRAC) | (1 << 23)) << 2,
        carry: 0,
    };
    let mut selector = Selector::INITIAL;
    // The leading +1 and 24 signed digits bound the quotient to 1..2^25.
    let mut quotient = 0i32;
    for _ in 0..24 {
        quotient = quotient * 2 + selector.digit();
        let term = selector.select(!divisor, divisor);
        selector = rem.advance(selector, term);
    }
    quotient = quotient * 2 + selector.digit();
    let exponent = ((a & EXP) >> 23) as i32 - ((b & EXP) >> 23) as i32 + 127;
    pack(sign, quotient as u32, exponent, 24)
}

pub(crate) fn sqrt_bits(bits: u32) -> u32 {
    let exponent = (bits & EXP) >> 23;
    if exponent == 0 {
        return 0;
    }
    let significand = (bits & FRAC) | (1 << 23);
    let mut rem = Remainder {
        sum: significand << if exponent & 1 != 0 { 1 } else { 2 },
        carry: 0,
    };
    let mut root = 0u32;
    let mut selector = Selector::INITIAL;
    let mut weight = 1u32 << 24;
    for _ in 0..24 {
        // Each candidate uses the half-step for the trial remainder and
        // the full step for the root. A zero digit selects zero for both.
        let term = selector.select(!root.wrapping_add(weight), root.wrapping_sub(weight));
        root = root.wrapping_add(selector.select(weight << 1, (weight << 1).wrapping_neg()));
        selector = rem.advance(selector, term);
        weight >>= 1;
    }
    root = root.wrapping_add((selector.digit() * 2) as u32);
    (((exponent + 127) >> 1) << 23) | ((root >> 2) & FRAC)
}

fn ordered(bits: u32) -> u32 {
    if bits & SIGN == 0 { bits | SIGN } else { !bits }
}

pub(crate) fn to_integer(bits: u32) -> u32 {
    let exponent = ((bits & EXP) >> 23) as i32;
    if exponent < 127 {
        return 0;
    }
    if exponent > 157 {
        return if bits & SIGN == 0 {
            i32::MAX as u32
        } else {
            i32::MIN as u32
        };
    }
    let significand = (bits & FRAC) | (1 << 23);
    let shift = exponent - 150;
    let magnitude = if shift >= 0 {
        significand << shift
    } else {
        significand >> -shift
    };
    if bits & SIGN == 0 {
        magnitude
    } else {
        magnitude.wrapping_neg()
    }
}

impl Fpu {
    pub fn read_control(&self, index: u32) -> Option<u32> {
        match index {
            0..=15 => Some(0x2e30), // Revision observed by ps2autotests.
            16..=31 => Some(self.control),
            _ => None,
        }
    }

    /// FCR31 has fixed rounding/flush bits and no exception enables. Writes to
    /// other architectural control indices are ignored; out-of-range is false.
    pub fn write_control(&mut self, index: u32, value: u32) -> bool {
        if index > 31 {
            return false;
        }
        if index == 31 {
            self.control = (value & WRITABLE_CONTROL) | FIXED_CONTROL;
        }
        true
    }

    pub fn set_acc(&mut self, bits: u32) {
        self.acc = bits;
    }

    pub fn condition(&self) -> bool {
        self.control & CONDITION != 0
    }

    fn arithmetic_flags(&mut self, result: ResultBits) {
        self.control &= !(OVERFLOW | UNDERFLOW);
        if result.overflow {
            self.control |= OVERFLOW | STICKY_OVERFLOW;
        }
        if result.underflow {
            self.control |= UNDERFLOW | STICKY_UNDERFLOW;
        }
    }

    fn accumulate(&mut self, a: u32, b: u32, subtract: bool) -> ResultBits {
        let product = multiply(a, b);
        if product.underflow {
            self.control |= STICKY_UNDERFLOW;
        }
        let signed = product.bits ^ if subtract { SIGN } else { 0 };
        if product.overflow {
            ResultBits {
                bits: signed,
                ..product
            }
        } else {
            add(self.acc, signed)
        }
    }

    fn division(&mut self, a: u32, b: u32) -> u32 {
        self.control &= !(INVALID | DIVIDE_BY_ZERO);
        if b & EXP == 0 {
            if a & EXP == 0 {
                self.control |= INVALID | STICKY_INVALID;
            } else {
                self.control |= DIVIDE_BY_ZERO | STICKY_DIVIDE_BY_ZERO;
            }
            ((a ^ b) & SIGN) | MAX
        } else {
            divide_bits(a, b)
        }
    }

    fn square_root(&mut self, a: u32, b: u32, reciprocal: bool) -> u32 {
        self.control &= !(INVALID | DIVIDE_BY_ZERO);
        if b & EXP == 0 {
            if !reciprocal {
                return 0;
            }
            if a & EXP == 0 {
                self.control |= INVALID | STICKY_INVALID;
            } else {
                self.control |= DIVIDE_BY_ZERO | STICKY_DIVIDE_BY_ZERO;
            }
            return (a & SIGN) | MAX;
        }
        if b & SIGN != 0 {
            self.control |= INVALID | STICKY_INVALID;
        }
        let root = sqrt_bits(b);
        if reciprocal {
            divide_bits(a, root)
        } else {
            root
        }
    }

    /// Execute only COP1 S/W arithmetic, conversions and comparisons. Unknown
    /// formats/functions leave every register, ACC and control bit unchanged.
    pub fn execute(&mut self, instruction: u32) -> Result<(), FpuError> {
        let fmt = (instruction >> 21) & 31;
        let function = instruction & 63;
        let supported = instruction >> 26 == 17
            && ((fmt == 20 && function == 32)
                || (fmt == 16
                    && matches!(function, 0..=7 | 22 | 24..=26 | 28..=31 | 36 | 40 | 41 | 48 | 50 | 52 | 54)));
        if !supported {
            return Err(FpuError::UnsupportedInstruction { instruction });
        }
        let fs = ((instruction >> 11) & 31) as usize;
        let ft = ((instruction >> 16) & 31) as usize;
        let fd = ((instruction >> 6) & 31) as usize;
        let (a, b) = (self.r[fs], self.r[ft]);
        if fmt == 20 {
            self.r[fd] = pack(a & SIGN, (a as i32).unsigned_abs(), 150, 23);
            return Ok(());
        }
        if matches!(function, 48 | 50 | 52 | 54) {
            let (a, b) = (flush(a), flush(b));
            let equal = a == b || (a & !SIGN == 0 && b & !SIGN == 0);
            let less = !equal && ordered(a) < ordered(b);
            let condition = match function {
                48 => false,
                50 => equal,
                52 => less,
                _ => equal || less,
            };
            self.control = (self.control & !CONDITION) | if condition { CONDITION } else { 0 };
            return Ok(());
        }
        if matches!(function, 0..=2 | 24..=26 | 28..=31) {
            let result = match function {
                0 | 24 => add(a, b),
                1 | 25 => add(a, b ^ SIGN),
                2 | 26 => multiply(a, b),
                _ => self.accumulate(a, b, function & 1 != 0),
            };
            self.arithmetic_flags(result);
            if matches!(function, 24..=26 | 30 | 31) {
                self.acc = result.bits;
            } else {
                self.r[fd] = result.bits;
            }
            return Ok(());
        }
        let bits = match function {
            3 => self.division(a, b),
            4 | 22 => self.square_root(a, b, function == 22),
            5 | 7 | 40 | 41 => {
                self.control &= !(OVERFLOW | UNDERFLOW);
                match function {
                    5 => a & !SIGN,
                    7 => a ^ SIGN,
                    40 => {
                        if ordered(a) >= ordered(b) {
                            a
                        } else {
                            b
                        }
                    }
                    _ => {
                        if ordered(a) <= ordered(b) {
                            a
                        } else {
                            b
                        }
                    }
                }
            }
            6 => a,
            36 => to_integer(a),
            _ => unreachable!(),
        };
        self.r[fd] = bits;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Selector;

    #[test]
    fn srt_selector_has_asymmetric_zero_boundaries() {
        for (estimate, digit, term) in [
            (i32::MIN, -1, 0xabcd),
            (-(1 << 24) - 1, -1, 0xabcd),
            (-(1 << 24), 0, 0),
            ((1 << 23) - 1, 0, 0),
            (1 << 23, 1, 0x1234),
            (i32::MAX, 1, 0x1234),
        ] {
            let selector = Selector(estimate);
            assert_eq!(selector.digit(), digit);
            assert_eq!(selector.select(0x1234, 0xabcd), term);
        }
    }
}
