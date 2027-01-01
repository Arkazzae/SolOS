//! Game data install (sceUtilityGamedataInstall): the files of the disc's PSP_GAME/INSDIR copied into a
//! save directory on the Memory Stick, ms0:/PSP/SAVEDATA/<game name><data name>, with a PARAM.SFO made
//! from the request. It is a utility dialog with nothing to answer: initializing, running while the game
//! calls Update (a mebibyte copied each time, the progress in percent written back), finished, shut down.
//!
//! Layout, sizes, timing and results: PPSSPP's PSPGamedataInstallDialog and sceUtility.

use crate::io::{FileSystem, NOT_FOUND};
use crate::{Cpu, Import, Memory, MemoryError};

const INVALID_STATUS: u32 = 0x8011_0001;
const INVALID_ADDRESS: u32 = 0x8011_0002;
const INVALID_SIZE: u32 = 0x8011_0004;
pub(crate) const WRONG_TYPE: u32 = 0x8011_0005;
const INVALID_MODE: u32 = 0x8011_1908;
const INIT_US: u64 = 200_000;
const SHUTDOWN_US: u64 = 2_000;
const SOURCE: &str = "disc0:/PSP_GAME/INSDIR";
/// The request's fields: its result, mode, game and data names, SFO parameters, progress and two counts.
const RESULT: u32 = 0x1c;
const MODE: u32 = 0x30;
const GAME: u32 = 0x34;
const DATA: u32 = 0x44;
const SFO: u32 = 0x58;
const PROGRESS: u32 = 0x55c;
const COPIED: u32 = 0x560;
/// The bytes copied by one Update (PPSSPP copies 640 KiB).
const CHUNK: usize = 1024 * 1024;

const INIT_START: u32 = 0x24ac_31eb;
const SHUTDOWN_START: u32 = 0x32e3_2dcb;
const UPDATE: u32 = 0x4aec_d179;
const GET_STATUS: u32 = 0xb57e_95d9;
const ABORT: u32 = 0x180f_7b62;

#[derive(Debug)]
pub enum GamedataError {
    Memory(MemoryError),
    /// The filesystem failed with this PSP error while a file was copied.
    Filesystem(u32),
}
impl From<MemoryError> for GamedataError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl std::fmt::Display for GamedataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::Filesystem(code) => write!(f, "game data install: filesystem error {code:08x}"),
        }
    }
}
impl std::error::Error for GamedataError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum State {
    None,
    Initializing,
    Running,
    Finished,
    ShuttingDown,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Install {
    address: u32,
    directory: String,
    files: Vec<(String, u64)>,
    total: u64,
    next: usize,
    /// How far into the current file the copy is.
    offset: u64,
    copied: u64,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Gamedata {
    state: State,
    deadline: u64,
    initialized: bool,
    install: Option<Install>,
}

impl Default for Gamedata {
    fn default() -> Self {
        Self::new()
    }
}

/// A NUL-terminated name of at most `length` bytes that can be part of a save directory's name.
fn name(memory: &Memory, address: u32, length: usize) -> Option<String> {
    let bytes = memory.read_copy(address, length).ok()?;
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(length);
    let text = &bytes[..end];
    text.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')).then(|| String::from_utf8_lossy(text).into_owned())
}

/// Writes all of `data` to `path` at `offset`, however few bytes each write takes.
fn write_all(fs: &mut dyn FileSystem, path: &str, mut offset: u64, mut data: &[u8]) -> Result<(), u32> {
    while !data.is_empty() {
        let count = fs.write(path, offset, data)?;
        if count == 0 {
            return Err(crate::io::NO_DEVICE);
        }
        offset += count as u64;
        data = &data[count..];
    }
    Ok(())
}

/// A new, empty file in the save directory, made as sceIoOpen makes one (the directories first, then the
/// file truncated), so an install of any size goes in; a save's all-at-once replacement holds 64 MB.
fn create(fs: &mut dyn FileSystem, directory: &str, name: &str) -> Result<String, u32> {
    for parent in ["ms0:/PSP", "ms0:/PSP/SAVEDATA", directory] {
        match fs.stat(parent) {
            Ok(info) if info.is_directory => {}
            Ok(_) => return Err(crate::io::NOT_DIRECTORY),
            Err(NOT_FOUND) => fs.create_dir(parent, 0o777)?,
            Err(code) => return Err(code),
        }
    }
    let path = format!("{directory}/{name}");
    fs.truncate(&path, 0)?;
    Ok(path)
}

impl Gamedata {
    pub fn new() -> Self {
        Self { state: State::None, deadline: 0, initialized: false, install: None }
    }

    pub fn supports(import: &Import) -> bool {
        import.library == "sceUtility" && matches!(import.nid, INIT_START | SHUTDOWN_START | UPDATE | GET_STATUS | ABORT)
    }

    fn advance(&mut self, now: u64) {
        if now < self.deadline {
            return;
        }
        match self.state {
            State::Initializing => self.state = State::Running,
            State::ShuttingDown => {
                self.state = State::None;
                self.install = None;
            }
            _ => {}
        }
    }

    pub fn is_busy(&mut self, now: u64) -> bool {
        self.advance(now);
        self.state != State::None
    }

    fn status(&mut self, now: u64) -> u32 {
        self.advance(now);
        if !self.initialized {
            return WRONG_TYPE;
        }
        match self.state {
            State::None => 0,
            State::Initializing => 1,
            State::Running => 2,
            State::Finished => 3,
            State::ShuttingDown => 4,
        }
    }

    fn init(&mut self, address: u32, memory: &Memory, fs: Option<&mut dyn FileSystem>, now: u64) -> Result<u32, GamedataError> {
        if self.state != State::None {
            return Ok(INVALID_STATUS);
        }
        if address & 3 != 0 || memory.check_range(address, 4).is_err() {
            return Ok(INVALID_ADDRESS);
        }
        let size = memory.read_u32(address)?;
        if !matches!(size, 1424 | 1432) {
            return Ok(INVALID_SIZE);
        }
        if memory.check_range(address, size as usize).is_err() {
            return Ok(INVALID_ADDRESS);
        }
        let (Some(game), Some(data)) = (name(memory, address + GAME, 13), name(memory, address + DATA, 20)) else {
            return Ok(INVALID_SIZE);
        };
        // The files to install, by name; with none (or no disc) there is nothing to install.
        let mut files = Vec::new();
        if let Some(fs) = fs {
            match fs.list(SOURCE) {
                Ok(entries) => {
                    for entry in entries.into_iter().filter(|e| !e.info.is_directory) {
                        files.push((entry.name, entry.info.size));
                    }
                }
                Err(NOT_FOUND) => {}
                Err(code) => return Err(GamedataError::Filesystem(code)),
            }
        }
        files.sort();
        let total: u64 = files.iter().map(|(_, size)| size).sum();
        if total == 0 {
            return Ok(u32::MAX);
        }
        self.install = Some(Install {
            address,
            directory: format!("ms0:/PSP/SAVEDATA/{game}{data}"),
            files,
            total,
            next: 0,
            offset: 0,
            copied: 0,
        });
        self.initialized = true;
        self.state = State::Initializing;
        self.deadline = now.saturating_add(INIT_US);
        Ok(0)
    }

    /// One Update: the next mebibyte of the files copied and the progress written back, or, once all are,
    /// PARAM.SFO.
    fn update(&mut self, memory: &mut Memory, fs: Option<&mut dyn FileSystem>) -> Result<u32, GamedataError> {
        if self.state != State::Running {
            return Ok(INVALID_STATUS);
        }
        let install = self.install.as_mut().expect("a running install has its request");
        let address = install.address;
        if memory.read_u32(address + MODE)? >= 2 {
            memory.write_u32(address + RESULT, INVALID_MODE)?;
            self.state = State::Finished;
            return Ok(0);
        }
        let Some(fs) = fs else {
            return Err(GamedataError::Filesystem(crate::io::NO_DEVICE));
        };
        if let Some((file, size)) = install.files.get(install.next).cloned() {
            let target = format!("{}/{file}", install.directory);
            if install.offset == 0 {
                create(fs, &install.directory, &file).map_err(GamedataError::Filesystem)?;
            }
            let mut chunk = vec![0; CHUNK.min((size - install.offset) as usize)];
            let mut read = 0;
            while read < chunk.len() {
                let source = format!("{SOURCE}/{file}");
                match fs.read(&source, install.offset + read as u64, &mut chunk[read..]) {
                    Ok(0) => break,
                    Ok(count) => read += count,
                    Err(code) => return Err(GamedataError::Filesystem(code)),
                }
            }
            write_all(fs, &target, install.offset, &chunk[..read]).map_err(GamedataError::Filesystem)?;
            install.offset += read as u64;
            install.copied += read as u64;
            // A file that ends early (shorter than its listing) ends there.
            if read < chunk.len() || install.offset >= size {
                install.copied += size - install.offset;
                install.next += 1;
                install.offset = 0;
            }
            memory.write_u32(address + PROGRESS, (install.copied * 100 / install.total) as u32)?;
            return Ok(0);
        }
        let sfo: [u8; 1284] = memory.read_copy(address + SFO, 1284)?.try_into().unwrap();
        let directory_name = install.directory.rsplit('/').next().unwrap();
        let bytes = crate::savedata::sfo::encode(&sfo, directory_name).map_err(|_| GamedataError::Filesystem(INVALID_SIZE))?;
        let path = create(fs, &install.directory, "PARAM.SFO").map_err(GamedataError::Filesystem)?;
        write_all(fs, &path, 0, &bytes).map_err(GamedataError::Filesystem)?;
        let count = install.files.len() as u32;
        memory.write_u32(address + PROGRESS, 100)?;
        memory.write_u32(address + COPIED, count)?;
        memory.write_u32(address + COPIED + 4, count)?;
        memory.write_u32(address + RESULT, 0)?;
        self.state = State::Finished;
        Ok(0)
    }

    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        fs: Option<&mut dyn FileSystem>,
        now: u64,
    ) -> Result<u32, GamedataError> {
        self.advance(now);
        if import.nid != INIT_START && !self.initialized {
            return Ok(WRONG_TYPE);
        }
        match import.nid {
            INIT_START => self.init(cpu.r[4], memory, fs, now),
            GET_STATUS => Ok(self.status(now)),
            UPDATE => self.update(memory, fs),
            SHUTDOWN_START => {
                if self.state != State::Finished {
                    return Ok(INVALID_STATUS);
                }
                self.state = State::ShuttingDown;
                self.deadline = now.saturating_add(SHUTDOWN_US);
                Ok(0)
            }
            ABORT => {
                if matches!(self.state, State::None | State::ShuttingDown) {
                    return Ok(INVALID_STATUS);
                }
                if let Some(install) = &self.install {
                    memory.write_u32(install.address + RESULT, 1)?;
                }
                self.state = State::ShuttingDown;
                self.deadline = now.saturating_add(SHUTDOWN_US);
                Ok(0)
            }
            _ => unreachable!(),
        }
    }
}
