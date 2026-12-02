//! Operands (rcheevos's rc_operand.c): the two sides of a condition, a constant, a float, a memory reference read
//! as it is now, as it was last frame (d), before its last change (p), as BCD (b) or inverted (~), or what a
//! Remember remembered ({recall}).

use super::condition::Oper;
use super::memref::{parse_memref, transform, MemrefId, Memrefs, ModifiedMemref, Size};
use super::parse::{Cursor, Parse};
use super::typed_value::{TypedValue, ValueType};
use super::Error;

/// What an operand is (RC_OPERAND_*).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OperandType {
    #[default]
    None,
    /// A memory reference's value now.
    Address,
    /// Its value last frame.
    Delta,
    Const,
    Fp,
    /// A function call (@name), which rcheevos never made do anything: 0.
    Func,
    /// Its value before its last change.
    Prior,
    /// Its value decoded from BCD.
    Bcd,
    /// Its value with its bits inverted.
    Inverted,
    /// What the last Remember remembered.
    Recall,
}

impl OperandType {
    /// Whether an operand of the type reads a memory reference (rc_operand_type_is_memref).
    pub fn is_memref(self) -> bool {
        !matches!(self, OperandType::Const | OperandType::Fp | OperandType::Func | OperandType::Recall)
    }
}

/// An operand (rc_operand_t).
#[derive(Clone, Copy, Debug, Default)]
pub struct Operand {
    /// The memory reference it reads, if any; None for a {recall} with nothing remembered.
    pub memref: Option<MemrefId>,
    /// Its constant: a u32 in the low half or a double, which share their bytes as rcheevos's union does.
    pub(crate) raw: u64,
    pub kind: OperandType,
    /// The size the definition asked for, which the memory reference's may be shared with.
    pub size: Size,
    /// How a {recall} reads what it recalls: the remembered operand's type.
    pub access: OperandType,
    /// It is the current condition combined with those before it (AddSource).
    pub is_combining: bool,
}

impl Operand {
    pub fn none() -> Operand {
        Operand::default()
    }

    /// A constant (rc_operand_set_const).
    pub fn constant(value: u32) -> Operand {
        let mut operand = Operand::none();
        operand.set_const(value);
        operand
    }

    /// A float constant (rc_operand_set_float_const).
    pub fn float(value: f64) -> Operand {
        let mut operand = Operand::none();
        operand.set_float_const(value);
        operand
    }

    pub fn num(&self) -> u32 {
        self.raw as u32
    }

    pub fn dbl(&self) -> f64 {
        f64::from_bits(self.raw)
    }

    /// Sets the u32 constant, which leaves the upper half of the union as it was.
    pub fn set_num(&mut self, value: u32) {
        self.raw = (self.raw & !0xffffffff) | value as u64;
    }

    pub fn set_dbl(&mut self, value: f64) {
        self.raw = value.to_bits();
    }

    pub fn set_const(&mut self, value: u32) {
        self.size = Size::Bits32;
        self.kind = OperandType::Const;
        self.access = OperandType::None;
        self.set_num(value);
    }

    pub fn set_float_const(&mut self, value: f64) {
        self.size = Size::Float;
        self.kind = OperandType::Fp;
        self.access = OperandType::None;
        self.set_dbl(value);
    }

    /// Whether it reads a memory reference (rc_operand_is_memref).
    pub fn is_memref(&self) -> bool {
        self.kind.is_memref()
    }

    pub fn is_recall(&self) -> bool {
        self.kind == OperandType::Recall
    }

    /// The derived memory reference it reads, if it reads one.
    pub(crate) fn modified_memref<'a>(&self, memrefs: &'a Memrefs) -> Option<&'a ModifiedMemref> {
        self.memref.filter(|_| self.is_memref()).and_then(|id| memrefs.modified(id))
    }

    /// Whether it reads a memory reference holding a float (rc_operand_is_float_memref).
    pub fn is_float_memref(&self, memrefs: &Memrefs) -> bool {
        if !self.is_memref() {
            return false;
        }
        if let Some(id) = self.memref
            && let Some(modified) = memrefs.modified(id)
            && modified.modifier_type != Oper::IndirectRead
        {
            return memrefs.value(id).size.is_float();
        }
        self.size.is_float()
    }

    /// Whether its value is a float (rc_operand_is_float).
    pub fn is_float(&self, memrefs: &Memrefs) -> bool {
        match self.kind {
            OperandType::Fp => true,
            OperandType::Recall => self.size.is_float(),
            _ => self.is_float_memref(memrefs),
        }
    }

    /// Whether two operands are the same (rc_operands_are_equal): the same constant, or the same memory reference
    /// read the same way. A {recall} with nothing remembered equals only itself.
    pub fn equals(&self, other: &Operand, memrefs: &Memrefs) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        if self.kind != other.kind {
            return false;
        }
        match self.kind {
            OperandType::Const => return self.num() == other.num(),
            OperandType::Fp => return self.dbl() == other.dbl(),
            OperandType::Recall => {
                if self.access != other.access {
                    return false;
                }
                match self.access {
                    OperandType::Const => return self.num() == other.num(),
                    OperandType::Fp => return self.dbl() == other.dbl(),
                    _ if self.memref.is_none() || other.memref.is_none() => return false,
                    _ => {}
                }
            }
            _ => {}
        }
        if self.size != other.size {
            return false;
        }
        let (Some(left), Some(right)) = (self.memref, other.memref) else { return self.memref == other.memref };
        if left == right {
            return true;
        }
        match (memrefs.modified(left), memrefs.modified(right)) {
            (Some(l), Some(r)) => {
                l.modifier_type == r.modifier_type && l.depth == r.depth && l.modifier.equals(&r.modifier, memrefs)
                    && l.parent.equals(&r.parent, memrefs)
            }
            (None, None) => {
                let (l, r) = (memrefs.get(left), memrefs.get(right));
                l.address == r.address && l.value.size == r.value.size
            }
            _ => false,
        }
    }

    /// Its value this frame (rc_evaluate_operand): read from its memory reference, made its size's value, then
    /// decoded from BCD or inverted.
    pub fn evaluate(&self, memrefs: &Memrefs) -> TypedValue {
        let mut result = match self.kind {
            OperandType::Const => return TypedValue::unsigned(self.num()),
            OperandType::Fp => return TypedValue::float(self.dbl() as f32),
            OperandType::Func => return TypedValue::unsigned(0),
            OperandType::Recall => {
                if !self.access.is_memref() {
                    let mut recall = *self;
                    recall.kind = self.access;
                    return recall.evaluate(memrefs);
                }
                match self.memref {
                    Some(id) => memrefs.value(id).get(self.access),
                    None => return TypedValue::unsigned(0),
                }
            }
            kind => match self.memref {
                Some(id) => memrefs.value(id).get(kind),
                None => return TypedValue::unsigned(0),
            },
        };
        transform(&mut result, self.size);
        if result.kind == ValueType::Unsigned {
            result.bits = self.transform_value(result.bits);
        }
        result
    }

    /// A value decoded from BCD or inverted, as the operand's type says (rc_transform_operand_value).
    fn transform_value(&self, value: u32) -> u32 {
        use Size::*;
        match self.kind {
            OperandType::Bcd => {
                let digits = match self.size {
                    Bits8 => 2,
                    Bits16 | Bits16Be => 4,
                    Bits24 | Bits24Be => 6,
                    Bits32 | Bits32Be | Variable => 8,
                    _ => return value,
                };
                (0..digits).rev().fold(0u32, |sum, d| sum.wrapping_mul(10).wrapping_add((value >> (d * 4)) & 0x0f))
            }
            OperandType::Inverted => match self.size {
                Low | High => value ^ 0x0f,
                Bits8 => value ^ 0xff,
                Bits16 | Bits16Be => value ^ 0xffff,
                Bits24 | Bits24Be => value ^ 0xffffff,
                Bits32 | Bits32Be | Variable => value ^ 0xffffffff,
                _ => value ^ 0x01,
            },
            _ => value,
        }
    }
}

/// An operand of a definition (rc_parse_operand): text moves past it, but not on an error.
pub(crate) fn parse_operand(text: &mut Cursor, parse: &mut Parse) -> Result<Operand, Error> {
    let mut aux = *text;
    let mut operand = Operand::none();
    match aux.peek() {
        b'h' | b'H' => {
            // H0x1234 is a typo, for H1234 or 0xH1234
            if matches!(aux.at(2), b'x' | b'X') {
                return Err(Error::InvalidConstOperand);
            }
            aux.pos += 1;
            let (value, end) = aux.strtoul(16);
            if end == aux.pos {
                return Err(Error::InvalidConstOperand);
            }
            operand.set_const(value.min(0xffffffff) as u32);
            aux.pos = end;
        }
        b'f' | b'F' if aux.at(1).is_ascii_alphabetic() => parse_memory(&mut operand, &mut aux, parse)?,
        b'f' | b'F' => {
            aux.pos += 1;
            parse_signed(&mut operand, &mut aux, true)?;
        }
        b'v' | b'V' => {
            aux.pos += 1;
            parse_signed(&mut operand, &mut aux, false)?;
        }
        b'+' | b'-' => parse_signed(&mut operand, &mut aux, false)?,
        b'{' => {
            aux.pos += 1;
            parse_variable(&mut operand, &mut aux, parse)?;
        }
        b'0' if !matches!(aux.at(1), b'x' | b'X') => parse_unsigned(&mut operand, &mut aux)?,
        b'1'..=b'9' => parse_unsigned(&mut operand, &mut aux)?,
        b'@' => {
            // a function call: never did anything
            aux.pos += 1;
            if !aux.peek().is_ascii_alphabetic() {
                return Err(Error::InvalidFuncOperand);
            }
            while aux.peek().is_ascii_alphanumeric() || aux.peek() == b'_' {
                aux.pos += 1;
            }
            operand.kind = OperandType::Func;
            operand.size = Size::Bits32;
            operand.access = OperandType::Address;
        }
        _ => parse_memory(&mut operand, &mut aux, parse)?,
    }
    text.pos = aux.pos;
    Ok(operand)
}

/// An unsigned decimal constant, at most 0xFFFFFFFF.
fn parse_unsigned(operand: &mut Operand, aux: &mut Cursor) -> Result<(), Error> {
    let (value, end) = aux.strtoul(10);
    if end == aux.pos {
        return Err(Error::InvalidConstOperand);
    }
    operand.set_const(value.min(0xffffffff) as u32);
    aux.pos = end;
    Ok(())
}

/// A signed decimal constant (after V, or a sign), within ±0x7FFFFFFF; or after f a float, read without the
/// locale and keeping 9 digits of its fraction.
fn parse_signed(operand: &mut Operand, aux: &mut Cursor, allow_decimal: bool) -> Result<(), Error> {
    let negative = aux.peek() == b'-';
    if matches!(aux.peek(), b'-' | b'+') {
        aux.pos += 1;
    }
    let (value, end) = aux.strtoul(10);
    // C's -(long)value, on a 64-bit long
    let negated = (value as i64).wrapping_neg();
    if aux.text.get(end) == Some(&b'.') && allow_decimal {
        aux.pos = end + 1;
        if !aux.peek().is_ascii_digit() {
            return Err(Error::InvalidFpOperand);
        }
        let (mut shift, mut fraction) = (1u64, 0u64);
        while aux.peek().is_ascii_digit() {
            // only as many digits as fit in 32 bits; a float has about 7 anyway
            if shift < 1000000000 {
                fraction = fraction * 10 + (aux.peek() - b'0') as u64;
                shift *= 10;
            }
            aux.pos += 1;
        }
        let whole = if negative { negated as f64 } else { value as f64 };
        let fraction = fraction as f64 / shift as f64;
        let dbl = if fraction == 0.0 { whole } else if negative { whole - fraction } else { whole + fraction };
        operand.set_float_const(dbl);
    } else {
        if end == aux.pos {
            return Err(if allow_decimal { Error::InvalidFpOperand } else { Error::InvalidConstOperand });
        }
        aux.pos = end;
        let value = value.min(0x7fffffff);
        operand.set_const(if negative { (value as i64).wrapping_neg() as u32 } else { value as u32 });
    }
    Ok(())
}

/// A variable after its {: only {recall}, a copy of what the last Remember remembered.
fn parse_variable(operand: &mut Operand, aux: &mut Cursor, parse: &mut Parse) -> Result<(), Error> {
    // rc_value_get_variable_name: a letter, then letters and digits, 15 at most
    if !aux.peek().is_ascii_alphabetic() {
        return Err(Error::InvalidVariableName);
    }
    let start = aux.pos;
    while aux.pos - start < 15 && (aux.pos == start || aux.peek().is_ascii_alphanumeric()) {
        aux.pos += 1;
    }
    let name = &aux.text[start..aux.pos];
    if aux.peek() != b'}' {
        return Err(Error::InvalidVariableName);
    }
    aux.pos += 1;
    if name != b"recall" {
        return Err(Error::UnknownVariableName);
    }
    if parse.remember.kind == OperandType::None {
        operand.memref = None;
        operand.size = Size::Bits32;
        operand.access = OperandType::Address;
    } else {
        *operand = parse.remember;
        operand.is_combining = false;
        operand.access = operand.kind;
    }
    operand.kind = OperandType::Recall;
    Ok(())
}

/// A memory reference with its prefix (rc_parse_operand_memory): the read is shared with the other sizes of its
/// address where they read the same bytes, or follows the AddAddress chain being built.
fn parse_memory(operand: &mut Operand, aux: &mut Cursor, parse: &mut Parse) -> Result<(), Error> {
    operand.kind = match aux.peek() {
        b'd' | b'D' => OperandType::Delta,
        b'p' | b'P' => OperandType::Prior,
        b'b' | b'B' => OperandType::Bcd,
        b'~' => OperandType::Inverted,
        _ => OperandType::Address,
    };
    if operand.kind != OperandType::Address {
        aux.pos += 1;
    }
    operand.access = operand.kind;
    let (size, address) = parse_memref(aux)?;
    operand.size = size;
    let mut shared = size.shared();
    // a prior of fewer bits than its shared read changes when the bits outside it do, so it reads on its own
    if shared != size && operand.kind == OperandType::Prior && shared.mask() != size.mask() {
        shared = size;
    }
    operand.memref = Some(if parse.indirect_parent.kind != OperandType::None {
        let parent = parse.indirect_parent;
        parse.memrefs.alloc_modified(shared, &parent, Oper::IndirectRead, &Operand::constant(address))
    } else {
        parse.memrefs.alloc(address, shared)
    });
    Ok(())
}
