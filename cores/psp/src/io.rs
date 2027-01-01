//! Stateful PSP file descriptors over a host-supplied filesystem. This module
//! performs no host filesystem I/O. Timed async requests retain their real
//! backend result until virtual completion, then remain busy until collected.
//!
//! ABI/NIDs: <https://github.com/pspdev/pspsdk/blob/master/src/user/IoFileMgrForUser.S>
//! and the PSP SDK filemgr headers. Error values and async lifetime cross-check:
//! <https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceIo.cpp>.

use crate::{Cpu, Import, Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};

pub const NOT_FOUND: u32 = 0x8001_0002;
pub const IO_ERROR: u32 = 0x8001_0005;
pub const NO_DEVICE: u32 = 0x8001_0013;
pub const NOT_DIRECTORY: u32 = 0x8001_0014;
pub const IS_DIRECTORY: u32 = 0x8001_0015;
pub const INVALID: u32 = 0x8001_0016;
pub const TOO_BIG: u32 = 0x8001_001b;
pub const READ_ONLY: u32 = 0x8001_001e;
pub const NOT_SUPPORTED: u32 = 0x8001_b000;
pub const BAD_FD: u32 = 0x8002_0323;
pub const ASYNC_BUSY: u32 = 0x8002_0329;
pub const NO_ASYNC: u32 = 0x8002_032a;
const TOO_MANY_FILES: u32 = 0x8002_0320;
const MAX_PATH: usize = 1024;
const MAX_TTY: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileInfo {
    pub size: u64,
    pub is_directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    pub info: FileInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoCall {
    pub value: u32,
    /// Retry this wait at the deadline; the result buffer is still untouched.
    pub wait_until: Option<u64>,
}

/// One file in an atomic savedata directory update.
#[derive(Debug)]
pub struct FileWrite {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub trait FileSystem: std::fmt::Debug {
    /// Commit every supplied file together, preserving other files in the
    /// save directory. On failure its previous visible contents are unchanged.
    fn replace_files(&mut self, _directory: &str, _files: &[FileWrite]) -> Result<(), u32> {
        Err(NOT_SUPPORTED)
    }
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32>;
    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32>;
    fn write(&mut self, _path: &str, _offset: u64, _data: &[u8]) -> Result<usize, u32> {
        Err(READ_ONLY)
    }
    fn truncate(&mut self, _path: &str, _size: u64) -> Result<(), u32> {
        Err(READ_ONLY)
    }
    fn list(&mut self, _path: &str) -> Result<Vec<DirectoryEntry>, u32> {
        Err(NOT_SUPPORTED)
    }
    fn sync(&mut self, _path: &str) -> Result<(), u32> {
        Err(NOT_SUPPORTED)
    }
    fn free_space(&mut self, _path: &str) -> Result<(u64, u64), u32> {
        Err(NOT_SUPPORTED)
    }
    fn start_sector(&mut self, _path: &str) -> Result<u32, u32> {
        Err(NOT_SUPPORTED)
    }
    fn is_read_only(&self, _path: &str) -> bool {
        true
    }
    fn remove(&mut self, _path: &str) -> Result<(), u32> {
        Err(READ_ONLY)
    }
    fn create_dir(&mut self, _path: &str, _mode: u32) -> Result<(), u32> {
        Err(READ_ONLY)
    }
    fn remove_dir(&mut self, _path: &str) -> Result<(), u32> {
        Err(READ_ONLY)
    }
    fn rename(&mut self, _source: &str, _destination: &str) -> Result<(), u32> {
        Err(READ_ONLY)
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Handle {
    path: String,
    position: u64,
    /// Guest cursor/read units; filesystem offsets and FileInfo stay bytes.
    unit: u32,
    info: FileInfo,
    flags: u32,
    pending: Option<i64>,
    pending_deadline: Option<u64>,
    closing: bool,
    open_error: Option<u32>,
    entries: Option<VecDeque<DirectoryEntry>>,
    callback: Option<(u32, u32)>,
    async_priority: i32,
    /// A PGD file opened with the game's key: its position and size are then those of the decrypted data,
    /// and the last block decrypted is kept.
    pgd: Option<PgdFile>,
}

/// A file's PGD: where its header starts in the file (0, or 0x90 in an EDATA file) and the last block
/// decrypted.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PgdFile {
    pgd: crate::pgd::Pgd,
    base: u64,
    cache: Option<(u32, Vec<u8>)>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Io {
    #[serde(skip)]
    pub(crate) filesystem: Option<Box<dyn FileSystem>>,
    handles: BTreeMap<u32, Handle>,
    cwd: String,
    tty: Vec<u8>,
    input: VecDeque<u8>,
    callbacks: VecDeque<(u32, u32)>,
    memory_stick_callbacks: Vec<u32>,
    memory_stick_fat_callbacks: Vec<u32>,
    memory_stick_present: bool,
    memory_stick_fat_enabled: bool,
    default_async_priority: i32,
    /// The licensee key a game set with sceNpDrmSetLicenseeKey.
    licensee_key: Option<[u8; 16]>,
    async_latency_us: u64,
}

impl Default for Io {
    fn default() -> Self {
        Self::new()
    }
}

impl Io {
    pub fn new() -> Self {
        Self {
            filesystem: None,
            handles: BTreeMap::new(),
            cwd: "disc0:/".into(),
            tty: Vec::new(),
            input: VecDeque::new(),
            callbacks: VecDeque::new(),
            memory_stick_callbacks: Vec::new(),
            memory_stick_fat_callbacks: Vec::new(),
            memory_stick_present: false,
            memory_stick_fat_enabled: true,
            default_async_priority: -1,
            licensee_key: None,
            async_latency_us: 4_000,
        }
    }

    pub fn attach(&mut self, filesystem: Box<dyn FileSystem>) {
        self.filesystem = Some(filesystem);
        self.handles.clear();
        self.callbacks.clear();
        self.cwd = "disc0:/".into();
        self.refresh_memory_stick();
    }

    pub(crate) fn filesystem_mut(&mut self) -> Option<&mut (dyn FileSystem + '_)> {
        match self.filesystem.as_mut() {
            Some(fs) => Some(fs.as_mut()),
            None => None,
        }
    }

    pub(crate) fn refresh_filesystem_metadata(&mut self) {
        if let Some(fs) = self.filesystem.as_mut() {
            for handle in self.handles.values_mut() {
                if let Ok(info) = fs.stat(&handle.path) {
                    handle.info = info;
                }
            }
        }
    }

    /// Captured stdout/stderr tail, bounded to 1 MiB. Guest writes still
    /// report their actual length if earlier diagnostic output is discarded.
    pub fn tty(&self) -> &[u8] {
        &self.tty
    }
    /// Adds kernel diagnostic output to the same bounded stdout/stderr tail.
    pub fn append_tty(&mut self, bytes: &[u8]) {
        let retained = bytes.len().min(MAX_TTY);
        let remove = (self.tty.len() + retained).saturating_sub(MAX_TTY);
        self.tty.drain(..remove);
        self.tty.extend_from_slice(&bytes[bytes.len() - retained..]);
    }
    pub fn feed_stdin(&mut self, bytes: &[u8]) {
        self.input.extend(bytes);
    }
    pub fn current_directory(&self) -> &str {
        &self.cwd
    }
    /// Configured asynchronous priority; -1 means inherit the requesting
    /// thread. u32::MAX queries the default for newly opened descriptors.
    pub fn async_priority(&self, fd: u32) -> Result<i32, u32> {
        if fd == u32::MAX {
            return Ok(self.default_async_priority);
        }
        self.handles
            .get(&fd)
            .map(|handle| handle.async_priority)
            .ok_or(BAD_FD)
    }
    pub fn take_callback_notifications(&mut self) -> Vec<(u32, u32)> {
        self.callbacks.drain(..).collect()
    }

    /// Functional device latency, not a measured PSP timing model. The default
    /// 4 ms estimates a UMD open; callers may choose another latency for tests
    /// or a future device model. Backend transfers themselves remain eager.
    pub fn set_async_latency_us(&mut self, latency: u64) {
        self.async_latency_us = latency;
    }

    /// Earliest outstanding completion, for an idle kernel to advance time.
    pub fn next_async_deadline(&self) -> Option<u64> {
        self.handles
            .values()
            .filter_map(|handle| handle.pending_deadline)
            .min()
    }

    /// Publish completed requests once. Callback registration alone never
    /// replays a completion. Firmware async_loop reads the then-current
    /// callback only after performing the operation:
    /// https://github.com/uofw/uofw/blob/master/src/kd/iofilemgr/iofilemgr.c
    pub fn advance(&mut self, now_us: u64) {
        for handle in self.handles.values_mut() {
            if handle
                .pending_deadline
                .is_some_and(|deadline| deadline <= now_us)
            {
                handle.pending_deadline = None;
                if let Some(callback) = handle.callback {
                    self.callbacks.push_back(callback);
                }
            }
        }
    }

    pub fn read_file(&mut self, path: &str, maximum: usize) -> Result<Vec<u8>, u32> {
        let path = normalize_path(&self.cwd, path)?;
        let filesystem = self.filesystem.as_mut().ok_or(NO_DEVICE)?;
        let info = filesystem.stat(&path)?;
        if info.is_directory {
            return Err(IS_DIRECTORY);
        }
        if info.size > maximum.min(64 * 1024 * 1024) as u64 {
            return Err(TOO_BIG);
        }
        let mut data = vec![0; info.size as usize];
        let mut offset = 0;
        while offset < data.len() {
            let count = filesystem.read(&path, offset as u64, &mut data[offset..])?;
            if count == 0 || count > data.len() - offset {
                return Err(IO_ERROR);
            }
            offset += count;
        }
        Ok(data)
    }

    /// Read a module from an existing readable disc descriptor at its current
    /// offset. The descriptor remains open and advances by bytes actually read.
    /// Firmware LoadModuleByID checks ioctl 0x208001; isofs accepts it, whereas
    /// arbitrary user Memory Stick descriptors are not load-module devices.
    /// https://github.com/uofw/uofw/blob/master/src/kd/modulemgr/loadModule.c
    /// https://github.com/uofw/uofw/blob/master/src/kd/isofs/isofs.c
    pub fn read_module_fd(&mut self, fd: u32, maximum: usize) -> Result<Vec<u8>, u32> {
        self.ready(fd)?;
        let handle = &self.handles[&fd];
        if handle.flags & 1 == 0 {
            return Err(BAD_FD);
        }
        if !handle.path.starts_with("disc0:/") {
            return Err(0x8002_0146); // PROHIBIT_LOADMODULE_DEVICE.
        }
        let remaining = handle.info.size.saturating_sub(handle.position);
        if remaining > maximum.min(64 * 1024 * 1024) as u64 {
            return Err(TOO_BIG);
        }
        let path = handle.path.clone();
        let mut data = vec![0; remaining as usize];
        let mut loaded = 0;
        while loaded < data.len() {
            let position = self.handles[&fd].position;
            let count = self.filesystem.as_mut().ok_or(NO_DEVICE)?.read(
                &path,
                position,
                &mut data[loaded..],
            )?;
            if count == 0 || count > data.len() - loaded {
                return Err(IO_ERROR);
            }
            loaded += count;
            self.handles.get_mut(&fd).unwrap().position += count as u64;
        }
        Ok(data)
    }

    pub fn supports(import: &Import) -> bool {
        match import.library.as_str() {
            "IoFileMgrForUser" => matches!(
                import.nid,
                0x109f_50bc
                    | 0x89aa_9906
                    | 0x810c_4bc3
                    | 0xff59_40b6
                    | 0x6a63_8d83
                    | 0xa0b5_a7c2
                    | 0x42ec_03ac
                    | 0x0fac_ab19
                    | 0x27eb_27b8
                    | 0x71b1_9e77
                    | 0x6896_3324
                    | 0x1b38_5d8f
                    | 0x3251_ea56
                    | 0xe23e_ec33
                    | 0x35db_d746
                    | 0xcb05_f8d6
                    | 0xace9_46e8
                    | 0x55f4_717d
                    | 0xab96_437f
                    | 0xb29d_df9c
                    | 0xe3eb_004c
                    | 0xeb09_2469
                    | 0xa12a_0514
                    | 0xf27a_9c51
                    | 0x06a7_0004
                    | 0x1117_c65f
                    | 0xb8a7_40f4
                    | 0x7791_03a0
                    | 0x54f5_fb11
                    | 0x6363_2449
                    | 0xe95a_012b
                    | 0xb293_727f
            ),
            "StdioForUser" => matches!(import.nid, 0x172d_316e | 0xa6ba_b2e9 | 0xf78b_a90a),
            _ => false,
        }
    }

    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), MemoryError> {
        self.invoke_inner(import, cpu, memory, None)
    }

    /// Executes with a virtual completion clock. WaitAsync/GetAsyncStat return
    /// a retry deadline while PollAsync reports 1; neither consumes the result
    /// or writes the completion output before the deadline.
    pub fn invoke_at(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
        now_us: u64,
        wait_allowed: bool,
    ) -> Result<IoCall, MemoryError> {
        self.advance(now_us);
        if import.library == "IoFileMgrForUser"
            && matches!(
                import.nid,
                0x3251_ea56 | 0xe23e_ec33 | 0x35db_d746 | 0xcb05_f8d6
            )
            && let Some(deadline) = self
                .handles
                .get(&cpu.r[4])
                .and_then(|handle| handle.pending_deadline)
        {
            let address = if import.nid == 0xcb05_f8d6 {
                cpu.r[6]
            } else {
                cpu.r[5]
            };
            if address != 0 {
                memory.check_range(address, 8)?;
            }
            let poll = import.nid == 0x3251_ea56 || (import.nid == 0xcb05_f8d6 && cpu.r[5] != 0);
            let value = if poll {
                1
            } else if !wait_allowed {
                0x8002_01a7
            } else {
                0
            };
            cpu.r[2] = value;
            cpu.r[3] = (value as i32 as i64 >> 32) as u32;
            return Ok(IoCall {
                value,
                wait_until: (!poll && wait_allowed).then_some(deadline),
            });
        }
        self.invoke_inner(import, cpu, memory, Some(now_us))?;
        // A configured zero latency still publishes once at this boundary.
        self.advance(now_us);
        Ok(IoCall {
            value: cpu.r[2],
            wait_until: None,
        })
    }

    fn invoke_inner(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
        now_us: Option<u64>,
    ) -> Result<(), MemoryError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        let mut wide = None;
        let result = if import.library == "StdioForUser" {
            match import.nid {
                0x172d_316e => 0,
                0xa6ba_b2e9 => 1,
                0xf78b_a90a => 2,
                _ => NOT_SUPPORTED,
            }
        } else if import.library != "IoFileMgrForUser" {
            NOT_SUPPORTED
        } else {
            match import.nid {
                0xb293_727f => {
                    let priority = a[1] as i32;
                    if priority != -1 && !(8..=119).contains(&priority) {
                        0x8002_0193
                    } else if a[0] == u32::MAX {
                        self.default_async_priority = priority;
                        0
                    } else if let Some(handle) = self.handles.get_mut(&a[0]) {
                        handle.async_priority = priority;
                        0
                    } else {
                        BAD_FD
                    }
                }
                0x6363_2449 | 0xe95a_012b => {
                    if let Err(error) = self.ready(a[0]) {
                        error
                    } else {
                        let value = self.ioctl(a, memory)?;
                        if import.nid == 0xe95a_012b {
                            self.complete(a[0], i64::from(value as i32), now_us);
                            0
                        } else {
                            value
                        }
                    }
                }
                0x54f5_fb11 => {
                    let device = guest_string(memory, a[0])?;
                    self.devctl(&device, a, memory)?
                }
                0x109f_50bc | 0x89aa_9906 => {
                    let path = guest_string(memory, a[0])?;
                    self.open(&path, a[1], import.nid == 0x89aa_9906, now_us)
                }
                0x810c_4bc3 | 0xff59_40b6 => self.close(a[0], import.nid == 0xff59_40b6, now_us),
                0x6a63_8d83 | 0xa0b5_a7c2 => {
                    let asynchronous = import.nid == 0xa0b5_a7c2;
                    if asynchronous && self.ready(a[0]).is_err() {
                        self.ready(a[0]).unwrap_err()
                    } else {
                        let result = self.read(a[0], a[1], a[2], memory)?;
                        if asynchronous {
                            self.complete(a[0], i64::from(result as i32), now_us);
                            0
                        } else {
                            result
                        }
                    }
                }
                0x42ec_03ac | 0x0fac_ab19 => {
                    let asynchronous = import.nid == 0x0fac_ab19;
                    if asynchronous && self.ready(a[0]).is_err() {
                        self.ready(a[0]).unwrap_err()
                    } else {
                        let result = self.write(a[0], a[1], a[2], memory)?;
                        if asynchronous {
                            self.complete(a[0], i64::from(result as i32), now_us);
                            0
                        } else {
                            result
                        }
                    }
                }
                0x27eb_27b8 | 0x71b1_9e77 | 0x6896_3324 | 0x1b38_5d8f => {
                    let is_wide = matches!(import.nid, 0x27eb_27b8 | 0x71b1_9e77);
                    let asynchronous = matches!(import.nid, 0x71b1_9e77 | 0x1b38_5d8f);
                    let offset = if is_wide {
                        ((u64::from(a[3]) << 32) | u64::from(a[2])) as i64
                    } else {
                        i64::from(a[1] as i32)
                    };
                    let whence = if is_wide { a[4] } else { a[2] };
                    if asynchronous && self.ready(a[0]).is_err() {
                        self.ready(a[0]).unwrap_err()
                    } else {
                        let result = self.seek(a[0], offset, whence);
                        if asynchronous {
                            self.complete(a[0], result, now_us);
                            0
                        } else {
                            if is_wide {
                                wide = Some(result);
                            }
                            result as u32
                        }
                    }
                }
                0x3251_ea56 | 0xe23e_ec33 | 0x35db_d746 | 0xcb05_f8d6 => self.collect(
                    a[0],
                    if import.nid == 0xcb05_f8d6 {
                        a[2]
                    } else {
                        a[1]
                    },
                    memory,
                )?,
                0xace9_46e8 => {
                    let path = guest_string(memory, a[0])?;
                    // The PSP refuses getstat on a device's volume root;
                    // filesystem stat itself still exposes it for chdir/list.
                    if normalize_path(&self.cwd, &path).is_ok_and(|path| path == "disc0:/") {
                        INVALID
                    } else {
                        match self.stat(&path) {
                            Ok(info) => {
                                let path = normalize_path(&self.cwd, &path).unwrap();
                                let read_only =
                                    self.filesystem.as_ref().unwrap().is_read_only(&path);
                                let sector =
                                    self.filesystem.as_mut().unwrap().start_sector(&path).ok();
                                write_stat(memory, a[1], info, read_only)?;
                                if let Some(sector) = sector {
                                    write_iso_private(memory, a[1], sector)?;
                                }
                                0
                            }
                            Err(error) => error,
                        }
                    }
                }
                0x55f4_717d => {
                    let path = guest_string(memory, a[0])?;
                    self.chdir(&path).err().unwrap_or(0)
                }
                0xab96_437f => {
                    let path = guest_string(memory, a[0])?;
                    match normalize_path(&self.cwd, &path) {
                        Ok(path) => self
                            .filesystem
                            .as_mut()
                            .ok_or(NO_DEVICE)
                            .and_then(|fs| fs.sync(&path))
                            .err()
                            .unwrap_or(0),
                        Err(error) => error,
                    }
                }
                0xb29d_df9c => {
                    let path = guest_string(memory, a[0])?;
                    self.open_directory(&path)
                }
                0xe3eb_004c => self.read_directory(a[0], a[1], memory)?,
                0xeb09_2469 => {
                    if self.handles.get(&a[0]).is_some_and(|h| h.entries.is_some()) {
                        self.handles.remove(&a[0]);
                        0
                    } else {
                        BAD_FD
                    }
                }
                0xa12a_0514 => {
                    if let Some(handle) = self.handles.get_mut(&a[0]) {
                        handle.callback = (a[1] != 0).then_some((a[1], a[2]));
                        0
                    } else {
                        BAD_FD
                    }
                }
                0xf27a_9c51 | 0x06a7_0004 | 0x1117_c65f | 0x7791_03a0 => {
                    let path = guest_string(memory, a[0])?;
                    let destination = if import.nid == 0x7791_03a0 {
                        Some(guest_string(memory, a[1])?)
                    } else {
                        None
                    };
                    (|| {
                        let path = normalize_path(&self.cwd, &path)?;
                        let destination = destination
                            .as_deref()
                            .map(|p| normalize_path(&self.cwd, p))
                            .transpose()?;
                        let fs = self.filesystem.as_mut().ok_or(NO_DEVICE)?;
                        match import.nid {
                            0xf27a_9c51 => fs.remove(&path),
                            0x06a7_0004 => fs.create_dir(&path, a[1]),
                            0x1117_c65f => fs.remove_dir(&path),
                            _ => {
                                let destination = destination.as_ref().unwrap();
                                fs.rename(&path, destination)?;
                                for handle in self.handles.values_mut() {
                                    if let Some(renamed) =
                                        renamed_path(&handle.path, &path, destination)
                                    {
                                        handle.path = renamed;
                                    }
                                }
                                if let Some(renamed) = renamed_path(&self.cwd, &path, destination) {
                                    self.cwd = renamed;
                                }
                                Ok(())
                            }
                        }
                    })()
                    .err()
                    .unwrap_or(0)
                }
                0xb8a7_40f4 => READ_ONLY, // Timestamp/attribute mutation is not implemented.
                _ => NOT_SUPPORTED,
            }
        };
        let result = wide.unwrap_or_else(|| i64::from(result as i32));
        cpu.r[2] = result as u32;
        cpu.r[3] = (result as u64 >> 32) as u32;
        Ok(())
    }

    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        let path = normalize_path(&self.cwd, path)?;
        let mut info = self.filesystem.as_mut().ok_or(NO_DEVICE)?.stat(&path)?;
        if path == "umd0:" {
            info.size /= 2048;
        }
        Ok(info)
    }

    pub fn chdir(&mut self, path: &str) -> Result<(), u32> {
        let path = normalize_path(&self.cwd, path)?;
        let info = self.filesystem.as_mut().ok_or(NO_DEVICE)?.stat(&path)?;
        if !info.is_directory {
            return Err(NOT_DIRECTORY);
        }
        self.cwd = path;
        Ok(())
    }

    /// The UMD drive's commands (on umd0:, umd1: and umd:), after PPSSPP's sceIoDevctl: the disc's type,
    /// its current and last sectors, and seeking or reading ahead into its cache, which a disc image needs
    /// nothing for. Patapon waits on the read-ahead before it reads its data. Others stay unsupported.
    fn umd_devctl(&mut self, a: [u32; 6], memory: &mut Memory) -> Result<u32, MemoryError> {
        const BAD_PARAMETERS: u32 = 0x8022_0081;
        let input = a[3] >= 4 && memory.check_range(a[2], 4).is_ok();
        let output = |size: u32| a[4] & 3 == 0 && a[5] >= size && memory.check_range(a[4], size as usize).is_ok();
        Ok(match a[1] {
            // The disc's type: a game.
            0x01f2_0001 if output(8) => {
                memory.write_u32(a[4] + 4, 0x10)?;
                0
            }
            // The sector the drive is at.
            0x01f2_0002 if output(4) => {
                memory.write_u32(a[4], 0x10)?;
                0
            }
            // The disc's last sector.
            0x01f2_0003 if input && output(4) => {
                let Some(filesystem) = self.filesystem.as_mut() else {
                    return Ok(NO_DEVICE);
                };
                match filesystem.stat("umd0:") {
                    Ok(info) => {
                        memory.write_u32(a[4], (info.size / 2048).saturating_sub(1) as u32)?;
                        0
                    }
                    Err(error) => error,
                }
            }
            // Seek, read ahead into the cache, and wait for, poll or cancel that read: done at once.
            0x01f1_00a3 | 0x01f1_00a4 | 0x01f3_00a7 | 0x01f3_00a8 | 0x01f3_00a9 if input => 0,
            // Read ahead and say it finished.
            0x01f3_00a5 if input => {
                if output(4) {
                    memory.write_u32(a[4], 1)?;
                }
                0
            }
            0x01f2_0001 | 0x01f2_0002 | 0x01f2_0003 | 0x01f1_00a3 | 0x01f1_00a4 | 0x01f3_00a5 | 0x01f3_00a7
            | 0x01f3_00a8 | 0x01f3_00a9 => BAD_PARAMETERS,
            _ => NOT_SUPPORTED,
        })
    }

    fn devctl(
        &mut self,
        device: &str,
        a: [u32; 6],
        memory: &mut Memory,
    ) -> Result<u32, MemoryError> {
        // Command ABIs cross-checked against PPSSPP sceIo.cpp and the
        // pspautotests io/msstor tests. Media presence and capacity come from
        // the attached filesystem rather than an invented inserted card.
        const BAD_PARAMETERS: u32 = 0x8022_0081;
        self.refresh_memory_stick();
        let device = device.to_ascii_lowercase();
        let fat = device == "fatms0:";
        let controller = matches!(device.as_str(), "mscmhc0:" | "ms0:" | "memstick:");
        if matches!(device.as_str(), "umd0:" | "umd1:" | "umd:") {
            return self.umd_devctl(a, memory);
        }
        if !fat && !controller {
            return Ok(if device == "disc0:" { NOT_SUPPORTED } else { NO_DEVICE });
        }
        let input_word =
            a[2] != 0 && a[2] & 3 == 0 && a[3] >= 4 && memory.check_range(a[2], 4).is_ok();
        let output_word = a[4] != 0 && a[4] & 3 == 0 && memory.check_range(a[4], 4).is_ok();
        match a[1] {
            0x0241_5821 | 0x0201_5804
                if (fat && a[1] == 0x0241_5821) || (controller && a[1] == 0x0201_5804) =>
            {
                if !input_word || a[4] != 0 {
                    return Ok(BAD_PARAMETERS);
                }
                let callback = memory.read_u32(a[2])?;
                let callbacks = if fat {
                    &mut self.memory_stick_fat_callbacks
                } else {
                    &mut self.memory_stick_callbacks
                };
                if callback == 0 || callback > i32::MAX as u32 || callbacks.len() == 32 {
                    return Ok(INVALID);
                }
                // Kernel checks that this UID names a callback before dispatch.
                // Empty-slot registration stores the subscription without an
                // invented insertion event.
                callbacks.push(callback);
                if self.memory_stick_present {
                    self.callbacks.push_back((callback, 1));
                }
                Ok(0)
            }
            0x0241_5822 | 0x0201_5805
                if (fat && a[1] == 0x0241_5822) || (controller && a[1] == 0x0201_5805) =>
            {
                if !input_word {
                    return Ok(BAD_PARAMETERS);
                }
                let callback = memory.read_u32(a[2])?;
                let callbacks = if fat {
                    &mut self.memory_stick_fat_callbacks
                } else {
                    &mut self.memory_stick_callbacks
                };
                let Some(index) = callbacks.iter().position(|&id| id == callback) else {
                    return Ok(INVALID);
                };
                callbacks.remove(index);
                Ok(0)
            }
            0x0242_5823 if fat => {
                // Hardware ignores outLen for this particular query.
                if a[4]
                    .checked_add(a[5])
                    .is_none_or(|end| end > i32::MAX as u32)
                {
                    return Ok(0x8002_00d3);
                }
                if !output_word {
                    return Ok(INVALID);
                }
                memory.write_u32(
                    a[4],
                    u32::from(self.memory_stick_present && self.memory_stick_fat_enabled),
                )?;
                Ok(0)
            }
            0x0202_5801 | 0x0202_5806 if controller => {
                if !output_word || a[5] < 4 {
                    return Ok(BAD_PARAMETERS);
                }
                let state = match (a[1], self.memory_stick_present) {
                    (0x0202_5801, true) => 4,
                    (0x0202_5801, false) => 1,
                    (_, true) => 1,
                    (_, false) => 2,
                };
                memory.write_u32(a[4], state)?;
                Ok(0)
            }
            0x0241_5823 if fat => {
                if !input_word || a[3] != 4 {
                    return Ok(BAD_PARAMETERS);
                }
                let state = memory.read_u32(a[2])?;
                if state > 1 {
                    return Ok(INVALID);
                }
                if state == 1 && !self.memory_stick_present {
                    return Ok(NO_DEVICE);
                }
                self.memory_stick_fat_enabled = state != 0;
                Ok(0)
            }
            0x0242_5824 => {
                if !self.memory_stick_present {
                    return Ok(NO_DEVICE);
                }
                if !output_word || a[5] != 4 {
                    return Ok(BAD_PARAMETERS);
                }
                let read_only = self.filesystem.as_ref().unwrap().is_read_only("ms0:/");
                memory.write_u32(a[4], u32::from(read_only))?;
                Ok(0)
            }
            0x0242_5818 => {
                if !self.memory_stick_present {
                    return Ok(NO_DEVICE);
                }
                if !input_word {
                    return Ok(BAD_PARAMETERS);
                }
                let destination = memory.read_u32(a[2])?;
                if destination == 0
                    || destination & 3 != 0
                    || memory.check_range(destination, 20).is_err()
                {
                    return Ok(BAD_PARAMETERS);
                }
                let (free, total) = match self.filesystem.as_mut().unwrap().free_space("ms0:/") {
                    Ok(space) => space,
                    Err(error) => return Ok(error),
                };
                let clusters = (total / 32768).min(u32::MAX as u64) as u32;
                let free_clusters = (free.min(total) / 32768).min(u32::MAX as u64) as u32;
                // The third PSP field mirrors the maximum cluster count.
                for (index, value) in [clusters, free_clusters, clusters, 512, 64]
                    .into_iter()
                    .enumerate()
                {
                    memory.write_u32(destination + index as u32 * 4, value)?;
                }
                Ok(0)
            }
            _ => Ok(NOT_SUPPORTED),
        }
    }

    fn refresh_memory_stick(&mut self) {
        let present = self
            .filesystem
            .as_mut()
            .is_some_and(|fs| fs.stat("ms0:/").is_ok_and(|info| info.is_directory));
        if present == self.memory_stick_present {
            return;
        }
        self.memory_stick_present = present;
        self.memory_stick_fat_enabled = present;
        let state = if present { 1 } else { 2 };
        for callback in self
            .memory_stick_callbacks
            .iter()
            .chain(&self.memory_stick_fat_callbacks)
        {
            self.callbacks.push_back((*callback, state));
        }
    }

    fn available_fd(&self) -> Result<u32, u32> {
        (3..64)
            .find(|fd| !self.handles.contains_key(fd))
            .ok_or(TOO_MANY_FILES)
    }

    fn open(&mut self, path: &str, flags: u32, asynchronous: bool, now_us: Option<u64>) -> u32 {
        // SCE_O_NOBUF (0x4000) is a valid device-buffer hint, used by retail
        // disc reads. This functional backend has no device ring buffer.
        // uOFW io flags and isofsDrvOpen's readFlags |= 8 handling:
        // https://github.com/uofw/uofw/blob/master/include/iofilemgr_kernel.h
        // https://github.com/uofw/uofw/blob/master/src/kd/isofs/isofs.c
        // FGAMEDATA marks game-data/NPDRM handles. Until a separate key/setup
        // ioctl, reads use the ordinary file bytes; this flag alone does not
        // request successful decryption. SCE_O_ENCRYPTED remains unsupported.
        // uOFW include/iofilemgr_kernel.h and isofsDrvOpen accept this bit.
        // Bits 16-19 come with Star Wars: Battlefront II's disc reads (0x000f0001), which the PSP opens; they
        // ask nothing of this backend either.
        if flags & 3 == 0 || flags & !0x400f_cf0f != 0 {
            return INVALID;
        }
        let path = match normalize_path(&self.cwd, path) {
            Ok(path) => path,
            Err(error) => return error,
        };
        let fd = match self.available_fd() {
            Ok(fd) => fd,
            Err(error) => return error,
        };
        let outcome = (|| {
            let fs = self.filesystem.as_mut().ok_or(NO_DEVICE)?;
            let initial = fs.stat(&path);
            let mut info = match initial {
                Ok(info) => {
                    if flags & 0x0a00 == 0x0a00 {
                        return Err(0x8001_0011);
                    }
                    info
                }
                Err(NOT_FOUND) if flags & 0x0200 != 0 => {
                    fs.truncate(&path, 0)?;
                    fs.stat(&path)?
                }
                Err(error) => return Err(error),
            };
            if info.is_directory {
                return Err(IS_DIRECTORY);
            }
            if flags & (0x0200 | 0x0400) != 0 {
                fs.truncate(&path, if flags & 0x0400 != 0 { 0 } else { info.size })?;
                info = fs.stat(&path)?;
            }
            if flags & 2 != 0 {
                fs.write(&path, 0, &[])?;
            }
            Ok(info)
        })();
        if let Err(error) = outcome
            && !asynchronous
        {
            return error;
        }
        let info = outcome.unwrap_or(FileInfo {
            size: 0,
            is_directory: false,
        });
        let open_error = outcome.err();
        if open_error.is_none() {
            for handle in self
                .handles
                .values_mut()
                .filter(|handle| handle.path.eq_ignore_ascii_case(&path))
            {
                handle.info = info;
            }
        }
        // Bare umd0: is the raw UMD block device. Its read sizes, return
        // counts and seek positions use 2048-byte sectors, unlike ISO files.
        // https://github.com/hrydgard/ppsspp/blob/master/Core/FileSystems/ISOFileSystem.cpp
        let unit = if path == "umd0:" { 2048 } else { 1 };
        self.handles.insert(
            fd,
            Handle {
                path,
                position: if flags & 0x0100 != 0 {
                    info.size / u64::from(unit)
                } else {
                    0
                },
                unit,
                info,
                flags,
                pending: None,
                pending_deadline: None,
                closing: asynchronous && open_error.is_some(),
                open_error,
                entries: None,
                callback: None,
                async_priority: self.default_async_priority,
                pgd: None,
            },
        );
        if asynchronous {
            self.complete(fd, i64::from(open_error.unwrap_or(fd) as i32), now_us);
        }
        fd
    }

    fn ready(&self, fd: u32) -> Result<(), u32> {
        let handle = self.handles.get(&fd).ok_or(BAD_FD)?;
        if handle.pending.is_some() {
            return Err(ASYNC_BUSY);
        }
        if let Some(error) = handle.open_error {
            return Err(error);
        }
        if handle.entries.is_some() {
            return Err(IS_DIRECTORY);
        }
        Ok(())
    }

    fn ioctl(&mut self, a: [u32; 6], memory: &mut Memory) -> Result<u32, MemoryError> {
        let path = self.handles[&a[0]].path.clone();
        match a[1] {
            // The game's key for a PGD file (amctrl, after PPSSPP's sceIo): the file's data is decrypted from
            // here on. A file that is no PGD is read as it is; one whose MACs fail is an error.
            0x0410_0001 => {
                let key = if a[3] == 16 && memory.check_range(a[2], 16).is_ok() {
                    Some(memory.read_copy(a[2], 16)?.try_into().unwrap())
                } else {
                    None
                };
                return Ok(self.open_pgd(a[0], 0, key));
            }
            // Seek, as Patapon does on a disc file before reading it: a 16-byte {u64 offset, u32, u32 whence}
            // whatever the length given, and an I/O error beyond either end (PPSSPP's sceIo, __IoIoctl).
            0x0101_0005 => {
                if a[3] < 4 || memory.check_range(a[2], 16).is_err() {
                    return Ok(INVALID);
                }
                let offset = u64::from(memory.read_u32(a[2])?) | u64::from(memory.read_u32(a[2] + 4)?) << 32;
                let whence = memory.read_u32(a[2] + 12)?;
                let handle = &self.handles[&a[0]];
                let size = handle.info.size / u64::from(handle.unit);
                let base = match whence {
                    0 => 0,
                    1 => handle.position,
                    2 => size,
                    _ => return Ok(INVALID),
                };
                let target = i128::from(base) + i128::from(offset as i64);
                if target < 0 || target > i128::from(size) {
                    return Ok(IO_ERROR);
                }
                self.handles.get_mut(&a[0]).unwrap().position = target as u64;
                return Ok(0);
            }
            // The sector size and the file's position.
            0x0102_0003 | 0x0102_0004 => {
                if a[5] < 4 || memory.check_range(a[4], 4).is_err() {
                    return Ok(INVALID);
                }
                let value = if a[1] == 0x0102_0003 { 2048 } else { self.handles[&a[0]].position as u32 };
                memory.write_u32(a[4], value)?;
                return Ok(0);
            }
            _ => {}
        }
        let output_size = match a[1] {
            0x0102_0006 => 4,
            0x0102_0007 => 8,
            _ => return Ok(NOT_SUPPORTED),
        };
        if a[4] == 0
            || a[4] & 3 != 0
            || a[5] < output_size
            || memory.check_range(a[4], output_size as usize).is_err()
        {
            return Ok(INVALID);
        }
        let Some(filesystem) = self.filesystem.as_mut() else {
            return Ok(NO_DEVICE);
        };
        match a[1] {
            0x0102_0006 => match filesystem.start_sector(&path) {
                Ok(sector) => {
                    memory.write_u32(a[4], sector)?;
                    Ok(0)
                }
                Err(error) => Ok(error),
            },
            0x0102_0007 => {
                if !path.starts_with("disc0:/") {
                    return Ok(NOT_SUPPORTED);
                }
                match filesystem.stat(&path) {
                    Ok(info) => {
                        memory.load(a[4], &info.size.to_le_bytes())?;
                        Ok(0)
                    }
                    Err(error) => Ok(error),
                }
            }
            _ => unreachable!(),
        }
    }

    fn complete(&mut self, fd: u32, result: i64, now_us: Option<u64>) {
        if let Some(handle) = self.handles.get_mut(&fd) {
            handle.pending = Some(result);
            handle.pending_deadline = now_us.map(|now| now.saturating_add(self.async_latency_us));
            if now_us.is_none()
                && let Some(callback) = handle.callback
            {
                self.callbacks.push_back(callback);
            }
        }
    }

    fn close(&mut self, fd: u32, asynchronous: bool, now_us: Option<u64>) -> u32 {
        if fd <= 2 {
            return 0x8002_00d1;
        }
        let Some(handle) = self.handles.get_mut(&fd) else {
            return BAD_FD;
        };
        if handle.pending.is_some() {
            return ASYNC_BUSY;
        }
        if asynchronous {
            handle.closing = true;
            self.complete(fd, 0, now_us);
        } else {
            self.handles.remove(&fd);
        }
        0
    }

    fn read(
        &mut self,
        fd: u32,
        address: u32,
        size: u32,
        memory: &mut Memory,
    ) -> Result<u32, MemoryError> {
        if size > i32::MAX as u32 {
            return Ok(INVALID);
        }
        if fd == 0 {
            let count = (size as usize).min(self.input.len());
            if count == 0 {
                return Ok(0);
            }
            memory.check_range(address, count)?;
            let bytes: Vec<_> = self.input.drain(..count).collect();
            memory.load(address, &bytes)?;
            return Ok(count as u32);
        }
        if let Err(error) = self.ready(fd) {
            return Ok(error);
        }
        let handle = &self.handles[&fd];
        if handle.flags & 1 == 0 {
            return Ok(BAD_FD);
        }
        if size == 0 {
            return Ok(0);
        }
        let unit = u64::from(handle.unit);
        let Some(requested) = u64::from(size)
            .checked_mul(unit)
            .and_then(|size| usize::try_from(size).ok())
        else {
            return Ok(INVALID);
        };
        // Validate the complete sector buffer before backend I/O or cursor
        // changes, including reads which will reach the image boundary.
        memory.check_range(address, requested)?;
        let count =
            u64::from(size).min((handle.info.size / unit).saturating_sub(handle.position)) * unit;
        let count = count as usize;
        if count == 0 {
            return Ok(0);
        }
        if handle.pgd.is_some() {
            return self.read_pgd(fd, address, count, memory);
        }
        let mut bytes = vec![0; count];
        let result = self
            .filesystem
            .as_mut()
            .ok_or(NO_DEVICE)
            .and_then(|fs| fs.read(&handle.path, handle.position * unit, &mut bytes));
        match result {
            Ok(count) if count <= bytes.len() && count.is_multiple_of(unit as usize) => {
                memory.load(address, &bytes[..count])?;
                let units = count as u64 / unit;
                self.handles.get_mut(&fd).unwrap().position += units;
                Ok(units as u32)
            }
            Ok(_) => Ok(IO_ERROR),
            Err(error) => Ok(error),
        }
    }

    /// Opens the PGD whose header is at `base` in an open file: from then on the file reads as its decrypted
    /// data. A file that is no PGD stays as it is; one whose MACs fail with this key is an error.
    fn open_pgd(&mut self, fd: u32, base: u64, key: Option<[u8; 16]>) -> u32 {
        let path = self.handles[&fd].path.clone();
        let Some(filesystem) = self.filesystem.as_mut() else {
            return NO_DEVICE;
        };
        let mut header = [0u8; 0x90];
        if !matches!(filesystem.read(&path, base, &mut header), Ok(0x90)) {
            return 0;
        }
        match crate::pgd::Pgd::open(&header, key.as_ref()) {
            Ok(pgd) => {
                let handle = self.handles.get_mut(&fd).unwrap();
                handle.info.size = u64::from(pgd.data_size);
                handle.position = 0;
                handle.pgd = Some(PgdFile { pgd, base, cache: None });
                0
            }
            Err(crate::pgd::Error::NotPgd) => 0,
            Err(crate::pgd::Error::Invalid) => crate::pgd::INVALID_HEADER,
            Err(crate::pgd::Error::Unsupported) => NOT_SUPPORTED,
        }
    }

    pub fn supports_npdrm(nid: u32) -> bool {
        matches!(nid, 0xa133_6091 | 0x9b74_5542 | 0x2759_87d1 | 0x08d9_8894 | 0x219e_f5cc)
    }

    /// scePspNpDrm_user: the licensee key a game gives, and EDATA files, whose PGD header sits at 0x90
    /// after a "\0PSPEDAT" header and opens with the key its inner MAC gives (after PPSSPP).
    pub fn npdrm(&mut self, nid: u32, a: [u32; 6], memory: &Memory) -> Result<u32, MemoryError> {
        const NO_LICENSEE_KEY: u32 = 0x8055_0901;
        const INVALID_FILE: u32 = 0x8055_0902;
        Ok(match nid {
            0xa133_6091 => {
                if memory.check_range(a[0], 16).is_err() {
                    INVALID_FILE
                } else {
                    self.licensee_key = Some(memory.read_copy(a[0], 16)?.try_into().unwrap());
                    0
                }
            }
            0x9b74_5542 => {
                self.licensee_key = None;
                0
            }
            0x2759_87d1 => 0,
            0x08d9_8894 => {
                let Some(handle) = self.handles.get(&a[0]) else {
                    return Ok(u32::MAX);
                };
                let path = handle.path.clone();
                let mut magic = [0u8; 8];
                let edata = self
                    .filesystem
                    .as_mut()
                    .is_some_and(|fs| matches!(fs.read(&path, 0, &mut magic), Ok(8)) && &magic == b"\0PSPEDAT");
                if !edata {
                    0
                } else if self.licensee_key.is_none() {
                    NO_LICENSEE_KEY
                } else {
                    self.open_pgd(a[0], 0x90, None)
                }
            }
            _ => match self.handles.get(&a[0]) {
                Some(handle) => handle.info.size as u32,
                None => BAD_FD,
            },
        })
    }

    /// Reads `count` bytes of a PGD file's decrypted data from its position, a block at a time.
    fn read_pgd(&mut self, fd: u32, address: u32, count: usize, memory: &mut Memory) -> Result<u32, MemoryError> {
        let handle = self.handles.get_mut(&fd).unwrap();
        let Some(filesystem) = self.filesystem.as_mut() else {
            return Ok(NO_DEVICE);
        };
        let PgdFile { pgd, base, cache } = handle.pgd.as_mut().unwrap();
        let block_size = pgd.block_size as usize;
        let mut out = Vec::with_capacity(count);
        while out.len() < count {
            let at = handle.position as usize + out.len();
            let index = (at / block_size) as u32;
            if cache.as_ref().is_none_or(|(cached, _)| *cached != index) {
                let mut block = vec![0; block_size];
                let offset = *base + u64::from(pgd.data_offset) + u64::from(index) * block_size as u64;
                if let Err(error) = filesystem.read(&handle.path, offset, &mut block) {
                    return Ok(error);
                }
                pgd.decrypt_block(index, &mut block);
                *cache = Some((index, block));
            }
            let block = &cache.as_ref().unwrap().1;
            let from = at % block_size;
            let take = (block_size - from).min(count - out.len());
            out.extend_from_slice(&block[from..from + take]);
        }
        memory.load(address, &out)?;
        handle.position += count as u64;
        Ok(count as u32)
    }

    fn write(
        &mut self,
        fd: u32,
        address: u32,
        size: u32,
        memory: &Memory,
    ) -> Result<u32, MemoryError> {
        if size > i32::MAX as u32 {
            return Ok(INVALID);
        }
        if !matches!(fd, 1 | 2)
            && let Err(error) = self.ready(fd)
        {
            return Ok(error);
        }
        if !matches!(fd, 1 | 2) && self.handles[&fd].flags & 2 == 0 {
            return Ok(BAD_FD);
        }
        if size == 0 {
            return Ok(0);
        }
        let bytes = memory.read_copy(address, size as usize)?;
        if matches!(fd, 1 | 2) {
            self.append_tty(&bytes);
            return Ok(size);
        }
        let handle = &self.handles[&fd];
        let path = handle.path.clone();
        let position = handle.position;
        let append = handle.flags & 0x100 != 0;
        let Some(filesystem) = self.filesystem.as_mut() else {
            return Ok(NO_DEVICE);
        };
        // Aliases and other descriptors can change EOF since this handle was
        // opened. Append must use the current file size, never its old cache.
        let info = match filesystem.stat(&path) {
            Ok(info) if !info.is_directory => info,
            Ok(_) => return Ok(IS_DIRECTORY),
            Err(error) => return Ok(error),
        };
        let offset = if append { info.size } else { position };
        let result = filesystem.write(&path, offset, &bytes);
        match result {
            Ok(count) if count <= bytes.len() => {
                let handle = self.handles.get_mut(&fd).unwrap();
                handle.position = offset + count as u64;
                let size = info.size.max(handle.position);
                for handle in self
                    .handles
                    .values_mut()
                    .filter(|handle| handle.path.eq_ignore_ascii_case(&path))
                {
                    handle.info.size = size;
                }
                Ok(count as u32)
            }
            Ok(_) => Ok(IO_ERROR),
            Err(error) => Ok(error),
        }
    }

    fn seek(&mut self, fd: u32, offset: i64, whence: u32) -> i64 {
        if let Err(error) = self.ready(fd) {
            return i64::from(error as i32);
        }
        let handle = self.handles.get_mut(&fd).unwrap();
        let base = match whence {
            0 => 0,
            1 => handle.position,
            2 => handle.info.size / u64::from(handle.unit),
            _ => return i64::from(INVALID as i32),
        };
        let position = i128::from(base) + i128::from(offset);
        if position < 0 || position > i128::from(i64::MAX) {
            return i64::from(INVALID as i32);
        }
        handle.position = position as u64;
        position as i64
    }

    fn collect(&mut self, fd: u32, address: u32, memory: &mut Memory) -> Result<u32, MemoryError> {
        let Some(handle) = self.handles.get_mut(&fd) else {
            return Ok(BAD_FD);
        };
        let Some(result) = handle.pending else {
            return Ok(NO_ASYNC);
        };
        if handle.pending_deadline.is_some() {
            return Ok(1);
        }
        if address != 0 {
            memory.check_range(address, 8)?;
            memory.load(address, &result.to_le_bytes())?;
        }
        handle.pending = None;
        if handle.closing {
            self.handles.remove(&fd);
        }
        Ok(0)
    }

    fn open_directory(&mut self, path: &str) -> u32 {
        let path = match normalize_path(&self.cwd, path) {
            Ok(path) => path,
            Err(error) => return error,
        };
        let fd = match self.available_fd() {
            Ok(fd) => fd,
            Err(error) => return error,
        };
        let result = self.filesystem.as_mut().ok_or(NO_DEVICE).and_then(|fs| {
            let info = fs.stat(&path)?;
            if !info.is_directory {
                return Err(NOT_DIRECTORY);
            }
            Ok((info, fs.list(&path)?))
        });
        match result {
            Ok((info, entries)) => {
                self.handles.insert(
                    fd,
                    Handle {
                        path,
                        position: 0,
                        unit: 1,
                        info,
                        flags: 1,
                        pending: None,
                        pending_deadline: None,
                        closing: false,
                        open_error: None,
                        entries: Some(entries.into()),
                        callback: None,
                        async_priority: self.default_async_priority,
                        pgd: None,
                    },
                );
                fd
            }
            Err(error) => error,
        }
    }

    fn read_directory(
        &mut self,
        fd: u32,
        address: u32,
        memory: &mut Memory,
    ) -> Result<u32, MemoryError> {
        let Some(handle) = self.handles.get_mut(&fd) else {
            return Ok(BAD_FD);
        };
        let Some(entries) = handle.entries.as_mut() else {
            return Ok(BAD_FD);
        };
        let Some(entry) = entries.front() else {
            return Ok(0);
        };
        memory.check_range(address, 352)?;
        let read_only = self
            .filesystem
            .as_ref()
            .is_none_or(|fs| fs.is_read_only(&handle.path));
        let sector = normalize_path(&handle.path, &entry.name)
            .ok()
            .and_then(|path| {
                self.filesystem
                    .as_mut()
                    .and_then(|fs| fs.start_sector(&path).ok())
            });
        write_stat(memory, address, entry.info, read_only)?;
        if let Some(sector) = sector {
            write_iso_private(memory, address, sector)?;
        }
        let mut name = [0; 256];
        let count = entry.name.len().min(255);
        name[..count].copy_from_slice(&entry.name.as_bytes()[..count]);
        memory.load(address + 88, &name)?;
        entries.pop_front();
        Ok(1)
    }
}

fn renamed_path(path: &str, source: &str, destination: &str) -> Option<String> {
    if path.eq_ignore_ascii_case(source) {
        return Some(destination.into());
    }
    if path
        .get(..source.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(source))
        && path.as_bytes().get(source.len()) == Some(&b'/')
    {
        return Some(format!("{destination}{}", &path[source.len()..]));
    }
    None
}

pub fn normalize_path(cwd: &str, path: &str) -> Result<String, u32> {
    if path.len() > MAX_PATH || path.bytes().any(|b| b == 0 || b == b'\\' || b < 32) {
        return Err(INVALID);
    }
    // An empty raw-device path is distinct from the ISO root directory.
    // Preserve only this verified spelling; nonempty umd0 paths retain their
    // existing filesystem alias behavior.
    if path
        .split_once(':')
        .is_some_and(|(device, tail)| device.eq_ignore_ascii_case("umd0") && tail.is_empty())
    {
        return Ok("umd0:".into());
    }
    let canonical_device = |device: &str| {
        if device.eq_ignore_ascii_case("disc0") || device.eq_ignore_ascii_case("umd0") {
            Ok("disc0")
        } else if device.eq_ignore_ascii_case("ms0") || device.eq_ignore_ascii_case("fatms0") {
            Ok("ms0")
        } else {
            Err(NO_DEVICE)
        }
    };
    // A device path without its first slash ("ms0:PSP/SAVEDATA", as Metal Gear Solid: Peace Walker
    // spells its save directory) is from the device's root, as PPSSPP's RealPath reads it.
    let (device, tail, relative) = if let Some((device, tail)) = path.split_once(':') {
        (canonical_device(device)?, tail, false)
    } else {
        let device = canonical_device(cwd.split_once(':').ok_or(INVALID)?.0)?;
        (device, path, !path.starts_with('/'))
    };
    let mut parts: Vec<&str> = if relative {
        cwd.split_once(':')
            .ok_or(INVALID)?
            .1
            .split('/')
            .filter(|p| !p.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    for part in tail.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(INVALID);
                }
            }
            _ if part.contains(':') => return Err(INVALID),
            _ => parts.push(part),
        }
    }
    let result = format!("{device}:/{}", parts.join("/"));
    if result.len() > MAX_PATH {
        return Err(INVALID);
    }
    Ok(result)
}

fn guest_string(memory: &Memory, address: u32) -> Result<String, MemoryError> {
    let mut bytes = Vec::new();
    for offset in 0..=MAX_PATH {
        let byte = memory.read_u8(address.wrapping_add(offset as u32))?;
        if byte == 0 {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        bytes.push(byte);
    }
    // normalize_path rejects the overlong value without an unbounded scan.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn write_stat(
    memory: &mut Memory,
    address: u32,
    info: FileInfo,
    read_only: bool,
) -> Result<(), MemoryError> {
    memory.check_range(address, 88)?;
    let mut bytes = [0; 64];
    let mode = if info.is_directory {
        0x1000_u32 | if read_only { 0o555 } else { 0o777 }
    } else {
        0x2000 | if read_only { 0o444 } else { 0o666 }
    };
    bytes[..4].copy_from_slice(&mode.to_le_bytes());
    bytes[4..8].copy_from_slice(&(if info.is_directory { 0x10_u32 } else { 0x20 }).to_le_bytes());
    bytes[8..16].copy_from_slice(&info.size.to_le_bytes());
    // Unknown timestamps are zero; PSP leaves the six private words alone.
    memory.load(address, &bytes)
}

/// ISOFS returns the extent LBN and clears the remaining private stat words.
/// Generic backends without sector metadata retain their existing stat fields.
/// https://github.com/uofw/uofw/blob/master/src/kd/isofs/isofs.c
fn write_iso_private(memory: &mut Memory, address: u32, sector: u32) -> Result<(), MemoryError> {
    // Validate the complete SceIoStat even when only its tail is written.
    memory.check_range(address, 88)?;
    let mut bytes = [0; 24];
    bytes[..4].copy_from_slice(&sector.to_le_bytes());
    memory.load(address + 64, &bytes)
}
