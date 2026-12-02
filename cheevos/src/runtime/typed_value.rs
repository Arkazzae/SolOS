//! Values as conditions compute them (rcheevos's rc_typed_value.c): 32 bits read as unsigned, signed or a float,
//! combined and compared as rcheevos does, an unsigned and a signed one as two's complement, an integer and a
//! float as floats.

use super::condition::Oper;

/// What a value's bits hold (RC_VALUE_TYPE_*); None is no value, as a division by zero leaves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueType {
    #[default]
    None,
    Unsigned,
    Signed,
    Float,
}

/// A value: its 32 bits and what they hold, as rcheevos's union of a u32, an i32 and a float.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TypedValue {
    pub bits: u32,
    pub kind: ValueType,
}

/// A float as an unsigned int the way x86-64 compilers turn one into it, through a 64-bit signed integer:
/// -1.0 is 0xFFFFFFFF, NaN and anything past ±2^63 are 0. C leaves these to the compiler, and the
/// RetroAchievements emulators and rcheevos's own tests run on x86-64.
pub(crate) fn f32_to_u32(f: f32) -> u32 {
    f64_to_u32(f as f64)
}

/// A double as an unsigned int, as f32_to_u32.
pub(crate) fn f64_to_u32(f: f64) -> u32 {
    // NaN is in no range
    if (-9223372036854775808.0..9223372036854775808.0).contains(&f) { f as i64 as u32 } else { 0 }
}

/// A float as an int the way x86 does it: NaN and anything outside an int's range are 0x80000000.
pub(crate) fn f32_to_i32(f: f32) -> i32 {
    if (-2147483648.0..2147483648.0).contains(&f) { f as i32 } else { i32::MIN }
}

impl TypedValue {
    pub fn unsigned(value: u32) -> TypedValue {
        TypedValue { bits: value, kind: ValueType::Unsigned }
    }

    pub fn signed(value: i32) -> TypedValue {
        TypedValue { bits: value as u32, kind: ValueType::Signed }
    }

    pub fn float(value: f32) -> TypedValue {
        TypedValue { bits: value.to_bits(), kind: ValueType::Float }
    }

    pub fn u32(&self) -> u32 {
        self.bits
    }

    pub fn i32(&self) -> i32 {
        self.bits as i32
    }

    pub fn f32(&self) -> f32 {
        f32::from_bits(self.bits)
    }

    fn set_i32(&mut self, value: i32) {
        self.bits = value as u32;
    }

    fn set_f32(&mut self, value: f32) {
        self.bits = value.to_bits();
    }

    /// The value as another type (rc_typed_value_convert); no value converts to 0.
    pub fn convert(&mut self, to: ValueType) {
        use ValueType::*;
        match (to, self.kind) {
            (Unsigned, Unsigned) | (Signed, Signed) | (Float, Float) => return,
            (Unsigned, Signed) => {}
            (Unsigned, Float) => self.bits = f32_to_u32(self.f32()),
            (Unsigned, None) => self.bits = 0,
            (Signed, Unsigned) => {}
            (Signed, Float) => self.set_i32(f32_to_i32(self.f32())),
            (Signed, None) => self.bits = 0,
            (Float, Unsigned) => self.set_f32(self.bits as f32),
            (Float, Signed) => self.set_f32(self.i32() as f32),
            (Float, None) => self.set_f32(0.0),
            (None, _) => {}
        }
        self.kind = to;
    }

    fn converted(&self, to: ValueType) -> TypedValue {
        let mut value = *self;
        value.convert(to);
        value
    }

    /// The value with its sign changed (rc_typed_value_negate), an unsigned one made signed first.
    pub fn negate(&mut self) {
        match self.kind {
            ValueType::Unsigned => {
                self.convert(ValueType::Signed);
                self.set_i32(self.i32().wrapping_neg());
            }
            ValueType::Signed => self.set_i32(self.i32().wrapping_neg()),
            ValueType::Float => self.set_f32(-self.f32()),
            ValueType::None => {}
        }
    }

    /// Adds amount (rc_typed_value_add): a float makes both floats, else amount takes this value's type; no
    /// value plus amount is amount.
    pub fn add(&mut self, amount: &TypedValue) {
        let mut amount = *amount;
        if amount.kind != self.kind && self.kind != ValueType::None {
            if amount.kind == ValueType::Float {
                self.convert(ValueType::Float);
            } else {
                amount = amount.converted(self.kind);
            }
        }
        match self.kind {
            ValueType::Unsigned => self.bits = self.bits.wrapping_add(amount.bits),
            ValueType::Signed => self.set_i32(self.i32().wrapping_add(amount.i32())),
            ValueType::Float => self.set_f32(self.f32() + amount.f32()),
            ValueType::None => *self = amount,
        }
    }

    /// Multiplies by amount (rc_typed_value_multiply): integers wrap at 32 bits, so an unsigned times a
    /// negative is the negative product.
    pub fn multiply(&mut self, amount: &TypedValue) {
        use ValueType::*;
        match (self.kind, amount.kind) {
            (Unsigned, Unsigned) | (Unsigned, Signed) => self.bits = self.bits.wrapping_mul(amount.bits),
            (Signed, Signed) | (Signed, Unsigned) => self.set_i32(self.i32().wrapping_mul(amount.i32())),
            (Unsigned, Float) | (Signed, Float) => {
                self.convert(Float);
                self.set_f32(self.f32() * amount.f32());
            }
            (Float, None) => self.kind = None,
            (Float, _) => self.set_f32(self.f32() * amount.converted(Float).f32()),
            _ => self.kind = None,
        }
    }

    /// Divides by amount (rc_typed_value_divide): integers as integers, else as floats; by zero is no value.
    pub fn divide(&mut self, amount: &TypedValue) {
        self.divide_with(amount, |a, b| a.wrapping_div(b), |a, b| a / b, |a, b| a / b);
    }

    /// The remainder of dividing by amount (rc_typed_value_modulus), as divide.
    pub fn modulus(&mut self, amount: &TypedValue) {
        self.divide_with(amount, |a, b| a.wrapping_rem(b), |a, b| a % b, |a, b| a % b);
    }

    fn divide_with(&mut self, amount: &TypedValue, int: fn(i32, i32) -> i32, uint: fn(u32, u32) -> u32,
                   float: fn(f32, f32) -> f32) {
        use ValueType::*;
        let mut amount = *amount;
        match amount.kind {
            Unsigned | Signed => {
                if amount.bits == 0 {
                    self.kind = None;
                    return;
                }
                match self.kind {
                    Unsigned => return self.bits = uint(self.bits, amount.bits),
                    Signed => return self.set_i32(int(self.i32(), amount.i32())),
                    Float => amount.convert(Float),
                    None => {
                        self.kind = None;
                        return;
                    }
                }
            }
            Float => {}
            None => {
                self.kind = None;
                return;
            }
        }
        if amount.f32() == 0.0 {
            self.kind = None;
            return;
        }
        self.convert(Float);
        self.set_f32(float(self.f32(), amount.f32()));
    }

    /// Combines with amount by oper (rc_typed_value_combine), which may convert or negate amount.
    pub fn combine(&mut self, amount: &mut TypedValue, oper: Oper) {
        match oper {
            Oper::Mult => self.multiply(amount),
            Oper::Div => self.divide(amount),
            Oper::And | Oper::Xor => {
                self.convert(ValueType::Unsigned);
                amount.convert(ValueType::Unsigned);
                self.bits = if oper == Oper::And { self.bits & amount.bits } else { self.bits ^ amount.bits };
            }
            Oper::Mod => self.modulus(amount),
            Oper::Add => self.add(amount),
            Oper::Sub => {
                amount.negate();
                self.add(amount);
            }
            _ => {}
        }
    }

    /// Whether this value is oper other (rc_typed_value_compare): a float on either side compares floats, else
    /// other takes this value's signedness. Anything not a comparison is true.
    pub fn compare(&self, other: &TypedValue, oper: Oper) -> bool {
        let (mut a, mut b) = (*self, *other);
        if b.kind != a.kind {
            if b.kind == ValueType::Float {
                a = a.converted(b.kind);
            } else {
                b = b.converted(a.kind);
            }
        }
        match a.kind {
            ValueType::Unsigned => compare(a.bits, b.bits, oper),
            ValueType::Signed => compare(a.i32(), b.i32(), oper),
            ValueType::Float => compare_floats(a.f32(), b.f32(), oper),
            ValueType::None => true,
        }
    }
}

/// Whether a is oper b; true for anything not a comparison.
pub(crate) fn compare<T: PartialOrd>(a: T, b: T, oper: Oper) -> bool {
    match oper {
        Oper::Eq => a == b,
        Oper::Ne => a != b,
        Oper::Lt => a < b,
        Oper::Le => a <= b,
        Oper::Gt => a > b,
        Oper::Ge => a >= b,
        _ => true,
    }
}

/// Whether f1 is oper f2, two floats within the smaller one's epsilon being equal (about 7 significant digits).
fn compare_floats(f1: f32, f2: f32, oper: Oper) -> bool {
    // C's own abs and min, which treat NaN their own way
    let abs = |f: f32| if f < 0.0 { -f } else { f };
    if f1 != f2 {
        let (abs1, abs2) = (abs(f1), abs(f2));
        let threshold = (if abs1 < abs2 { abs1 } else { abs2 }) * f32::EPSILON;
        let diff = f1 - f2;
        if abs(diff) <= threshold {
            // approximately equal
        } else if diff > threshold {
            return matches!(oper, Oper::Ne | Oper::Gt | Oper::Ge);
        } else {
            return matches!(oper, Oper::Ne | Oper::Lt | Oper::Le);
        }
    }
    matches!(oper, Oper::Eq | Oper::Ge | Oper::Le)
}
