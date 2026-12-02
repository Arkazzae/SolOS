//! What parsing a definition keeps as it goes (rcheevos's rc_parse_state_t): where the memory references go,
//! the AddSource, AddAddress and Remember chains being built, and the Measured target; and the C library's
//! number parsing, which the definitions' syntax leans on.

use super::condition::Oper;
use super::memref::Memrefs;
use super::operand::Operand;

/// A place in a definition being parsed, as rcheevos's `const char**` into it: past the end reads as 0, as C
/// reads the terminator (and the byte after it, which rcheevos sometimes looks at).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cursor<'a> {
    pub text: &'a [u8],
    pub pos: usize,
}

impl<'a> Cursor<'a> {
    /// A cursor at the start of text, which ends at its first NUL as a C string does.
    pub fn new(text: &'a str) -> Cursor<'a> {
        let text = text.as_bytes();
        let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
        Cursor { text: &text[..end], pos: 0 }
    }

    /// The byte i places on.
    pub fn at(&self, i: usize) -> u8 {
        self.text.get(self.pos + i).copied().unwrap_or(0)
    }

    pub fn peek(&self) -> u8 {
        self.at(0)
    }

    /// strtoul from here: the number and where it ends.
    pub fn strtoul(&self, base: u32) -> (u64, usize) {
        strtoul(self.text, self.pos, base)
    }
}

/// glibc's strtoul from text[start..]: white space, a sign and for base 16 an 0x before the digits; the value
/// saturating at u64's largest (an unsigned long on 64-bit Linux), a minus negating it; the end at start when
/// there are no digits.
pub(crate) fn strtoul(text: &[u8], start: usize, base: u32) -> (u64, usize) {
    let at = |i: usize| text.get(i).copied().unwrap_or(0);
    let mut i = start;
    while matches!(at(i), b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let negative = at(i) == b'-';
    if matches!(at(i), b'-' | b'+') {
        i += 1;
    }
    let mut prefixed = false;
    if base == 16 && at(i) == b'0' && at(i + 1).eq_ignore_ascii_case(&b'x') {
        i += 2;
        prefixed = true;
    }
    let digits = i;
    let (mut value, mut overflow) = (0u64, false);
    while let Some(d) = (at(i) as char).to_digit(base) {
        match value.checked_mul(base as u64).and_then(|v| v.checked_add(d as u64)) {
            Some(v) => value = v,
            None => overflow = true,
        }
        i += 1;
    }
    if i == digits {
        // no digits: 0, ending after the 0 of an 0x that no hex digit follows, else at the start
        return (0, if prefixed { digits - 1 } else { start });
    }
    if overflow {
        (u64::MAX, i)
    } else {
        (if negative { value.wrapping_neg() } else { value }, i)
    }
}

/// The state of a parse (rc_parse_state_t).
pub(crate) struct Parse<'m> {
    /// The memory references the definition's operands point into, shared with what was parsed into them before.
    pub memrefs: &'m mut Memrefs,
    /// The AddSource/SubSource chain so far, as an operand.
    pub addsource_parent: Operand,
    /// The AddAddress chain so far, as an operand.
    pub indirect_parent: Operand,
    /// What the last Remember remembered.
    pub remember: Operand,
    /// The Measured target, which every group must agree on.
    pub measured_target: u32,
    /// How the next condition joins the AddSource chain.
    pub addsource_oper: Oper,
    /// A value is being parsed rather than a trigger.
    pub is_value: bool,
    /// A condition has a hit target.
    pub has_required_hits: bool,
    /// The Measured value shows as a percentage (Measured%, G:).
    pub measured_as_percent: bool,
    /// Only syntax errors fail the parse, not the checks after it (several Measured, a missing right side).
    pub ignore_non_parse_errors: bool,
}

impl<'m> Parse<'m> {
    pub fn new(memrefs: &'m mut Memrefs) -> Parse<'m> {
        Parse {
            memrefs,
            addsource_parent: Operand::none(),
            indirect_parent: Operand::none(),
            remember: Operand::none(),
            measured_target: 0,
            addsource_oper: Oper::None,
            is_value: false,
            has_required_hits: false,
            measured_as_percent: false,
            ignore_non_parse_errors: false,
        }
    }
}
