//! Host adapter: every guest path resolves to a validated extent inside one
//! already-open ISO. Guest names are never opened on the host filesystem.

use super::iso::{InputError, IsoFile, IsoIndex};
use crate::io::{
    DirectoryEntry, FileInfo, FileSystem, INVALID, IO_ERROR, IS_DIRECTORY, NOT_FOUND,
    NOT_SUPPORTED, normalize_path,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Debug)]
pub struct DiscFs<R = File> {
    input: R,
    index: IsoIndex,
    entries: BTreeMap<String, IsoFile>,
    raw_size: u64,
}

impl DiscFs {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, InputError> {
        // File::open is read-only. In particular, no guest flags can turn a
        // NAS ISO into a writable file or refer to another host pathname.
        Self::from_reader(File::open(path)?)
    }
}

impl<R: Read + Seek> DiscFs<R> {
    pub fn from_reader(mut input: R) -> Result<Self, InputError> {
        let index = IsoIndex::open(&mut input)?;
        // Only complete sectors from this already-open validated ISO image.
        let raw_size = input.seek(SeekFrom::End(0))? / 2048 * 2048;
        Ok(Self {
            input,
            index,
            entries: BTreeMap::new(),
            raw_size,
        })
    }

    fn resolve(&mut self, path: &str) -> Result<IsoFile, u32> {
        let path = normalize_path("disc0:/", path)?;
        if path == "umd0:" {
            return Ok(IsoFile {
                offset: 0,
                size: self.raw_size,
                is_directory: false,
            });
        }
        let internal = path.strip_prefix("disc0:").ok_or(INVALID)?;
        if let Some(body) = internal.strip_prefix("/sce_lbn") {
            // ISOFS's virtual extent name is not a directory entry. Size and
            // I/O remain byte units for disc0:, unlike bare umd0: sector mode.
            // https://github.com/uofw/uofw/blob/master/src/kd/isofs/isofs.c
            if internal.len() > 31 {
                return Err(INVALID);
            }
            let (lbn, size) = body.split_once("_size").ok_or(NOT_FOUND)?;
            let hex = |text: &str| {
                let text = text
                    .strip_prefix("0x")
                    .or_else(|| text.strip_prefix("0X"))
                    .unwrap_or(text);
                if text.is_empty() || text.len() > 8 || !text.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(INVALID);
                }
                u32::from_str_radix(text, 16).map_err(|_| INVALID)
            };
            return self
                .index
                .raw_extent(hex(lbn)?, hex(size)?)
                .ok_or(NOT_FOUND);
        }
        let key = path.to_ascii_uppercase();
        if let Some(entry) = self.entries.get(&key) {
            return Ok(*entry);
        }
        let entry = self
            .index
            .lookup(&mut self.input, internal)
            .map_err(map_error)?
            .ok_or(NOT_FOUND)?;
        self.entries.insert(key, entry);
        Ok(entry)
    }
}

fn map_error(error: InputError) -> u32 {
    match error {
        InputError::Io(_) => IO_ERROR,
        InputError::Invalid(_) => 0x8001_007c, // Invalid medium.
        InputError::Unsupported(_) => NOT_SUPPORTED,
    }
}

fn info(entry: IsoFile) -> FileInfo {
    FileInfo {
        size: entry.size,
        is_directory: entry.is_directory,
    }
}

impl<R: Read + Seek + std::fmt::Debug> FileSystem for DiscFs<R> {
    fn start_sector(&mut self, path: &str) -> Result<u32, u32> {
        let entry = self.resolve(path)?;
        u32::try_from(entry.offset / 2048).map_err(|_| INVALID)
    }

    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        self.resolve(path).map(info)
    }

    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        let entry = self.resolve(path)?;
        if entry.is_directory {
            return Err(IS_DIRECTORY);
        }
        let count = entry.size.saturating_sub(offset).min(data.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        self.input
            .seek(SeekFrom::Start(
                entry.offset.checked_add(offset).ok_or(INVALID)?,
            ))
            .map_err(|_| IO_ERROR)?;
        self.input
            .read_exact(&mut data[..count])
            .map_err(|_| IO_ERROR)?;
        Ok(count)
    }

    fn list(&mut self, path: &str) -> Result<Vec<DirectoryEntry>, u32> {
        let path = normalize_path("disc0:/", path)?;
        let entry = self.resolve(&path)?;
        if !entry.is_directory {
            return Err(crate::io::NOT_DIRECTORY);
        }
        let internal = path.strip_prefix("disc0:").ok_or(INVALID)?;
        let entries = self
            .index
            .list(&mut self.input, internal)
            .map_err(map_error)?
            .ok_or(NOT_FOUND)?;
        Ok(entries
            .into_iter()
            .map(|(name, entry)| DirectoryEntry {
                name,
                info: info(entry),
            })
            .collect())
    }

    fn sync(&mut self, path: &str) -> Result<(), u32> {
        // Reads are synchronous and this device has no writable state.
        normalize_path("disc0:/", path)?;
        Ok(())
    }
}
