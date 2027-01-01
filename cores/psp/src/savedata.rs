//! Stateful PSP Savedata through the attached filesystem.
//! Native saves use chnnlsv authentication/encryption; local_plain is an explicit
//! emulator extension, not a PSP firmware disk format.
//! ABI/modes: https://github.com/pspdev/pspsdk/blob/master/src/utility/psputility_savedata.h
//! FSM: https://github.com/hrydgard/pspautotests/tree/master/tests/utility/savedata
mod queries;
pub mod secure;
pub(crate) mod sfo;
use crate::{
    Cpu, Import, Memory, MemoryError,
    io::{FileSystem, FileWrite, NOT_FOUND, NOT_SUPPORTED},
};
use std::{collections::BTreeSet, fmt};
const INVALID_STATUS: u32 = 0x8011_0001;
const INVALID_ADDRESS: u32 = 0x8011_0002;
const INVALID_SIZE: u32 = 0x8011_0004;
const WRONG_TYPE: u32 = 0x8011_0005;
const LOAD_NO_MS: u32 = 0x8011_0301;
const LOAD_ACCESS: u32 = 0x8011_0305;
const LOAD_BROKEN: u32 = 0x8011_0306;
const LOAD_NO_DATA: u32 = 0x8011_0307;
const LOAD_PARAM: u32 = 0x8011_0308;
const LOAD_NO_FILE: u32 = 0x8011_0309;
const SAVE_NO_MS: u32 = 0x8011_0381;
const SAVE_NO_SPACE: u32 = 0x8011_0383;
const SAVE_PROTECTED: u32 = 0x8011_0384;
const SAVE_ACCESS: u32 = 0x8011_0385;
const SAVE_PARAM: u32 = 0x8011_0388;
const BAD_BUFFER: u32 = 0x8011_0328;
/// The data modes (MAKEDATA, READDATA, WRITEDATA and their secure forms) report these instead of the
/// load and save errors (PPSSPP's PSPSaveDialog).
const RW_NO_MEMSTICK: u32 = 0x8011_0321;
const RW_MEMSTICK_FULL: u32 = 0x8011_0323;
const RW_DATA_BROKEN: u32 = 0x8011_0326;
const RW_NO_DATA: u32 = 0x8011_0327;
const MAX_DATA: usize = 32 * 1024 * 1024;
const MAX_ICON: usize = 4 * 1024 * 1024;
const MAX_SFO: usize = 64 * 1024;
const MAX_SLOTS: usize = 64;
const INIT_DELAY: u64 = 200_000;
const SHUTDOWN_DELAY: u64 = 2_000;
const ICONS: [(&str, usize); 4] = [
    ("ICON0.PNG", 1412),
    ("ICON1.PMF", 1428),
    ("PIC1.PNG", 1444),
    ("SND0.AT3", 1460),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SavedataState {
    None,
    Initializing,
    Visible,
    Finished,
    ShuttingDown,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedataSlot {
    pub name: String,
    pub exists: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedataRequest {
    pub token: u64,
    pub mode: u32,
    pub game_name: String,
    pub title: String,
    pub slots: Vec<SavedataSlot>,
    /// PSPSDK common.buttonSwap: 0 accepts Circle, 1 accepts Cross.
    pub confirm_cross: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SavedataChoice {
    Cancel,
    Select {
        slot: String,
        overwrite_confirmed: bool,
    },
}
#[derive(Debug)]
pub enum SavedataError {
    Memory(MemoryError),
    Unsupported(&'static str),
    InvalidChoice,
    CryptoHost(crate::console_crypto::Error),
}
impl From<MemoryError> for SavedataError {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}
impl fmt::Display for SavedataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(e) => write!(f, "savedata: {e}"),
            Self::Unsupported(reason) => write!(f, "unsupported savedata: {reason}"),
            Self::InvalidChoice => write!(f, "invalid or stale savedata host choice"),
            Self::CryptoHost(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for SavedataError {}
impl From<crate::console_crypto::Error> for SavedataError {
    fn from(error: crate::console_crypto::Error) -> Self {
        Self::CryptoHost(error)
    }
}
pub struct CryptoContext<'a> {
    pub console: &'a mut crate::console_crypto::ConsoleCrypto,
    pub sdk: u32,
}
struct Encoding<'a> {
    local_plain: bool,
    sdk: u32,
    host: Option<&'a mut crate::console_crypto::ConsoleCrypto>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Buffer {
    address: u32,
    capacity: u32,
    size: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Request {
    address: u32,
    size: usize,
    mode: u32,
    game: String,
    slot: String,
    filename: String,
    list: Vec<String>,
    data: Buffer,
    #[serde(with = "serde_big_array::BigArray")]
    sfo: [u8; 1284],
    icons: [Buffer; 4],
    secure: bool,
    key: [u8; 16],
    version: u32,
    bind: u32,
    confirm_cross: bool,
    ms_free: u32,
    ms_data: u32,
    utility_data: u32,
    id_list: u32,
    file_list: u32,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Savedata {
    local_plain: bool,
    state: SavedataState,
    has_initialized: bool,
    deadline: u64,
    request: Option<Request>,
    pending: Option<SavedataRequest>,
    response: Option<SavedataChoice>,
    next_token: u64,
    storage_revision: u64,
    pub last_error: Option<String>,
}
impl Default for Savedata {
    fn default() -> Self {
        Self::new()
    }
}
impl Savedata {
    pub fn new() -> Self {
        Self {
            local_plain: false,
            state: SavedataState::None,
            has_initialized: false,
            deadline: 0,
            request: None,
            pending: None,
            response: None,
            next_token: 1,
            storage_revision: 0,
            last_error: None,
        }
    }
    /// Explicit local plaintext extension retained for earlier functional tests.
    /// Its files are not advertised as PSP firmware-compatible Savedata.
    pub fn local_plain() -> Self {
        let mut service = Self::new();
        service.local_plain = true;
        service
    }
    pub fn state(&self) -> SavedataState {
        self.state
    }
    pub fn pending_request(&self) -> Option<&SavedataRequest> {
        self.pending.as_ref()
    }
    /// A host decision is required only until a response is queued. The guest
    /// still performs the actual operation through its next Update call.
    pub fn awaiting_response(&self) -> Option<&SavedataRequest> {
        if self.state == SavedataState::Visible && self.response.is_none() {
            self.pending.as_ref()
        } else {
            None
        }
    }
    pub fn supports(import: &Import) -> bool {
        import.library == "sceUtility"
            && matches!(
                import.nid,
                0x50c4_cd57 | 0x9790_b33c | 0xd4b9_5ffb | 0x8874_dbe0
            )
    }
    fn advance(&mut self, now: u64) {
        if now >= self.deadline {
            match self.state {
                SavedataState::Initializing => self.state = SavedataState::Visible,
                SavedataState::ShuttingDown => {
                    self.state = SavedataState::None;
                    self.request = None;
                    self.pending = None;
                    self.response = None;
                }
                _ => {}
            }
        }
    }
    pub fn get_status(&mut self, now: u64) -> u32 {
        // The firmware remembers the last successfully started dialog type even
        // after shutdown. At boot no type is current; a failed Init cannot claim it.
        // https://github.com/hrydgard/pspautotests/blob/master/tests/utility/dialog/status.expected
        if !self.has_initialized {
            return WRONG_TYPE;
        }
        self.advance(now);
        match self.state {
            SavedataState::None => 0,
            SavedataState::Initializing => 1,
            SavedataState::Visible => 2,
            SavedataState::Finished => 3,
            SavedataState::ShuttingDown => 4,
        }
    }
    pub fn respond(&mut self, token: u64, choice: SavedataChoice) -> Result<(), SavedataError> {
        let pending = self.pending.as_ref().ok_or(SavedataError::InvalidChoice)?;
        if self.state != SavedataState::Visible || pending.token != token || self.response.is_some()
        {
            return Err(SavedataError::InvalidChoice);
        }
        if let SavedataChoice::Select {
            slot,
            overwrite_confirmed,
        } = &choice
        {
            if slot.len() > 20 || component(slot.as_bytes(), true, false).is_err() {
                return Err(SavedataError::InvalidChoice);
            }
            let item = pending
                .slots
                .iter()
                .find(|s| s.name == *slot)
                .ok_or(SavedataError::InvalidChoice)?;
            if matches!(pending.mode, 3 | 5) && item.exists && !*overwrite_confirmed {
                return Err(SavedataError::InvalidChoice);
            }
        }
        self.response = Some(choice);
        Ok(())
    }
    /// Host cancellation only: PSPSDK exports no SavedataAbort syscall.
    /// A queued cancellation is applied by Update before any filesystem write.
    pub fn abort(&mut self, token: u64) -> Result<(), SavedataError> {
        self.respond(token, SavedataChoice::Cancel)
    }
    /// Preferred kernel entry: committed saves refresh existing descriptor sizes
    /// without consuming their cursors or asynchronous completion results.
    pub fn invoke_with_io(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        io: &mut crate::io::Io,
        now: u64,
    ) -> Result<u32, SavedataError> {
        let before = self.storage_revision;
        let result = self.invoke(import, cpu, memory, io.filesystem_mut(), now);
        if self.storage_revision != before {
            io.refresh_filesystem_metadata();
        }
        result
    }

    pub fn invoke_with_console(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        io: &mut crate::io::Io,
        context: CryptoContext<'_>,
        now: u64,
    ) -> Result<u32, SavedataError> {
        let before = self.storage_revision;
        let result =
            self.invoke_derived(import, cpu, memory, io.filesystem_mut(), Some(context), now);
        if self.storage_revision != before {
            io.refresh_filesystem_metadata();
        }
        result
    }

    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        fs: Option<&mut dyn FileSystem>,
        now: u64,
    ) -> Result<u32, SavedataError> {
        self.invoke_derived(import, cpu, memory, fs, None, now)
    }
    fn invoke_derived(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        fs: Option<&mut dyn FileSystem>,
        context: Option<CryptoContext<'_>>,
        now: u64,
    ) -> Result<u32, SavedataError> {
        if !Self::supports(import) {
            return Err(SavedataError::Unsupported("library or savedata NID"));
        }
        self.advance(now);
        if !self.has_initialized && import.nid != 0x50c4_cd57 {
            return Ok(WRONG_TYPE);
        }
        match import.nid {
            0x8874_dbe0 => Ok(self.get_status(now)),
            0x50c4_cd57 => {
                if self.state != SavedataState::None {
                    return Ok(INVALID_STATUS);
                }
                let request = match Request::parse(memory, cpu.r[4]) {
                    Ok(r) => r,
                    Err(code) => return Ok(code),
                };
                self.request = Some(request);
                self.has_initialized = true;
                self.state = SavedataState::Initializing;
                self.deadline = now.saturating_add(INIT_DELAY);
                self.last_error = None;
                Ok(0)
            }
            0x9790_b33c => {
                if self.state != SavedataState::Finished {
                    return Ok(INVALID_STATUS);
                }
                self.state = SavedataState::ShuttingDown;
                self.deadline = now.saturating_add(SHUTDOWN_DELAY);
                Ok(0)
            }
            0xd4b9_5ffb => self.update(memory, fs, context),
            _ => Err(SavedataError::Unsupported("unknown savedata NID")),
        }
    }
    fn finish(
        &mut self,
        memory: &mut Memory,
        request: &Request,
        result: u32,
    ) -> Result<u32, SavedataError> {
        memory.check_range(request.address, request.size)?;
        memory.write_u32(request.address + 28, result)?;
        self.state = SavedataState::Finished;
        self.pending = None;
        self.response = None;
        Ok(0)
    }
    fn update(
        &mut self,
        memory: &mut Memory,
        fs: Option<&mut dyn FileSystem>,
        context: Option<CryptoContext<'_>>,
    ) -> Result<u32, SavedataError> {
        if self.state != SavedataState::Visible {
            return Ok(INVALID_STATUS);
        }
        let previous = self.request.as_ref().unwrap();
        let request = match Request::parse(memory, previous.address) {
            Ok(r) => r,
            Err(code) => return Ok(code),
        };
        if &request != previous {
            self.pending = None;
            self.response = None;
            self.request = Some(request.clone());
        }
        // The data modes read or write one file of a save without a dialog; a save of several files
        // takes a call for each, and keeps the other files' entries in its PARAM.SFO.
        if !matches!(request.mode, 0..=5 | 8 | 11..=18) {
            return Err(SavedataError::Unsupported(
                "savedata mode is not implemented",
            ));
        }
        let Some(fs) = fs else {
            return self.finish(
                memory,
                &request,
                if request.mode == 8 {
                    0x8011_03c1
                } else if (11..=18).contains(&request.mode) {
                    RW_NO_MEMSTICK
                } else if request.is_load() {
                    LOAD_NO_MS
                } else {
                    SAVE_NO_MS
                },
            );
        };
        if matches!(request.mode, 8 | 11 | 12) {
            let mut query = request.clone();
            if !self.local_plain {
                query.secure = true;
            }
            let result = queries::invoke(&query, memory, fs)?;
            return self.finish(memory, &request, result);
        }
        let slot = if matches!(request.mode, 2..=5) {
            if self.pending.is_none() {
                let slots = match request.slots(fs) {
                    Ok(slots) => slots,
                    Err(e) => {
                        return self.finish(
                            memory,
                            &request,
                            if request.is_load() {
                                map_load(e)
                            } else {
                                map_save(e)
                            },
                        );
                    }
                };
                if request.is_load() && slots.iter().all(|s| !s.exists) {
                    return self.finish(memory, &request, LOAD_NO_DATA);
                }
                let token = self.next_token;
                self.next_token =
                    self.next_token
                        .checked_add(1)
                        .ok_or(SavedataError::Unsupported(
                            "savedata request token exhausted",
                        ))?;
                self.pending = Some(SavedataRequest {
                    token,
                    mode: request.mode,
                    game_name: request.game.clone(),
                    title: field_text(&request.sfo[..128]),
                    slots,
                    confirm_cross: request.confirm_cross,
                });
            }
            match self.response.clone() {
                None => return Ok(0),
                Some(SavedataChoice::Cancel) => return self.finish(memory, &request, 1),
                Some(SavedataChoice::Select { slot, .. }) => slot,
            }
        } else {
            request.slot.clone()
        };
        let (sdk, host) = context
            .map(|c| (c.sdk, Some(c.console)))
            .unwrap_or((0, None));
        let encoding = Encoding {
            local_plain: self.local_plain,
            sdk,
            host,
        };
        let result = if request.is_load() {
            load(&request, &slot, memory, fs, &mut self.last_error, encoding)?
        } else {
            save(&request, &slot, memory, fs, &mut self.last_error, encoding)?
        };
        if request.is_load() && result == LOAD_BROKEN {
            memory.write_u32(request.address + 124, 0)?;
        }
        let result = match (request.mode, result) {
            (15 | 16, LOAD_BROKEN) => RW_DATA_BROKEN,
            (15 | 16, LOAD_NO_DATA) => RW_NO_DATA,
            (13 | 14, SAVE_NO_SPACE) => RW_MEMSTICK_FULL,
            _ => result,
        };
        if !request.is_load() && result == 0 {
            self.storage_revision = self.storage_revision.wrapping_add(1);
        }
        self.finish(memory, &request, result)
    }
}
fn field_text(bytes: &[u8]) -> String {
    let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..n]).into_owned()
}
fn component(bytes: &[u8], allow_empty: bool, filename: bool) -> Result<String, u32> {
    let n = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let value = &bytes[..n];
    if (!allow_empty && value.is_empty())
        || value == b"."
        || value == b".."
        || !value.iter().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-') || (filename && *b == b'.')
        })
    {
        return Err(INVALID_SIZE);
    }
    Ok(std::str::from_utf8(value)
        .map_err(|_| INVALID_SIZE)?
        .to_owned())
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
impl Request {
    fn parse(memory: &Memory, address: u32) -> Result<Self, u32> {
        if address == 0 || address & 3 != 0 {
            return Err(INVALID_ADDRESS);
        }
        let size = memory.read_u32(address).map_err(|_| INVALID_ADDRESS)? as usize;
        if !matches!(size, 1480 | 1500 | 1536) {
            return Err(INVALID_SIZE);
        }
        let b = memory
            .read_copy(address, size)
            .map_err(|_| INVALID_ADDRESS)?;
        let mode = word(&b, 48);
        let game = component(&b[60..73], false, false)?;
        let slot = if mode == 11 {
            queries::pattern(&b[76..96])?
        } else if mode == 8 || (matches!(mode, 4 | 5) && b[76] == b'*') {
            String::new()
        } else {
            // A save name may hold dots (Silent Hill: Shattered Memories saves STORE.000), as a
            // file name does; "." and ".." stay invalid.
            component(&b[76..96], true, true)?
        };
        let filename = component(&b[100..113], true, true)?;
        if [
            "PARAM.SFO",
            "ICON0.PNG",
            "ICON1.PMF",
            "PIC1.PNG",
            "SND0.AT3",
        ]
        .iter()
        .any(|name| filename.eq_ignore_ascii_case(name))
        {
            return Err(INVALID_SIZE);
        }
        let list_ptr = word(&b, 96);
        let mut list = Vec::new();
        if list_ptr != 0 && matches!(mode, 4 | 5) {
            for n in 0..=MAX_SLOTS {
                let at = list_ptr
                    .checked_add((n * 20) as u32)
                    .ok_or(INVALID_ADDRESS)?;
                let name = memory.read_copy(at, 20).map_err(|_| INVALID_ADDRESS)?;
                if name[0] == 0 {
                    break;
                }
                if n == MAX_SLOTS {
                    return Err(INVALID_SIZE);
                }
                let slot = component(&name, false, false)?;
                if list
                    .iter()
                    .any(|name: &String| name.eq_ignore_ascii_case(&slot))
                {
                    return Err(INVALID_SIZE);
                }
                list.push(slot);
            }
        }
        let data = Buffer {
            address: word(&b, 116),
            capacity: word(&b, 120),
            size: word(&b, 124),
        };
        let icons = std::array::from_fn(|n| {
            let offset = ICONS[n].1;
            Buffer {
                address: word(&b, offset),
                capacity: word(&b, offset + 4),
                size: word(&b, offset + 8),
            }
        });
        let mut sfo = [0; 1284];
        sfo.copy_from_slice(&b[128..1412]);
        let secure = matches!(mode, 13 | 15 | 17)
            || (size >= 1536 && (word(&b, 1516) != 0 || b[1500..1516].iter().any(|&b| b != 0)));
        Ok(Self {
            address,
            size,
            mode,
            game,
            slot,
            filename,
            list,
            data,
            sfo,
            icons,
            secure,
            key: if size == 1536 {
                b[1500..1516].try_into().unwrap()
            } else {
                [0; 16]
            },
            version: if size == 1536 { word(&b, 1516) } else { 0 },
            bind: word(&b, 52),
            confirm_cross: word(&b, 8) == 1,
            ms_free: if size >= 1500 { word(&b, 1488) } else { 0 },
            ms_data: if size >= 1500 { word(&b, 1492) } else { 0 },
            utility_data: if size >= 1500 { word(&b, 1496) } else { 0 },
            id_list: if size >= 1536 { word(&b, 1524) } else { 0 },
            file_list: if size >= 1536 { word(&b, 1528) } else { 0 },
        })
    }
    fn is_load(&self) -> bool {
        matches!(self.mode, 0 | 2 | 4 | 15 | 16)
    }
    fn directory(&self, slot: &str) -> String {
        format!("ms0:/PSP/SAVEDATA/{}{slot}", self.game)
    }
    fn slots(&self, fs: &mut dyn FileSystem) -> Result<Vec<SavedataSlot>, u32> {
        let mut names = if matches!(self.mode, 2 | 3) {
            vec![self.slot.clone()]
        } else {
            self.list.clone()
        };
        if names.is_empty() {
            let entries = match fs.list("ms0:/PSP/SAVEDATA") {
                Ok(entries) => entries,
                Err(NOT_FOUND) => Vec::new(),
                Err(error) => return Err(error),
            };
            for entry in entries {
                if let Some(slot) = entry.name.strip_prefix(&self.game)
                    && entry.info.is_directory
                    && slot.len() <= 20
                    && component(slot.as_bytes(), true, false).is_ok()
                {
                    names.push(slot.to_owned());
                    if names.len() > MAX_SLOTS {
                        return Err(crate::io::TOO_BIG);
                    }
                }
            }
            if self.mode == 5 && !names.contains(&self.slot) {
                names.push(self.slot.clone());
            }
        }
        let mut seen = BTreeSet::new();
        names.retain(|name| seen.insert(name.to_ascii_uppercase()));
        if names.len() > MAX_SLOTS {
            return Err(crate::io::TOO_BIG);
        }
        names
            .into_iter()
            .map(|name| {
                let exists = match fs.stat(&self.directory(&name)) {
                    Ok(info) => info.is_directory,
                    Err(NOT_FOUND) => false,
                    Err(e) => return Err(e),
                };
                Ok(SavedataSlot { name, exists })
            })
            .collect()
    }
}
fn map_save(error: u32) -> u32 {
    match error {
        0x8001_001c => SAVE_NO_SPACE,
        0x8001_000d | 0x8001_001e => SAVE_PROTECTED,
        crate::io::NO_DEVICE => SAVE_NO_MS,
        _ => SAVE_ACCESS,
    }
}
fn map_load(error: u32) -> u32 {
    match error {
        crate::io::NO_DEVICE => LOAD_NO_MS,
        _ => LOAD_ACCESS,
    }
}
fn read_file(fs: &mut dyn FileSystem, path: &str, maximum: usize) -> Result<Vec<u8>, u32> {
    let info = fs.stat(path)?;
    if info.is_directory {
        return Err(crate::io::IS_DIRECTORY);
    }
    if info.size > maximum as u64 {
        return Err(crate::io::TOO_BIG);
    }
    let mut bytes = vec![0; info.size as usize];
    let mut done = 0;
    while done < bytes.len() {
        let read = fs.read(path, done as u64, &mut bytes[done..])?;
        if read == 0 || read > bytes.len() - done {
            return Err(crate::io::IO_ERROR);
        }
        done += read;
    }
    Ok(bytes)
}
fn checked_buffer(memory: &Memory, buffer: &Buffer, size: usize, maximum: usize) -> bool {
    size <= maximum
        && buffer.capacity as usize <= maximum
        && size <= buffer.capacity as usize
        && (size == 0
            || (buffer.address != 0
                && memory
                    .check_range(buffer.address, buffer.capacity as usize)
                    .is_ok()))
}
fn write_slot(memory: &mut Memory, address: u32, slot: &str) -> Result<(), MemoryError> {
    let mut name = [0; 20];
    name[..slot.len()].copy_from_slice(slot.as_bytes());
    memory.load(address + 76, &name)
}
fn save(
    request: &Request,
    slot: &str,
    memory: &mut Memory,
    fs: &mut dyn FileSystem,
    last: &mut Option<String>,
    encoding: Encoding<'_>,
) -> Result<u32, SavedataError> {
    if encoding.local_plain && request.secure {
        return Err(SavedataError::Unsupported(
            "secure savedata encryption/integrity",
        ));
    }
    if request.data.size > request.data.capacity
        || request.icons.iter().any(|b| b.size > b.capacity)
    {
        return Ok(BAD_BUFFER);
    }
    if !checked_buffer(memory, &request.data, request.data.size as usize, MAX_DATA)
        || request
            .icons
            .iter()
            .any(|b| !checked_buffer(memory, b, b.size as usize, MAX_ICON))
    {
        return Ok(SAVE_PARAM);
    }
    let profile = if encoding.local_plain {
        None
    } else {
        match secure::Profile::select(
            request.size as u32,
            encoding.sdk,
            request.version,
            request.key,
        ) {
            Ok(profile) => Some(profile),
            Err(error) => {
                *last = Some(format!("savedata crypto parameters: {error:?}"));
                return Ok(SAVE_PARAM);
            }
        }
    };
    if profile.is_some() && !request.filename.is_empty() && request.data.size == 0 {
        return Ok(SAVE_PARAM);
    }
    let directory = request.directory(slot);
    let sfo_path = format!("{directory}/PARAM.SFO");
    let old_sfo = match read_file(fs, &sfo_path, MAX_SFO) {
        Ok(bytes) => {
            let metadata = if let Some(profile) = profile {
                if let Err(error) = secure::verify_sfo(&bytes, profile.mode(), None) {
                    *last = Some(format!("existing savedata SFO authentication: {error:?}"));
                    return Ok(SAVE_ACCESS);
                }
                sfo::authenticated_metadata(&bytes)
            } else {
                sfo::parse(&bytes, &request.filename)
            };
            match metadata {
                Ok(metadata)
                    if metadata.directory.is_empty()
                        || metadata
                            .directory
                            .eq_ignore_ascii_case(&format!("{}{slot}", request.game)) => {}
                Ok(_) => return Ok(SAVE_ACCESS),
                Err(sfo::SfoError::Encrypted) => {
                    return Err(SavedataError::Unsupported(
                        "overwriting encrypted savedata in local plaintext mode",
                    ));
                }
                Err(error) => {
                    *last = Some(format!("existing savedata SFO: {error:?}"));
                    return Ok(SAVE_ACCESS);
                }
            }
            Some(bytes)
        }
        Err(NOT_FOUND) => None,
        Err(error) => {
            *last = Some(format!("savedata SFO read: {error:08x}"));
            return Ok(map_save(error));
        }
    };
    let mut metadata = match sfo::encode(&request.sfo, &format!("{}{slot}", request.game)) {
        Ok(data) => data,
        Err(error) => {
            *last = Some(format!("savedata SFO: {error:?}"));
            return Ok(SAVE_PARAM);
        }
    };
    // Preserve authenticated entries for other data files in this same slot.
    if profile.is_some()
        && let Some(old) = old_sfo
    {
        let old_fields = sfo::crypto_fields(&old).expect("authenticated above");
        let new_fields = sfo::crypto_fields(&metadata).expect("our SFO encoder");
        metadata[new_fields.list_offset..new_fields.list_offset + old_fields.list_len]
            .copy_from_slice(
                &old[old_fields.list_offset..old_fields.list_offset + old_fields.list_len],
            );
    }
    let mut files = Vec::new();
    let mut total = metadata.len();
    let mut console = encoding.host;
    // All native SFOs contain a genuine per-console hash. The host backend is
    // mandatory for a write; an unavailable backend never falls back to plain.
    let fuse_key = if profile.is_some() {
        Some(
            console
                .as_mut()
                .ok_or(crate::console_crypto::Error::Unavailable)?
                .per_console_key()?,
        )
    } else {
        None
    };
    if !request.filename.is_empty() {
        let data = if request.data.size == 0 {
            Vec::new()
        } else {
            memory.read_copy(request.data.address, request.data.size as usize)?
        };
        let data = if let Some(profile) = profile {
            if data.is_empty() {
                return Ok(SAVE_PARAM);
            }
            let nonce = console
                .as_mut()
                .ok_or(crate::console_crypto::Error::Unavailable)?
                .nonce96()?;
            let (cipher, hash) = match secure::encrypt(profile, nonce, &data) {
                Ok(result) => result,
                Err(error) => {
                    *last = Some(format!("savedata encryption: {error:?}"));
                    return Ok(SAVE_PARAM);
                }
            };
            metadata = match secure::upsert_file_hash(&metadata, &request.filename, hash) {
                Ok(result) => result,
                Err(error) => {
                    *last = Some(format!("savedata file list: {error:?}"));
                    return Ok(SAVE_PARAM);
                }
            };
            cipher
        } else {
            data
        };
        total += data.len();
        files.push(FileWrite {
            name: request.filename.clone(),
            bytes: data,
        });
    }
    if let Some(profile) = profile {
        metadata = match secure::sign_sfo(
            &metadata,
            profile.mode(),
            fuse_key.as_ref().expect("native console key"),
        ) {
            Ok(result) => result,
            Err(error) => {
                *last = Some(format!("savedata SFO authentication: {error:?}"));
                return Ok(SAVE_PARAM);
            }
        };
    }
    files.push(FileWrite {
        name: "PARAM.SFO".into(),
        bytes: metadata,
    });
    if total > MAX_DATA {
        return Ok(SAVE_PARAM);
    }
    for ((name, _), buffer) in ICONS.iter().zip(&request.icons) {
        if buffer.address != 0 {
            let bytes = if buffer.size == 0 {
                Vec::new()
            } else {
                memory.read_copy(buffer.address, buffer.size as usize)?
            };
            total += bytes.len();
            if total > MAX_DATA {
                return Ok(SAVE_PARAM);
            }
            files.push(FileWrite {
                name: (*name).into(),
                bytes,
            });
        }
    }
    memory.check_range(request.address, request.size)?;
    match fs.replace_files(&directory, &files) {
        Ok(()) => {
            write_slot(memory, request.address, slot)?;
            Ok(0)
        }
        Err(NOT_SUPPORTED) => Err(SavedataError::Unsupported(
            "filesystem lacks atomic savedata transactions",
        )),
        Err(e) => {
            *last = Some(format!("savedata commit: {e:08x}"));
            Ok(map_save(e))
        }
    }
}
fn load(
    request: &Request,
    slot: &str,
    memory: &mut Memory,
    fs: &mut dyn FileSystem,
    last: &mut Option<String>,
    encoding: Encoding<'_>,
) -> Result<u32, SavedataError> {
    let directory = request.directory(slot);
    match fs.stat(&directory) {
        Ok(info) if info.is_directory => {}
        Ok(_) | Err(NOT_FOUND) => return Ok(LOAD_NO_DATA),
        Err(e) => return Ok(map_load(e)),
    }
    let path = format!("{directory}/{}", request.filename);
    if !request.filename.is_empty() {
        match fs.stat(&path) {
            Ok(info) if !info.is_directory => {}
            Ok(_) | Err(NOT_FOUND) => return Ok(LOAD_NO_FILE),
            Err(e) => return Ok(map_load(e)),
        }
    }
    if encoding.local_plain && request.secure {
        return Err(SavedataError::Unsupported(
            "secure savedata decryption/integrity",
        ));
    }
    let profile = if encoding.local_plain {
        None
    } else {
        match secure::Profile::select(
            request.size as u32,
            encoding.sdk,
            request.version,
            request.key,
        ) {
            Ok(profile) => Some(profile),
            Err(error) => {
                *last = Some(format!("savedata crypto parameters: {error:?}"));
                return Ok(LOAD_PARAM);
            }
        }
    };
    let sfo_bytes = match read_file(fs, &format!("{directory}/PARAM.SFO"), MAX_SFO) {
        Ok(bytes) => bytes,
        Err(NOT_FOUND) | Err(crate::io::TOO_BIG) => return Ok(LOAD_BROKEN),
        Err(error) => return Ok(map_load(error)),
    };
    let metadata = if let Some(profile) = profile {
        // The global hash authenticates the opaque per-console hash too. A
        // portable load does not require the saving console's private key.
        if let Err(error) = secure::verify_sfo(&sfo_bytes, profile.mode(), None) {
            *last = Some(format!("savedata SFO authentication: {error:?}"));
            return Ok(LOAD_BROKEN);
        }
        sfo::authenticated_metadata(&sfo_bytes)
    } else {
        sfo::parse(&sfo_bytes, &request.filename)
    };
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(sfo::SfoError::Encrypted) => {
            return Err(SavedataError::Unsupported(
                "encrypted savedata in local plaintext mode",
            ));
        }
        Err(error) => {
            *last = Some(format!("savedata SFO: {error:?}"));
            return Ok(LOAD_BROKEN);
        }
    };
    if !metadata.directory.is_empty()
        && !metadata
            .directory
            .eq_ignore_ascii_case(&format!("{}{slot}", request.game))
    {
        return Ok(LOAD_BROKEN);
    }
    let mut outputs: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut sizes = [0u32; 4];
    let mut data_size = 0;
    if !request.filename.is_empty() {
        let data = match read_file(fs, &path, MAX_DATA + if profile.is_some() { 16 } else { 0 }) {
            Ok(data) => data,
            Err(crate::io::TOO_BIG) => return Ok(LOAD_BROKEN),
            Err(e) => return Ok(map_load(e)),
        };
        let data = if let Some(profile) = profile {
            let hash = match secure::sfo_file_hash(&sfo_bytes, &request.filename) {
                Ok(hash) => hash,
                Err(error) => {
                    *last = Some(format!("savedata data file hash: {error:?}"));
                    return Ok(LOAD_BROKEN);
                }
            };
            match secure::decrypt(profile, &data, &hash) {
                Ok(plain) => plain,
                Err(error) => {
                    *last = Some(format!("savedata data authentication: {error:?}"));
                    return Ok(LOAD_BROKEN);
                }
            }
        } else {
            data
        };
        data_size = data.len() as u32;
        if request.data.address != 0 || request.data.capacity != 0 {
            if !checked_buffer(memory, &request.data, data.len(), MAX_DATA) {
                return Ok(if data.len() > request.data.capacity as usize {
                    LOAD_BROKEN
                } else {
                    LOAD_PARAM
                });
            }
            outputs.push((request.data.address, data));
        }
    }
    for (i, ((name, _), buffer)) in ICONS.iter().zip(&request.icons).enumerate() {
        let bytes = match read_file(fs, &format!("{directory}/{name}"), MAX_ICON) {
            Ok(data) => data,
            Err(NOT_FOUND) => continue,
            Err(e) => return Ok(map_load(e)),
        };
        sizes[i] = bytes.len() as u32;
        // Media outputs are optional: the PSPSDK utility sample loads with
        // no media buffers. A real Patapon2 autoload retains ICON0 capacity
        // 0x40000 while its pointer is NULL; that does not request a copy.
        // Keep this separate from the required main data-buffer validation.
        if buffer.address != 0 {
            if !checked_buffer(memory, buffer, bytes.len(), MAX_ICON) {
                return Ok(LOAD_PARAM);
            }
            outputs.push((buffer.address, bytes));
        }
    }
    let total: usize = outputs.iter().map(|(_, data)| data.len()).sum();
    if total > MAX_DATA {
        return Ok(LOAD_PARAM);
    }
    memory.check_range(request.address, request.size)?;
    for (address, bytes) in &outputs {
        if !bytes.is_empty() {
            memory.check_range(*address, bytes.len())?;
        }
    }
    for (address, bytes) in outputs {
        if !bytes.is_empty() {
            memory.load(address, &bytes)?;
        }
    }
    write_slot(memory, request.address, slot)?;
    memory.write_u32(request.address + 52, 1021)?;
    memory.write_u32(request.address + 124, data_size)?;
    memory.load(request.address + 128, &metadata.param)?;
    for ((_, offset), size) in ICONS.iter().zip(sizes) {
        memory.write_u32(request.address + *offset as u32 + 8, size)?;
    }
    Ok(0)
}
