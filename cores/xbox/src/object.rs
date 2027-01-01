//! Checked Xbox counted ANSI names and OBJECT_ATTRIBUTES.
//!
//! nxdk's CC0 xboxkrnl.h defines 8-byte OBJECT_STRING and 12-byte
//! OBJECT_ATTRIBUTES. These are not desktop NT Unicode/security structures.
//! No filesystem operation or host path conversion happens here.

use crate::memory::{Memory, MemoryError};

pub const MAX_NAME_BYTES: usize = 4096;
pub const OBJ_CASE_INSENSITIVE: u32 = 0x40;
pub const DOS_DEVICES_DIRECTORY: u32 = 0xffff_fffd;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountedName {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: u32,
    /// Exactly Length bytes. Non-UTF8 and embedded NUL bytes are preserved;
    /// the object manager/filesystem decides whether a name is admissible.
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectAttributes {
    pub root_directory: u32,
    pub name: Option<CountedName>,
    pub attributes: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ObjectError {
    Memory(MemoryError),
    Invalid(&'static str),
    NameTooLong,
}

impl From<MemoryError> for ObjectError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl std::fmt::Display for ObjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "object-name guest memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid object name: {reason}"),
            Self::NameTooLong => f.write_str("object name exceeds the bounded name length"),
        }
    }
}

impl std::error::Error for ObjectError {}

fn uppercase(byte: u8) -> u8 {
    // Fixed Xbox byte profile documented by Cxbx's RtlUpperChar316:
    // <https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/master/src/core/kernel/exports/EmuKrnlRtl.cpp>.
    // No host locale or Unicode expansion participates in counted ANSI equality.
    match byte {
        b'a'..=b'z' | 0xe0..=0xf6 | 0xf8..=0xfe => byte ^ 0x20,
        0xff => b'?',
        _ => byte,
    }
}

/// RtlEqualString compares the counted bytes, including embedded NUL.
/// MaximumLength is irrelevant. Length mismatch or empty strings need no
/// Buffer read, unlike the stricter filesystem-name parser below.
pub fn equal_strings(
    memory: &Memory,
    left: u32,
    right: u32,
    case_insensitive: bool,
) -> Result<bool, ObjectError> {
    if left == 0 || right == 0 {
        return Err(ObjectError::Invalid("null counted string pointer"));
    }
    let length = memory.read16(left)?;
    if length != memory.read16(right)? {
        return Ok(false);
    }
    if length == 0 {
        return Ok(true);
    }
    let buffer = |address: u32| -> Result<u32, ObjectError> {
        let at = address.checked_add(4).ok_or(MemoryError::AddressOverflow)?;
        Ok(memory.read32(at)?)
    };
    let (left_buffer, right_buffer) = (buffer(left)?, buffer(right)?);
    for index in 0..u32::from(length) {
        let read = |address: u32| -> Result<u8, ObjectError> {
            let at = address
                .checked_add(index)
                .ok_or(MemoryError::AddressOverflow)?;
            Ok(memory.read8(at)?)
        };
        let (mut a, mut b) = (read(left_buffer)?, read(right_buffer)?);
        if case_insensitive {
            (a, b) = (uppercase(a), uppercase(b));
        }
        if a != b {
            return Ok(false);
        }
    }
    Ok(true)
}

/// RtlInitAnsiString initializes an alias to a guest C string; it does not
/// copy its content. The supported range is 0..=65534 bytes, so Length and
/// MaximumLength (including NUL) both fit USHORT. Longer sources stop
/// explicitly: historical Xbox/NT references differ on wrap vs saturation.
/// Normal/null source semantics:
/// <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdm/nf-wdm-rtlinitansistring>.
pub fn initialize_ansi_string(
    memory: &mut Memory,
    destination: u32,
    source: u32,
) -> Result<(), ObjectError> {
    if destination == 0 {
        return Err(ObjectError::Invalid("null destination string pointer"));
    }
    memory.check_write(destination, 8)?;
    let (length, maximum) = if source == 0 {
        (0_u16, 0_u16)
    } else {
        let mut length = 0_u16;
        loop {
            let at = source
                .checked_add(u32::from(length))
                .ok_or(MemoryError::AddressOverflow)?;
            if memory.read8(at)? == 0 {
                break (length, length + 1);
            }
            if length == u16::MAX - 1 {
                return Err(ObjectError::NameTooLong);
            }
            length += 1;
        }
    };
    let mut header = [0; 8];
    header[..2].copy_from_slice(&length.to_le_bytes());
    header[2..4].copy_from_slice(&maximum.to_le_bytes());
    header[4..].copy_from_slice(&source.to_le_bytes());
    memory.write_bytes(destination, &header)?;
    Ok(())
}

pub fn read_name(memory: &Memory, address: u32) -> Result<CountedName, ObjectError> {
    if address == 0 {
        return Err(ObjectError::Invalid("null OBJECT_STRING pointer"));
    }
    let mut header = [0; 8];
    memory.read_bytes(address, &mut header)?;
    let length = u16::from_le_bytes(header[..2].try_into().unwrap());
    let maximum_length = u16::from_le_bytes(header[2..4].try_into().unwrap());
    let buffer = u32::from_le_bytes(header[4..].try_into().unwrap());
    if length > maximum_length {
        return Err(ObjectError::Invalid("Length exceeds MaximumLength"));
    }
    if usize::from(length) > MAX_NAME_BYTES {
        return Err(ObjectError::NameTooLong);
    }
    if length != 0 && buffer == 0 {
        return Err(ObjectError::Invalid("null nonempty name buffer"));
    }
    let mut bytes = vec![0; usize::from(length)];
    if length != 0 {
        memory.read_bytes(buffer, &mut bytes)?;
    }
    Ok(CountedName {
        length,
        maximum_length,
        buffer,
        bytes,
    })
}

pub fn read_attributes(memory: &Memory, address: u32) -> Result<ObjectAttributes, ObjectError> {
    if address == 0 {
        return Err(ObjectError::Invalid("null OBJECT_ATTRIBUTES pointer"));
    }
    let mut bytes = [0; 12];
    memory.read_bytes(address, &mut bytes)?;
    let root_directory = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    let name_address = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    let attributes = u32::from_le_bytes(bytes[8..].try_into().unwrap());
    let name = if name_address == 0 {
        None
    } else {
        Some(read_name(memory, name_address)?)
    };
    Ok(ObjectAttributes {
        root_directory,
        name,
        attributes,
    })
}
