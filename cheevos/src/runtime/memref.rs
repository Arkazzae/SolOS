//! Memory references (rcheevos's rc_memref.c and rc_modified_memref.h): the reads of the emulated memory that
//! the achievements' operands share, each read once a frame and keeping its value before the last change (prior)
//! and whether it changed this frame (for delta); and the references derived from them (modified memrefs): a
//! pointer followed (AddAddress), an AddSource chain summed, a value remembered, each kept as a memory reference
//! is so that its delta and prior work the same way.

use super::condition::Oper;
use super::operand::{Operand, OperandType};
use super::parse::Cursor;
use super::typed_value::{TypedValue, ValueType};
use super::Error;

/// The emulated memory, as achievements read it.
pub trait Memory {
    /// The num_bytes bytes (1 to 4) at address, the first in the lowest 8 bits (rcheevos's read_memory, the old
    /// rc_runtime_peek_t); bytes past the end of the memory are 0. None says there is no memory at the address:
    /// a runtime then disables the achievements reading it, as rcheevos's hosts do by calling
    /// rc_runtime_invalidate_address from their read callback.
    fn peek(&mut self, address: u32, num_bytes: u32) -> Option<u32>;
}

impl<F: FnMut(u32, u32) -> u32> Memory for F {
    fn peek(&mut self, address: u32, num_bytes: u32) -> Option<u32> {
        Some(self(address, num_bytes))
    }
}

/// How much is read at an address and how (RC_MEMSIZE_*).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Size {
    #[default]
    Bits8,
    Bits16,
    Bits24,
    Bits32,
    Low,
    High,
    Bit0,
    Bit1,
    Bit2,
    Bit3,
    Bit4,
    Bit5,
    Bit6,
    Bit7,
    BitCount,
    Bits16Be,
    Bits24Be,
    Bits32Be,
    Float,
    Mbf32,
    Mbf32Le,
    FloatBe,
    Double32,
    Double32Be,
    Variable,
}

/// Bytes read for each size, in Size's order.
const BYTES: [u32; 25] = [1, 2, 3, 4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 3, 4, 4, 4, 4, 4, 4, 4, 0];

/// The bits of a read that each size keeps, in Size's order.
const MASKS: [u32; 25] = [
    0xff, 0xffff, 0xffffff, 0xffffffff, 0x0f, 0xf0, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0xff, 0xffff,
    0xffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff, 0xffffffff,
];

impl Size {
    /// The bytes read for it (rc_memref_bytes).
    pub fn bytes(self) -> u32 {
        BYTES[self as usize]
    }

    /// The bits of the shared read it uses (rc_memref_mask).
    pub fn mask(self) -> u32 {
        MASKS[self as usize]
    }

    /// The size whose read it shares (rc_memref_shared_size): a bit or a nibble the byte's, a big-endian value
    /// the little-endian one's, 24 bits and the floats 32 bits'.
    pub fn shared(self) -> Size {
        use Size::*;
        match self {
            Bits8 | Low | High | Bit0 | Bit1 | Bit2 | Bit3 | Bit4 | Bit5 | Bit6 | Bit7 | BitCount => Bits8,
            Bits16 | Bits16Be => Bits16,
            _ => Bits32,
        }
    }

    /// Whether it reads a float (rc_memsize_is_float).
    pub fn is_float(self) -> bool {
        use Size::*;
        matches!(self, Float | FloatBe | Double32 | Double32Be | Mbf32 | Mbf32Le)
    }
}

/// A memory reference's value (rc_memref_value_t).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MemrefValue {
    /// The value this frame.
    pub value: u32,
    /// The value before the last change.
    pub prior: u32,
    pub size: Size,
    /// The value changed this frame.
    pub changed: bool,
    /// What the value's bits hold; None once its address is known to be invalid, which stops it being read.
    pub kind: ValueType,
}

impl MemrefValue {
    /// Takes this frame's value (rc_update_memref_value).
    pub fn update(&mut self, value: u32) {
        if self.value == value {
            self.changed = false;
        } else {
            self.prior = self.value;
            self.value = value;
            self.changed = true;
        }
    }

    /// The value as an operand of the type reads it (rc_get_memref_value): the current one, the one last frame
    /// (delta), or the one before the last change (prior).
    pub fn get(&self, kind: OperandType) -> TypedValue {
        let bits = match kind {
            OperandType::Delta if self.changed => self.prior,
            OperandType::Prior => self.prior,
            _ => self.value,
        };
        TypedValue { bits, kind: self.kind }
    }
}

/// A read of the memory (rc_memref_t).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Memref {
    pub value: MemrefValue,
    pub address: u32,
}

/// A value derived from others as a memory reference (rc_modified_memref_t): parent combined with modifier.
#[derive(Clone, Copy, Debug)]
pub struct ModifiedMemref {
    /// Its value; the address is the modifier's (an offset or a constant), only for show.
    pub memref: Memref,
    pub parent: Operand,
    pub modifier: Operand,
    /// How modifier applies to parent: an operator, or IndirectRead, SubParent, AddAccumulator, SubAccumulator.
    pub modifier_type: Oper,
    /// How many modified memrefs it is derived through.
    pub depth: u16,
}

/// A memory reference in a pool: a read of the memory or a value derived from them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemrefId {
    Direct(u32),
    Modified(u32),
}

/// The memory references a set of definitions share (rc_memrefs_t), each kept once however many operands use it,
/// in the order they were first needed; a derived one always after those it is derived from.
#[derive(Clone, Debug, Default)]
pub struct Memrefs {
    pub direct: Vec<Memref>,
    pub modified: Vec<ModifiedMemref>,
}

impl Memrefs {
    pub fn get(&self, id: MemrefId) -> &Memref {
        match id {
            MemrefId::Direct(i) => &self.direct[i as usize],
            MemrefId::Modified(i) => &self.modified[i as usize].memref,
        }
    }

    pub fn value(&self, id: MemrefId) -> &MemrefValue {
        &self.get(id).value
    }

    pub fn modified(&self, id: MemrefId) -> Option<&ModifiedMemref> {
        match id {
            MemrefId::Modified(i) => Some(&self.modified[i as usize]),
            MemrefId::Direct(_) => None,
        }
    }

    /// The read of size at address, a new one when no operand reads it yet (rc_alloc_memref).
    pub(crate) fn alloc(&mut self, address: u32, size: Size) -> MemrefId {
        if let Some(i) = self.direct.iter().position(|m| m.address == address && m.value.size == size) {
            return MemrefId::Direct(i as u32);
        }
        let value = MemrefValue { size, kind: ValueType::Unsigned, ..MemrefValue::default() };
        self.direct.push(Memref { value, address });
        MemrefId::Direct(self.direct.len() as u32 - 1)
    }

    /// The derived value of size from parent and modifier, a new one when none is derived that way yet
    /// (rc_alloc_modified_memref).
    pub(crate) fn alloc_modified(&mut self, size: Size, parent: &Operand, modifier_type: Oper, modifier: &Operand)
                                 -> MemrefId {
        let found = self.modified.iter().position(|m| {
            m.memref.value.size == size && m.modifier_type == modifier_type && parent.equals(&m.parent, self)
                && modifier.equals(&m.modifier, self)
        });
        if let Some(i) = found {
            return MemrefId::Modified(i as u32);
        }
        let kind = if size.is_float() { ValueType::Float } else { ValueType::Unsigned };
        let address = match modifier.memref {
            Some(id) if modifier.is_memref() => self.get(id).address,
            _ => modifier.num(),
        };
        let depth = match parent.memref {
            Some(MemrefId::Modified(i)) if parent.is_memref() => self.modified[i as usize].depth + 1,
            _ => 0,
        };
        let value = MemrefValue { size, kind, ..MemrefValue::default() };
        let memref = Memref { value, address };
        self.modified.push(ModifiedMemref { memref, parent: *parent, modifier: *modifier, modifier_type, depth });
        MemrefId::Modified(self.modified.len() as u32 - 1)
    }

    /// Marks every read of address as invalid, which stops it being read (the memory half of
    /// rc_runtime_invalidate_address).
    pub(crate) fn invalidate(&mut self, address: u32) {
        for memref in self.direct.iter_mut().filter(|m| m.address == address) {
            memref.value.kind = ValueType::None;
        }
    }

    /// Reads the memory for this frame (rc_update_memref_values): every valid read, then every derived value in
    /// order. Without invalid, an address the memory has nothing at reads as 0; with it, it also invalidates the
    /// address there and then and is added to invalid, for the runtime to disable what reads it.
    pub(crate) fn update(&mut self, memory: &mut dyn Memory, mut invalid: Option<&mut Vec<u32>>) {
        for i in 0..self.direct.len() {
            let Memref { value, address } = self.direct[i];
            if value.kind != ValueType::None {
                let read = self.read(memory, address, value.size, invalid.as_deref_mut());
                self.direct[i].value.update(read);
            }
        }
        for i in 0..self.modified.len() {
            let value = self.modified_value(i, &mut |memrefs, address, size| {
                memrefs.read(memory, address, size, invalid.as_deref_mut())
            });
            self.modified[i].memref.value.update(value);
        }
    }

    /// size at address (rc_read_memory), invalidating the address when the memory has nothing there and invalid
    /// is given.
    fn read(&mut self, memory: &mut dyn Memory, address: u32, size: Size, invalid: Option<&mut Vec<u32>>) -> u32 {
        if size.bytes() == 0 {
            return 0;
        }
        match memory.peek(address, size.bytes()) {
            Some(value) => value & size.mask(),
            None => {
                if let Some(invalid) = invalid {
                    self.invalidate(address);
                    invalid.push(address);
                }
                0
            }
        }
    }

    /// The value of the i'th derived memref this frame (rc_get_modified_memref_value), read reading the memory
    /// where a pointer leads.
    pub(crate) fn modified_value(&mut self, i: usize, read: &mut dyn FnMut(&mut Memrefs, u32, Size) -> u32) -> u32 {
        let m = self.modified[i];
        let mut value = m.parent.evaluate(self);
        let mut modifier = m.modifier.evaluate(self);
        match m.modifier_type {
            Oper::IndirectRead => {
                value.add(&modifier);
                value.convert(ValueType::Unsigned);
                value.bits = read(self, value.bits, m.memref.value.size);
                value.kind = m.memref.value.kind;
            }
            Oper::SubParent => {
                // -parent + modifier
                value.negate();
                value.add(&modifier);
                value.convert(m.memref.value.kind);
            }
            Oper::AddAccumulator | Oper::SubAccumulator => {
                // the modifier takes the accumulator's type rather than both the less restrictive one:
                // (int)(18 - (int)17.5) is 1, where (int)((float)18 - 17.5) would be 0
                if m.modifier_type == Oper::SubAccumulator {
                    modifier.negate();
                }
                modifier.convert(value.kind);
                value.add(&modifier);
                value.convert(m.memref.value.kind);
            }
            oper => {
                value.combine(&mut modifier, oper);
                value.convert(m.memref.value.kind);
            }
        }
        value.bits
    }
}

/// The size and address of a memory reference in a definition (rc_parse_memref): 0xH1234 (the letter the size,
/// none 16 bits), fF1234 (a float).
pub(crate) fn parse_memref(text: &mut Cursor) -> Result<(Size, u32), Error> {
    use Size::*;
    let mut aux = *text;
    let size;
    if aux.peek() == b'0' {
        if !matches!(aux.at(1), b'x' | b'X') {
            return Err(Error::InvalidMemoryOperand);
        }
        aux.pos += 2;
        let c = aux.peek();
        aux.pos += 1;
        size = match c.to_ascii_lowercase() {
            b'h' => Bits8,
            b' ' => Bits16,
            b'x' => Bits32,
            b'm' => Bit0,
            b'n' => Bit1,
            b'o' => Bit2,
            b'p' => Bit3,
            b'q' => Bit4,
            b'r' => Bit5,
            b's' => Bit6,
            b't' => Bit7,
            b'l' => Low,
            b'u' => High,
            b'k' => BitCount,
            b'w' => Bits24,
            b'g' => Bits32Be,
            b'i' => Bits16Be,
            b'j' => Bits24Be,
            // an extra 0x mistyped: 0x0xabcd
            b'0' if aux.peek() == b'x' => return Err(Error::InvalidMemoryOperand),
            // no size letter: 16 bits, the hex digit the address's
            b'0'..=b'9' | b'a'..=b'f' => {
                aux.pos -= 1;
                Bits16
            }
            _ => return Err(Error::InvalidMemoryOperand),
        };
    } else if matches!(aux.peek(), b'f' | b'F') {
        let c = aux.at(1);
        aux.pos += 2;
        size = match c.to_ascii_lowercase() {
            b'f' => Float,
            b'b' => FloatBe,
            b'h' => Double32,
            b'i' => Double32Be,
            b'm' => Mbf32,
            b'l' => Mbf32Le,
            _ => return Err(Error::InvalidFpOperand),
        };
    } else {
        return Err(Error::InvalidMemoryOperand);
    }
    let (value, end) = aux.strtoul(16);
    if end == aux.pos {
        return Err(Error::InvalidMemoryOperand);
    }
    text.pos = end;
    Ok((size, value.min(0xffffffff) as u32))
}

/// A float from its sign, its exponent and the 23 bits of its mantissa after the implied 1 (rc_build_float),
/// worked out in doubles as rcheevos does, an exponent over 127 being infinity or NaN.
fn build_float(mantissa_bits: u32, mut exponent: i32, sign: bool) -> f32 {
    let implied_bit = 1u32 << 23;
    let mantissa = mantissa_bits | implied_bit;
    let mut dbl = mantissa as f64 / implied_bit as f64;
    if exponent > 127 {
        dbl = if mantissa_bits == 0 { f32::INFINITY } else { f32::NAN } as f64;
    } else if exponent > 0 {
        while exponent > 30 {
            dbl *= (1u32 << 30) as f64;
            exponent -= 30;
        }
        dbl *= (1i64 << exponent) as f64;
    } else if exponent < 0 {
        if exponent == -127 {
            // all exponent bits 0: a denormal, no implied bit, exponent -126
            dbl = mantissa_bits as f64 / implied_bit as f64;
            exponent = 126;
        } else {
            exponent = -exponent;
        }
        while exponent > 30 {
            dbl /= (1u32 << 30) as f64;
            exponent -= 30;
        }
        dbl /= (1i64 << exponent) as f64;
    }
    if sign { -dbl as f32 } else { dbl as f32 }
}

/// A 32-bit IEEE 754 float.
fn float(v: u32) -> f32 {
    build_float(v & 0x7fffff, ((v >> 23) & 0xff) as i32 - 127, v & 0x80000000 != 0)
}

/// A big-endian 32-bit IEEE 754 float.
fn float_be(v: u32) -> f32 {
    let mantissa = ((v & 0xff000000) >> 24) | ((v & 0x00ff0000) >> 8) | ((v & 0x00007f00) << 8);
    let exponent = (((v & 0x0000007f) << 1) | ((v & 0x00008000) >> 15)) as i32 - 127;
    build_float(mantissa, exponent, v & 0x00000080 != 0)
}

/// The four most significant bytes of an IEEE 754 double, as a float.
fn double32(v: u32) -> f32 {
    build_float((v & 0x000fffff) << 3, ((v >> 20) & 0x7ff) as i32 - 1023, v & 0x80000000 != 0)
}

/// The four most significant bytes of a big-endian IEEE 754 double, as a float.
fn double32_be(v: u32) -> f32 {
    let mantissa = (((v & 0xff000000) >> 24) | ((v & 0x00ff0000) >> 8) | ((v & 0x00000f00) << 8)) << 3;
    let exponent = (((v & 0x0000007f) << 4) | ((v & 0x0000f000) >> 12)) as i32 - 1023;
    build_float(mantissa, exponent, v & 0x00000080 != 0)
}

/// A Microsoft Binary Format float, stored big-endian (Apple II).
fn mbf32(v: u32) -> f32 {
    let mantissa = ((v & 0xff000000) >> 24) | ((v & 0x00ff0000) >> 8) | ((v & 0x00007f00) << 8);
    let exponent = (v & 0xff) as i32 - 129;
    mbf(mantissa, exponent, v & 0x00008000 != 0)
}

/// A Microsoft Binary Format float, stored little-endian (Locomotive BASIC on the Amstrad CPC).
fn mbf32_le(v: u32) -> f32 {
    let mantissa = v & 0x007fffff;
    let exponent = (v >> 24) as i32 - 129;
    mbf(mantissa, exponent, v & 0x00800000 != 0)
}

/// An MBF float from its parts; an exponent byte of 0 is zero, whatever the mantissa.
fn mbf(mantissa: u32, exponent: i32, sign: bool) -> f32 {
    if mantissa == 0 && exponent == -129 {
        return if sign { -0.0 } else { 0.0 };
    }
    build_float(mantissa, exponent, sign)
}

/// A shared read made the value of size (rc_transform_memref_value): its bits picked out, its bytes swapped, or
/// decoded as a float.
pub(crate) fn transform(value: &mut TypedValue, size: Size) {
    use Size::*;
    let v = value.bits;
    let float_value = |value: &mut TypedValue, f: f32| *value = TypedValue::float(f);
    match size {
        Bits8 => value.bits = v & 0xff,
        Bits16 => value.bits = v & 0xffff,
        Bits24 => value.bits = v & 0xffffff,
        Bit0 | Bit1 | Bit2 | Bit3 | Bit4 | Bit5 | Bit6 | Bit7 => {
            value.bits = (v >> (size as u32 - Bit0 as u32)) & 1;
        }
        Low => value.bits = v & 0x0f,
        High => value.bits = (v >> 4) & 0x0f,
        BitCount => value.bits = (v & 0xff).count_ones(),
        Bits16Be => value.bits = ((v & 0xff00) >> 8) | ((v & 0x00ff) << 8),
        Bits24Be => value.bits = ((v & 0xff0000) >> 16) | (v & 0x00ff00) | ((v & 0x0000ff) << 16),
        Bits32Be => value.bits = v.swap_bytes(),
        Float => float_value(value, float(v)),
        FloatBe => float_value(value, float_be(v)),
        Double32 => float_value(value, double32(v)),
        Double32Be => float_value(value, double32_be(v)),
        Mbf32 => float_value(value, mbf32(v)),
        Mbf32Le => float_value(value, mbf32_le(v)),
        Bits32 | Variable => {}
    }
}
