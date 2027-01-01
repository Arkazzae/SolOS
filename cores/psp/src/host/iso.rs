//! Bounded host I/O for raw PSP programs and ISO9660 disc images. The core
//! receives executable bytes, never an entire UMD image.
//!
//! Layout cross-checks: ECMA-119, sections 8.4 and 9.1, and
//! <https://github.com/hrydgard/ppsspp/blob/master/Core/FileSystems/ISOFileSystem.cpp>.

use std::io::{self, Read, Seek, SeekFrom};

const SECTOR: u64 = 2048;
const MAX_PROGRAM: u64 = 64 * 1024 * 1024;
const MAX_DIRECTORY: u64 = 1024 * 1024;
const MAX_DESCRIPTORS: u64 = 256;

#[derive(Debug)]
pub struct Program {
    pub bytes: Vec<u8>,
    pub source: &'static str,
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
            Self::Invalid(reason) => write!(f, "invalid PSP input: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported PSP input: {reason}"),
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

/// Validated metadata shared with the host's read-only disc filesystem.
#[derive(Debug)]
pub struct IsoIndex {
    volume: Volume,
    root: Entry,
}

#[derive(Clone, Copy, Debug)]
pub struct IsoFile {
    pub offset: u64,
    pub size: u64,
    pub is_directory: bool,
}

impl From<Entry> for IsoFile {
    fn from(entry: Entry) -> Self {
        Self {
            offset: entry.offset,
            size: entry.size,
            is_directory: entry.directory,
        }
    }
}

impl IsoIndex {
    pub fn open<R: Read + Seek>(input: &mut R) -> Result<Self, InputError> {
        let size = input.seek(SeekFrom::End(0))?;
        let (volume, root) = read_volume(input, size)?;
        Ok(Self { volume, root })
    }

    /// A byte-sized extent addressed by a PSP /sce_lbn pseudo-file. It must
    /// lie wholly inside the validated ISO volume, even if the host has a tail.
    pub fn raw_extent(&self, lbn: u32, size: u32) -> Option<IsoFile> {
        let offset = u64::from(lbn).checked_mul(SECTOR)?;
        let size = u64::from(size);
        (offset.checked_add(size)? <= self.volume.size).then_some(IsoFile {
            offset,
            size,
            is_directory: false,
        })
    }

    /// The path is internal to this ISO. No component is interpreted as a
    /// host filesystem path, and parent traversal must be normalized first.
    pub fn lookup<R: Read + Seek>(
        &self,
        input: &mut R,
        path: &str,
    ) -> Result<Option<IsoFile>, InputError> {
        let parts = internal_parts(path)?;
        let mut entry = self.root;
        for part in parts {
            let found = find_entries(input, self.volume, entry, &[part.as_bytes()])?;
            let Some(next) = found[0] else {
                return Ok(None);
            };
            entry = next;
        }
        Ok(Some(entry.into()))
    }

    pub fn list<R: Read + Seek>(
        &self,
        input: &mut R,
        path: &str,
    ) -> Result<Option<Vec<(String, IsoFile)>>, InputError> {
        let Some(directory) = self.lookup(input, path)? else {
            return Ok(None);
        };
        let mut entries = Vec::new();
        scan_directory(
            input,
            self.volume,
            Entry {
                offset: directory.offset,
                size: directory.size,
                directory: directory.is_directory,
            },
            |entry, name| {
                if name == [0] || name == [1] {
                    return Ok(());
                }
                let name = name.split(|&b| b == b';').next().unwrap();
                let name = std::str::from_utf8(name)
                    .map_err(|_| InputError::Unsupported("non-UTF8 ISO filename"))?;
                entries.push((name.to_owned(), entry.into()));
                Ok(())
            },
        )?;
        Ok(Some(entries))
    }
}

fn internal_parts(path: &str) -> Result<Vec<&str>, InputError> {
    if path.len() > 1024 || path.bytes().any(|b| b == b'\\' || b == b':' || b < 32) {
        return Err(InputError::Invalid("invalid internal ISO path"));
    }
    let parts: Vec<_> = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if parts.len() > 32 || parts.contains(&"..") {
        return Err(InputError::Invalid("invalid internal ISO path traversal"));
    }
    Ok(parts)
}

/// Reads ELF/PBP/encrypted module bytes, or extracts the executable from a
/// sector-based ISO9660 image. The file is accessed with seeks and bounded
/// reads; an ISO's assets are never loaded into host memory.
///
/// Encrypted `~PSP`/`~SCE` payloads are intentionally passed through so the
/// emulator's loader reports its actual encryption support. BOOT.BIN is used
/// only when EBOOT.BIN is absent, never as an encryption workaround.
pub fn read_program<R: Read + Seek>(input: &mut R) -> Result<Program, InputError> {
    read_input(input, false)
}

/// Explicit diagnostic selection of an ISO's BOOT.BIN. This never substitutes
/// EBOOT.BIN when BOOT.BIN is missing and does not accept standalone programs.
pub fn read_boot_program<R: Read + Seek>(input: &mut R) -> Result<Program, InputError> {
    read_input(input, true)
}

fn read_input<R: Read + Seek>(input: &mut R, boot: bool) -> Result<Program, InputError> {
    let input_size = input.seek(SeekFrom::End(0))?;
    if input_size < 4 {
        return Err(InputError::Invalid("missing program or disc header"));
    }
    let mut magic = [0; 4];
    read_at(input, 0, &mut magic)?;
    let source = match &magic {
        b"\x7fELF" => Some("ELF"),
        b"\0PBP" => Some("PBP"),
        b"~PSP" => Some("~PSP"),
        b"~SCE" => Some("~SCE"),
        b"CISO" | b"ZISO" => {
            return Err(InputError::Unsupported("compressed disc images"));
        }
        _ => None,
    };
    if let Some(source) = source {
        if boot {
            return Err(InputError::Unsupported(
                "BOOT.BIN selection requires an ISO image",
            ));
        }
        return Ok(Program {
            bytes: read_program_extent(input, 0, input_size)?,
            source,
        });
    }

    let (volume, root) = read_volume(input, input_size)?;
    let game = find_entries(input, volume, root, &[b"PSP_GAME"])?[0]
        .ok_or(InputError::Invalid("ISO is missing PSP_GAME"))?;
    let sysdir = find_entries(input, volume, game, &[b"SYSDIR"])?[0]
        .ok_or(InputError::Invalid("ISO is missing PSP_GAME/SYSDIR"))?;
    let programs = find_entries(input, volume, sysdir, &[b"EBOOT.BIN", b"BOOT.BIN"])?;
    let (entry, source) = if boot {
        (
            programs[1].ok_or(InputError::Invalid(
                "ISO is missing PSP_GAME/SYSDIR/BOOT.BIN",
            ))?,
            "PSP_GAME/SYSDIR/BOOT.BIN",
        )
    } else if let Some(entry) = programs[0] {
        (entry, "PSP_GAME/SYSDIR/EBOOT.BIN")
    } else if let Some(entry) = programs[1] {
        (entry, "PSP_GAME/SYSDIR/BOOT.BIN")
    } else {
        return Err(InputError::Invalid("ISO is missing EBOOT.BIN and BOOT.BIN"));
    };
    if entry.directory {
        return Err(InputError::Invalid("ISO executable is a directory"));
    }
    Ok(Program {
        bytes: read_program_extent(input, entry.offset, entry.size)?,
        source,
    })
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
                // ECMA-119 BP 882 is zero-based offset 881. PSP UMDs also
                // use value 2 here with the same directory/extent layout:
                // observed on FFII, Killzone and Patapon retail masterings.
                // Keep the supported set explicit instead of accepting any
                // version merely because the descriptor has CD001 magic.
                if !matches!(descriptor[881], 1 | 2) {
                    return Err(InputError::Unsupported(
                        "ISO file structure version is not 1 or PSP UMD version 2",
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
