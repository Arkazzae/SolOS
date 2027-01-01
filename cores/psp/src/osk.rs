//! The on-screen keyboard (sceUtilityOsk): a game asks for a line of text, and the host answers it as
//! a player would type it, or cancels. The dialog runs as the PSP's utility dialogs do: initializing,
//! running while the game calls Update each frame, finished once answered, then shut down.
//!
//! PSP ABI: pspsdk's psputility_osk.h. Sizes, timing and results: PPSSPP's PSPOskDialog.

use crate::{Cpu, Import, Memory, MemoryError};
use std::fmt;

const INVALID_STATUS: u32 = 0x8011_0001;
const INVALID_ADDRESS: u32 = 0x8011_0002;
const INVALID_SIZE: u32 = 0x8011_0004;
pub(crate) const WRONG_TYPE: u32 = 0x8011_0005;
const INIT_US: u64 = 300_000;
const SHUTDOWN_US: u64 = 40_000;
/// Where SceUtilityOskParams keeps its fields (after the common dialog block and the field count); the
/// first is the one asked.
const FIELDS: u32 = 0x34;
/// SceUtilityOskData: the description, initial and output text pointers and the output's sizes.
const FIELD_SIZE: u32 = 0x34;
const LINES: u32 = 0x14;
const DESCRIPTION: u32 = 0x1c;
const INITIAL: u32 = 0x20;
const OUTPUT_LENGTH: u32 = 0x24;
const OUTPUT: u32 = 0x28;
const RESULT: u32 = 0x2c;
const OUTPUT_LIMIT: u32 = 0x30;
/// What a field's result says.
const UNCHANGED: u32 = 0;
const CANCELLED: u32 = 1;
const CHANGED: u32 = 2;

const INIT_START: u32 = 0xf626_9b82;
const SHUTDOWN_START: u32 = 0x3dfa_eba9;
const UPDATE: u32 = 0x4b85_c861;
const GET_STATUS: u32 = 0xf3f7_6017;

#[derive(Debug)]
pub enum KeyboardError {
    Memory(MemoryError),
    InvalidAnswer,
}
impl From<MemoryError> for KeyboardError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl fmt::Display for KeyboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::InvalidAnswer => f.write_str("no keyboard request awaits this answer"),
        }
    }
}
impl std::error::Error for KeyboardError {}

/// What the game asks the player to type.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyboardRequest {
    pub token: u64,
    pub description: String,
    /// The text the field starts with.
    pub initial: String,
    /// The most characters the game takes.
    pub max_length: u32,
    pub lines: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum State {
    None,
    Initializing,
    Visible,
    Finished,
    ShuttingDown,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Osk {
    state: State,
    deadline: u64,
    initialized: bool,
    next_token: u64,
    /// The parameter block and its first field's address.
    params: Option<(u32, u32)>,
    request: Option<KeyboardRequest>,
    /// Asked of the host from the first Update on.
    asked: bool,
    /// The host's answer: the text, or None to cancel.
    answer: Option<Option<String>>,
}

impl Default for Osk {
    fn default() -> Self {
        Self::new()
    }
}

/// A NUL-terminated UTF-16 string of at most `limit` units.
fn utf16(memory: &Memory, address: u32, limit: u32) -> String {
    let mut units = Vec::new();
    for n in 0..limit {
        match memory.read_u16(address.wrapping_add(n * 2)) {
            Ok(0) | Err(_) => break,
            Ok(unit) => units.push(unit),
        }
    }
    String::from_utf16_lossy(&units)
}

impl Osk {
    pub fn new() -> Self {
        Self {
            state: State::None,
            deadline: 0,
            initialized: false,
            next_token: 1,
            params: None,
            request: None,
            asked: false,
            answer: None,
        }
    }

    pub fn supports(import: &Import) -> bool {
        import.library == "sceUtility" && matches!(import.nid, INIT_START | SHUTDOWN_START | UPDATE | GET_STATUS)
    }

    /// The request the host has to answer, while the keyboard is up and unanswered.
    pub fn awaiting_response(&self) -> Option<&KeyboardRequest> {
        self.request.as_ref().filter(|_| self.state == State::Visible && self.asked && self.answer.is_none())
    }

    /// Answers the request: the typed text, or None to cancel.
    pub fn respond(&mut self, token: u64, text: Option<String>) -> Result<(), KeyboardError> {
        match self.awaiting_response() {
            Some(request) if request.token == token => {
                self.answer = Some(text);
                Ok(())
            }
            _ => Err(KeyboardError::InvalidAnswer),
        }
    }

    fn advance(&mut self, now: u64) {
        if now < self.deadline {
            return;
        }
        match self.state {
            State::Initializing => self.state = State::Visible,
            State::ShuttingDown => {
                self.state = State::None;
                self.params = None;
                self.request = None;
                self.answer = None;
            }
            _ => {}
        }
    }

    pub fn is_busy(&mut self, now: u64) -> bool {
        self.advance(now);
        self.state != State::None
    }

    pub fn get_status(&mut self, now: u64) -> u32 {
        self.advance(now);
        if !self.initialized {
            return WRONG_TYPE;
        }
        match self.state {
            State::None => 0,
            State::Initializing => 1,
            State::Visible => 2,
            State::Finished => 3,
            State::ShuttingDown => 4,
        }
    }

    fn init(&mut self, address: u32, memory: &Memory, now: u64) -> Result<u32, KeyboardError> {
        if self.state != State::None {
            return Ok(INVALID_STATUS);
        }
        if address & 3 != 0 || memory.check_range(address, 4).is_err() {
            return Ok(INVALID_ADDRESS);
        }
        let size = memory.read_u32(address)?;
        if !matches!(size, 0x40 | 0x44) {
            return Ok(INVALID_SIZE);
        }
        if memory.check_range(address, size as usize).is_err() {
            return Ok(INVALID_ADDRESS);
        }
        let field = memory.read_u32(address + FIELDS)?;
        if memory.check_range(field, FIELD_SIZE as usize).is_err() {
            return Ok(u32::MAX);
        }
        let word = |offset: u32| memory.read_u32(field + offset);
        let length = word(OUTPUT_LENGTH)?;
        let limit = word(OUTPUT_LIMIT)?;
        let max_length = match length {
            0 => 0,
            _ if limit == 0 || limit > length - 1 => length - 1,
            _ => limit,
        };
        self.request = Some(KeyboardRequest {
            token: self.next_token,
            description: utf16(memory, word(DESCRIPTION)?, 512),
            initial: utf16(memory, word(INITIAL)?, 512),
            max_length,
            lines: word(LINES)?,
        });
        self.next_token += 1;
        self.params = Some((address, field));
        self.initialized = true;
        self.state = State::Initializing;
        self.deadline = now.saturating_add(INIT_US);
        self.asked = false;
        self.answer = None;
        Ok(0)
    }

    /// One Update: asks the host the first time, and once answered writes the text and finishes.
    fn update(&mut self, memory: &mut Memory) -> Result<u32, KeyboardError> {
        if self.state != State::Visible {
            return Ok(INVALID_STATUS);
        }
        self.asked = true;
        let Some(answer) = self.answer.clone() else {
            return Ok(0);
        };
        let (address, field) = self.params.unwrap();
        let request = self.request.as_ref().unwrap();
        let (text, result) = match answer {
            Some(text) if text == request.initial => (text, UNCHANGED),
            Some(text) => (text, CHANGED),
            None => (request.initial.clone(), CANCELLED),
        };
        // The text and its terminator, cut to what the field takes; not the rest of the buffer.
        let length = memory.read_u32(field + OUTPUT_LENGTH)?;
        let units: Vec<u16> = text.encode_utf16().take(request.max_length as usize).collect();
        let output = memory.read_u32(field + OUTPUT)?;
        if length != 0 && memory.check_range(output, (units.len() + 1) * 2).is_ok() {
            let bytes: Vec<u8> = units.iter().chain([&0]).flat_map(|unit| unit.to_le_bytes()).collect();
            memory.load(output, &bytes)?;
        }
        memory.write_u32(field + RESULT, result)?;
        memory.write_u32(address + 0x1c, 0)?;
        self.state = State::Finished;
        Ok(0)
    }

    pub fn invoke(&mut self, import: &Import, cpu: &Cpu, memory: &mut Memory, now: u64) -> Result<u32, KeyboardError> {
        self.advance(now);
        if import.nid != INIT_START && !self.initialized {
            return Ok(WRONG_TYPE);
        }
        match import.nid {
            INIT_START => self.init(cpu.r[4], memory, now),
            GET_STATUS => Ok(self.get_status(now)),
            UPDATE => self.update(memory),
            SHUTDOWN_START => {
                if self.state != State::Finished {
                    return Ok(INVALID_STATUS);
                }
                self.state = State::ShuttingDown;
                self.deadline = now.saturating_add(SHUTDOWN_US);
                Ok(0)
            }
            _ => unreachable!(),
        }
    }
}
