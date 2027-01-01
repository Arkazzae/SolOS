//! A read-only UMD and a bounded in-memory Memory Stick for hosts without
//! a local filesystem. The stick is backed up independently of snapshots.
use super::disc_fs::DiscFs;
use crate::io::*;
use savestate::snapshot::{decode, encode};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt::Debug,
    io::{Read, Seek},
    rc::Rc,
};

const TAG: &[u8; 8] = b"SOLMS001";
const LIMIT: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const EXISTS: u32 = 0x8001_0011;
const NO_SPACE: u32 = 0x8001_001c;

// A missing payload represents a directory. Empty files have Some(vec![]).
type Files = BTreeMap<String, Option<Vec<u8>>>;

#[derive(Clone, Debug)]
pub struct Stick(Rc<RefCell<Files>>);

impl Default for Stick {
    fn default() -> Self {
        let files = ["ms0:/", "ms0:/PSP", "ms0:/PSP/SAVEDATA"].map(|p| (p.to_owned(), None));
        Self(Rc::new(RefCell::new(files.into())))
    }
}

fn key(path: &str) -> Result<String, u32> {
    let path = normalize_path("disc0:/", path)?;
    let relative = path.strip_prefix("ms0:/").ok_or(READ_ONLY)?;
    Ok(format!("ms0:/{}", relative.to_ascii_uppercase()))
}

fn check_parent(files: &Files, path: &str) -> Result<(), u32> {
    let (parent, name) = path.rsplit_once('/').ok_or(INVALID)?;
    if name.is_empty() {
        return Err(INVALID);
    }
    match files.get(if parent == "ms0:" { "ms0:/" } else { parent }) {
        Some(None) => Ok(()),
        Some(_) => Err(NOT_DIRECTORY),
        None => Err(NOT_FOUND),
    }
}

fn used(files: &Files) -> usize {
    files.values().flatten().map(Vec::len).sum()
}

fn info(data: &Option<Vec<u8>>) -> FileInfo {
    FileInfo {
        size: data.as_ref().map_or(0, Vec::len) as u64,
        is_directory: data.is_none(),
    }
}

impl Stick {
    /// Keep the virtual console identity alongside the backup, outside the guest filesystem.
    pub fn save(&self, identity: [u8; 16]) -> Vec<u8> {
        encode(TAG, &(identity, &*self.0.borrow()))
    }

    pub fn load(&self, data: &[u8]) -> Result<[u8; 16], String> {
        let (identity, files): ([u8; 16], Files) = decode(TAG, data)?;
        if files.len() > MAX_ENTRIES
            || used(&files) > LIMIT
            || files.get("ms0:/") != Some(&None)
            || files.keys().any(|p| {
                key(p).as_ref() != Ok(p) || (p != "ms0:/" && check_parent(&files, p).is_err())
            })
        {
            return Err("invalid Memory Stick image".into());
        }
        *self.0.borrow_mut() = files;
        Ok(identity)
    }
}

#[derive(Debug)]
pub struct Storage<R> {
    pub disc: DiscFs<R>,
    pub stick: Stick,
}

impl<R: Read + Seek + Debug> FileSystem for Storage<R> {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        let Ok(path) = key(path) else {
            return self.disc.stat(path);
        };
        self.stick.0.borrow().get(&path).map(info).ok_or(NOT_FOUND)
    }

    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        let Ok(path) = key(path) else {
            return self.disc.read(path, offset, data);
        };
        let files = self.stick.0.borrow();
        let file = files
            .get(&path)
            .ok_or(NOT_FOUND)?
            .as_ref()
            .ok_or(IS_DIRECTORY)?;
        let from = offset.min(file.len() as u64) as usize;
        let n = data.len().min(file.len() - from);
        data[..n].copy_from_slice(&file[from..from + n]);
        Ok(n)
    }

    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<usize, u32> {
        let name = key(path)?;
        let size = self.stat(&name)?.size;
        let end = offset.checked_add(data.len() as u64).ok_or(NO_SPACE)?;
        if end > size {
            self.truncate(&name, end)?;
        }
        let mut files = self.stick.0.borrow_mut();
        let file = files
            .get_mut(&name)
            .ok_or(NOT_FOUND)?
            .as_mut()
            .ok_or(IS_DIRECTORY)?;
        file[offset as usize..end as usize].copy_from_slice(data);
        Ok(data.len())
    }

    fn truncate(&mut self, path: &str, size: u64) -> Result<(), u32> {
        let path = key(path)?;
        let mut files = self.stick.0.borrow_mut();
        check_parent(&files, &path)?;
        if files.len() >= MAX_ENTRIES && !files.contains_key(&path) {
            return Err(NO_SPACE);
        }
        let old = files
            .get(&path)
            .and_then(Option::as_ref)
            .map_or(0, Vec::len);
        if size > (LIMIT - used(&files) + old) as u64 {
            return Err(NO_SPACE);
        }
        files
            .entry(path)
            .or_insert_with(|| Some(Vec::new()))
            .as_mut()
            .ok_or(IS_DIRECTORY)?
            .resize(size as usize, 0);
        Ok(())
    }

    fn list(&mut self, path: &str) -> Result<Vec<DirectoryEntry>, u32> {
        let Ok(path) = key(path) else {
            return self.disc.list(path);
        };
        if !self.stat(&path)?.is_directory {
            return Err(NOT_DIRECTORY);
        }
        let prefix = format!("{}/", path.trim_end_matches('/'));
        Ok(self
            .stick
            .0
            .borrow()
            .iter()
            .filter_map(|(p, data)| {
                let name = p.strip_prefix(&prefix)?;
                (!name.is_empty() && !name.contains('/')).then(|| DirectoryEntry {
                    name: name.into(),
                    info: info(data),
                })
            })
            .collect())
    }

    fn create_dir(&mut self, path: &str, _: u32) -> Result<(), u32> {
        let path = key(path)?;
        let mut files = self.stick.0.borrow_mut();
        if files.contains_key(&path) {
            return Err(EXISTS);
        }
        check_parent(&files, &path)?;
        if files.len() >= MAX_ENTRIES {
            return Err(NO_SPACE);
        }
        files.insert(path, None);
        Ok(())
    }

    fn remove(&mut self, path: &str) -> Result<(), u32> {
        let path = key(path)?;
        if self.stat(&path)?.is_directory {
            return Err(IS_DIRECTORY);
        }
        self.stick.0.borrow_mut().remove(&path);
        Ok(())
    }

    fn remove_dir(&mut self, path: &str) -> Result<(), u32> {
        let path = key(path)?;
        if path == "ms0:/" || !self.list(&path)?.is_empty() {
            return Err(INVALID);
        }
        self.stick.0.borrow_mut().remove(&path);
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), u32> {
        let (from, to) = (key(from)?, key(to)?);
        if from == "ms0:/" || to.starts_with(&format!("{from}/")) {
            return Err(INVALID);
        }
        let mut files = self.stick.0.borrow_mut();
        check_parent(&files, &to)?;
        if !files.contains_key(&from) {
            return Err(NOT_FOUND);
        }
        if files.contains_key(&to) {
            return Err(EXISTS);
        }
        let prefix = format!("{from}/");
        let moves: Vec<_> = files
            .keys()
            .filter(|p| **p == from || p.starts_with(&prefix))
            .map(|p| (p.clone(), format!("{to}{}", &p[from.len()..])))
            .collect();
        if moves.iter().any(|(_, p)| p.len() > 1024) {
            return Err(INVALID);
        }
        for (src, dst) in moves {
            let entry = files.remove(&src).unwrap();
            files.insert(dst, entry);
        }
        Ok(())
    }

    fn replace_files(&mut self, directory: &str, writes: &[FileWrite]) -> Result<(), u32> {
        let dir = key(directory)?;
        let mut files = self.stick.0.borrow().clone();
        check_parent(&files, &dir)?;
        if matches!(files.get(&dir), Some(Some(_))) {
            return Err(NOT_DIRECTORY);
        }
        files.insert(dir.clone(), None);
        if files.len() > MAX_ENTRIES {
            return Err(NO_SPACE);
        }
        for item in writes {
            if item.name.is_empty()
                || item.name.contains('/')
                || matches!(item.name.as_str(), "." | "..")
            {
                return Err(INVALID);
            }
            let dst = key(&format!("{dir}/{}", item.name))?;
            if files.get(&dst) == Some(&None) {
                return Err(IS_DIRECTORY);
            }
            files.insert(dst, Some(item.bytes.clone()));
            if used(&files) > LIMIT || files.len() > MAX_ENTRIES {
                return Err(NO_SPACE);
            }
        }
        *self.stick.0.borrow_mut() = files;
        Ok(())
    }

    fn is_read_only(&self, path: &str) -> bool {
        key(path).is_err()
    }
    fn sync(&mut self, _: &str) -> Result<(), u32> {
        Ok(())
    }
    fn start_sector(&mut self, path: &str) -> Result<u32, u32> {
        self.disc.start_sector(path)
    }
    fn free_space(&mut self, path: &str) -> Result<(u64, u64), u32> {
        key(path)?;
        Ok(((LIMIT - used(&self.stick.0.borrow())) as u64, LIMIT as u64))
    }
}
