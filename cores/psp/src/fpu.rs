//! Allegrex's scalar COP1. Registers retain raw bits across transfers/moves.
//! Arithmetic rounds binary significands explicitly, so guest rounding modes
//! do not depend on the host FPU or change the calling application's state.
//!
//! References: <https://pspdev.github.io/pspsdk/pspfpu_8h.html>,
//! <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/fpu/roundmode.expected>,
//! <https://github.com/hrydgard/ppsspp/blob/master/Core/MIPS/Interpreter.cpp>.

use std::fmt;

pub const FCR0: u32 = 0x0000_3351;
pub const CONDITION: u32 = 1 << 23;
pub const FLUSH: u32 = 1 << 24;
const WRITABLE: u32 = 0x0181_ffff;
const INEXACT: u8 = 1;
const UNDERFLOW: u8 = 2;
const OVERFLOW: u8 = 4;
const DIVIDE_ZERO: u8 = 8;
const INVALID: u8 = 16;
const SIGN: u32 = 0x8000_0000;
const INFINITY: u32 = 0x7f80_0000;
const QUIET_NAN: u32 = 0x7fc0_0000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FpuError {
    UnsupportedInstruction {
        instruction: u32,
    },
    UnsupportedControl {
        register: u8,
    },
    /// IEEE exception bits in SDK order: I/U/O/Z/V. FCR31 Cause is updated,
    /// but a trapped instruction does not overwrite its destination.
    Exception {
        cause: u8,
    },
}

impl fmt::Display for FpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedInstruction { instruction } => {
                write!(f, "unsupported COP1 instruction {instruction:#010x}")
            }
            Self::UnsupportedControl { register } => {
                write!(f, "unsupported COP1 control register {register}")
            }
            Self::Exception { cause } => write!(f, "COP1 floating-point exception {cause:#04x}"),
        }
    }
}

impl std::error::Error for FpuError {}

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Fpu {
    pub r: [u32; 32],
    pub fcr31: u32,
}

impl Fpu {
    pub fn condition(&self) -> bool {
        self.fcr31 & CONDITION != 0
    }

    pub fn read_control(&self, register: u8) -> Result<u32, FpuError> {
        match register {
            0 => Ok(FCR0),
            31 => Ok(self.fcr31 & WRITABLE),
            _ => Err(FpuError::UnsupportedControl { register }),
        }
    }

    pub fn write_control(&mut self, register: u8, value: u32) -> Result<(), FpuError> {
        match register {
            0 => Ok(()), // The implementation/revision register is read-only.
            31 => {
                self.fcr31 = value & WRITABLE;
                Ok(())
            }
            _ => Err(FpuError::UnsupportedControl { register }),
        }
    }

    fn operand(&self, bits: u32) -> u32 {
        if self.fcr31 & FLUSH != 0 && bits & !SIGN < 0x0080_0000 {
            bits & SIGN
        } else {
            bits
        }
    }

    fn finish(&mut self, flags: u8) -> Result<(), FpuError> {
        self.fcr31 = (self.fcr31 & !(0x1f << 12)) | (u32::from(flags) << 12);
        if flags & ((self.fcr31 >> 7) as u8 & 31) != 0 {
            return Err(FpuError::Exception { cause: flags });
        }
        self.fcr31 |= u32::from(flags) << 2;
        Ok(())
    }

    /// Executes scalar arithmetic/conversion/comparison. Transfers and BC1
    /// are decoded by the CPU because they involve GPRs and delay slots.
    pub fn execute(&mut self, instruction: u32) -> Result<(), FpuError> {
        let format = (instruction >> 21) & 31;
        let fs = ((instruction >> 11) & 31) as usize;
        let ft = ((instruction >> 16) & 31) as usize;
        let fd = ((instruction >> 6) & 31) as usize;
        let operation = instruction & 63;
        let unsupported = FpuError::UnsupportedInstruction { instruction };
        if instruction >> 26 != 17 {
            return Err(unsupported);
        }
        if format == 20 && operation == 32 {
            let integer = self.r[fs] as i32;
            let (result, flags) =
                self.round(integer < 0, u128::from(integer.unsigned_abs()), 0, false);
            self.finish(flags)?;
            self.r[fd] = result;
            return Ok(());
        }
        if format != 16 {
            return Err(unsupported);
        }
        let original_a = self.r[fs];
        let original_b = self.r[ft];
        let a = self.operand(original_a);
        let b = self.operand(original_b);
        if (48..=63).contains(&operation) {
            let unordered = is_nan(a) || is_nan(b);
            let af = f32::from_bits(a);
            let bf = f32::from_bits(b);
            let condition = operation & 1 != 0 && unordered
                || operation & 2 != 0 && !unordered && af == bf
                || operation & 4 != 0 && !unordered && af < bf;
            let invalid = unordered && (operation & 8 != 0 || signaling_nan(a) || signaling_nan(b));
            self.finish(if invalid { INVALID } else { 0 })?;
            self.fcr31 = (self.fcr31 & !CONDITION) | if condition { CONDITION } else { 0 };
            return Ok(());
        }
        let (result, flags) = match operation {
            0 => self.add(a, b),
            1 => propagate_nan(a, b).unwrap_or_else(|| self.add(a, b ^ SIGN)),
            2 => self.multiply(a, b),
            3 => self.divide(a, b),
            4 => self.sqrt(a),
            5 => (original_a & !SIGN, 0),
            6 => (original_a, 0),
            7 => (original_a ^ SIGN, 0),
            12..=15 | 36 => {
                let mode = match operation {
                    12 => 0,
                    13 => 1,
                    14 => 2,
                    15 => 3,
                    _ => self.fcr31 & 3,
                };
                float_to_integer(a, mode)
            }
            _ => return Err(unsupported),
        };
        self.finish(flags)?;
        self.r[fd] = result;
        Ok(())
    }

    /// Round mantissa * 2^exponent (plus a positive sub-unit remainder if
    /// sticky is set) to binary32. All callers retain enough guard bits for
    /// nearest-even and all three directed rounding modes.
    fn round(&self, negative: bool, mantissa: u128, exponent: i32, sticky: bool) -> (u32, u8) {
        let sign = if negative { SIGN } else { 0 };
        if mantissa == 0 {
            return (sign, 0);
        }
        let highest = 127 - mantissa.leading_zeros() as i32;
        let mut unit_exponent = (exponent + highest - 23).max(-149);
        let cut = unit_exponent - exponent;
        let (mut significand, discarded, halfway) = if cut > 0 {
            if cut >= 128 {
                (0, mantissa != 0 || sticky, -1)
            } else {
                let remainder = mantissa & ((1_u128 << cut) - 1);
                let half = 1_u128 << (cut - 1);
                let comparison = if remainder < half {
                    -1
                } else if remainder > half || sticky {
                    1
                } else {
                    0
                };
                (mantissa >> cut, remainder != 0 || sticky, comparison)
            }
        } else {
            (mantissa << -cut, sticky, -1)
        };
        let increment = match self.fcr31 & 3 {
            0 => halfway > 0 || halfway == 0 && significand & 1 != 0,
            1 => false,
            2 => !negative && discarded,
            _ => negative && discarded,
        };
        if increment {
            significand += 1;
        }
        if significand >= 1 << 24 {
            significand >>= 1;
            unit_exponent += 1;
        }
        if unit_exponent + 23 > 127 {
            let infinity = match self.fcr31 & 3 {
                0 => true,
                1 => false,
                2 => !negative,
                _ => negative,
            };
            return (
                sign | if infinity { INFINITY } else { 0x7f7f_ffff },
                OVERFLOW | INEXACT,
            );
        }
        let tiny = unit_exponent == -149 && significand < 1 << 23;
        let mut flags = if discarded { INEXACT } else { 0 };
        if tiny && discarded {
            flags |= UNDERFLOW;
        }
        if tiny && significand != 0 && self.fcr31 & FLUSH != 0 {
            return (sign, flags | UNDERFLOW | INEXACT);
        }
        let bits = if tiny {
            significand as u32
        } else {
            (((unit_exponent + 150) as u32) << 23) | (significand as u32 & 0x007f_ffff)
        };
        (sign | bits, flags)
    }

    fn add(&self, a: u32, b: u32) -> (u32, u8) {
        if let Some(nan) = propagate_nan(a, b) {
            return nan;
        }
        if is_infinite(a) || is_infinite(b) {
            return if is_infinite(a) && is_infinite(b) && (a ^ b) & SIGN != 0 {
                (QUIET_NAN, INVALID)
            } else {
                (if is_infinite(a) { a } else { b }, 0)
            };
        }
        let (am, ae) = finite(a);
        let (bm, be) = finite(b);
        if am == 0 && bm == 0 {
            let negative = a & b & SIGN != 0 || (a ^ b) & SIGN != 0 && self.fcr31 & 3 == 3;
            return (if negative { SIGN } else { 0 }, 0);
        }
        let (large, le, ls, small, se, ss) = if ae >= be {
            (am, ae, a & SIGN != 0, bm, be, b & SIGN != 0)
        } else {
            (bm, be, b & SIGN != 0, am, ae, a & SIGN != 0)
        };
        let difference = le - se;
        let (large, small, exponent) = if difference <= 100 {
            (u128::from(large) << difference, u128::from(small), se)
        } else {
            (u128::from(large) << 3, u128::from(small != 0), le - 3)
        };
        if ls == ss {
            self.round(ls, large + small, exponent, false)
        } else if large == small {
            (if self.fcr31 & 3 == 3 { SIGN } else { 0 }, 0)
        } else if large > small {
            self.round(ls, large - small, exponent, false)
        } else {
            self.round(ss, small - large, exponent, false)
        }
    }

    fn multiply(&self, a: u32, b: u32) -> (u32, u8) {
        if let Some(nan) = propagate_nan(a, b) {
            return nan;
        }
        let negative = (a ^ b) & SIGN != 0;
        if is_infinite(a) || is_infinite(b) {
            return if a & !SIGN == 0 || b & !SIGN == 0 {
                (QUIET_NAN, INVALID)
            } else {
                ((if negative { SIGN } else { 0 }) | INFINITY, 0)
            };
        }
        let (am, ae) = finite(a);
        let (bm, be) = finite(b);
        self.round(negative, u128::from(am) * u128::from(bm), ae + be, false)
    }

    fn divide(&self, a: u32, b: u32) -> (u32, u8) {
        if let Some(nan) = propagate_nan(a, b) {
            return nan;
        }
        let sign = (a ^ b) & SIGN;
        if is_infinite(a) && is_infinite(b) || a & !SIGN == 0 && b & !SIGN == 0 {
            return (QUIET_NAN, INVALID);
        }
        if is_infinite(a) {
            return (sign | INFINITY, 0);
        }
        if is_infinite(b) {
            return (sign, 0);
        }
        if b & !SIGN == 0 {
            return (sign | INFINITY, DIVIDE_ZERO);
        }
        let (am, ae) = finite(a);
        let (bm, be) = finite(b);
        let numerator = u128::from(am) << 64;
        let denominator = u128::from(bm);
        self.round(
            sign != 0,
            numerator / denominator,
            ae - be - 64,
            numerator % denominator != 0,
        )
    }

    fn sqrt(&self, bits: u32) -> (u32, u8) {
        if let Some(nan) = propagate_nan(bits, bits) {
            return nan;
        }
        if bits & !SIGN == 0 {
            return (bits, 0);
        }
        if bits & SIGN != 0 {
            return (QUIET_NAN, INVALID);
        }
        if is_infinite(bits) {
            return (bits, 0);
        }
        let (mantissa, mut exponent) = finite(bits);
        let mut mantissa = u128::from(mantissa);
        if exponent & 1 != 0 {
            mantissa <<= 1;
            exponent -= 1;
        }
        let radicand = mantissa << 80;
        let root = radicand.isqrt();
        self.round(false, root, exponent / 2 - 40, root * root != radicand)
    }
}

fn is_nan(bits: u32) -> bool {
    bits & !SIGN > INFINITY
}
fn is_infinite(bits: u32) -> bool {
    bits & !SIGN == INFINITY
}
fn signaling_nan(bits: u32) -> bool {
    is_nan(bits) && bits & 0x0040_0000 == 0
}

fn propagate_nan(a: u32, b: u32) -> Option<(u32, u8)> {
    if !is_nan(a) && !is_nan(b) {
        return None;
    }
    Some((
        (if is_nan(a) { a } else { b }) | 0x0040_0000,
        if signaling_nan(a) || signaling_nan(b) {
            INVALID
        } else {
            0
        },
    ))
}

fn finite(bits: u32) -> (u32, i32) {
    let exponent = ((bits >> 23) & 255) as i32;
    if exponent == 0 {
        (bits & 0x007f_ffff, -149)
    } else {
        ((bits & 0x007f_ffff) | 0x0080_0000, exponent - 150)
    }
}

fn float_to_integer(bits: u32, mode: u32) -> (u32, u8) {
    if is_nan(bits) {
        return (i32::MAX as u32, INVALID);
    }
    let negative = bits & SIGN != 0;
    let saturation = if negative {
        i32::MIN as u32
    } else {
        i32::MAX as u32
    };
    if is_infinite(bits) {
        return (saturation, INVALID);
    }
    let (mantissa, exponent) = finite(bits);
    if mantissa == 0 {
        return (0, 0);
    }
    let (mut integer, discarded, halfway) = if exponent >= 0 {
        if exponent >= 32 {
            return (saturation, INVALID);
        }
        (u64::from(mantissa) << exponent, false, -1)
    } else {
        let cut = -exponent;
        if cut >= 32 {
            (0, true, -1)
        } else {
            let remainder = mantissa & ((1 << cut) - 1);
            let half = 1 << (cut - 1);
            let comparison = if remainder < half {
                -1
            } else if remainder > half {
                1
            } else {
                0
            };
            (u64::from(mantissa >> cut), remainder != 0, comparison)
        }
    };
    let increment = match mode {
        0 => halfway > 0 || halfway == 0 && integer & 1 != 0,
        1 => false,
        2 => !negative && discarded,
        _ => negative && discarded,
    };
    if increment {
        integer += 1;
    }
    let limit = if negative { 0x8000_0000 } else { 0x7fff_ffff };
    if integer > limit {
        return (saturation, INVALID);
    }
    let value = if negative {
        0_u32.wrapping_sub(integer as u32)
    } else {
        integer as u32
    };
    (value, if discarded { INEXACT } else { 0 })
}
