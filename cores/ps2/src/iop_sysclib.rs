//! Pure, bounded sysclib imports for guest IOP modules.
//!
//! Ordinals and ABI: ps2sdk iop/system/sysclib/src/exports.tab and
//! iop/system/sysclib/include/sysclib.h. Byte/string semantics follow its
//! musl/string implementations. strtol uses the default PS2SDK profile's
//! embeddedartistry semantics (32-bit long, binary prefixes, no errno state).
//! This is an independently written backend;
//! scheduling, import trampolines, formatting and the IOP kernel are separate.
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sysclib/src/exports.tab>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sysclib/include/sysclib.h>

use crate::{Memory, iop::Iop};
use std::fmt;

pub const MAX_WORK_BYTES: usize = 2 * 1024 * 1024;
/// Reserved native BIOS RAM, separate from code thunks, stacks and the heap.
pub const CTYPE_TABLE_ADDRESS: u32 = 0x0000_c100;
pub const CTYPE_TABLE_BYTES: usize = 256;
const RAM_BYTES: u32 = 2 * 1024 * 1024;

/// Populate the native BIOS's actual, guest-readable and writable ctype table.
///
/// SDK ABI: ordinal 8 takes a `char` and returns its classification byte;
/// ordinal 9 returns the table pointer. The ASCII masks follow its default
/// table, including space=0x18, TAB=0x08, digits=0x04, and DEL=0x20:
/// <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sysclib/src/nonstd/ctype.c>
/// <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sysclib/include/ctype.h>
///
/// That SDK table has 128 entries yet indexes `(unsigned char)character`.
/// Our explicit native locale profile extends it to 256 entries, with zero
/// classification for bytes >=128, instead of relying on out-of-bounds data.
/// There is no EOF slot: the `char` ABI truncates -1 to byte 255. This is not
/// the libc `isalpha(int)` API and does not claim a Sony ROM's high-byte data.
pub fn initialize(memory: &mut Memory) -> Result<(), ImportError> {
    let table: [u8; CTYPE_TABLE_BYTES] = std::array::from_fn(|index| match index {
        0..=8 | 14..=31 | 127 => 0x20,
        9..=13 => 0x08,
        32 => 0x18,
        48..=57 => 0x04,
        65..=70 => 0x41,
        71..=90 => 0x01,
        97..=102 => 0x42,
        103..=122 => 0x02,
        33..=126 => 0x10,
        _ => 0,
    });
    Call { ordinal: 9 }.write(memory, CTYPE_TABLE_ADDRESS, &table)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    Unsupported {
        ordinal: u16,
        args: [u32; 4],
    },
    InvalidMemory {
        ordinal: u16,
        address: u32,
        len: usize,
    },
    Unterminated {
        ordinal: u16,
        address: u32,
        limit: usize,
    },
    Limit {
        ordinal: u16,
        requested: usize,
        limit: usize,
    },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { ordinal, args } => {
                write!(
                    f,
                    "unsupported IOP sysclib import {ordinal}, args={args:#010x?}"
                )
            }
            Self::InvalidMemory {
                ordinal,
                address,
                len,
            } => write!(
                f,
                "IOP sysclib import {ordinal}: invalid RAM/scratch access {address:#010x} ({len} bytes)"
            ),
            Self::Unterminated {
                ordinal,
                address,
                limit,
            } => write!(
                f,
                "IOP sysclib import {ordinal}: unterminated string at {address:#010x} within {limit} bytes"
            ),
            Self::Limit {
                ordinal,
                requested,
                limit,
            } => write!(
                f,
                "IOP sysclib import {ordinal}: {requested} bytes exceed work limit {limit}"
            ),
        }
    }
}
impl std::error::Error for ImportError {}

#[derive(Clone, Copy)]
struct Span {
    mapped: u32,
    len: usize,
}

#[derive(Clone, Copy)]
struct Call {
    ordinal: u16,
}

impl Call {
    fn invalid(self, address: u32, len: usize) -> ImportError {
        ImportError::InvalidMemory {
            ordinal: self.ordinal,
            address,
            len,
        }
    }
    fn limit(self, requested: usize) -> ImportError {
        ImportError::Limit {
            ordinal: self.ordinal,
            requested,
            limit: MAX_WORK_BYTES,
        }
    }
    fn count(self, count: u32) -> Result<usize, ImportError> {
        let count = count as usize;
        if count > MAX_WORK_BYTES {
            return Err(self.limit(count));
        }
        Ok(count)
    }

    // Resolve the same physical RAM/scratch views as the IOP CPU. In
    // particular, an EE RAM pointer or the EE's 1c000000 IOP window is not an
    // IOP pointer. Splitting at RAM mirror boundaries preserves real aliases.
    fn chunk(self, address: u32) -> Result<Span, ImportError> {
        let physical = if (0x8000_0000..0xc000_0000).contains(&address) {
            address & 0x1fff_ffff
        } else {
            address
        };
        match physical {
            0..=0x007f_ffff => {
                let offset = physical & (RAM_BYTES - 1);
                Ok(Span {
                    mapped: 0x1c00_0000 | offset,
                    len: (RAM_BYTES - offset) as usize,
                })
            }
            0x1f80_0000..=0x1f80_03ff => Ok(Span {
                mapped: physical,
                len: (0x1f80_0400 - physical) as usize,
            }),
            _ => Err(self.invalid(address, 1)),
        }
    }

    fn address(self, base: u32, offset: usize) -> Result<u32, ImportError> {
        base.checked_add(offset as u32)
            .ok_or_else(|| self.invalid(base, offset))
    }

    fn spans(self, memory: &Memory, address: u32, len: usize) -> Result<Vec<Span>, ImportError> {
        if len > MAX_WORK_BYTES {
            return Err(self.limit(len));
        }
        if u64::from(address) + len as u64 > u64::from(u32::MAX) + 1 {
            return Err(self.invalid(address, len));
        }
        let mut spans = Vec::new();
        let mut done = 0;
        while done < len {
            let guest = self.address(address, done)?;
            let mut span = self.chunk(guest)?;
            span.len = span.len.min(len - done);
            memory
                .read(span.mapped, span.len)
                .map_err(|_| self.invalid(guest, span.len))?;
            done += span.len;
            spans.push(span);
        }
        Ok(spans)
    }

    fn read(self, memory: &Memory, address: u32, len: usize) -> Result<Vec<u8>, ImportError> {
        let spans = self.spans(memory, address, len)?;
        let mut bytes = Vec::with_capacity(len);
        for span in spans {
            bytes.extend_from_slice(
                memory
                    .read(span.mapped, span.len)
                    .map_err(|_| self.invalid(address, len))?,
            );
        }
        Ok(bytes)
    }

    fn commit(self, memory: &mut Memory, spans: &[Span], bytes: &[u8]) -> Result<(), ImportError> {
        let mut offset = 0;
        for span in spans {
            // Every span is prevalidated writable RAM/scratch. There are no
            // callbacks or MMIO side effects between validation and commit.
            memory
                .load(span.mapped, &bytes[offset..offset + span.len])
                .map_err(|_| self.invalid(span.mapped, span.len))?;
            offset += span.len;
        }
        Ok(())
    }

    fn write(self, memory: &mut Memory, address: u32, bytes: &[u8]) -> Result<(), ImportError> {
        let spans = self.spans(memory, address, bytes.len())?;
        self.commit(memory, &spans, bytes)
    }

    fn copy(
        self,
        memory: &mut Memory,
        dest: u32,
        source: u32,
        count: u32,
    ) -> Result<(), ImportError> {
        let count = self.count(count)?;
        let spans = self.spans(memory, dest, count)?;
        let bytes = self.read(memory, source, count)?;
        // Staging provides memmove/bcopy overlap semantics, including physical
        // aliases. memcpy callers still have its normal non-overlap contract.
        self.commit(memory, &spans, &bytes)
    }

    /// Includes a found NUL. A bounded prefix may legally reach its limit
    /// without NUL (strncpy/strncat); an unbounded string must terminate.
    fn string(
        self,
        memory: &Memory,
        address: u32,
        limit: usize,
        require_nul: bool,
    ) -> Result<Vec<u8>, ImportError> {
        let mut bytes = Vec::new();
        while bytes.len() < limit {
            let guest = self.address(address, bytes.len())?;
            let span = self.chunk(guest)?;
            let count = span.len.min(limit - bytes.len());
            let data = memory
                .read(span.mapped, count)
                .map_err(|_| self.invalid(guest, count))?;
            if let Some(end) = data.iter().position(|&byte| byte == 0) {
                bytes.extend_from_slice(&data[..=end]);
                return Ok(bytes);
            }
            bytes.extend_from_slice(data);
        }
        if require_nul {
            Err(ImportError::Unterminated {
                ordinal: self.ordinal,
                address,
                limit,
            })
        } else {
            Ok(bytes)
        }
    }

    fn compare(
        self,
        memory: &Memory,
        left: u32,
        right: u32,
        bound: Option<usize>,
    ) -> Result<u32, ImportError> {
        let limit = bound.unwrap_or(MAX_WORK_BYTES);
        let mut done = 0;
        while done < limit {
            let lhs = self.address(left, done)?;
            let rhs = self.address(right, done)?;
            let a = self.chunk(lhs)?;
            let b = self.chunk(rhs)?;
            let count = a.len.min(b.len).min(limit - done);
            let a = memory
                .read(a.mapped, count)
                .map_err(|_| self.invalid(lhs, count))?;
            let b = memory
                .read(b.mapped, count)
                .map_err(|_| self.invalid(rhs, count))?;
            for (&a, &b) in a.iter().zip(b) {
                if a != b || a == 0 {
                    return Ok((i32::from(a) - i32::from(b)) as u32);
                }
            }
            done += count;
        }
        if bound.is_some() {
            Ok(0)
        } else {
            Err(ImportError::Unterminated {
                ordinal: self.ordinal,
                address: left,
                limit,
            })
        }
    }

    fn concatenate(
        self,
        memory: &mut Memory,
        dest: u32,
        source: u32,
        bound: Option<usize>,
    ) -> Result<(), ImportError> {
        let mut bytes = self.string(memory, dest, MAX_WORK_BYTES, true)?;
        bytes.pop();
        let mut source = self.string(
            memory,
            source,
            bound.unwrap_or(MAX_WORK_BYTES),
            bound.is_none(),
        )?;
        if source.last() == Some(&0) {
            source.pop();
        }
        let total = bytes.len() + source.len() + 1;
        if total > MAX_WORK_BYTES {
            return Err(self.limit(total));
        }
        bytes.extend_from_slice(&source);
        bytes.push(0);
        self.write(memory, dest, &bytes)
    }

    fn strtol(
        self,
        memory: &mut Memory,
        source: u32,
        endptr: u32,
        base: i32,
    ) -> Result<u32, ImportError> {
        let target = if endptr == 0 {
            Vec::new()
        } else {
            if endptr & 3 != 0 {
                return Err(self.invalid(endptr, 4));
            }
            self.spans(memory, endptr, 4)?
        };
        // The default PS2SDK implementation explicitly checks these bases
        // before dereferencing nptr, sets endptr=nptr and returns zero.
        let (value, end) = if !(0..=36).contains(&base) {
            (0, 0)
        } else {
            let bytes = self.string(memory, source, MAX_WORK_BYTES, true)?;
            parse_long(&bytes, base as u32)
        };
        if endptr != 0 {
            self.commit(memory, &target, &self.address(source, end)?.to_le_bytes())?;
        }
        Ok(value)
    }
}

/// Facts from PS2SDK's default embeddedartistry_libc/stdlib/strtol.c.
/// This also preserves its accepted base1 (zero digits only) and returns the
/// original pointer when a prefix/sign consumes no digits. Overflow clamps,
/// but scanning continues to the first invalid digit for an accurate endptr.
fn parse_long(bytes: &[u8], mut base: u32) -> (u32, usize) {
    let mut cursor = 0;
    while matches!(bytes.get(cursor), Some(b' ' | b'\t'..=b'\r')) {
        cursor += 1;
    }
    let negative = bytes.get(cursor) == Some(&b'-');
    if matches!(bytes.get(cursor), Some(b'+' | b'-')) {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'0') {
        if (base == 0 || base == 16) && matches!(bytes.get(cursor + 1), Some(b'x' | b'X')) {
            base = 16;
            cursor += 2;
        } else if (base == 0 || base == 2) && matches!(bytes.get(cursor + 1), Some(b'b' | b'B')) {
            base = 2;
            cursor += 2;
        }
    }
    if base == 0 {
        base = if bytes.get(cursor) == Some(&b'0') {
            8
        } else {
            10
        };
    }
    let first = cursor;
    let limit = if negative {
        0x8000_0000u64
    } else {
        0x7fff_ffff
    };
    let mut magnitude = 0u64;
    let mut overflow = false;
    while let Some(&byte) = bytes.get(cursor) {
        let digit = match byte {
            b'0'..=b'9' => u32::from(byte - b'0'),
            b'A'..=b'Z' => u32::from(byte - b'A') + 10,
            b'a'..=b'z' => u32::from(byte - b'a') + 10,
            _ => break,
        };
        if digit >= base {
            break;
        }
        if !overflow {
            let next = magnitude * u64::from(base) + u64::from(digit);
            overflow = next > limit;
            if !overflow {
                magnitude = next;
            }
        }
        cursor += 1;
    }
    if cursor == first {
        return (0, 0);
    }
    let magnitude = if overflow {
        limit as u32
    } else {
        magnitude as u32
    };
    (
        if negative {
            0u32.wrapping_sub(magnitude)
        } else {
            magnitude
        },
        cursor,
    )
}

/// Invoke a verified sysclib export using IOP a0..a3. Success changes only v0
/// and the function's destination bytes; void exports preserve v0. Errors
/// leave registers and guest memory unchanged. This never advances PC/time.
pub fn invoke(ordinal: u16, cpu: &mut Iop, memory: &mut Memory) -> Result<(), ImportError> {
    let [a0, a1, a2, a3] = std::array::from_fn(|i| cpu.r[4 + i]);
    let call = Call { ordinal };
    let value = match ordinal {
        // _toupper and _tolower: the letter in the other case, anything else as it came.
        6 => Some(if (u32::from(b'a')..=u32::from(b'z')).contains(&a0) {
            a0 - 32
        } else {
            a0
        }),
        7 => Some(if (u32::from(b'A')..=u32::from(b'Z')).contains(&a0) {
            a0 + 32
        } else {
            a0
        }),
        8 => Some(u32::from(
            call.read(memory, CTYPE_TABLE_ADDRESS + u32::from(a0 as u8), 1)?[0],
        )),
        9 => Some(CTYPE_TABLE_ADDRESS),
        10 => {
            let bytes = call.read(memory, a0, call.count(a2)?)?;
            Some(match bytes.iter().position(|&byte| byte == a1 as u8) {
                Some(offset) => call.address(a0, offset)?,
                None => 0,
            })
        }
        11 | 15 => {
            let count = call.count(a2)?;
            let left = call.read(memory, a0, count)?;
            let right = call.read(memory, a1, count)?;
            Some(
                left.iter()
                    .zip(right)
                    .find_map(|(&a, b)| (a != b).then_some((i32::from(a) - i32::from(b)) as u32))
                    .unwrap_or(0),
            )
        }
        12 | 13 => {
            call.copy(memory, a0, a1, a2)?;
            Some(a0)
        }
        14 => {
            let count = call.count(a2)?;
            let spans = call.spans(memory, a0, count)?;
            call.commit(memory, &spans, &vec![a1 as u8; count])?;
            Some(a0)
        }
        16 => {
            call.copy(memory, a1, a0, a2)?;
            None // bcopy(source, destination, count) is void.
        }
        17 => {
            let count = call.count(a1)?;
            let spans = call.spans(memory, a0, count)?;
            call.commit(memory, &spans, &vec![0; count])?;
            None // bzero is void.
        }
        20 | 28 => {
            let bound = if ordinal == 28 {
                Some(call.count(a2)?)
            } else {
                None
            };
            call.concatenate(memory, a0, a1, bound)?;
            Some(a0)
        }
        21 | 25 | 26 | 32 => {
            let bytes = call.string(memory, a0, MAX_WORK_BYTES, true)?;
            let at = if ordinal == 26 || ordinal == 32 {
                bytes.iter().rposition(|&byte| byte == a1 as u8)
            } else {
                bytes.iter().position(|&byte| byte == a1 as u8)
            };
            Some(match at {
                Some(offset) => call.address(a0, offset)?,
                None => 0,
            })
        }
        // strcspn, strspn: how far the string goes with no byte (24) or only bytes (33) of the set.
        24 | 33 => {
            let text = call.string(memory, a0, MAX_WORK_BYTES, true)?;
            let set = call.string(memory, a1, MAX_WORK_BYTES, true)?;
            let (text, set) = (&text[..text.len() - 1], &set[..set.len() - 1]);
            let span = text
                .iter()
                .take_while(|byte| set.contains(byte) == (ordinal == 33))
                .count();
            Some(span as u32)
        }
        // strpbrk: the first byte of the string that is in the set.
        31 => {
            let text = call.string(memory, a0, MAX_WORK_BYTES, true)?;
            let set = call.string(memory, a1, MAX_WORK_BYTES, true)?;
            let (text, set) = (&text[..text.len() - 1], &set[..set.len() - 1]);
            Some(match text.iter().position(|byte| set.contains(byte)) {
                Some(offset) => call.address(a0, offset)?,
                None => 0,
            })
        }
        // strstr: the first place the second string occurs in the first (at once for an empty one).
        34 => {
            let text = call.string(memory, a0, MAX_WORK_BYTES, true)?;
            let needle = call.string(memory, a1, MAX_WORK_BYTES, true)?;
            let (text, needle) = (&text[..text.len() - 1], &needle[..needle.len() - 1]);
            let at = if needle.is_empty() {
                Some(0)
            } else {
                text.windows(needle.len())
                    .position(|window| window == needle)
            };
            Some(match at {
                Some(offset) => call.address(a0, offset)?,
                None => 0,
            })
        }
        22 => Some(call.compare(memory, a0, a1, None)?),
        23 => {
            let bytes = call.string(memory, a1, MAX_WORK_BYTES, true)?;
            call.write(memory, a0, &bytes)?;
            Some(a0)
        }
        27 => Some((call.string(memory, a0, MAX_WORK_BYTES, true)?.len() - 1) as u32),
        29 => Some(call.compare(memory, a0, a1, Some(call.count(a2)?))?),
        30 => {
            let count = call.count(a2)?;
            let spans = call.spans(memory, a0, count)?;
            let source = call.string(memory, a1, count, false)?;
            let mut bytes = vec![0; count];
            bytes[..source.len()].copy_from_slice(&source);
            call.commit(memory, &spans, &bytes)?;
            Some(a0)
        }
        36 | 38 => Some(call.strtol(memory, a0, a1, a2 as i32)?),
        40 => {
            // Non-standard byte count: only complete aligned u32 words.
            let count = a2 & !3;
            call.count(count)?;
            if count != 0 {
                if a0 & 3 != 0 {
                    return Err(call.invalid(a0, 4));
                }
                if a1 & 3 != 0 {
                    return Err(call.invalid(a1, 4));
                }
            }
            call.copy(memory, a0, a1, count)?;
            Some(a0)
        }
        41 => {
            let count = call.count(a2 & !3)?;
            if count != 0 && a0 & 3 != 0 {
                return Err(call.invalid(a0, 4));
            }
            let spans = call.spans(memory, a0, count)?;
            let mut bytes = vec![0; count];
            for word in bytes.chunks_exact_mut(4) {
                word.copy_from_slice(&a1.to_le_bytes());
            }
            call.commit(memory, &spans, &bytes)?;
            Some(a0)
        }
        _ => {
            return Err(ImportError::Unsupported {
                ordinal,
                args: [a0, a1, a2, a3],
            });
        }
    };
    if let Some(value) = value {
        cpu.r[2] = value;
    }
    Ok(())
}
