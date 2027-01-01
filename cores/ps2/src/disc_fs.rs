//! Read-only, sector-backed ISO9660 filesystem for runtime disc services.
//!
//! The caller supplies cooked sectors; this module performs no host I/O. It
//! uses the primary hierarchy from ECMA-119 (8.4, 9.1 and 9.4), validates both
//! endian copies and the L/M path tables, then walks directory records. Joliet,
//! extended attributes, multi-volume/interleaved/multi-extent files are explicit
//! unsupported cases. Metadata work and allocation are independently bounded.
//! <https://www.ecma-international.org/wp-content/uploads/ECMA-119_4th_edition_june_2019.pdf>

use std::fmt;

pub type Sector = [u8; 2048];
/// The mounted disc, shared by the IOP's RPC services and its BIOS (ioman):
/// one drive, whichever side reads it.
pub type SharedDisc = std::rc::Rc<std::cell::RefCell<Option<DiscFs>>>;
const SECTOR_SIZE: u64 = 2048;
const MAX_DESCRIPTORS: u32 = 256;
const MAX_DIRECTORY: u32 = 1024 * 1024;
const MAX_PATH_TABLE: u32 = 1024 * 1024;
const MAX_ENTRIES: usize = 32_768;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscError {
    Backend(String),
    Invalid(&'static str),
    Unsupported(&'static str),
    NotFound(String),
    IsDirectory,
    NotDirectory,
    Limit(&'static str),
}

impl fmt::Display for DiscError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(error) => write!(f, "disc backend: {error}"),
            Self::Invalid(reason) => write!(f, "invalid ISO9660: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported ISO9660: {reason}"),
            Self::NotFound(path) => write!(f, "disc path not found: {path}"),
            Self::IsDirectory => f.write_str("disc entry is a directory"),
            Self::NotDirectory => f.write_str("disc entry is not a directory"),
            Self::Limit(reason) => write!(f, "disc resource limit: {reason}"),
        }
    }
}
impl std::error::Error for DiscError {}

/// Cooked 2048-byte, read-only logical sectors. Backends must report failures;
/// they must not replace an unavailable sector with fabricated zero data.
pub trait Disc {
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError>;
    /// Known physical capacity, when available (for example an ISO/CHD adapter).
    fn sector_count(&self) -> Option<u64> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub extent: u32,
    pub size: u32,
    pub is_directory: bool,
    /// Raw ISO9660 seven-byte recording time, including signed timezone byte.
    pub recording_date: [u8; 7],
    pub flags: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PathRecord {
    name: Vec<u8>,
    extent: u32,
    parent: u16,
}

pub struct DiscFs {
    pub(crate) volume_id: u32,
    disc: Box<dyn Disc>,
    sectors: u32,
    root: FileEntry,
    cached_lba: Option<u32>,
    cache: Sector,
}

impl fmt::Debug for DiscFs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscFs")
            .field("sectors", &self.sectors)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl DiscFs {
    pub fn new(mut disc: Box<dyn Disc>) -> Result<Self, DiscError> {
        let mut primary = None;
        let mut volume_id = 0;
        let mut terminated = false;
        let mut sector = [0; 2048];
        for lba in 16..16 + MAX_DESCRIPTORS {
            if disc
                .sector_count()
                .is_some_and(|count| u64::from(lba) >= count)
            {
                return Err(DiscError::Invalid("truncated volume descriptor sequence"));
            }
            if primary.as_ref().is_some_and(|(size, _, _)| lba >= *size) {
                return Err(DiscError::Invalid("descriptor lies outside the volume"));
            }
            disc.read_sector(lba, &mut sector)?;
            if &sector[1..6] != b"CD001" || sector[6] != 1 {
                return Err(DiscError::Invalid("volume descriptor signature/version"));
            }
            match sector[0] {
                0 | 2 | 3 => {} // Other hierarchies are not used for primary lookup.
                1 => {
                    if primary.is_some() {
                        return Err(DiscError::Unsupported("multiple primary descriptors"));
                    }
                    if sector[881] != 1 {
                        return Err(DiscError::Unsupported("file structure version is not one"));
                    }
                    if both16(&sector[128..132])? != 2048 {
                        return Err(DiscError::Unsupported("logical blocks are not 2048 bytes"));
                    }
                    if both16(&sector[120..124])? != 1 || both16(&sector[124..128])? != 1 {
                        return Err(DiscError::Unsupported("multi-volume image"));
                    }
                    let sectors = both32(&sector[80..88])?;
                    if sectors <= lba
                        || disc
                            .sector_count()
                            .is_some_and(|count| u64::from(sectors) > count)
                    {
                        return Err(DiscError::Invalid("volume length exceeds its disc"));
                    }
                    let (mut root, name) = parse_record(&sector[156..190], sectors)?;
                    if sector[156] != 34 || name != [0] || !root.is_directory {
                        return Err(DiscError::Invalid("primary root directory record"));
                    }
                    root.name = "/".into();
                    let table_size = both32(&sector[132..140])?;
                    if table_size == 0 || table_size > MAX_PATH_TABLE {
                        return Err(DiscError::Limit("path table is empty or exceeds 1 MiB"));
                    }
                    let tables = [
                        u32::from_le_bytes(sector[140..144].try_into().unwrap()),
                        u32::from_le_bytes(sector[144..148].try_into().unwrap()),
                        u32::from_be_bytes(sector[148..152].try_into().unwrap()),
                        u32::from_be_bytes(sector[152..156].try_into().unwrap()),
                    ];
                    if tables[0] == 0 || tables[2] == 0 {
                        return Err(DiscError::Invalid("missing mandatory L/M path table"));
                    }
                    for &extent in &tables {
                        if extent != 0 {
                            check_extent(extent, table_size, sectors)?;
                        }
                    }
                    volume_id = savestate::snapshot::checksum(&sector);
                    primary = Some((sectors, root, (table_size, tables)));
                }
                255 => {
                    terminated = true;
                    break;
                }
                _ => return Err(DiscError::Invalid("unknown volume descriptor type")),
            }
        }
        if !terminated {
            return Err(DiscError::Limit("volume descriptors exceed 256 sectors"));
        }
        let (sectors, root, (table_size, tables)) =
            primary.ok_or(DiscError::Invalid("missing primary volume descriptor"))?;
        let mut fs = Self {
            volume_id,
            disc,
            sectors,
            root,
            cached_lba: None,
            cache: [0; 2048],
        };
        let mut canonical = None;
        for (index, extent) in tables.into_iter().enumerate() {
            if extent == 0 {
                continue;
            }
            let bytes = fs.metadata_extent(extent, table_size)?;
            let records = parse_path_table(&bytes, index >= 2, sectors, fs.root.extent)?;
            if canonical.as_ref().is_some_and(|other| *other != records) {
                return Err(DiscError::Invalid("path table copies disagree"));
            }
            canonical = Some(records);
        }
        // Check the root's own record before exposing the mounted filesystem.
        fs.directory(&fs.root.clone())?;
        Ok(fs)
    }

    pub fn volume_sectors(&self) -> u32 {
        self.sectors
    }
    pub fn root(&self) -> &FileEntry {
        &self.root
    }

    /// Raw CDVD LSN access, bounded by the mounted volume rather than by a file.
    pub fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        self.load_sector(lba)?;
        out.copy_from_slice(&self.cache);
        Ok(())
    }

    pub fn find(&mut self, path: &str) -> Result<FileEntry, DiscError> {
        let components = components(path)?;
        let mut stack = vec![self.root.clone()];
        for component in components {
            let current = stack.last().unwrap();
            if component == "." || component == ".." {
                if !current.is_directory {
                    return Err(DiscError::NotDirectory);
                }
                if component == ".." {
                    if stack.len() == 1 {
                        return Err(DiscError::Invalid("path escapes the disc root"));
                    }
                    stack.pop();
                }
                continue;
            }
            let entries = self.directory(current)?;
            let (wanted, explicit) = identifier(component.as_bytes(), false)?;
            let mut found: Option<(FileEntry, u16)> = None;
            for entry in entries {
                let (name, version) = identifier(entry.name.as_bytes(), entry.is_directory)?;
                if !name.eq_ignore_ascii_case(wanted)
                    || explicit.is_some_and(|v| version != Some(v))
                {
                    continue;
                }
                let version = version.unwrap_or(0);
                if found
                    .as_ref()
                    .is_none_or(|(_, previous)| version > *previous)
                {
                    found = Some((entry, version));
                }
            }
            stack.push(found.ok_or_else(|| DiscError::NotFound(path.into()))?.0);
        }
        Ok(stack.pop().unwrap())
    }

    /// Returns children, excluding the special current/parent directory records.
    /// Names retain their on-disc spelling and explicit file version suffix.
    pub fn read_dir(&mut self, path: &str) -> Result<Vec<FileEntry>, DiscError> {
        let entry = self.find(path)?;
        self.directory(&entry)
    }

    /// Reads no bytes beyond the file's declared size. On a backend failure,
    /// completed earlier chunks may already be present in `out`; callers must
    /// publish guest data only after a successful result.
    pub fn read_at(
        &mut self,
        entry: &FileEntry,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize, DiscError> {
        if entry.is_directory {
            return Err(DiscError::IsDirectory);
        }
        check_extent(entry.extent, entry.size, self.sectors)?;
        if offset >= u64::from(entry.size) || out.is_empty() {
            return Ok(0);
        }
        let count = out.len().min((u64::from(entry.size) - offset) as usize);
        self.copy_extent(entry.extent, offset, &mut out[..count])?;
        Ok(count)
    }

    pub fn read_file(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>, DiscError> {
        let entry = self.find(path)?;
        if entry.is_directory {
            return Err(DiscError::IsDirectory);
        }
        if u64::from(entry.size) > max_bytes as u64 {
            return Err(DiscError::Limit("file exceeds caller's allocation limit"));
        }
        let mut bytes = vec![0; entry.size as usize];
        self.read_at(&entry, 0, &mut bytes)?;
        Ok(bytes)
    }

    fn load_sector(&mut self, lba: u32) -> Result<(), DiscError> {
        if lba >= self.sectors {
            return Err(DiscError::Invalid("sector lies outside the mounted volume"));
        }
        if self.cached_lba != Some(lba) {
            self.cached_lba = None;
            self.disc.read_sector(lba, &mut self.cache)?;
            self.cached_lba = Some(lba);
        }
        Ok(())
    }

    fn copy_extent(&mut self, extent: u32, offset: u64, out: &mut [u8]) -> Result<(), DiscError> {
        let mut position = u64::from(extent) * SECTOR_SIZE + offset;
        let mut done = 0;
        while done < out.len() {
            self.load_sector((position / SECTOR_SIZE) as u32)?;
            let within = (position % SECTOR_SIZE) as usize;
            let count = (2048 - within).min(out.len() - done);
            out[done..done + count].copy_from_slice(&self.cache[within..within + count]);
            done += count;
            position += count as u64;
        }
        Ok(())
    }

    fn metadata_extent(&mut self, extent: u32, size: u32) -> Result<Vec<u8>, DiscError> {
        check_extent(extent, size, self.sectors)?;
        let mut bytes = vec![0; size as usize];
        self.copy_extent(extent, 0, &mut bytes)?;
        Ok(bytes)
    }

    fn directory(&mut self, directory: &FileEntry) -> Result<Vec<FileEntry>, DiscError> {
        if !directory.is_directory {
            return Err(DiscError::NotDirectory);
        }
        if directory.size == 0 {
            return Err(DiscError::Invalid("directory has no records"));
        }
        if directory.size > MAX_DIRECTORY {
            return Err(DiscError::Limit("directory exceeds 1 MiB"));
        }
        let bytes = self.metadata_extent(directory.extent, directory.size)?;
        let mut position = 0;
        let mut specials = 0;
        let mut entries = Vec::new();
        let mut names = std::collections::BTreeSet::new();
        while position < bytes.len() {
            let end = ((position / 2048 + 1) * 2048).min(bytes.len());
            let length = usize::from(bytes[position]);
            if length == 0 {
                if specials < 2 {
                    return Err(DiscError::Invalid(
                        "missing current/parent directory records",
                    ));
                }
                if bytes[position..end].iter().any(|&byte| byte != 0) {
                    return Err(DiscError::Invalid("nonzero directory sector padding"));
                }
                position = end;
                continue;
            }
            if position + length > end {
                return Err(DiscError::Invalid(
                    "directory record crosses a sector boundary",
                ));
            }
            let (entry, name) = parse_record(&bytes[position..position + length], self.sectors)?;
            position += length;
            if specials < 2 {
                if name != [specials] || !entry.is_directory {
                    return Err(DiscError::Invalid(
                        "missing current/parent directory records",
                    ));
                }
                if specials == 0
                    && (entry.extent != directory.extent || entry.size != directory.size)
                {
                    return Err(DiscError::Invalid(
                        "directory self record disagrees with its entry",
                    ));
                }
                if specials == 1
                    && directory.extent == self.root.extent
                    && (entry.extent != self.root.extent || entry.size != self.root.size)
                {
                    return Err(DiscError::Invalid("root parent is not the root directory"));
                }
                specials += 1;
                continue;
            }
            if name == [0] || name == [1] {
                return Err(DiscError::Invalid("duplicate special directory record"));
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(DiscError::Limit("directory contains too many entries"));
            }
            let (basename, version) = identifier(name, entry.is_directory)?;
            if !names.insert((basename.to_ascii_uppercase(), version)) {
                return Err(DiscError::Invalid("duplicate directory identifier"));
            }
            entries.push(entry);
        }
        if specials != 2 {
            return Err(DiscError::Invalid(
                "missing current/parent directory records",
            ));
        }
        Ok(entries)
    }
}

fn both16(bytes: &[u8]) -> Result<u16, DiscError> {
    let value = u16::from_le_bytes(bytes[..2].try_into().unwrap());
    if value != u16::from_be_bytes(bytes[2..4].try_into().unwrap()) {
        return Err(DiscError::Invalid("little/big-endian fields disagree"));
    }
    Ok(value)
}

fn both32(bytes: &[u8]) -> Result<u32, DiscError> {
    let value = u32::from_le_bytes(bytes[..4].try_into().unwrap());
    if value != u32::from_be_bytes(bytes[4..8].try_into().unwrap()) {
        return Err(DiscError::Invalid("little/big-endian fields disagree"));
    }
    Ok(value)
}

fn check_extent(extent: u32, size: u32, sectors: u32) -> Result<(), DiscError> {
    let end = u64::from(extent) * SECTOR_SIZE + u64::from(size);
    if end > u64::from(sectors) * SECTOR_SIZE {
        return Err(DiscError::Invalid("extent lies outside the volume"));
    }
    Ok(())
}

fn identifier(name: &[u8], directory: bool) -> Result<(&[u8], Option<u16>), DiscError> {
    if name == b"." || name == b".." {
        return Err(DiscError::Invalid("literal dot directory identifier"));
    }
    if name.is_empty()
        || name.len() > 255
        || name
            .iter()
            .any(|&byte| !(32..127).contains(&byte) || matches!(byte, b'/' | b'\\' | b':' | b'"'))
    {
        return Err(DiscError::Unsupported(
            "non-ASCII or invalid primary identifier",
        ));
    }
    let Some(at) = name.iter().position(|&byte| byte == b';') else {
        return Ok((name, None));
    };
    if directory || at == 0 {
        return Err(DiscError::Invalid("invalid identifier version suffix"));
    }
    let mut version = 0u16;
    let digits = &name[at + 1..];
    if digits.is_empty() || digits.len() > 5 || !digits.iter().all(u8::is_ascii_digit) {
        return Err(DiscError::Invalid("invalid identifier version suffix"));
    }
    for &digit in digits {
        version = version
            .checked_mul(10)
            .and_then(|v| v.checked_add(u16::from(digit - b'0')))
            .ok_or(DiscError::Invalid("identifier version overflows"))?;
    }
    if !(1..=32767).contains(&version) {
        return Err(DiscError::Invalid("identifier version is outside 1..32767"));
    }
    Ok((&name[..at], Some(version)))
}

fn components(path: &str) -> Result<Vec<&str>, DiscError> {
    if path.len() > 1024 || path.bytes().any(|byte| byte < 32) {
        return Err(DiscError::Limit(
            "path is too long or contains control bytes",
        ));
    }
    let path = if let Some((device, rest)) = path.split_once(':') {
        if !device.eq_ignore_ascii_case("cdrom") && !device.eq_ignore_ascii_case("cdrom0") {
            return Err(DiscError::Unsupported("path device is not cdrom0/cdrom"));
        }
        rest
    } else {
        path
    };
    let mut out = Vec::new();
    for component in path.split(['/', '\\']).filter(|part| !part.is_empty()) {
        if component != "." && component != ".." {
            identifier(component.as_bytes(), false)?;
        }
        out.push(component);
        if out.len() > 32 {
            return Err(DiscError::Limit("path exceeds 32 components"));
        }
    }
    Ok(out)
}

fn parse_record(bytes: &[u8], sectors: u32) -> Result<(FileEntry, &[u8]), DiscError> {
    if bytes.len() < 34 {
        return Err(DiscError::Invalid("truncated directory record"));
    }
    let length = usize::from(bytes[0]);
    let name_length = usize::from(bytes[32]);
    let minimum = 33 + name_length + usize::from(name_length.is_multiple_of(2));
    if name_length == 0 || length < minimum || length > bytes.len() || length % 2 != 0 {
        return Err(DiscError::Invalid("directory record width"));
    }
    if bytes[1] != 0 {
        return Err(DiscError::Unsupported("extended attribute record"));
    }
    if bytes[26] != 0 || bytes[27] != 0 {
        return Err(DiscError::Unsupported("interleaved file"));
    }
    let flags = bytes[25];
    if flags & 0x80 != 0 {
        return Err(DiscError::Unsupported("multi-extent file"));
    }
    if flags & 0x60 != 0 {
        return Err(DiscError::Invalid("reserved directory record flags"));
    }
    if flags & 0x1c != 0 {
        return Err(DiscError::Unsupported(
            "associated or record-structured/protected file",
        ));
    }
    if both16(&bytes[28..32])? != 1 {
        return Err(DiscError::Unsupported("extent belongs to another volume"));
    }
    let extent = both32(&bytes[2..10])?;
    let size = both32(&bytes[10..18])?;
    check_extent(extent, size, sectors)?;
    let name = &bytes[33..33 + name_length];
    if name_length.is_multiple_of(2) && bytes[33 + name_length] != 0 {
        return Err(DiscError::Invalid("nonzero directory identifier padding"));
    }
    let is_directory = flags & 2 != 0;
    let text = if name == [0] || name == [1] {
        String::new()
    } else {
        identifier(name, is_directory)?;
        // identifier() above established ASCII.
        String::from_utf8(name.to_vec()).unwrap()
    };
    Ok((
        FileEntry {
            name: text,
            extent,
            size,
            is_directory,
            recording_date: bytes[18..25].try_into().unwrap(),
            flags,
        },
        name,
    ))
}

fn parse_path_table(
    bytes: &[u8],
    big_endian: bool,
    sectors: u32,
    root_extent: u32,
) -> Result<Vec<PathRecord>, DiscError> {
    let mut records = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let mut extents = std::collections::BTreeSet::new();
    let mut position = 0;
    while position < bytes.len() {
        let remaining = &bytes[position..];
        if remaining.len() < 8 || remaining[0] == 0 {
            return Err(DiscError::Invalid("truncated path table record"));
        }
        let name_length = usize::from(remaining[0]);
        let length = 8 + name_length + name_length % 2;
        if length > remaining.len() {
            return Err(DiscError::Invalid(
                "path table identifier exceeds its table",
            ));
        }
        if remaining[1] != 0 {
            return Err(DiscError::Unsupported("path table extended attributes"));
        }
        let extent_bytes = remaining[2..6].try_into().unwrap();
        let parent_bytes = remaining[6..8].try_into().unwrap();
        let (extent, parent) = if big_endian {
            (
                u32::from_be_bytes(extent_bytes),
                u16::from_be_bytes(parent_bytes),
            )
        } else {
            (
                u32::from_le_bytes(extent_bytes),
                u16::from_le_bytes(parent_bytes),
            )
        };
        check_extent(extent, 2048, sectors)?;
        let name = &remaining[8..8 + name_length];
        if name_length % 2 != 0 && remaining[8 + name_length] != 0 {
            return Err(DiscError::Invalid("nonzero path table identifier padding"));
        }
        if records.is_empty() {
            if name != [0] || extent != root_extent || parent != 1 {
                return Err(DiscError::Invalid(
                    "path table root disagrees with primary root",
                ));
            }
        } else if parent == 0 || usize::from(parent) > records.len() {
            return Err(DiscError::Invalid(
                "path table parent is not an earlier directory",
            ));
        } else {
            identifier(name, true)?;
        }
        if !names.insert((parent, name.to_ascii_uppercase())) || !extents.insert(extent) {
            return Err(DiscError::Invalid("duplicate path table directory"));
        }
        if records.len() >= u16::MAX as usize {
            return Err(DiscError::Limit("path table exceeds 65535 directories"));
        }
        records.push(PathRecord {
            name: name.to_vec(),
            extent,
            parent,
        });
        position += length;
    }
    Ok(records)
}
