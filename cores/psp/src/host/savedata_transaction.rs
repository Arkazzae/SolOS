//! Local Memory Stick saves commit data, SFO and icons as one directory switch.
use super::{
    File, GameFs, INVALID, MEMORY_STICK_CAPACITY, NO_SPACE, OpenOptions, Path, PathBuf, READ_ONLY,
    Write, fs, host_error,
};
use crate::io::{FileWrite, NOT_SUPPORTED};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};
const LIMIT_FILES: usize = 128;
const LIMIT_BYTES: u64 = 64 * 1024 * 1024;
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Staging {
    path: PathBuf,
    cleanup: bool,
}
impl Drop for Staging {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
fn component(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl GameFs {
    pub(super) fn replace_savedata_files(
        &mut self,
        path: &str,
        files: &[FileWrite],
    ) -> Result<(), u32> {
        let path = crate::io::normalize_path("ms0:/", path)?;
        let slot = path.strip_prefix("ms0:/PSP/SAVEDATA/").ok_or(READ_ONLY)?;
        if !component(slot) || files.is_empty() || files.len() > LIMIT_FILES {
            return Err(INVALID);
        }
        let target = self.resolve(&path, true)?;
        let exists = target.exists();
        if exists && !target.is_dir() {
            return Err(crate::io::NOT_DIRECTORY);
        }
        let mut replacements = BTreeMap::new();
        let mut total = 0u64;
        for file in files {
            if !component(&file.name)
                || replacements
                    .insert(file.name.to_ascii_uppercase(), file)
                    .is_some()
            {
                return Err(INVALID);
            }
            total = total.checked_add(file.bytes.len() as u64).ok_or(NO_SPACE)?;
        }
        let mut old = BTreeMap::new();
        if exists {
            for (i, entry) in fs::read_dir(&target).map_err(host_error)?.enumerate() {
                if i >= LIMIT_FILES {
                    return Err(NOT_SUPPORTED);
                }
                let entry = entry.map_err(host_error)?;
                let source = entry.path();
                let metadata = fs::symlink_metadata(&source).map_err(host_error)?;
                self.inspect(&source, &metadata)?;
                if !metadata.is_file() {
                    return Err(NOT_SUPPORTED);
                }
                let name = entry.file_name().to_str().ok_or(INVALID)?.to_owned();
                if !component(&name) {
                    return Err(INVALID);
                }
                let key = name.to_ascii_uppercase();
                if old
                    .insert(key.clone(), (source, name, metadata.len()))
                    .is_some()
                {
                    return Err(INVALID);
                }
                if !replacements.contains_key(&key) {
                    total = total.checked_add(metadata.len()).ok_or(NO_SPACE)?;
                }
            }
        }
        if total > LIMIT_BYTES || old.len() + files.len() > LIMIT_FILES {
            return Err(NOT_SUPPORTED);
        }
        if self
            .sizes
            .len()
            .saturating_add(files.len())
            .saturating_add(old.len())
            > super::MAX_TOTAL_ENTRIES
        {
            return Err(NO_SPACE);
        }
        let tracked: Vec<_> = self
            .sizes
            .keys()
            .filter(|p| p.starts_with(&target))
            .cloned()
            .collect();
        let old_size: u64 = tracked.iter().map(|p| self.sizes[p]).sum();
        if self
            .used
            .saturating_sub(old_size)
            .checked_add(total)
            .ok_or(NO_SPACE)?
            > MEMORY_STICK_CAPACITY
        {
            return Err(NO_SPACE);
        }
        let parent = target.parent().ok_or(INVALID)?;
        let mut stage = (0..32)
            .find_map(|_| {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = parent.join(format!(".sol-psp-save-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => Some(Ok(Staging {
                        path,
                        cleanup: true,
                    })),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(e) => Some(Err(host_error(e))),
                }
            })
            .ok_or(NO_SPACE)??;
        let mut committed = BTreeMap::new();
        for (key, (source, name, size)) in &old {
            if !replacements.contains_key(key) {
                fs::copy(source, stage.path.join(name)).map_err(host_error)?;
                File::open(stage.path.join(name))
                    .map_err(host_error)?
                    .sync_all()
                    .map_err(host_error)?;
                committed.insert(name.clone(), *size);
            }
        }
        for (key, file) in replacements {
            let name = old
                .get(&key)
                .map(|(_, name, _)| name.as_str())
                .unwrap_or(&file.name);
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(stage.path.join(name))
                .map_err(host_error)?;
            output.write_all(&file.bytes).map_err(host_error)?;
            output.sync_all().map_err(host_error)?;
            committed.insert(name.to_owned(), file.bytes.len() as u64);
        }
        File::open(&stage.path)
            .map_err(host_error)?
            .sync_all()
            .map_err(host_error)?;
        atomic_install(&stage.path, &target, exists)?;
        // From here the complete new save is visible. No later cleanup failure
        // may turn that successful commit into a reported failed transaction.
        for file in tracked {
            self.sizes.remove(&file);
            self.dirty.remove(&file);
        }
        self.used = self.used.saturating_sub(old_size);
        for (name, size) in committed {
            let file = target.join(name);
            self.account(file.clone(), size);
            self.dirty.insert(file);
        }
        if exists && fs::remove_dir_all(&stage.path).is_err() {
            // Account for a retained old snapshot if the host refuses cleanup.
            // It remains bounded by the same Memory Stick capacity on later saves.
            for (_, (_, name, size)) in old {
                self.account(stage.path.join(name), size);
            }
        }
        stage.cleanup = false;
        let _ = File::open(parent).and_then(|p| p.sync_all());
        Ok(())
    }
}

/// Atomic, same-parent directory exchange (or no-replace creation). No fallback
/// through two renames: an unsupported filesystem leaves the prior save intact.
/// Linux: https://man7.org/linux/man-pages/man2/rename.2.html
/// Darwin constants/prototype: SDK usr/include/sys/stdio.h.
#[cfg(unix)]
fn atomic_install(source: &Path, target: &Path, exchange: bool) -> Result<(), u32> {
    use std::{
        ffi::{CString, c_char, c_int, c_long},
        os::unix::ffi::OsStrExt,
    };
    let source = CString::new(source.as_os_str().as_bytes()).map_err(|_| INVALID)?;
    let target = CString::new(target.as_os_str().as_bytes()).map_err(|_| INVALID)?;
    #[cfg(target_os = "macos")]
    let result = {
        unsafe extern "C" {
            fn renamex_np(old: *const c_char, new: *const c_char, flags: u32) -> c_int;
        }
        // SAFETY: both C strings remain live and contain no interior NUL.
        unsafe {
            renamex_np(
                source.as_ptr(),
                target.as_ptr(),
                if exchange { 2 } else { 4 },
            ) as c_long
        }
    };
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "x86_64",
            target_arch = "riscv64"
        )
    ))]
    let result = {
        unsafe extern "C" {
            fn syscall(number: c_long, ...) -> c_long;
        }
        #[cfg(target_arch = "arm")]
        const SYS: c_long = 382;
        #[cfg(target_arch = "x86_64")]
        const SYS: c_long = 316;
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        const SYS: c_long = 276;
        // ABI numbers: Linux arch/arm/tools/syscall.tbl, arch/x86/entry/syscalls/
        // syscall_64.tbl and include/uapi/asm-generic/unistd.h. Musl's stable
        // syscall wrapper is used because some versions do not export renameat2.
        // SAFETY: syscall consumes two live C strings and integer flags only.
        unsafe {
            syscall(
                SYS,
                -100 as c_int,
                source.as_ptr() as *const c_char,
                -100 as c_int,
                target.as_ptr() as *const c_char,
                if exchange { 2u32 } else { 1u32 },
            )
        }
    };
    #[cfg(not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "x86_64",
                target_arch = "riscv64"
            )
        )
    )))]
    return Err(NOT_SUPPORTED);
    #[cfg(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "x86_64",
                target_arch = "riscv64"
            )
        )
    ))]
    if result == 0 {
        Ok(())
    } else {
        let error = std::io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(22 | 38 | 45 | 95)) {
            Err(NOT_SUPPORTED)
        } else {
            Err(host_error(error))
        }
    }
}
#[cfg(not(unix))]
fn atomic_install(_: &Path, _: &Path, _: bool) -> Result<(), u32> {
    Err(NOT_SUPPORTED)
}
