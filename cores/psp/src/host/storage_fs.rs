//! Host storage adapter: a read-only ISO plus one persistent local Memory Stick.
//! Guest paths are normalized and resolved component by component inside the
//! configured root. Symlinks, nonregular files and Unix hard-linked files are
//! refused; no guest pathname is used as an unrestricted host pathname.

use super::disc_fs::DiscFs;
use crate::io::{
    DirectoryEntry, FileInfo, FileSystem, INVALID, IO_ERROR, IS_DIRECTORY, NOT_DIRECTORY,
    NOT_FOUND, READ_ONLY, normalize_path,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub const MEMORY_STICK_CAPACITY: u64 = 2 * 1024 * 1024 * 1024;
const PERMISSION: u32 = 0x8001_000d;
const EXISTS: u32 = 0x8001_0011;
const NO_SPACE: u32 = 0x8001_001c;
const MAX_DIRECTORY_ENTRIES: usize = 4096;
const MAX_TOTAL_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 64;

#[derive(Debug)]
pub struct GameFs {
    disc: DiscFs,
    root: PathBuf,
    sizes: BTreeMap<PathBuf, u64>,
    used: u64,
    dirty: BTreeSet<PathBuf>,
}

impl GameFs {
    pub fn open(
        iso_path: impl AsRef<Path>,
        stick_root: impl AsRef<Path>,
    ) -> Result<Self, Box<dyn Error>> {
        let disc = DiscFs::open(iso_path)?;
        let root = stick_root.as_ref();
        if fs::symlink_metadata(root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Memory Stick root is a symlink",
            )
            .into());
        }
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "Memory Stick root is not a directory",
            )
            .into());
        }
        let mut storage = Self {
            disc,
            root,
            sizes: BTreeMap::new(),
            used: 0,
            dirty: BTreeSet::new(),
        };
        for path in ["ms0:/PSP", "ms0:/PSP/SAVEDATA"] {
            match storage.resolve(path, true) {
                Ok(path) if path.is_dir() => (),
                Ok(path) => fs::create_dir(path)?,
                Err(error) => {
                    return Err(io::Error::other(format!(
                        "invalid Memory Stick directory: {error:#010x}"
                    ))
                    .into());
                }
            }
        }
        storage.scan_usage().map_err(|error| {
            io::Error::other(format!("invalid Memory Stick contents: {error:#010x}"))
        })?;
        Ok(storage)
    }

    fn inspect(&self, path: &Path, metadata: &Metadata) -> Result<(), u32> {
        if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
            return Err(PERMISSION);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.is_file() && metadata.nlink() != 1 {
                return Err(PERMISSION);
            }
        }
        let canonical = path.canonicalize().map_err(host_error)?;
        if !canonical.starts_with(&self.root) {
            return Err(PERMISSION);
        }
        Ok(())
    }

    fn resolve(&self, path: &str, missing_leaf: bool) -> Result<PathBuf, u32> {
        let normalized = normalize_path("ms0:/", path)?;
        let tail = normalized.strip_prefix("ms0:/").ok_or(READ_ONLY)?;
        let root_metadata = fs::symlink_metadata(&self.root).map_err(host_error)?;
        self.inspect(&self.root, &root_metadata)?;
        if !root_metadata.is_dir() {
            return Err(NOT_DIRECTORY);
        }
        let parts: Vec<_> = tail.split('/').filter(|part| !part.is_empty()).collect();
        if parts.len() > MAX_DEPTH {
            return Err(INVALID);
        }
        let mut location = self.root.clone();
        for (index, part) in parts.iter().enumerate() {
            if part.contains(['*', '?']) || part.len() > 255 {
                return Err(INVALID);
            }
            let mut candidate = location.join(part);
            let mut metadata = fs::symlink_metadata(&candidate);
            if metadata
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                // PSP FAT names are case-insensitive, including paths created
                // with a different case by a previous emulator invocation.
                let mut found = None;
                for (count, entry) in fs::read_dir(&location).map_err(host_error)?.enumerate() {
                    if count >= MAX_DIRECTORY_ENTRIES {
                        return Err(INVALID);
                    }
                    let entry = entry.map_err(host_error)?;
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case(part))
                    {
                        if found.is_some() {
                            return Err(INVALID);
                        }
                        found = Some(entry.path());
                    }
                }
                if let Some(found) = found {
                    candidate = found;
                    metadata = fs::symlink_metadata(&candidate);
                }
            }
            match metadata {
                Ok(metadata) => {
                    self.inspect(&candidate, &metadata)?;
                    if index + 1 != parts.len() && !metadata.is_dir() {
                        return Err(NOT_DIRECTORY);
                    }
                    location = candidate.canonicalize().map_err(host_error)?;
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && missing_leaf
                        && index + 1 == parts.len() =>
                {
                    location = candidate;
                }
                Err(error) => return Err(host_error(error)),
            }
        }
        Ok(location)
    }

    fn scan_usage(&mut self) -> Result<(), u32> {
        let mut pending = vec![(self.root.clone(), 0usize)];
        let mut entries = 0usize;
        while let Some((directory, depth)) = pending.pop() {
            if depth > MAX_DEPTH {
                return Err(INVALID);
            }
            let mut names = BTreeSet::new();
            for entry in fs::read_dir(directory).map_err(host_error)? {
                entries += 1;
                if entries > MAX_TOTAL_ENTRIES {
                    return Err(INVALID);
                }
                let entry = entry.map_err(host_error)?;
                let name = entry.file_name();
                let name = name.to_str().ok_or(INVALID)?;
                if !names.insert(name.to_ascii_uppercase()) {
                    return Err(INVALID);
                }
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).map_err(host_error)?;
                self.inspect(&path, &metadata)?;
                if metadata.is_dir() {
                    pending.push((path, depth + 1));
                } else {
                    let size = metadata.len();
                    self.used = self.used.checked_add(size).ok_or(NO_SPACE)?;
                    if self.used > MEMORY_STICK_CAPACITY {
                        return Err(NO_SPACE);
                    }
                    self.sizes
                        .insert(path.canonicalize().map_err(host_error)?, size);
                }
            }
        }
        Ok(())
    }

    fn permitted_size(&self, path: &Path, size: u64) -> Result<(), u32> {
        let old = self.sizes.get(path).copied().unwrap_or(0);
        let projected = self
            .used
            .saturating_sub(old)
            .checked_add(size)
            .ok_or(NO_SPACE)?;
        if projected > MEMORY_STICK_CAPACITY {
            Err(NO_SPACE)
        } else {
            Ok(())
        }
    }

    fn account(&mut self, path: PathBuf, size: u64) {
        let old = self.sizes.insert(path, size).unwrap_or(0);
        self.used = self.used.saturating_sub(old).saturating_add(size);
    }

    fn local_info(path: &Path) -> Result<FileInfo, u32> {
        let metadata = fs::metadata(path).map_err(host_error)?;
        Ok(FileInfo {
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            is_directory: metadata.is_dir(),
        })
    }
}

fn host_error(error: io::Error) -> u32 {
    match error.kind() {
        io::ErrorKind::NotFound => NOT_FOUND,
        io::ErrorKind::PermissionDenied => PERMISSION,
        io::ErrorKind::AlreadyExists => EXISTS,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => INVALID,
        io::ErrorKind::NotADirectory => NOT_DIRECTORY,
        io::ErrorKind::IsADirectory => IS_DIRECTORY,
        io::ErrorKind::DirectoryNotEmpty => 0x8001_005a,
        io::ErrorKind::StorageFull => NO_SPACE,
        _ => IO_ERROR,
    }
}

#[path = "savedata_transaction.rs"]
mod savedata_transaction;

impl FileSystem for GameFs {
    fn replace_files(&mut self, directory: &str, files: &[crate::io::FileWrite]) -> Result<(), u32> {
        self.replace_savedata_files(directory, files)
    }

    fn start_sector(&mut self, path: &str) -> Result<u32, u32> {
        let path = normalize_path("disc0:/", path)?;
        if path.starts_with("disc0:/") || path == "umd0:" {
            self.disc.start_sector(&path)
        } else {
            Err(crate::io::NOT_SUPPORTED)
        }
    }

    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        let path = normalize_path("disc0:/", path)?;
        if path.starts_with("disc0:/") || path == "umd0:" {
            return self.disc.stat(&path);
        }
        Self::local_info(&self.resolve(&path, false)?)
    }

    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        let path = normalize_path("disc0:/", path)?;
        if path.starts_with("disc0:/") || path == "umd0:" {
            return self.disc.read(&path, offset, data);
        }
        let local = self.resolve(&path, false)?;
        if Self::local_info(&local)?.is_directory {
            return Err(IS_DIRECTORY);
        }
        let mut file = File::open(local).map_err(host_error)?;
        file.seek(SeekFrom::Start(offset)).map_err(host_error)?;
        file.read(data).map_err(host_error)
    }

    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<usize, u32> {
        let local = self.resolve(path, false)?;
        let info = Self::local_info(&local)?;
        if info.is_directory {
            return Err(IS_DIRECTORY);
        }
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset.checked_add(data.len() as u64).ok_or(NO_SPACE)?;
        self.permitted_size(&local, info.size.max(end))?;
        let mut file = OpenOptions::new()
            .write(true)
            .open(&local)
            .map_err(host_error)?;
        file.seek(SeekFrom::Start(offset)).map_err(host_error)?;
        let written = file.write(data).map_err(host_error)?;
        self.account(local.clone(), file.metadata().map_err(host_error)?.len());
        self.dirty.insert(local);
        Ok(written)
    }

    fn truncate(&mut self, path: &str, size: u64) -> Result<(), u32> {
        let local = self.resolve(path, true)?;
        if local.is_dir() {
            return Err(IS_DIRECTORY);
        }
        self.permitted_size(&local, size)?;
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&local)
            .map_err(host_error)?;
        file.set_len(size).map_err(host_error)?;
        self.account(local.clone(), size);
        self.dirty.insert(local);
        Ok(())
    }

    fn list(&mut self, path: &str) -> Result<Vec<DirectoryEntry>, u32> {
        let path = normalize_path("disc0:/", path)?;
        if path.starts_with("disc0:/") || path == "umd0:" {
            return self.disc.list(&path);
        }
        let local = self.resolve(&path, false)?;
        if !Self::local_info(&local)?.is_directory {
            return Err(NOT_DIRECTORY);
        }
        let mut entries = Vec::new();
        for (count, entry) in fs::read_dir(local).map_err(host_error)?.enumerate() {
            if count >= MAX_DIRECTORY_ENTRIES {
                return Err(INVALID);
            }
            let entry = entry.map_err(host_error)?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(host_error)?;
            self.inspect(&path, &metadata)?;
            entries.push(DirectoryEntry {
                name: entry.file_name().to_str().ok_or(INVALID)?.into(),
                info: FileInfo {
                    size: if metadata.is_dir() { 0 } else { metadata.len() },
                    is_directory: metadata.is_dir(),
                },
            });
        }
        entries.sort_by_key(|entry| entry.name.to_ascii_uppercase());
        Ok(entries)
    }

    fn sync(&mut self, path: &str) -> Result<(), u32> {
        let path = normalize_path("disc0:/", path)?;
        if path.starts_with("disc0:/") || path == "umd0:" {
            return self.disc.sync(&path);
        }
        self.resolve(&path, false)?;
        for path in &self.dirty {
            self.inspect(path, &fs::symlink_metadata(path).map_err(host_error)?)?;
            File::open(path)
                .map_err(host_error)?
                .sync_all()
                .map_err(host_error)?;
        }
        File::open(&self.root)
            .map_err(host_error)?
            .sync_all()
            .map_err(host_error)?;
        self.dirty.clear();
        Ok(())
    }

    fn free_space(&mut self, path: &str) -> Result<(u64, u64), u32> {
        self.resolve(path, false)?;
        Ok((
            MEMORY_STICK_CAPACITY.saturating_sub(self.used),
            MEMORY_STICK_CAPACITY,
        ))
    }

    fn is_read_only(&self, path: &str) -> bool {
        !normalize_path("disc0:/", path).is_ok_and(|path| path.starts_with("ms0:/"))
    }

    fn remove(&mut self, path: &str) -> Result<(), u32> {
        let local = self.resolve(path, false)?;
        if Self::local_info(&local)?.is_directory {
            return Err(IS_DIRECTORY);
        }
        fs::remove_file(&local).map_err(host_error)?;
        self.used = self
            .used
            .saturating_sub(self.sizes.remove(&local).unwrap_or(0));
        self.dirty.remove(&local);
        Ok(())
    }

    fn create_dir(&mut self, path: &str, _mode: u32) -> Result<(), u32> {
        let local = self.resolve(path, true)?;
        if local.exists() {
            return Err(EXISTS);
        }
        fs::create_dir(local).map_err(host_error)
    }

    fn remove_dir(&mut self, path: &str) -> Result<(), u32> {
        let local = self.resolve(path, false)?;
        if local == self.root {
            return Err(PERMISSION);
        }
        if !Self::local_info(&local)?.is_directory {
            return Err(NOT_DIRECTORY);
        }
        fs::remove_dir(local).map_err(host_error)
    }

    fn rename(&mut self, source: &str, destination: &str) -> Result<(), u32> {
        let source = self.resolve(source, false)?;
        if source == self.root {
            return Err(PERMISSION);
        }
        let destination = self.resolve(destination, true)?;
        if destination.exists() {
            return Err(EXISTS);
        }
        fs::rename(&source, &destination).map_err(host_error)?;
        let moved: Vec<_> = self
            .sizes
            .keys()
            .filter(|path| path.starts_with(&source))
            .cloned()
            .collect();
        for old in moved {
            let suffix = old.strip_prefix(&source).unwrap();
            let new = if suffix.as_os_str().is_empty() {
                destination.clone()
            } else {
                destination.join(suffix)
            };
            let size = self.sizes.remove(&old).unwrap();
            self.sizes.insert(new.clone(), size);
            if self.dirty.remove(&old) {
                self.dirty.insert(new);
            }
        }
        Ok(())
    }
}
