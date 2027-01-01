//! Bounded host reads of a PS2 ELF or the BOOT2 executable in an ISO9660 image.
//! Directory/extent checks follow the existing PSP host adapter and ECMA-119.
//! Loading BOOT2 is a diagnostic entry point; it does not implement the PS2 BIOS.

use std::io::{self, Read, Seek, SeekFrom};

const SECTOR: u64 = 2048;
const MAX_PROGRAM: u64 = 64 * 1024 * 1024;
const MAX_DIRECTORY: u64 = 1024 * 1024;
const MAX_DESCRIPTORS: u64 = 256;
const MAX_CONFIG: u64 = 64 * 1024;

#[derive(Debug)]
pub struct Program {
    pub bytes: Vec<u8>,
    pub source: String,
}

#[derive(Debug)]
pub enum InputError {
    Io(io::Error),
    Invalid(&'static str),
    Unsupported(&'static str),
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Invalid(reason) => write!(f, "invalid PS2 input: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported PS2 input: {reason}"),
        }
    }
}

impl std::error::Error for InputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for InputError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: u64,
    size: u64,
    directory: bool,
}

#[derive(Clone, Copy, Debug)]
struct Volume {
    size: u64,
    sequence: u16,
}

/// Read only the boot configuration, directory metadata and selected ELF.
/// Disc assets are not read, and the complete image is never held in memory.
pub fn read_program<R: Read + Seek>(input: &mut R) -> Result<Program, InputError> {
    let size = input.seek(SeekFrom::End(0))?;
    if size < 4 {
        return Err(InputError::Invalid("missing ELF or disc header"));
    }
    let mut magic = [0; 4];
    read_at(input, 0, &mut magic)?;
    if &magic == b"\x7fELF" {
        return Ok(Program {
            bytes: read_program_extent(input, 0, size)?,
            source: "ELF".into(),
        });
    }
    if matches!(&magic, b"MCom" | b"CISO" | b"ZISO") {
        return Err(InputError::Unsupported(
            "compressed image requires a supported sector adapter",
        ));
    }
    let (volume, root) = read_volume(input, size)?;
    let config = find_entries(input, volume, root, &[b"SYSTEM.CNF"])?[0]
        .ok_or(InputError::Invalid("ISO is missing SYSTEM.CNF"))?;
    if config.directory || config.size == 0 || config.size > MAX_CONFIG {
        return Err(InputError::Invalid(
            "SYSTEM.CNF is not a small nonempty file",
        ));
    }
    let mut config_bytes = vec![0; config.size as usize];
    read_at(input, config.offset, &mut config_bytes)?;
    let path = boot_path(&config_bytes)?;
    let mut entry = root;
    for component in path.split('/') {
        entry = find_entries(input, volume, entry, &[component.as_bytes()])?[0]
            .ok_or(InputError::Invalid("BOOT2 executable path is missing"))?;
    }
    if entry.directory {
        return Err(InputError::Invalid("BOOT2 executable is a directory"));
    }
    let bytes = read_program_extent(input, entry.offset, entry.size)?;
    if !bytes.starts_with(b"\x7fELF") {
        return Err(InputError::Unsupported("BOOT2 executable is not an ELF"));
    }
    Ok(Program {
        bytes,
        source: path,
    })
}

fn boot_path(bytes: &[u8]) -> Result<String, InputError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| InputError::Invalid("SYSTEM.CNF is not UTF-8/ASCII"))?;
    let mut boot = None;
    for line in text.trim_end_matches('\0').lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("BOOT2") {
            continue;
        }
        if boot.is_some() {
            return Err(InputError::Invalid("duplicate BOOT2 configuration"));
        }
        let value = value.trim();
        let (device, path) = value
            .split_once(':')
            .ok_or(InputError::Invalid("BOOT2 has no CD device prefix"))?;
        if !device.eq_ignore_ascii_case("cdrom0") && !device.eq_ignore_ascii_case("cdrom") {
            return Err(InputError::Unsupported("BOOT2 device is not cdrom0/cdrom"));
        }
        let path = path.replace('\\', "/");
        let path = path.trim_start_matches('/');
        if path.is_empty()
            || path.len() > 1024
            || path.split('/').count() > 32
            || path.bytes().any(|b| b < 32 || b == b':' || b == b'"')
            || path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(InputError::Invalid("invalid BOOT2 internal path"));
        }
        boot = Some(path.to_owned());
    }
    boot.ok_or(InputError::Invalid("SYSTEM.CNF is missing BOOT2"))
}

fn read_at<R: Read + Seek>(input: &mut R, offset: u64, bytes: &mut [u8]) -> Result<(), InputError> {
    input.seek(SeekFrom::Start(offset))?;
    input.read_exact(bytes)?;
    Ok(())
}

fn read_program_extent<R: Read + Seek>(
    input: &mut R,
    offset: u64,
    size: u64,
) -> Result<Vec<u8>, InputError> {
    if size == 0 {
        return Err(InputError::Invalid("empty executable"));
    }
    if size > MAX_PROGRAM {
        return Err(InputError::Unsupported(
            "executable exceeds the 64 MiB limit",
        ));
    }
    let mut bytes = vec![0; size as usize];
    read_at(input, offset, &mut bytes)?;
    Ok(bytes)
}

fn both_u16(bytes: &[u8]) -> Result<u16, InputError> {
    let value = u16::from_le_bytes([bytes[0], bytes[1]]);
    if value != u16::from_be_bytes([bytes[2], bytes[3]]) {
        return Err(InputError::Invalid("ISO little/big-endian fields disagree"));
    }
    Ok(value)
}

fn both_u32(bytes: &[u8]) -> Result<u32, InputError> {
    let value = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    if value != u32::from_be_bytes(bytes[4..8].try_into().unwrap()) {
        return Err(InputError::Invalid("ISO little/big-endian fields disagree"));
    }
    Ok(value)
}

fn read_volume<R: Read + Seek>(
    input: &mut R,
    input_size: u64,
) -> Result<(Volume, Entry), InputError> {
    let mut primary = None;
    let mut descriptor = [0; SECTOR as usize];
    for index in 16..16 + MAX_DESCRIPTORS {
        let offset = index * SECTOR;
        if offset + SECTOR > input_size {
            return Err(InputError::Invalid(
                "truncated ISO volume descriptor sequence",
            ));
        }
        if primary.is_some_and(|(volume, _): (Volume, Entry)| offset + SECTOR > volume.size) {
            return Err(InputError::Invalid("ISO descriptor is outside its volume"));
        }
        read_at(input, offset, &mut descriptor)?;
        if &descriptor[1..6] != b"CD001" || descriptor[6] != 1 {
            return Err(InputError::Invalid(
                "missing ISO9660 descriptor signature/version",
            ));
        }
        match descriptor[0] {
            0 | 2 | 3 => {} // Boot/supplementary/partition descriptors.
            1 => {
                if primary.is_some() {
                    return Err(InputError::Unsupported("multiple ISO primary descriptors"));
                }
                if !matches!(descriptor[881], 1) {
                    return Err(InputError::Unsupported(
                        "ISO file structure version is not 1",
                    ));
                }
                if both_u16(&descriptor[128..132])? != SECTOR as u16 {
                    return Err(InputError::Unsupported(
                        "ISO logical block size is not 2048 bytes",
                    ));
                }
                let sectors = both_u32(&descriptor[80..88])?;
                let volume = Volume {
                    size: u64::from(sectors) * SECTOR,
                    sequence: both_u16(&descriptor[124..128])?,
                };
                if volume.size > input_size || offset + SECTOR > volume.size {
                    return Err(InputError::Invalid("ISO volume length exceeds its image"));
                }
                if both_u16(&descriptor[120..124])? != 1 || volume.sequence != 1 {
                    return Err(InputError::Unsupported("multi-volume ISO images"));
                }
                let (root, name) = parse_record(&descriptor[156..190], volume)?;
                if !root.directory || name != [0] || descriptor[156] != 34 {
                    return Err(InputError::Invalid("invalid ISO root directory record"));
                }
                primary = Some((volume, root));
            }
            255 => {
                return primary.ok_or(InputError::Invalid("ISO has no primary volume descriptor"));
            }
            _ => return Err(InputError::Invalid("unknown ISO volume descriptor type")),
        }
    }
    Err(InputError::Unsupported(
        "ISO descriptor sequence exceeds 256 sectors",
    ))
}

fn parse_record(bytes: &[u8], volume: Volume) -> Result<(Entry, &[u8]), InputError> {
    if bytes.len() < 34 {
        return Err(InputError::Invalid("truncated ISO directory record"));
    }
    let length = usize::from(bytes[0]);
    let name_length = usize::from(bytes[32]);
    let minimum = 33 + name_length + usize::from(name_length.is_multiple_of(2));
    if name_length == 0 || length < minimum || length > bytes.len() || length % 2 != 0 {
        return Err(InputError::Invalid("invalid ISO directory record width"));
    }
    if bytes[1] != 0 {
        return Err(InputError::Unsupported("ISO extended attribute records"));
    }
    if bytes[26] != 0 || bytes[27] != 0 {
        return Err(InputError::Unsupported("interleaved ISO files"));
    }
    if bytes[25] & 0x80 != 0 {
        return Err(InputError::Unsupported("multi-extent ISO files"));
    }
    if both_u16(&bytes[28..32])? != volume.sequence {
        return Err(InputError::Unsupported(
            "ISO extent refers to another volume",
        ));
    }
    let entry = Entry {
        offset: u64::from(both_u32(&bytes[2..10])?) * SECTOR,
        size: u64::from(both_u32(&bytes[10..18])?),
        directory: bytes[25] & 2 != 0,
    };
    if entry.offset > volume.size || entry.size > volume.size - entry.offset {
        return Err(InputError::Invalid("ISO extent is outside its volume"));
    }
    Ok((entry, &bytes[33..33 + name_length]))
}

fn name_matches(name: &[u8], expected: &[u8]) -> bool {
    fn versionless(name: &[u8]) -> Option<&[u8]> {
        if let Some(separator) = name.iter().position(|&byte| byte == b';') {
            let version = &name[separator + 1..];
            if version.is_empty() || !version.iter().all(u8::is_ascii_digit) {
                return None;
            }
            Some(&name[..separator])
        } else {
            Some(name)
        }
    }
    match (versionless(name), versionless(expected)) {
        (Some(name), Some(expected)) => name.eq_ignore_ascii_case(expected),
        _ => false,
    }
}

fn find_entries<R: Read + Seek>(
    input: &mut R,
    volume: Volume,
    directory: Entry,
    names: &[&[u8]],
) -> Result<Vec<Option<Entry>>, InputError> {
    let mut found = vec![None; names.len()];
    scan_directory(input, volume, directory, |entry, name| {
        for (index, expected) in names.iter().enumerate() {
            if name_matches(name, expected) {
                if found[index].is_some() {
                    return Err(InputError::Invalid(
                        "duplicate executable path entry in ISO",
                    ));
                }
                found[index] = Some(entry);
            }
        }
        Ok(())
    })?;
    Ok(found)
}

fn scan_directory<R: Read + Seek>(
    input: &mut R,
    volume: Volume,
    directory: Entry,
    mut visit: impl FnMut(Entry, &[u8]) -> Result<(), InputError>,
) -> Result<(), InputError> {
    if !directory.directory || directory.size == 0 {
        return Err(InputError::Invalid("ISO path component is not a directory"));
    }
    if directory.size > MAX_DIRECTORY {
        return Err(InputError::Unsupported(
            "ISO directory exceeds the 1 MiB limit",
        ));
    }
    let mut bytes = vec![0; directory.size as usize];
    read_at(input, directory.offset, &mut bytes)?;
    let mut offset = 0;
    while offset < bytes.len() {
        let sector_end = ((offset / SECTOR as usize + 1) * SECTOR as usize).min(bytes.len());
        let length = usize::from(bytes[offset]);
        if length == 0 {
            if bytes[offset..sector_end].iter().any(|&byte| byte != 0) {
                return Err(InputError::Invalid("nonzero ISO directory padding"));
            }
            offset = sector_end;
            continue;
        }
        if offset + length > sector_end {
            return Err(InputError::Invalid(
                "ISO directory record crosses a sector boundary",
            ));
        }
        let (entry, name) = parse_record(&bytes[offset..offset + length], volume)?;
        visit(entry, name)?;
        offset += length;
    }
    Ok(())
}
