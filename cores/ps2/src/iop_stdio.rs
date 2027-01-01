//! Native BIOS stdio's bounded, byte-oriented virtual console.
//!
//! `printf` is stdio ordinal 4. Arguments follow little-endian MIPS o32:
//! a1..a3, then the caller's stack argument area at sp+16; 64-bit arguments
//! occupy even-numbered word slots. See the MIPS ABI Supplement, chapter 3:
//! <https://www.uclibc.org/docs/psABI-mips.pdf>.
//! Ordinals and the distinction between formatting and the TTY sink come from
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/stdio/src/stdio.c>.
//!
//! This native profile captures raw formatted bytes (including LF), before
//! any TTY CR/LF translation. It does not claim to emulate a physical UART.
//! All arguments are preflighted before output or v0 changes. Accepted output
//! always progresses: capture retains the newest bytes, with explicit eviction
//! accounting, even when the host never drains it. Work limits are independent
//! of capture capacity. Integer/string formatting is implemented here; floats,
//! wide characters, positional arguments, and `%n` are explicit errors.

use crate::{Memory, iop::Iop};
use std::{collections::VecDeque, fmt};

pub const DEFAULT_CAPACITY: usize = 64 * 1024;
pub const MAX_CAPACITY: usize = 1024 * 1024;
/// Includes the terminating NUL.
pub const MAX_FORMAT_BYTES: usize = 4096;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StdioError {
    InvalidCapacity { requested: usize, limit: usize },
    InvalidMemory { address: u32, len: usize },
    Unterminated { address: u32, limit: usize },
    InvalidFormat { offset: usize },
    Unsupported { offset: usize, conversion: u8 },
    Limit { requested: usize, limit: usize },
    MisalignedStack { address: u32, alignment: u32 },
}

impl fmt::Display for StdioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCapacity { requested, limit } => {
                write!(f, "IOP console capacity {requested} exceeds {limit}")
            }
            Self::InvalidMemory { address, len } => write!(
                f,
                "IOP printf invalid RAM/scratch access {address:#010x} ({len} bytes)"
            ),
            Self::Unterminated { address, limit } => write!(
                f,
                "IOP printf unterminated string at {address:#010x} within {limit} bytes"
            ),
            Self::InvalidFormat { offset } => {
                write!(f, "IOP printf invalid format at byte {offset}")
            }
            Self::Unsupported { offset, conversion } => write!(
                f,
                "IOP printf unsupported conversion {conversion:#04x} at byte {offset}"
            ),
            Self::Limit { requested, limit } => {
                write!(f, "IOP printf {requested} bytes exceed work limit {limit}")
            }
            Self::MisalignedStack { address, alignment } => write!(
                f,
                "IOP printf stack {address:#010x} is not {alignment}-byte aligned"
            ),
        }
    }
}
impl std::error::Error for StdioError {}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Console {
    bytes: VecDeque<u8>,
    capacity: usize,
    total_written: u64,
    capture_evicted: u64,
}

impl Default for Console {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY).expect("default console capacity is valid")
    }
}

impl Console {
    /// Zero capacity is a valid nonblocking console with capture disabled.
    pub fn new(capacity: usize) -> Result<Self, StdioError> {
        if capacity > MAX_CAPACITY {
            return Err(StdioError::InvalidCapacity {
                requested: capacity,
                limit: MAX_CAPACITY,
            });
        }
        Ok(Self {
            bytes: VecDeque::with_capacity(capacity),
            capacity,
            total_written: 0,
            capture_evicted: 0,
        })
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn len(&self) -> usize {
        self.bytes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
    /// Lifetime counters saturate at u64::MAX; draining does not reset them.
    pub fn total_written(&self) -> u64 {
        self.total_written
    }
    pub fn capture_evicted(&self) -> u64 {
        self.capture_evicted
    }
    pub fn snapshot(&self) -> Vec<u8> {
        self.bytes.iter().copied().collect()
    }
    pub fn drain(&mut self) -> Vec<u8> {
        self.drain_up_to(self.len())
    }
    pub fn drain_up_to(&mut self, maximum: usize) -> Vec<u8> {
        self.bytes.drain(..maximum.min(self.len())).collect()
    }

    /// Success changes only v0 and this console. No guest RAM, CPU pipeline,
    /// or emulated clock is changed. Failure changes neither object.
    pub fn printf(&mut self, cpu: &mut Iop, memory: &Memory) -> Result<u32, StdioError> {
        let output = format(cpu, memory, cpu.r[4], 1)?;
        let count = output.0.len() as u32;
        self.total_written = self.total_written.saturating_add(u64::from(count));
        let evicted = (self.bytes.len() + output.0.len()).saturating_sub(self.capacity);
        self.capture_evicted = self.capture_evicted.saturating_add(evicted as u64);
        if output.0.len() >= self.capacity {
            self.bytes.clear();
            self.bytes
                .extend(&output.0[output.0.len() - self.capacity..]);
        } else {
            self.bytes.drain(..evicted);
            self.bytes.extend(output.0);
        }
        cpu.r[2] = count;
        Ok(count)
    }
}

/// The bytes the format string at FORMAT gives, its arguments from o32
/// slot FIRST on (1 for printf's a1, 2 for sprintf's a2).
fn format(cpu: &Iop, memory: &Memory, format: u32, first: usize) -> Result<Output, StdioError> {
    let format = string(memory, format, MAX_FORMAT_BYTES, true)?;
    let tokens = parse(&format)?;
    let mut arguments = Arguments {
        cpu,
        memory,
        slot: first,
    };
    let mut output = Output(Vec::new());
    for token in tokens {
        match token {
            Token::Literal(bytes) => output.bytes(&bytes)?,
            Token::Conversion(spec) => format_conversion(spec, &mut arguments, &mut output)?,
        }
    }
    Ok(output)
}

/// sysclib's sprintf (ordinal 19): `sprintf(buffer, format, ...)` writes the
/// formatted bytes and a NUL to BUFFER and gives their count without the NUL.
/// The format is the same as printf's, with its limits; nothing is written
/// when it fails.
pub fn sprintf(cpu: &mut Iop, memory: &mut Memory) -> Result<u32, StdioError> {
    let mut output = format(cpu, memory, cpu.r[5], 2)?;
    let count = output.0.len() as u32;
    output.0.push(0);
    let buffer = cpu.r[4];
    let (target, span) = mapped(buffer)?;
    if span < output.0.len() {
        return Err(StdioError::InvalidMemory {
            address: buffer,
            len: output.0.len(),
        });
    }
    memory
        .load(target, &output.0)
        .map_err(|_| StdioError::InvalidMemory {
            address: buffer,
            len: output.0.len(),
        })?;
    cpu.r[2] = count;
    Ok(count)
}

// This reads only ordinary IOP RAM/scratch. In particular, RAM's EE window
// (1c000000) is not an IOP pointer, and MMIO reads must never have side effects.
fn mapped(address: u32) -> Result<(u32, usize), StdioError> {
    let physical = if (0x8000_0000..0xc000_0000).contains(&address) {
        address & 0x1fff_ffff
    } else {
        address
    };
    match physical {
        0..=0x007f_ffff => {
            let offset = physical & 0x001f_ffff;
            Ok((0x1c00_0000 | offset, (0x0020_0000 - offset) as usize))
        }
        0x1f80_0000..=0x1f80_03ff => Ok((physical, (0x1f80_0400 - physical) as usize)),
        _ => Err(StdioError::InvalidMemory { address, len: 1 }),
    }
}

fn address(base: u32, offset: usize) -> Result<u32, StdioError> {
    u32::try_from(offset)
        .ok()
        .and_then(|offset| base.checked_add(offset))
        .ok_or(StdioError::InvalidMemory {
            address: base,
            len: offset,
        })
}

fn read_word(memory: &Memory, pointer: u32) -> Result<u32, StdioError> {
    if pointer & 3 != 0 {
        return Err(StdioError::MisalignedStack {
            address: pointer,
            alignment: 4,
        });
    }
    let (mapped, span) = mapped(pointer)?;
    if span < 4 {
        return Err(StdioError::InvalidMemory {
            address: pointer,
            len: 4,
        });
    }
    let bytes = memory
        .read(mapped, 4)
        .map_err(|_| StdioError::InvalidMemory {
            address: pointer,
            len: 4,
        })?;
    Ok(u32::from_le_bytes(
        bytes.try_into().expect("four-byte read"),
    ))
}

/// Does not include the terminating NUL. Precision-limited strings need not
/// terminate, and a zero precision deliberately does not dereference a pointer.
fn string(
    memory: &Memory,
    pointer: u32,
    limit: usize,
    require_nul: bool,
) -> Result<Vec<u8>, StdioError> {
    let mut bytes = Vec::new();
    while bytes.len() < limit {
        let guest = address(pointer, bytes.len())?;
        let (mapped, span) = mapped(guest)?;
        let count = span.min(limit - bytes.len());
        let data = memory
            .read(mapped, count)
            .map_err(|_| StdioError::InvalidMemory {
                address: guest,
                len: count,
            })?;
        if let Some(end) = data.iter().position(|&byte| byte == 0) {
            bytes.extend_from_slice(&data[..end]);
            return Ok(bytes);
        }
        bytes.extend_from_slice(data);
    }
    if require_nul {
        Err(StdioError::Unterminated {
            address: pointer,
            limit,
        })
    } else {
        Ok(bytes)
    }
}

struct Arguments<'a> {
    cpu: &'a Iop,
    memory: &'a Memory,
    slot: usize,
}
impl Arguments<'_> {
    fn word(&mut self) -> Result<u32, StdioError> {
        let slot = self.slot;
        self.slot += 1;
        if slot < 4 {
            return Ok(self.cpu.r[4 + slot]);
        }
        read_word(self.memory, address(self.cpu.r[29], slot * 4)?)
    }
    fn wide(&mut self) -> Result<u64, StdioError> {
        // o32 aligns argument slots, including the unused register a1/a3.
        self.slot = (self.slot + 1) & !1;
        if self.slot >= 4 && self.cpu.r[29] & 7 != 0 {
            return Err(StdioError::MisalignedStack {
                address: self.cpu.r[29],
                alignment: 8,
            });
        }
        let low = self.word()?;
        let high = self.word()?;
        Ok(u64::from(low) | (u64::from(high) << 32))
    }
}

#[derive(Clone, Copy, Default)]
struct Flags {
    left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    zero: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Length {
    Default,
    Char,
    Short,
    Long,
    LongLong,
    IntMax,
    Size,
    PtrDiff,
}
#[derive(Clone, Copy)]
enum Field {
    Number(usize),
    Argument,
}
#[derive(Clone, Copy)]
struct Spec {
    flags: Flags,
    width: Field,
    precision: Option<Field>,
    length: Length,
    conversion: u8,
}
enum Token {
    Literal(Vec<u8>),
    Conversion(Spec),
}

fn number(format: &[u8], cursor: &mut usize) -> Result<usize, StdioError> {
    let mut value = 0usize;
    while let Some(byte @ b'0'..=b'9') = format.get(*cursor) {
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(usize::from(byte - b'0')))
            .ok_or(StdioError::Limit {
                requested: usize::MAX,
                limit: MAX_OUTPUT_BYTES,
            })?;
        if value > MAX_OUTPUT_BYTES {
            return Err(StdioError::Limit {
                requested: value,
                limit: MAX_OUTPUT_BYTES,
            });
        }
        *cursor += 1;
    }
    Ok(value)
}

fn parse(format: &[u8]) -> Result<Vec<Token>, StdioError> {
    let mut tokens = Vec::new();
    let mut cursor = 0;
    while cursor < format.len() {
        if format[cursor] != b'%' {
            let start = cursor;
            while cursor < format.len() && format[cursor] != b'%' {
                cursor += 1;
            }
            tokens.push(Token::Literal(format[start..cursor].to_vec()));
            continue;
        }
        let offset = cursor;
        cursor += 1;
        if format.get(cursor) == Some(&b'%') {
            tokens.push(Token::Literal(vec![b'%']));
            cursor += 1;
            continue;
        }
        let mut flags = Flags::default();
        loop {
            match format.get(cursor) {
                Some(b'-') => flags.left = true,
                Some(b'+') => flags.plus = true,
                Some(b' ') => flags.space = true,
                Some(b'#') => flags.alternate = true,
                Some(b'0') => flags.zero = true,
                _ => break,
            }
            cursor += 1;
        }
        let width = if format.get(cursor) == Some(&b'*') {
            cursor += 1;
            Field::Argument
        } else {
            Field::Number(number(format, &mut cursor)?)
        };
        let precision = if format.get(cursor) == Some(&b'.') {
            cursor += 1;
            Some(if format.get(cursor) == Some(&b'*') {
                cursor += 1;
                Field::Argument
            } else {
                Field::Number(number(format, &mut cursor)?)
            })
        } else {
            None
        };
        let length = match format.get(cursor) {
            Some(b'h') => {
                cursor += 1;
                if format.get(cursor) == Some(&b'h') {
                    cursor += 1;
                    Length::Char
                } else {
                    Length::Short
                }
            }
            Some(b'l') => {
                cursor += 1;
                if format.get(cursor) == Some(&b'l') {
                    cursor += 1;
                    Length::LongLong
                } else {
                    Length::Long
                }
            }
            Some(b'j') => {
                cursor += 1;
                Length::IntMax
            }
            Some(b'z') => {
                cursor += 1;
                Length::Size
            }
            Some(b't') => {
                cursor += 1;
                Length::PtrDiff
            }
            _ => Length::Default,
        };
        let Some(&conversion) = format.get(cursor) else {
            return Err(StdioError::InvalidFormat { offset });
        };
        cursor += 1;
        if !matches!(
            conversion,
            b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'c' | b's' | b'p'
        ) {
            return Err(StdioError::Unsupported { offset, conversion });
        }
        if matches!(conversion, b'c' | b's' | b'p') && length != Length::Default {
            return Err(StdioError::Unsupported { offset, conversion });
        }
        tokens.push(Token::Conversion(Spec {
            flags,
            width,
            precision,
            length,
            conversion,
        }));
    }
    Ok(tokens)
}

struct Output(Vec<u8>);
impl Output {
    fn reserve(&self, count: usize) -> Result<(), StdioError> {
        let requested = self.0.len().saturating_add(count);
        if requested > MAX_OUTPUT_BYTES {
            Err(StdioError::Limit {
                requested,
                limit: MAX_OUTPUT_BYTES,
            })
        } else {
            Ok(())
        }
    }
    fn bytes(&mut self, bytes: &[u8]) -> Result<(), StdioError> {
        self.reserve(bytes.len())?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }
    fn repeat(&mut self, byte: u8, count: usize) -> Result<(), StdioError> {
        self.reserve(count)?;
        self.0.resize(self.0.len() + count, byte);
        Ok(())
    }
}

fn field(field: Field, arguments: &mut Arguments<'_>) -> Result<i64, StdioError> {
    Ok(match field {
        Field::Number(value) => value as i64,
        Field::Argument => i64::from(arguments.word()? as i32),
    })
}

fn format_conversion(
    spec: Spec,
    arguments: &mut Arguments<'_>,
    output: &mut Output,
) -> Result<(), StdioError> {
    let mut flags = spec.flags;
    let raw_width = field(spec.width, arguments)?;
    if raw_width < 0 {
        flags.left = true;
    }
    let width = raw_width.unsigned_abs() as usize;
    if width > MAX_OUTPUT_BYTES {
        return Err(StdioError::Limit {
            requested: width,
            limit: MAX_OUTPUT_BYTES,
        });
    }
    let precision = match spec.precision {
        Some(value) => {
            let value = field(value, arguments)?;
            if value < 0 {
                None
            } else {
                Some(value as usize)
            }
        }
        None => None,
    };
    if let Some(value) = precision
        && value > MAX_OUTPUT_BYTES
    {
        return Err(StdioError::Limit {
            requested: value,
            limit: MAX_OUTPUT_BYTES,
        });
    }
    if matches!(spec.conversion, b's' | b'c') {
        let value = arguments.word()?;
        let bytes = if spec.conversion == b'c' {
            vec![value as u8]
        } else {
            string(
                arguments.memory,
                value,
                precision.unwrap_or(MAX_OUTPUT_BYTES + 1),
                precision.is_none(),
            )?
        };
        let padding = width.saturating_sub(bytes.len());
        if !flags.left {
            output.repeat(b' ', padding)?;
        }
        output.bytes(&bytes)?;
        if flags.left {
            output.repeat(b' ', padding)?;
        }
        return Ok(());
    }
    let wide = matches!(spec.length, Length::LongLong | Length::IntMax);
    let raw = if wide {
        arguments.wide()?
    } else {
        u64::from(arguments.word()?)
    };
    let signed = matches!(spec.conversion, b'd' | b'i');
    let (value, negative) = if signed {
        let value = match spec.length {
            Length::Char => raw as i8 as i64,
            Length::Short => raw as i16 as i64,
            Length::LongLong | Length::IntMax => raw as i64,
            _ => raw as i32 as i64,
        };
        (value.unsigned_abs(), value < 0)
    } else {
        (
            match spec.length {
                Length::Char => u64::from(raw as u8),
                Length::Short => u64::from(raw as u16),
                _ => raw,
            },
            false,
        )
    };
    let base = match spec.conversion {
        b'o' => 8,
        b'x' | b'X' | b'p' => 16,
        _ => 10,
    };
    let alphabet = if spec.conversion == b'X' {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut digits = Vec::new();
    let mut remaining = value;
    if value != 0 || precision != Some(0) || spec.conversion == b'p' {
        loop {
            digits.push(alphabet[(remaining % base) as usize]);
            remaining /= base;
            if remaining == 0 {
                break;
            }
        }
        digits.reverse();
    }
    // Pointer spelling is a documented native profile: 0x plus exactly eight
    // lower-case digits for all pointers, including null (not host uintptr_t).
    let precision = if spec.conversion == b'p' {
        Some(8)
    } else {
        precision
    };
    let mut zeroes = precision.unwrap_or(0).saturating_sub(digits.len());
    if flags.alternate && base == 8 && zeroes == 0 && digits.first() != Some(&b'0') {
        zeroes = 1;
    }
    let prefix: &[u8] = if spec.conversion == b'p' || flags.alternate && base == 16 && value != 0 {
        if spec.conversion == b'X' {
            b"0X"
        } else {
            b"0x"
        }
    } else {
        b""
    };
    let sign = if negative {
        Some(b'-')
    } else if signed && flags.plus {
        Some(b'+')
    } else if signed && flags.space {
        Some(b' ')
    } else {
        None
    };
    let padding =
        width.saturating_sub(digits.len() + zeroes + prefix.len() + usize::from(sign.is_some()));
    let pad_zero = flags.zero && !flags.left && precision.is_none();
    if !flags.left && !pad_zero {
        output.repeat(b' ', padding)?;
    }
    if let Some(sign) = sign {
        output.bytes(&[sign])?;
    }
    output.bytes(prefix)?;
    if pad_zero {
        output.repeat(b'0', padding)?;
    }
    output.repeat(b'0', zeroes)?;
    output.bytes(&digits)?;
    if flags.left {
        output.repeat(b' ', padding)?;
    }
    Ok(())
}
