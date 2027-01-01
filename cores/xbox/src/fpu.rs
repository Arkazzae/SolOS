//! Exact integer-based x87 extended precision.
//!
//! Loads preserve the 15-bit exponent and all bits of FILD i64. Add, subtract,
//! multiply, divide and square root form the exact result (or an exact
//! truncation with a sticky bit far below the rounding position) in u128 and
//! round it once at PC24/53/64; stores round once to their destination format
//! independently of PC. Remainders, scaling, integer rounding and compares are
//! exact. No host floating-point operation is used.
//! Stack/tag handling and instruction commit belong to the CPU. Unmasked
//! exceptions return an explicit error; wrapped trap results are not modeled.
//!
//! Reference: Intel SDM Vol. 1 §§4.8–4.9, 8.1.5, 8.5, Vol. 2 FLD/FILD/FMUL/FST.

pub const IE: u16 = 1;
pub const DE: u16 = 1 << 1;
pub const ZE: u16 = 1 << 2;
pub const OE: u16 = 1 << 3;
pub const UE: u16 = 1 << 4;
pub const PE: u16 = 1 << 5;
const INTEGER: u64 = 1 << 63;
const QUIET: u64 = 1 << 62;
const BIAS: i32 = 16383;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ext80 {
    pub sign_exponent: u16,
    pub significand: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    Single24,
    Double53,
    Extended64,
}

impl Precision {
    pub fn bits(self) -> u32 {
        match self {
            Self::Single24 => 24,
            Self::Double53 => 53,
            Self::Extended64 => 64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    NearestEven,
    Down,
    Up,
    Zero,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    pub precision: Precision,
    pub rounding: Rounding,
    pub exception_mask: u16,
}

impl Control {
    pub fn from_word(word: u16) -> Result<Self, FpuError> {
        let precision = match (word >> 8) & 3 {
            0 => Precision::Single24,
            2 => Precision::Double53,
            3 => Precision::Extended64,
            _ => return Err(FpuError::UnsupportedControlWord(word)),
        };
        let rounding = match (word >> 10) & 3 {
            0 => Rounding::NearestEven,
            1 => Rounding::Down,
            2 => Rounding::Up,
            _ => Rounding::Zero,
        };
        Ok(Self {
            precision,
            rounding,
            exception_mask: word & 0x3f,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome<T> {
    pub value: T,
    pub exceptions: u16,
    /// True when rounding incremented the magnitude of the retained significand.
    /// This supplies the x87 C1 round-up indication to instruction commit.
    pub rounded_up: bool,
}

impl<T> Outcome<T> {
    fn exact(value: T) -> Self {
        Self {
            value,
            exceptions: 0,
            rounded_up: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpuError {
    UnsupportedControlWord(u16),
    /// Includes pseudo-denormals and unnormal/pseudo-NaN encodings. They are
    /// rejected explicitly rather than being interpreted as ordinary numbers.
    UnsupportedFormat(Ext80),
    /// The caller can merge these status bits and report #MF without committing
    /// a fabricated rounded/default value. Wrapped trap results are unsupported.
    UnmaskedException {
        exceptions: u16,
    },
}

impl std::fmt::Display for FpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedControlWord(word) => {
                write!(f, "unsupported x87 control word {word:#06x}")
            }
            Self::UnsupportedFormat(value) => write!(
                f,
                "unsupported ext80 encoding {:04x}:{:016x}",
                value.sign_exponent, value.significand
            ),
            Self::UnmaskedException { exceptions } => {
                write!(f, "unmasked x87 exception bits {exceptions:#04x}")
            }
        }
    }
}
impl std::error::Error for FpuError {}

#[derive(Clone, Copy)]
enum Class {
    Zero,
    Finite {
        exponent: i32,
        significand: u64,
        denormal: bool,
    },
    Infinity,
    Nan {
        signaling: bool,
    },
}

impl Ext80 {
    pub const ONE: Self = Self {
        sign_exponent: 0x3fff,
        significand: INTEGER,
    };
    pub const INDEFINITE: Self = Self {
        sign_exponent: 0xffff,
        significand: INTEGER | QUIET,
    };
    pub fn zero(negative: bool) -> Self {
        Self {
            sign_exponent: if negative { 0x8000 } else { 0 },
            significand: 0,
        }
    }
    pub fn infinity(negative: bool) -> Self {
        Self {
            sign_exponent: if negative { 0xffff } else { 0x7fff },
            significand: INTEGER,
        }
    }
    pub fn negative(self) -> bool {
        self.sign_exponent & 0x8000 != 0
    }
    pub fn from_i64(value: i64) -> Self {
        if value == 0 {
            return Self::zero(false);
        }
        let magnitude = value.unsigned_abs();
        let shift = magnitude.leading_zeros();
        let exponent = 63 - shift as i32;
        Self {
            sign_exponent: (if value < 0 { 0x8000 } else { 0 }) | (exponent + BIAS) as u16,
            significand: magnitude << shift,
        }
    }
    pub fn from_f32_bits(bits: u32) -> Outcome<Self> {
        Self::from_binary(u64::from(bits), 23, 8, 127)
    }
    pub fn from_f64_bits(bits: u64) -> Outcome<Self> {
        Self::from_binary(bits, 52, 11, 1023)
    }
    fn from_binary(bits: u64, fraction_bits: u32, exponent_bits: u32, bias: i32) -> Outcome<Self> {
        let negative = bits >> (fraction_bits + exponent_bits) != 0;
        let sign = if negative { 0x8000 } else { 0 };
        let exponent_mask = (1u64 << exponent_bits) - 1;
        let exponent = (bits >> fraction_bits) & exponent_mask;
        let fraction = bits & ((1u64 << fraction_bits) - 1);
        if exponent == exponent_mask {
            if fraction == 0 {
                return Outcome::exact(Self::infinity(negative));
            }
            let signaling = fraction & (1 << (fraction_bits - 1)) == 0;
            return Outcome {
                value: Self {
                    sign_exponent: sign | 0x7fff,
                    significand: INTEGER | QUIET | (fraction << (63 - fraction_bits)),
                },
                exceptions: if signaling { IE } else { 0 },
                rounded_up: false,
            };
        }
        if exponent == 0 {
            if fraction == 0 {
                return Outcome::exact(Self::zero(negative));
            }
            let top = 63 - fraction.leading_zeros();
            let unbiased = 1 - bias - fraction_bits as i32 + top as i32;
            return Outcome {
                value: Self {
                    sign_exponent: sign | (unbiased + BIAS) as u16,
                    significand: fraction << (63 - top),
                },
                exceptions: DE,
                rounded_up: false,
            };
        }
        Outcome::exact(Self {
            sign_exponent: sign | (exponent as i32 - bias + BIAS) as u16,
            significand: ((1 << fraction_bits) | fraction) << (63 - fraction_bits),
        })
    }
    fn classify(self) -> Result<Class, FpuError> {
        let exponent = self.sign_exponent & 0x7fff;
        if exponent == 0 {
            if self.significand == 0 {
                return Ok(Class::Zero);
            }
            if self.significand & INTEGER != 0 {
                return Err(FpuError::UnsupportedFormat(self));
            }
            let shift = self.significand.leading_zeros();
            return Ok(Class::Finite {
                exponent: 1 - BIAS - shift as i32,
                significand: self.significand << shift,
                denormal: true,
            });
        }
        if self.significand & INTEGER == 0 {
            return Err(FpuError::UnsupportedFormat(self));
        }
        if exponent == 0x7fff {
            if self.significand == INTEGER {
                return Ok(Class::Infinity);
            }
            return Ok(Class::Nan {
                signaling: self.significand & QUIET == 0,
            });
        }
        Ok(Class::Finite {
            exponent: i32::from(exponent) - BIAS,
            significand: self.significand,
            denormal: false,
        })
    }
    /// x87 NaN propagation for two operands (Intel SDM vol. 1, table 4-7):
    /// a QNaN beats an SNaN, two of a kind give the larger significand.
    fn nan_pair(self, rhs: Self, a: Class, b: Class) -> Option<Outcome<Self>> {
        if !matches!(a, Class::Nan { .. }) && !matches!(b, Class::Nan { .. }) {
            return None;
        }
        let signaling = matches!(a, Class::Nan { signaling: true })
            || matches!(b, Class::Nan { signaling: true });
        let selected = match (a, b) {
            (Class::Nan { signaling: false }, Class::Nan { signaling: true }) => self,
            (Class::Nan { signaling: true }, Class::Nan { signaling: false }) => rhs,
            (Class::Nan { .. }, Class::Nan { .. }) => {
                if self.significand > rhs.significand
                    || (self.significand == rhs.significand
                        && self.sign_exponent < rhs.sign_exponent)
                {
                    self
                } else {
                    rhs
                }
            }
            (Class::Nan { .. }, _) => self,
            _ => rhs,
        };
        Some(Outcome {
            value: Self {
                significand: selected.significand | QUIET,
                ..selected
            },
            exceptions: if signaling { IE } else { 0 },
            rounded_up: false,
        })
    }

    fn invalid(control: Control) -> Result<Outcome<Self>, FpuError> {
        finish(
            Outcome {
                value: Self::INDEFINITE,
                exceptions: IE,
                rounded_up: false,
            },
            control,
            false,
        )
    }

    /// DE for denormal operands, reported before the operation computes.
    fn denormal_check(classes: &[Class], control: Control) -> Result<u16, FpuError> {
        let denormal = classes
            .iter()
            .any(|class| matches!(class, Class::Finite { denormal: true, .. }));
        let flags = if denormal { DE } else { 0 };
        if flags & !control.exception_mask != 0 {
            return Err(FpuError::UnmaskedException { exceptions: flags });
        }
        Ok(flags)
    }

    /// Rounds the exact value magnitude * 2^power at the precision control.
    fn rounded(
        negative: bool,
        magnitude: u128,
        power: i32,
        control: Control,
        flags: u16,
    ) -> Result<Outcome<Self>, FpuError> {
        let rounded = round_binary(
            negative,
            magnitude,
            power,
            control.precision.bits(),
            -16382,
            16383,
            control,
        );
        let value = if rounded.infinity {
            Self::infinity(negative)
        } else {
            Self {
                sign_exponent: (if negative { 0x8000 } else { 0 })
                    | if rounded.normal {
                        (rounded.exponent + BIAS) as u16
                    } else {
                        0
                    },
                significand: rounded.integer << (64 - control.precision.bits()),
            }
        };
        finish(
            Outcome {
                value,
                exceptions: flags | rounded.exceptions,
                rounded_up: rounded.rounded_up,
            },
            control,
            false,
        )
    }

    pub fn mul(self, rhs: Self, control: Control) -> Result<Outcome<Self>, FpuError> {
        let (a, b) = (self.classify()?, rhs.classify()?);
        if let Some(nan) = self.nan_pair(rhs, a, b) {
            return finish(nan, control, false);
        }
        if matches!(
            (a, b),
            (Class::Zero, Class::Infinity) | (Class::Infinity, Class::Zero)
        ) {
            return finish(
                Outcome {
                    value: Self::INDEFINITE,
                    exceptions: IE,
                    rounded_up: false,
                },
                control,
                false,
            );
        }
        let negative = self.negative() ^ rhs.negative();
        let denormal = matches!(a, Class::Finite { denormal: true, .. })
            || matches!(b, Class::Finite { denormal: true, .. });
        let flags = if denormal { DE } else { 0 };
        if flags & !control.exception_mask != 0 {
            return Err(FpuError::UnmaskedException { exceptions: flags });
        }
        if matches!(a, Class::Infinity) || matches!(b, Class::Infinity) {
            return finish(
                Outcome {
                    value: Self::infinity(negative),
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            );
        }
        if matches!(a, Class::Zero) || matches!(b, Class::Zero) {
            return finish(
                Outcome {
                    value: Self::zero(negative),
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            );
        }
        let (
            Class::Finite {
                exponent: ea,
                significand: sa,
                ..
            },
            Class::Finite {
                exponent: eb,
                significand: sb,
                ..
            },
        ) = (a, b)
        else {
            unreachable!()
        };
        let rounded = round_binary(
            negative,
            u128::from(sa) * u128::from(sb),
            ea + eb - 126,
            control.precision.bits(),
            -16382,
            16383,
            control,
        );
        let value = if rounded.infinity {
            Self::infinity(negative)
        } else {
            Self {
                sign_exponent: (if negative { 0x8000 } else { 0 })
                    | if rounded.normal {
                        (rounded.exponent + BIAS) as u16
                    } else {
                        0
                    },
                significand: rounded.integer << (64 - control.precision.bits()),
            }
        };
        finish(
            Outcome {
                value,
                exceptions: flags | rounded.exceptions,
                rounded_up: rounded.rounded_up,
            },
            control,
            false,
        )
    }

    /// FADD/FSUB: `subtract` negates the right operand.
    pub fn add(
        self,
        rhs: Self,
        subtract: bool,
        control: Control,
    ) -> Result<Outcome<Self>, FpuError> {
        let (a, b) = (self.classify()?, rhs.classify()?);
        if let Some(nan) = self.nan_pair(rhs, a, b) {
            return finish(nan, control, false);
        }
        let negative_a = self.negative();
        let negative_b = rhs.negative() ^ subtract;
        if matches!((a, b), (Class::Infinity, Class::Infinity)) && negative_a != negative_b {
            return Self::invalid(control);
        }
        let flags = Self::denormal_check(&[a, b], control)?;
        let exact = |value| {
            finish(
                Outcome {
                    value,
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            )
        };
        match (a, b) {
            (Class::Infinity, _) => return exact(Self::infinity(negative_a)),
            (_, Class::Infinity) => return exact(Self::infinity(negative_b)),
            (Class::Zero, Class::Zero) => {
                let negative = if negative_a == negative_b {
                    negative_a
                } else {
                    control.rounding == Rounding::Down
                };
                return exact(Self::zero(negative));
            }
            _ => {}
        }
        let term = |class: Class| match class {
            Class::Finite {
                exponent,
                significand,
                ..
            } => Some((exponent, significand)),
            _ => None,
        };
        let (big, small, negative_big, negative_small) = match (term(a), term(b)) {
            (Some(x), None) => {
                return Self::rounded(negative_a, u128::from(x.1), x.0 - 63, control, flags);
            }
            (None, Some(y)) => {
                return Self::rounded(negative_b, u128::from(y.1), y.0 - 63, control, flags);
            }
            (Some(x), Some(y)) if x.0 >= y.0 => (x, y, negative_a, negative_b),
            (Some(x), Some(y)) => (y, x, negative_b, negative_a),
            _ => unreachable!(),
        };
        // The larger operand fills bits 126..63; the smaller is aligned below
        // it, its lost bits folded into a sticky bit 0, at least 61 bits under
        // any rounding position.
        let wide = u128::from(big.1) << 63;
        let distance = (big.0 - small.0) as u32;
        let aligned = if distance >= 127 {
            1
        } else {
            let full = u128::from(small.1) << 63;
            (full >> distance) | u128::from(full & ((1u128 << distance) - 1) != 0)
        };
        let (magnitude, negative) = if negative_big == negative_small {
            (wide + aligned, negative_big)
        } else if wide >= aligned {
            (wide - aligned, negative_big)
        } else {
            (aligned - wide, negative_small)
        };
        if magnitude == 0 {
            return exact(Self::zero(control.rounding == Rounding::Down));
        }
        Self::rounded(negative, magnitude, big.0 - 126, control, flags)
    }

    pub fn div(self, rhs: Self, control: Control) -> Result<Outcome<Self>, FpuError> {
        let (a, b) = (self.classify()?, rhs.classify()?);
        if let Some(nan) = self.nan_pair(rhs, a, b) {
            return finish(nan, control, false);
        }
        if matches!(
            (a, b),
            (Class::Zero, Class::Zero) | (Class::Infinity, Class::Infinity)
        ) {
            return Self::invalid(control);
        }
        let flags = Self::denormal_check(&[a, b], control)?;
        let negative = self.negative() ^ rhs.negative();
        let exact = |value, exceptions| {
            finish(
                Outcome {
                    value,
                    exceptions,
                    rounded_up: false,
                },
                control,
                false,
            )
        };
        match (a, b) {
            (Class::Infinity, _) => return exact(Self::infinity(negative), flags),
            (_, Class::Infinity) | (Class::Zero, _) => return exact(Self::zero(negative), flags),
            (_, Class::Zero) => return exact(Self::infinity(negative), flags | ZE),
            _ => {}
        }
        let (
            Class::Finite {
                exponent: ea,
                significand: sa,
                ..
            },
            Class::Finite {
                exponent: eb,
                significand: sb,
                ..
            },
        ) = (a, b)
        else {
            unreachable!()
        };
        // 64 + 64 quotient bits from two long-division steps, then a sticky bit.
        let numerator = u128::from(sa) << 64;
        let (q, r) = (numerator / u128::from(sb), numerator % u128::from(sb));
        let (q2, r2) = ((r << 64) / u128::from(sb), (r << 64) % u128::from(sb));
        let magnitude = (q << 62) | (q2 >> 2) | u128::from(q2 & 3 != 0 || r2 != 0);
        Self::rounded(negative, magnitude, ea - eb - 126, control, flags)
    }

    pub fn sqrt(self, control: Control) -> Result<Outcome<Self>, FpuError> {
        let class = self.classify()?;
        if let Class::Nan { signaling } = class {
            let value = Self {
                significand: self.significand | QUIET,
                ..self
            };
            return finish(
                Outcome {
                    value,
                    exceptions: if signaling { IE } else { 0 },
                    rounded_up: false,
                },
                control,
                false,
            );
        }
        if self.negative() && !matches!(class, Class::Zero) {
            return Self::invalid(control);
        }
        let flags = Self::denormal_check(&[class], control)?;
        let Class::Finite {
            exponent,
            significand,
            ..
        } = class
        else {
            return finish(
                Outcome {
                    value: self,
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            );
        };
        // N in [2^126, 2^128) with an even power: a 64-bit root, its next bit
        // (sqrt(N) > R + 1/2 iff N - R^2 > R; never a tie) and a sticky bit.
        let power = exponent - 63;
        let shift = if (power - 63) % 2 == 0 { 63 } else { 64 };
        let n = u128::from(significand) << shift;
        let root = n.isqrt();
        let remainder = n - root * root;
        let guard = remainder > root;
        let magnitude =
            (root << 2) | (u128::from(guard) << 1) | u128::from(guard || remainder != 0);
        Self::rounded(false, magnitude, (power - shift) / 2 - 2, control, flags)
    }

    /// Rounds to the precision control: the x87 result of an operation whose
    /// exact value is this (a load of a computed result, FLD of a constant).
    pub fn round_to_precision(self, control: Control) -> Result<Outcome<Self>, FpuError> {
        match self.classify()? {
            Class::Finite {
                exponent,
                significand,
                ..
            } => Self::rounded(
                self.negative(),
                u128::from(significand),
                exponent - 63,
                control,
                0,
            ),
            _ => Ok(Outcome::exact(self)),
        }
    }

    /// FCOM/FUCOM/FCOMI family: `None` is unordered. FUCOM (`signal_quiet`
    /// false) signals IE only for an SNaN; FCOM for any NaN.
    pub fn compare(
        self,
        rhs: Self,
        signal_quiet: bool,
    ) -> Result<(Option<std::cmp::Ordering>, u16), FpuError> {
        let (a, b) = (self.classify()?, rhs.classify()?);
        if let (Class::Nan { signaling: sa }, _) | (_, Class::Nan { signaling: sa }) = (a, b) {
            let signaling = sa
                || matches!(a, Class::Nan { signaling: true })
                || matches!(b, Class::Nan { signaling: true });
            return Ok((None, if signaling || signal_quiet { IE } else { 0 }));
        }
        let denormal = [a, b]
            .iter()
            .any(|class| matches!(class, Class::Finite { denormal: true, .. }));
        let key = |class: Class, negative: bool| -> (i8, i32, u64) {
            let (rank, exponent, significand) = match class {
                Class::Zero => return (0, 0, 0),
                Class::Finite {
                    exponent,
                    significand,
                    ..
                } => (1, exponent, significand),
                _ => (2, 0, 0),
            };
            if negative {
                (-rank, -exponent, !significand)
            } else {
                (rank, exponent, significand)
            }
        };
        let order = key(a, self.negative()).cmp(&key(b, rhs.negative()));
        Ok((Some(order), if denormal { DE } else { 0 }))
    }

    /// FRNDINT: round to an integral value with RC, ignoring PC.
    pub fn round_to_integral(self, control: Control) -> Result<Outcome<Self>, FpuError> {
        let class = self.classify()?;
        if let Class::Nan { signaling } = class {
            let value = Self {
                significand: self.significand | QUIET,
                ..self
            };
            return finish(
                Outcome {
                    value,
                    exceptions: if signaling { IE } else { 0 },
                    rounded_up: false,
                },
                control,
                false,
            );
        }
        let flags = Self::denormal_check(&[class], control)?;
        let Class::Finite {
            exponent,
            significand,
            ..
        } = class
        else {
            return finish(
                Outcome {
                    value: self,
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            );
        };
        if exponent >= 63 {
            return finish(
                Outcome {
                    value: self,
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            );
        }
        let negative = self.negative();
        let r = round_integer(
            u128::from(significand),
            63 - exponent,
            negative,
            control.rounding,
        );
        let value = if r.value == 0 {
            Self::zero(negative)
        } else {
            let shift = r.value.leading_zeros() - 64;
            Self {
                sign_exponent: (if negative { 0x8000 } else { 0 })
                    | (63 - shift as i32 + BIAS) as u16,
                significand: (r.value as u64) << shift,
            }
        };
        let exceptions = flags | if r.inexact { PE } else { 0 };
        finish(
            Outcome {
                value,
                exceptions,
                rounded_up: r.incremented,
            },
            control,
            false,
        )
    }

    /// FIST/FISTP to a 16-, 32- or 64-bit integer with RC. NaN, infinity
    /// and out-of-range values give the integer indefinite with IE.
    pub fn to_integer(self, bits: u32, control: Control) -> Result<Outcome<i64>, FpuError> {
        let indefinite = Outcome {
            value: i64::MIN >> (64 - bits),
            exceptions: IE,
            rounded_up: false,
        };
        let (negative, magnitude, inexact, incremented) = match self.classify()? {
            Class::Zero => return Ok(Outcome::exact(0)),
            Class::Nan { .. } | Class::Infinity => return finish(indefinite, control, true),
            Class::Finite { exponent, .. } if exponent > 63 => {
                return finish(indefinite, control, true);
            }
            Class::Finite {
                exponent,
                significand,
                ..
            } => {
                let r = round_integer(
                    u128::from(significand),
                    63 - exponent,
                    self.negative(),
                    control.rounding,
                );
                (self.negative(), r.value, r.inexact, r.incremented)
            }
        };
        let limit = 1u128 << (bits - 1);
        if magnitude > limit || (magnitude == limit && !negative) {
            return finish(indefinite, control, true);
        }
        let value = if negative {
            (magnitude as i128).wrapping_neg() as i64
        } else {
            magnitude as i64
        };
        finish(
            Outcome {
                value,
                exceptions: if inexact { PE } else { 0 },
                rounded_up: incremented,
            },
            control,
            true,
        )
    }

    /// FSCALE: self * 2^trunc(rhs), exact unless it overflows or underflows.
    pub fn scale(self, rhs: Self, control: Control) -> Result<Outcome<Self>, FpuError> {
        let (a, b) = (self.classify()?, rhs.classify()?);
        if let Some(nan) = self.nan_pair(rhs, a, b) {
            return finish(nan, control, false);
        }
        let flags = Self::denormal_check(&[a, b], control)?;
        let exact = |value| {
            finish(
                Outcome {
                    value,
                    exceptions: flags,
                    rounded_up: false,
                },
                control,
                false,
            )
        };
        match (a, b) {
            (Class::Zero, Class::Infinity) if !rhs.negative() => return Self::invalid(control),
            (Class::Infinity, Class::Infinity) if rhs.negative() => return Self::invalid(control),
            (Class::Zero | Class::Infinity, _) => return exact(self),
            (_, Class::Infinity) => {
                return exact(if rhs.negative() {
                    Self::zero(self.negative())
                } else {
                    Self::infinity(self.negative())
                });
            }
            _ => {}
        }
        let Class::Finite {
            exponent,
            significand,
            ..
        } = a
        else {
            unreachable!()
        };
        let scale = match b {
            Class::Finite {
                exponent: e,
                significand: s,
                ..
            } if e >= 0 => {
                // Beyond 2^17 every finite Ext80 overflows or underflows anyway.
                let integer = if e >= 17 {
                    1i64 << 17
                } else {
                    (s >> (63 - e)) as i64
                };
                if rhs.negative() { -integer } else { integer }
            }
            _ => 0,
        };
        let full = Control {
            precision: Precision::Extended64,
            ..control
        };
        Self::rounded(
            self.negative(),
            u128::from(significand),
            exponent - 63 + scale as i32,
            full,
            flags,
        )
    }

    /// FXTRACT: (exponent as a value, significand with exponent 0).
    pub fn extract(self, control: Control) -> Result<(Outcome<Self>, Self), FpuError> {
        let class = self.classify()?;
        match class {
            Class::Nan { signaling } => {
                let value = Self {
                    significand: self.significand | QUIET,
                    ..self
                };
                let outcome = finish(
                    Outcome {
                        value,
                        exceptions: if signaling { IE } else { 0 },
                        rounded_up: false,
                    },
                    control,
                    false,
                )?;
                Ok((outcome, outcome.value))
            }
            Class::Zero => {
                let outcome = finish(
                    Outcome {
                        value: Self::infinity(true),
                        exceptions: ZE,
                        rounded_up: false,
                    },
                    control,
                    false,
                )?;
                Ok((outcome, self))
            }
            Class::Infinity => Ok((Outcome::exact(Self::infinity(false)), self)),
            Class::Finite {
                exponent,
                significand,
                ..
            } => {
                let flags = Self::denormal_check(&[class], control)?;
                let sign = self.sign_exponent & 0x8000;
                Ok((
                    Outcome {
                        value: Self::from_i64(i64::from(exponent)),
                        exceptions: flags,
                        rounded_up: false,
                    },
                    Self {
                        sign_exponent: sign | BIAS as u16,
                        significand,
                    },
                ))
            }
        }
    }

    /// FPREM (truncating quotient) and FPREM1 (IEEE, nearest-even quotient):
    /// the exact remainder and the low three quotient bits, or a partial
    /// reduction (`complete` false, C2 set) when the exponents differ by 64
    /// or more.
    pub fn remainder(self, rhs: Self, ieee: bool, control: Control) -> Result<Remainder, FpuError> {
        let (a, b) = (self.classify()?, rhs.classify()?);
        let done = |value: Outcome<Self>| Remainder {
            value,
            quotient: 0,
            complete: true,
        };
        if let Some(nan) = self.nan_pair(rhs, a, b) {
            return Ok(done(finish(nan, control, false)?));
        }
        if matches!(a, Class::Infinity) || matches!(b, Class::Zero) {
            return Ok(done(Self::invalid(control)?));
        }
        let flags = Self::denormal_check(&[a, b], control)?;
        let (
            Class::Finite {
                exponent: ea,
                significand: sa,
                ..
            },
            Class::Finite {
                exponent: eb,
                significand: sb,
                ..
            },
        ) = (a, b)
        else {
            return Ok(done(Outcome {
                value: self,
                exceptions: flags,
                rounded_up: false,
            }));
        };
        let full = Control {
            precision: Precision::Extended64,
            ..control
        };
        let distance = ea - eb;
        if distance < 0 && !(ieee && distance == -1) {
            return Ok(done(Outcome {
                value: self,
                exceptions: flags,
                rounded_up: false,
            }));
        }
        if distance >= 64 {
            // Reduce by b * 2^(distance - n), n in 32..=63, as the hardware
            // does in steps; the caller repeats until C2 clears.
            let n = 32 + (distance % 32);
            let numerator = u128::from(sa) << n;
            let remainder = numerator % u128::from(sb);
            let value = if remainder == 0 {
                Outcome::exact(Self::zero(self.negative()))
            } else {
                Self::rounded(self.negative(), remainder, ea - n - 63, full, flags)?
            };
            return Ok(Remainder {
                value,
                quotient: 0,
                complete: false,
            });
        }
        let (numerator, divisor) = if distance < 0 {
            (u128::from(sa), u128::from(sb) << 1)
        } else {
            (u128::from(sa) << distance, u128::from(sb))
        };
        // Both operands in units of the smaller exponent's last bit.
        let power = ea.min(eb) - 63;
        let mut quotient = numerator / divisor;
        let mut remainder = numerator % divisor;
        let mut negative = self.negative();
        if ieee && (remainder * 2 > divisor || (remainder * 2 == divisor && quotient & 1 == 1)) {
            quotient += 1;
            remainder = divisor - remainder;
            negative = !negative;
        }
        let value = if remainder == 0 {
            Outcome::exact(Self::zero(self.negative()))
        } else {
            Self::rounded(negative, remainder, power, full, flags)?
        };
        Ok(Remainder {
            value,
            quotient: (quotient & 7) as u8,
            complete: true,
        })
    }

    /// FLD1/FLDL2T/FLDL2E/FLDPI/FLDLG2/FLDLN2/FLDZ (D9 E8..EE): the 66-bit
    /// internal constants rounded by RC (values as QEMU and Intel document).
    pub fn constant(index: u8, rounding: Rounding) -> Self {
        let (exponent, nearest, down) = match index {
            0 => return Self::ONE,
            1 => (0x4000, 0xd49a_784b_cd1b_8afe, 0xd49a_784b_cd1b_8afe),
            2 => (0x3fff, 0xb8aa_3b29_5c17_f0bc, 0xb8aa_3b29_5c17_f0bb),
            3 => (0x4000, 0xc90f_daa2_2168_c235, 0xc90f_daa2_2168_c234),
            4 => (0x3ffd, 0x9a20_9a84_fbcf_f799, 0x9a20_9a84_fbcf_f798),
            5 => (0x3ffe, 0xb172_17f7_d1cf_79ac, 0xb172_17f7_d1cf_79ab),
            _ => return Self::zero(false),
        };
        // log2(10) is the one rounded down at nearest; it rounds up only in Up.
        let significand = match (index, rounding) {
            (1, Rounding::Up) => nearest + 1,
            (1, _) | (_, Rounding::NearestEven | Rounding::Up) => nearest,
            _ => down,
        };
        Self {
            sign_exponent: exponent,
            significand,
        }
    }

    /// FXAM's class code C3,C2,C0 (C1 is the sign): 0b000 unsupported,
    /// 0b001 NaN, 0b010 normal, 0b011 infinity, 0b100 zero, 0b110 denormal.
    pub fn examine(self) -> u8 {
        match self.classify() {
            Err(_) => 0b000,
            Ok(Class::Nan { .. }) => 0b001,
            Ok(Class::Finite {
                denormal: false, ..
            }) => 0b010,
            Ok(Class::Infinity) => 0b011,
            Ok(Class::Zero) => 0b100,
            Ok(Class::Finite { denormal: true, .. }) => 0b110,
        }
    }

    pub fn is_nan(self) -> bool {
        self.sign_exponent & 0x7fff == 0x7fff && self.significand != INTEGER
    }

    pub fn to_f32_bits(self, control: Control) -> Result<Outcome<u32>, FpuError> {
        self.to_binary(24, -126, 127, 8, control).map(|r| Outcome {
            value: r.value as u32,
            exceptions: r.exceptions,
            rounded_up: r.rounded_up,
        })
    }
    pub fn to_f64_bits(self, control: Control) -> Result<Outcome<u64>, FpuError> {
        self.to_binary(53, -1022, 1023, 11, control)
    }
    fn to_binary(
        self,
        precision: u32,
        min_exponent: i32,
        max_exponent: i32,
        exponent_bits: u32,
        control: Control,
    ) -> Result<Outcome<u64>, FpuError> {
        let sign = u64::from(self.negative()) << (precision - 1 + exponent_bits);
        let exponent_mask = (1u64 << exponent_bits) - 1;
        let bias = 1 - min_exponent;
        let class = self.classify()?;
        let outcome = match class {
            Class::Zero => Outcome::exact(sign),
            Class::Infinity => Outcome::exact(sign | (exponent_mask << (precision - 1))),
            Class::Nan { signaling } => Outcome {
                value: sign
                    | (exponent_mask << (precision - 1))
                    | ((self.significand | QUIET) >> (64 - precision)
                        & ((1u64 << (precision - 1)) - 1)),
                exceptions: if signaling { IE } else { 0 },
                rounded_up: false,
            },
            Class::Finite {
                exponent,
                significand,
                ..
            } => {
                // FST does not raise DE for a denormal source in ST(0).
                let r = round_binary(
                    self.negative(),
                    u128::from(significand),
                    exponent - 63,
                    precision,
                    min_exponent,
                    max_exponent,
                    control,
                );
                let value = if r.infinity {
                    sign | (exponent_mask << (precision - 1))
                } else {
                    let encoded_exponent = if r.normal {
                        (r.exponent + bias) as u64
                    } else {
                        0
                    };
                    sign | (encoded_exponent << (precision - 1))
                        | (r.integer & ((1u64 << (precision - 1)) - 1))
                };
                Outcome {
                    value,
                    exceptions: r.exceptions,
                    rounded_up: r.rounded_up,
                }
            }
        };
        finish(outcome, control, true)
    }
}

fn finish<T>(
    mut outcome: Outcome<T>,
    control: Control,
    store: bool,
) -> Result<Outcome<T>, FpuError> {
    if store && outcome.exceptions & !control.exception_mask & (OE | UE) != 0 {
        // Unmasked range exceptions on a memory store do not report precision
        // or update the destination/pop the source. The CPU handles commit.
        outcome.exceptions &= !PE;
        outcome.rounded_up = false;
    }
    if outcome.exceptions & !control.exception_mask != 0 {
        Err(FpuError::UnmaskedException {
            exceptions: outcome.exceptions,
        })
    } else {
        Ok(outcome)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remainder {
    pub value: Outcome<Ext80>,
    /// The quotient's low three bits, for C0 (bit 2), C3 (bit 1), C1 (bit 0).
    pub quotient: u8,
    /// False for a partial remainder: C2 set, the program loops.
    pub complete: bool,
}

struct RoundedInteger {
    value: u128,
    inexact: bool,
    incremented: bool,
}
fn round_integer(
    magnitude: u128,
    shift: i32,
    negative: bool,
    rounding: Rounding,
) -> RoundedInteger {
    if shift <= 0 {
        return RoundedInteger {
            value: magnitude << (-shift) as u32,
            inexact: false,
            incremented: false,
        };
    }
    let shift = shift as u32;
    let (value, remainder, half_order) = if shift < 128 {
        let remainder = magnitude & ((1u128 << shift) - 1);
        (
            magnitude >> shift,
            remainder,
            remainder.cmp(&(1u128 << (shift - 1))),
        )
    } else if shift == 128 {
        (0, magnitude, magnitude.cmp(&(1u128 << 127)))
    } else {
        (0, magnitude, std::cmp::Ordering::Less)
    };
    let inexact = remainder != 0;
    let incremented = inexact
        && match rounding {
            Rounding::NearestEven => {
                half_order == std::cmp::Ordering::Greater
                    || (half_order == std::cmp::Ordering::Equal && value & 1 != 0)
            }
            Rounding::Down => negative,
            Rounding::Up => !negative,
            Rounding::Zero => false,
        };
    RoundedInteger {
        value: value + u128::from(incremented),
        inexact,
        incremented,
    }
}

struct RoundedBinary {
    integer: u64,
    exponent: i32,
    normal: bool,
    infinity: bool,
    exceptions: u16,
    rounded_up: bool,
}
fn round_binary(
    negative: bool,
    magnitude: u128,
    power: i32,
    precision: u32,
    min_exponent: i32,
    max_exponent: i32,
    control: Control,
) -> RoundedBinary {
    debug_assert_ne!(magnitude, 0);
    let top = 127 - magnitude.leading_zeros();
    let exponent = top as i32 + power;
    let mut normal = round_integer(
        magnitude,
        top as i32 - (precision as i32 - 1),
        negative,
        control.rounding,
    );
    let mut rounded_exponent = exponent;
    if normal.value == 1u128 << precision {
        normal.value >>= 1;
        rounded_exponent += 1;
    }
    if rounded_exponent > max_exponent {
        let infinity = match control.rounding {
            Rounding::NearestEven => true,
            Rounding::Up => !negative,
            Rounding::Down => negative,
            Rounding::Zero => false,
        };
        return RoundedBinary {
            integer: if precision == 64 {
                u64::MAX
            } else {
                (1u64 << precision) - 1
            },
            exponent: max_exponent,
            normal: true,
            infinity,
            exceptions: OE | PE,
            rounded_up: infinity,
        };
    }
    let tiny = rounded_exponent < min_exponent;
    let (r, stored_exponent) = if exponent < min_exponent {
        (
            round_integer(
                magnitude,
                min_exponent - (precision as i32 - 1) - power,
                negative,
                control.rounding,
            ),
            min_exponent,
        )
    } else {
        (normal, rounded_exponent)
    };
    let mut exceptions = if r.inexact { PE } else { 0 };
    if tiny && (r.inexact || control.exception_mask & UE == 0) {
        exceptions |= UE;
    }
    RoundedBinary {
        integer: r.value as u64,
        exponent: stored_exponent,
        normal: r.value >= 1u128 << (precision - 1),
        infinity: false,
        exceptions,
        rounded_up: r.incremented,
    }
}
