//! Bounded, read-only XDVDFS (XISO) access, with no host filesystem I/O.
//!
//! A host supplies positional reads and the explicit game-partition offset.
//! All sectors in directory records are relative to that partition, including
//! in full-disc dumps. The descriptor is at sector 32. Directory child links
//! are offsets in four-byte units, not sector numbers or byte offsets.
//!
//! Format references: <https://xboxdevwiki.net/XDVDFS> and Andrew de Quincey's
//! original description, <https://multimedia.cx/xdvdfs.html>. This module is
//! an independent implementation of that documented layout.

use std::collections::HashSet;
use std::fmt;

pub const SECTOR_SIZE: u64 = 2048;
pub const VOLUME_DESCRIPTOR_OFFSET: u64 = 0x10000;
pub const MAGIC: &[u8; 20] = b"MICROSOFT*XBOX*MEDIA";
/// A fixed bound on untrusted directory-table allocation.
pub const MAX_DIRECTORY_BYTES: u32 = 4 * 1024 * 1024;
/// Maximum data request made by the streaming file API in one call.
pub const MAX_FILE_READ_BYTES: usize = 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 65536;
pub const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_DEPTH: usize = 64;
const ENTRY_HEADER_BYTES: usize = 14;
const DIRECTORY_ATTRIBUTE: u8 = 0x10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscError {
    /// Host-supplied read error; the core itself never opens a host file.
    Io(String),
    Invalid(&'static str),
    OutOfBounds,
    NotFound,
    LimitExceeded,
}

impl fmt::Display for DiscError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "disc read: {message}"),
            Self::Invalid(message) => write!(f, "invalid XDVDFS: {message}"),
            Self::OutOfBounds => f.write_str("XDVDFS extent is outside the disc image"),
            Self::NotFound => f.write_str("XDVDFS entry was not found"),
            Self::LimitExceeded => f.write_str("XDVDFS read exceeds the configured bound"),
        }
    }
}

impl std::error::Error for DiscError {}

/// Exact positional reads of a disc image. Implementations must fill `data`
/// completely or return an error, and must not silently zero-fill short reads.
pub trait SectorReader {
    fn len(&self) -> u64;
    fn read_at(&mut self, offset: u64, data: &mut [u8]) -> Result<(), DiscError>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<R: SectorReader + ?Sized> SectorReader for Box<R> {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_at(&mut self, offset: u64, data: &mut [u8]) -> Result<(), DiscError> {
        (**self).read_at(offset, data)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// Single-byte on-disc names are displayed losslessly as Latin-1 code
    /// points. Lookup folds ASCII only; this is not Unicode case folding.
    pub name: String,
    pub sector: u32,
    pub size: u32,
    pub attributes: u8,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attributes & DIRECTORY_ATTRIBUTE != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Volume {
    pub partition_offset: u64,
    pub root_sector: u32,
    pub root_size: u32,
}

impl Volume {
    /// Opens a game partition. Offset discovery belongs to the host; this
    /// function does not scan a potentially multi-gigabyte image.
    pub fn open<R: SectorReader + ?Sized>(
        reader: &mut R,
        partition_offset: u64,
    ) -> Result<Self, DiscError> {
        if !partition_offset.is_multiple_of(SECTOR_SIZE) {
            return Err(DiscError::Invalid("unaligned partition offset"));
        }
        let offset = partition_offset
            .checked_add(VOLUME_DESCRIPTOR_OFFSET)
            .ok_or(DiscError::OutOfBounds)?;
        check_range(reader.len(), offset, SECTOR_SIZE)?;
        let mut descriptor = [0; SECTOR_SIZE as usize];
        reader.read_at(offset, &mut descriptor)?;
        if &descriptor[..20] != MAGIC || &descriptor[0x7ec..] != MAGIC {
            return Err(DiscError::Invalid("volume descriptor magic"));
        }
        let volume = Self {
            partition_offset,
            root_sector: u32_at(&descriptor, 0x14),
            root_size: u32_at(&descriptor, 0x18),
        };
        // Some valid images report the used directory bytes rather than a
        // sector-rounded size, so root_size need not be a multiple of 2048.
        volume.check_directory(reader, &volume.root())?;
        Ok(volume)
    }

    pub fn root(&self) -> Entry {
        Entry {
            name: String::new(),
            sector: self.root_sector,
            size: self.root_size,
            attributes: DIRECTORY_ATTRIBUTE,
        }
    }

    /// Lists one directory by walking its binary tree, iteratively. Every
    /// reachable child link is validated, including links in subtrees which
    /// would not be visited by a single-name binary search. Padding is ignored.
    pub fn read_dir<R: SectorReader + ?Sized>(
        &self,
        reader: &mut R,
        directory: &Entry,
    ) -> Result<Vec<Entry>, DiscError> {
        self.check_directory(reader, directory)?;
        if directory.size == 0 {
            return Ok(Vec::new());
        }
        let table = self.read_extent(reader, directory, MAX_DIRECTORY_BYTES as usize)?;
        if table.iter().all(|&byte| byte == 0xff) {
            return Ok(Vec::new());
        }
        let mut pending = vec![0usize];
        let mut visited = HashSet::new();
        let mut entries = Vec::new();
        while let Some(offset) = pending.pop() {
            if !visited.insert(offset) {
                return Err(DiscError::Invalid("cyclic or aliased directory tree"));
            }
            if visited.len() > MAX_DIRECTORY_ENTRIES {
                return Err(DiscError::LimitExceeded);
            }
            let header_end = offset
                .checked_add(ENTRY_HEADER_BYTES)
                .ok_or(DiscError::OutOfBounds)?;
            let header = table
                .get(offset..header_end)
                .ok_or(DiscError::Invalid("directory link outside table"))?;
            let name_len = usize::from(header[13]);
            let name_end = header_end
                .checked_add(name_len)
                .ok_or(DiscError::OutOfBounds)?;
            let name_bytes = table
                .get(header_end..name_end)
                .ok_or(DiscError::Invalid("truncated directory name"))?;
            validate_name(name_bytes)?;
            let entry = Entry {
                name: name_bytes.iter().map(|&byte| char::from(byte)).collect(),
                sector: u32_at(header, 4),
                size: u32_at(header, 8),
                attributes: header[12],
            };
            self.extent_offset(reader, &entry)?;
            if entry.is_dir() {
                self.check_directory(reader, &entry)?;
            }
            entries.push(entry);
            for link in [u16_at(header, 2), u16_at(header, 0)] {
                if link != 0 {
                    pending.push(usize::from(link) * 4);
                }
            }
        }
        entries.sort_by(|a, b| {
            a.name
                .bytes()
                .map(|byte| byte.to_ascii_uppercase())
                .cmp(b.name.bytes().map(|byte| byte.to_ascii_uppercase()))
        });
        if entries
            .windows(2)
            .any(|pair| pair[0].name.eq_ignore_ascii_case(&pair[1].name))
        {
            return Err(DiscError::Invalid(
                "duplicate case-insensitive directory name",
            ));
        }
        Ok(entries)
    }

    /// Resolves a partition-relative path. Both Xbox and Unix separators are
    /// accepted. Dot components, drive prefixes, control bytes and directory
    /// cycles are rejected; lookup cannot escape to a host filesystem.
    pub fn lookup<R: SectorReader + ?Sized>(
        &self,
        reader: &mut R,
        path: &str,
    ) -> Result<Entry, DiscError> {
        if path.len() > MAX_PATH_BYTES {
            return Err(DiscError::LimitExceeded);
        }
        let parts: Vec<&str> = path
            .split(['/', '\\'])
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            return Err(DiscError::Invalid("empty lookup path"));
        }
        if parts.len() > MAX_PATH_DEPTH {
            return Err(DiscError::LimitExceeded);
        }
        for part in &parts {
            validate_name(part.as_bytes())?;
        }
        let mut current = self.root();
        let mut directories = HashSet::new();
        for part in parts {
            if !current.is_dir() {
                return Err(DiscError::Invalid("path component is not a directory"));
            }
            if !directories.insert((current.sector, current.size)) {
                return Err(DiscError::Invalid("directory path cycle"));
            }
            current = self
                .read_dir(reader, &current)?
                .into_iter()
                .find(|entry| entry.name.eq_ignore_ascii_case(part))
                .ok_or(DiscError::NotFound)?;
        }
        Ok(current)
    }

    /// Reads an entire file only when it fits the caller's explicit limit.
    pub fn read_file<R: SectorReader + ?Sized>(
        &self,
        reader: &mut R,
        entry: &Entry,
        max_size: usize,
    ) -> Result<Vec<u8>, DiscError> {
        if entry.is_dir() {
            return Err(DiscError::Invalid("cannot read a directory as a file"));
        }
        self.read_extent(reader, entry, max_size)
    }

    /// Reads a bounded file range without allocating file or sector buffers.
    /// The whole entry extent is checked even for an empty read or EOF. A
    /// short successful result means the request reached the file's end; the
    /// unused buffer tail is unchanged. At or beyond EOF the result is zero.
    ///
    /// The backend must fill the requested prefix exactly or return its
    /// original error. As with SectorReader, a backend error may have changed
    /// that prefix; bridges needing atomic guest writes must stage their I/O.
    pub fn read_file_range<R: SectorReader + ?Sized>(
        &self,
        reader: &mut R,
        entry: &Entry,
        file_offset: u64,
        buffer: &mut [u8],
        max_chunk: usize,
    ) -> Result<usize, DiscError> {
        if entry.is_dir() {
            return Err(DiscError::Invalid("cannot read a directory as a file"));
        }
        if max_chunk > MAX_FILE_READ_BYTES || buffer.len() > max_chunk {
            return Err(DiscError::LimitExceeded);
        }
        let extent = self.extent_offset(reader, entry)?;
        let remaining = u64::from(entry.size).saturating_sub(file_offset);
        let count = remaining.min(buffer.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let offset = extent
            .checked_add(file_offset)
            .ok_or(DiscError::OutOfBounds)?;
        check_range(reader.len(), offset, count as u64)?;
        reader.read_at(offset, &mut buffer[..count])?;
        Ok(count)
    }

    fn check_directory<R: SectorReader + ?Sized>(
        &self,
        reader: &R,
        entry: &Entry,
    ) -> Result<(), DiscError> {
        if !entry.is_dir() {
            return Err(DiscError::Invalid("entry is not a directory"));
        }
        if entry.size > MAX_DIRECTORY_BYTES {
            return Err(DiscError::LimitExceeded);
        }
        if entry.size != 0 && entry.sector == 0 {
            return Err(DiscError::Invalid("nonempty directory at sector zero"));
        }
        self.extent_offset(reader, entry)?;
        Ok(())
    }

    fn extent_offset<R: SectorReader + ?Sized>(
        &self,
        reader: &R,
        entry: &Entry,
    ) -> Result<u64, DiscError> {
        let relative = u64::from(entry.sector)
            .checked_mul(SECTOR_SIZE)
            .ok_or(DiscError::OutOfBounds)?;
        let offset = self
            .partition_offset
            .checked_add(relative)
            .ok_or(DiscError::OutOfBounds)?;
        check_range(reader.len(), offset, u64::from(entry.size))?;
        Ok(offset)
    }

    fn read_extent<R: SectorReader + ?Sized>(
        &self,
        reader: &mut R,
        entry: &Entry,
        max_size: usize,
    ) -> Result<Vec<u8>, DiscError> {
        let size = usize::try_from(entry.size).map_err(|_| DiscError::LimitExceeded)?;
        if size > max_size {
            return Err(DiscError::LimitExceeded);
        }
        let offset = self.extent_offset(reader, entry)?;
        let mut data = Vec::new();
        data.try_reserve_exact(size)
            .map_err(|_| DiscError::LimitExceeded)?;
        data.resize(size, 0);
        if !data.is_empty() {
            reader.read_at(offset, &mut data)?;
        }
        Ok(data)
    }
}

fn check_range(len: u64, offset: u64, size: u64) -> Result<(), DiscError> {
    if offset.checked_add(size).is_none_or(|end| end > len) {
        return Err(DiscError::OutOfBounds);
    }
    Ok(())
}

fn validate_name(name: &[u8]) -> Result<(), DiscError> {
    if name.is_empty()
        || name == b"."
        || name == b".."
        || name
            .iter()
            .any(|&byte| byte < 0x20 || byte == 0x7f || matches!(byte, b'/' | b'\\' | b':'))
    {
        return Err(DiscError::Invalid("invalid path component"));
    }
    Ok(())
}

fn u16_at(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}
