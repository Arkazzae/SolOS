//! Bounded message-dialog state and explicit host decisions.
//! PSP ABI: pspsdk/src/utility/{sceUtility.S,psputility_msgdialog.h}.
//! Hardware sizes/errors/states: pspautotests tests/utility/{dialog,msgdialog}.
use crate::{Cpu, Import, Memory, MemoryError};
use std::fmt;
const INVALID_STATUS: u32 = 0x80110001;
const INVALID_ADDRESS: u32 = 0x80110002;
const INVALID_SIZE: u32 = 0x80110004;
pub(crate) const WRONG_TYPE: u32 = 0x80110005;
const BAD_OPTION: u32 = 0x80110501;
const BAD_ERROR: u32 = 0x80110502;
// Functional estimates from hardware utility/msgdialog/workshare.expected.
const INIT_US: u64 = 650000;
const SHUTDOWN_US: u64 = 30000;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageState {
    None,
    Initializing,
    Visible,
    Finished,
    ShuttingDown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageButtons {
    None,
    Ok,
    YesNo,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MessageChoice {
    Ok,
    Yes,
    No,
    Back,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MessageRequest {
    pub token: u64,
    pub text: String,
    pub error_code: Option<u32>,
    pub buttons: MessageButtons,
    pub can_cancel: bool,
    pub default_no: bool,
    pub confirm_cross: bool,
    pub confirm_label: String,
    pub back_label: String,
    pub silent: bool,
}
impl MessageRequest {
    pub fn interactive(&self) -> bool {
        self.can_cancel || self.buttons != MessageButtons::None
    }
    fn permits(&self, c: MessageChoice) -> bool {
        match c {
            MessageChoice::Ok => self.buttons == MessageButtons::Ok,
            MessageChoice::Yes | MessageChoice::No => self.buttons == MessageButtons::YesNo,
            MessageChoice::Back => self.can_cancel,
        }
    }
}
#[derive(Debug)]
pub enum MessageError {
    Memory(MemoryError),
    InvalidChoice,
    Unsupported(&'static str),
}
impl From<MemoryError> for MessageError {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}
impl fmt::Display for MessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(e) => write!(f, "message dialog: {e}"),
            Self::InvalidChoice => write!(f, "invalid or stale message-dialog host choice"),
            Self::Unsupported(s) => write!(f, "unsupported message dialog: {s}"),
        }
    }
}
impl std::error::Error for MessageError {}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Parameters {
    address: u32,
    size: usize,
    request: MessageRequest,
    error: Option<u32>,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct MsgDialog {
    state: MessageState,
    deadline: u64,
    initialized: bool,
    next_token: u64,
    params: Option<Parameters>,
    pending: Option<MessageRequest>,
    response: Option<MessageChoice>,
    abort: bool,
    updates: u32,
}
impl Default for MsgDialog {
    fn default() -> Self {
        Self::new()
    }
}
impl MsgDialog {
    pub fn new() -> Self {
        Self {
            state: MessageState::None,
            deadline: 0,
            initialized: false,
            next_token: 1,
            params: None,
            pending: None,
            response: None,
            abort: false,
            updates: 0,
        }
    }
    pub fn supports(i: &Import) -> bool {
        i.library == "sceUtility"
            && matches!(
                i.nid,
                0x2ad8e239 | 0x67af3428 | 0x95fc253b | 0x9a1c91d7 | 0x4928bd96
            )
    }
    pub fn state(&self) -> MessageState {
        self.state
    }
    pub fn pending_request(&self) -> Option<&MessageRequest> {
        self.pending.as_ref()
    }
    pub fn awaiting_response(&self) -> Option<&MessageRequest> {
        self.pending.as_ref().filter(|r| {
            self.state == MessageState::Visible
                && self.response.is_none()
                && !self.abort
                && r.interactive()
        })
    }
    pub fn respond(&mut self, token: u64, choice: MessageChoice) -> Result<(), MessageError> {
        let r = self
            .awaiting_response()
            .ok_or(MessageError::InvalidChoice)?;
        if r.token != token || !r.permits(choice) {
            return Err(MessageError::InvalidChoice);
        }
        self.response = Some(choice);
        Ok(())
    }
    fn advance(&mut self, now: u64) {
        if now >= self.deadline {
            match self.state {
                MessageState::Initializing => self.state = MessageState::Visible,
                MessageState::ShuttingDown => {
                    self.state = MessageState::None;
                    self.params = None;
                    self.pending = None;
                    self.response = None;
                }
                _ => {}
            }
        }
    }
    pub fn is_busy(&mut self, now: u64) -> bool {
        self.advance(now);
        self.state != MessageState::None
    }
    pub fn get_status(&mut self, now: u64) -> u32 {
        self.advance(now);
        if !self.initialized {
            return WRONG_TYPE;
        }
        match self.state {
            MessageState::None => 0,
            MessageState::Initializing => 1,
            MessageState::Visible => 2,
            MessageState::Finished => 3,
            MessageState::ShuttingDown => 4,
        }
    }
    pub fn invoke(
        &mut self,
        i: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
        now: u64,
    ) -> Result<u32, MessageError> {
        if !Self::supports(i) {
            return Err(MessageError::Unsupported("library or NID"));
        }
        self.advance(now);
        if i.nid != 0x2ad8e239 && !self.initialized {
            return Ok(WRONG_TYPE);
        }
        match i.nid {
            0x9a1c91d7 => Ok(self.get_status(now)),
            0x2ad8e239 => {
                if self.state != MessageState::None {
                    return Ok(INVALID_STATUS);
                }
                let mut p = match Parameters::parse(memory, cpu.r[4])? {
                    Ok(p) => p,
                    Err(code) => return Ok(code),
                };
                let next = self
                    .next_token
                    .checked_add(1)
                    .ok_or(MessageError::Unsupported("request token exhausted"))?;
                p.request.token = self.next_token;
                self.next_token = next;
                self.params = Some(p);
                self.initialized = true;
                self.state = MessageState::Initializing;
                self.deadline = now.saturating_add(INIT_US);
                self.pending = None;
                self.response = None;
                self.abort = false;
                self.updates = 0;
                Ok(0)
            }
            0x67af3428 => {
                if self.state != MessageState::Finished {
                    return Ok(INVALID_STATUS);
                }
                self.state = MessageState::ShuttingDown;
                self.deadline = now.saturating_add(SHUTDOWN_US);
                Ok(0)
            }
            0x4928bd96 => {
                if self.state != MessageState::Visible {
                    return Ok(INVALID_STATUS);
                }
                self.abort = true;
                self.pending = None;
                self.response = None;
                Ok(0)
            }
            0x95fc253b => self.update(memory),
            _ => unreachable!(),
        }
    }
    fn update(&mut self, memory: &mut Memory) -> Result<u32, MessageError> {
        if self.state != MessageState::Visible {
            return Ok(INVALID_STATUS);
        }
        let p = self
            .params
            .as_ref()
            .expect("visible message has parameters");
        memory.check_range(p.address, p.size)?;
        let updates = self.updates.saturating_add(1);
        // Hardware utility/dialog/abort: completion requires eight RUNNING Updates
        // total. The original buttonPressed value is preserved on Abort.
        if (self.abort || p.error.is_some()) && updates >= 8 {
            memory.write_u32(p.address + 48, p.error.unwrap_or(0))?;
            self.updates = updates;
            self.state = MessageState::Finished;
            self.pending = None;
            self.response = None;
            return Ok(0);
        }
        if let Some(choice) = self.response {
            let button = match choice {
                MessageChoice::Ok | MessageChoice::Yes => 1,
                MessageChoice::No => 2,
                MessageChoice::Back => {
                    if p.size == 708
                        || (p.size == 580 && p.request.buttons == MessageButtons::YesNo)
                    {
                        3
                    } else {
                        0
                    }
                }
            };
            memory.write_u32(p.address + 48, 0)?;
            if p.size >= 580 {
                memory.write_u32(p.address + 576, button)?;
            }
            self.updates = updates;
            self.state = MessageState::Finished;
            self.pending = None;
            self.response = None;
            return Ok(0);
        }
        if p.error.is_none() {
            memory.write_u32(p.address + 48, 0)?;
            if !self.abort && self.pending.is_none() {
                self.pending = Some(p.request.clone());
            }
        }
        self.updates = updates;
        Ok(0)
    }
}
fn word(bytes: &[u8], n: usize) -> u32 {
    u32::from_le_bytes(bytes[n..n + 4].try_into().unwrap())
}
fn text(b: &[u8]) -> String {
    let n = b.iter().position(|&v| v == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}
impl Parameters {
    fn parse(memory: &Memory, address: u32) -> Result<Result<Self, u32>, MessageError> {
        if address == 0 || address & 3 != 0 {
            return Ok(Err(INVALID_ADDRESS));
        }
        let size = match memory.read_u32(address) {
            Ok(s) => s as usize,
            Err(_) => return Ok(Err(INVALID_ADDRESS)),
        };
        if !matches!(size, 572 | 580 | 708) {
            return Ok(Err(INVALID_SIZE));
        }
        let b = match memory.read_copy(address, size) {
            Ok(b) => b,
            Err(_) => return Ok(Err(INVALID_ADDRESS)),
        };
        let mode = word(&b, 52);
        if mode > 1 {
            return Err(MessageError::Unsupported("mode other than error/text"));
        }
        let code = word(&b, 56);
        let options = if size >= 580 { word(&b, 572) } else { 0 };
        let mut error = (mode == 0 && code & 0x80000000 == 0).then_some(BAD_ERROR);
        let mask = if size == 580 && mode == 1 {
            0x111
        } else {
            0x1b3
        };
        // Bit 0x200 is physically tested as BAD_OPTION. Other bits outside
        // the documented flag family have no established ABI in this stage.
        if error.is_none()
            && (size == 580 && mode == 1 || size == 708)
            && options & !(0x1b3 | 0x200) != 0
        {
            return Err(MessageError::Unsupported("unknown option bits"));
        }
        if (size == 580 && mode == 1 || size == 708)
            && (options & !mask != 0
                || (size == 708 && options & 0x100 != 0 && options & 0x10 == 0))
        {
            error.get_or_insert(BAD_OPTION);
        }
        let yesno = options & 0x10 != 0 && (size == 708 || (size == 580 && mode == 1));
        let okay = options & 0x20 != 0 && size == 708;
        if error.is_none() && yesno && okay {
            return Err(MessageError::Unsupported("combined yes/no and OK controls"));
        }
        let buttons = if okay {
            MessageButtons::Ok
        } else if yesno {
            MessageButtons::YesNo
        } else {
            MessageButtons::None
        };
        let request = MessageRequest {
            token: 0,
            text: if mode == 0 {
                format!("PSP error: 0x{code:08X}")
            } else {
                text(&b[60..572])
            },
            error_code: (mode == 0).then_some(code),
            buttons,
            can_cancel: !(size == 708 && options & 0x80 != 0),
            default_no: yesno && options & 0x100 != 0,
            confirm_cross: word(&b, 8) == 1,
            confirm_label: if size == 708 {
                text(&b[580..644])
            } else {
                String::new()
            },
            back_label: if size == 708 {
                text(&b[644..708])
            } else {
                String::new()
            },
            silent: options & 2 != 0,
        };
        Ok(Ok(Self {
            address,
            size,
            request,
            error,
        }))
    }
}
