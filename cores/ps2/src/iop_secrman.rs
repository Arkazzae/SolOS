//! Native SECRMAN handler registry and durable first card-authentication step.
//! Primary: ps2sdk secrman.c SecrAuthCard, CardAuth.c card_auth_60, and
//! sio2man.h sio2_transfer_data_t. All serial arbitration belongs to the real
//! registered MC callback; this module never takes SIO2 MMIO ownership.
use crate::{
    Memory, MemoryError,
    iop_heap::{AllocationMode, Block, SharedSysmem},
};
use std::collections::BTreeMap;

pub const PACKET_BYTES: u32 = 148;
pub const TX_OFFSET: u32 = 160;
pub const RX_OFFSET: u32 = 168;
pub type Token = u64;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Handler {
    pub pc: u32,
    pub gp: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Return(i32),
    Invoke {
        token: Token,
        pc: u32,
        gp: u32,
        args: [u32; 3],
    },
}
#[derive(Debug)]
pub enum Error {
    Memory(MemoryError),
    Invalid(&'static str),
    Capacity,
    NoMemory,
    UnknownToken(Token),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IOP SECRMAN: {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Job {
    block: Block,
    handler: Handler,
}
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Secrman {
    #[serde(skip)]
    pub(crate) heap: SharedSysmem,
    command: Option<Handler>,
    device_id: Option<Handler>,
    jobs: BTreeMap<Token, Job>,
    next_token: Token,
}
fn physical(address: u32) -> Option<u32> {
    match address {
        0..=0x007fffff | 0x80000000..=0x807fffff | 0xa0000000..=0xa07fffff => {
            Some(address & 0x1fffff)
        }
        _ => None,
    }
}
fn mapped(address: u32, length: usize) -> Result<u32, Error> {
    let p = physical(address).ok_or(Error::Invalid("SECRMAN pointer is not IOP RAM"))?;
    if length > 0x200000 - p as usize {
        return Err(Error::Invalid("SECRMAN range crosses RAM mirror"));
    }
    Ok(0x1c000000 | p)
}
fn handler(pc: u32, gp: u32) -> Result<Option<Handler>, Error> {
    if pc == 0 {
        return Ok(None);
    }
    if pc & 3 != 0 {
        return Err(Error::Invalid("unaligned MC handler"));
    }
    mapped(pc, 4)?;
    Ok(Some(Handler { pc, gp }))
}
fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn overlap(a: u32, n: u32, b: u32, m: u32) -> bool {
    u64::from(a) < u64::from(b) + u64::from(m) && u64::from(b) < u64::from(a) + u64::from(n)
}
impl Secrman {
    pub fn new(heap: SharedSysmem) -> Self {
        Self {
            heap,
            command: None,
            device_id: None,
            jobs: BTreeMap::new(),
            next_token: 1,
        }
    }
    /// Export4 is void. A zero pointer actually unregisters the callback.
    pub fn set_command_handler(&mut self, pc: u32, gp: u32) -> Result<(), Error> {
        self.command = handler(pc, gp)?;
        Ok(())
    }
    /// Export5 is void. AuthCard6 already receives cnum from its caller, and
    /// therefore does not invoke this device-ID callback itself.
    pub fn set_device_id_handler(&mut self, pc: u32, gp: u32) -> Result<(), Error> {
        self.device_id = handler(pc, gp)?;
        Ok(())
    }
    pub fn command_handler(&self) -> Option<Handler> {
        self.command
    }
    pub fn device_id_handler(&self) -> Option<Handler> {
        self.device_id
    }
    pub fn pending(&self) -> usize {
        self.jobs.len()
    }
    pub fn begin_auth(
        &mut self,
        memory: &mut Memory,
        port: i32,
        slot: i32,
        _cnum: i32,
    ) -> Result<Action, Error> {
        // Primary has this separate state failure before any packet operation.
        let Some(handler) = self.command else {
            return Ok(Action::Return(0));
        };
        if !(0..4).contains(&port) || slot < 0 {
            return Err(Error::Invalid("invalid card port/slot"));
        }
        if self.jobs.len() == 32 {
            return Err(Error::Capacity);
        }
        let next = self.next_token.checked_add(1).ok_or(Error::Capacity)?;
        let block = self
            .heap
            .allocate_block(AllocationMode::First, RX_OFFSET + 5)
            .ok_or(Error::NoMemory)?;
        let mut bytes = vec![0; block.size as usize];
        put(&mut bytes, 4 + port as usize * 4, 0xff060505);
        put(&mut bytes, 20 + port as usize * 4, 0x0003ffff);
        put(&mut bytes, 40, (port as u32 & 3) | 0x00140540);
        put(&mut bytes, 108, 5);
        put(&mut bytes, 112, 5);
        put(&mut bytes, 116, block.address + TX_OFFSET);
        put(&mut bytes, 120, block.address + RX_OFFSET);
        bytes[TX_OFFSET as usize..TX_OFFSET as usize + 5].copy_from_slice(&[0x81, 0xf3, 0, 0, 0]);
        bytes[RX_OFFSET as usize..RX_OFFSET as usize + 5].fill(0xa5);
        let write = memory.load(mapped(block.address, bytes.len())?, &bytes);
        if let Err(e) = write {
            self.heap.free(block.address);
            return Err(e.into());
        }
        let token = self.next_token;
        self.next_token = next;
        self.jobs.insert(token, Job { block, handler });
        Ok(Action::Invoke {
            token,
            pc: handler.pc,
            gp: handler.gp,
            args: [port as u32, slot as u32, block.address],
        })
    }
    fn owned(&self, block: Block) -> bool {
        self.heap.is_active()
            && self.heap.query_block_top_address(block.address) == block.address
            && self.heap.query_block_size(block.address) == block.size
    }
    /// Called only after the registered handler's real JR/return delay slot.
    pub fn callback_return(
        &mut self,
        token: Token,
        result: i32,
        memory: &mut Memory,
    ) -> Result<Action, Error> {
        let job = *self.jobs.get(&token).ok_or(Error::UnknownToken(token))?;
        if !self.owned(job.block) {
            return Err(Error::Invalid("native authentication packet is not owned"));
        }
        let status = memory.read_u32(mapped(job.block.address, 4)?)?;
        let reply = memory.read(mapped(job.block.address + RX_OFFSET, 5)?, 5)?;
        let failed = result == 0 || status & 0xe000 != 0 || reply[3] != 0x2b || reply[4] == 0x66;
        if self.heap.free(job.block.address) != 0 {
            return Err(Error::Invalid("authentication packet release failed"));
        }
        self.jobs.remove(&token);
        // A card that framed a proper answer to the first authentication step
        // is accepted whole. The Mechacon chip's key exchange behind this step
        // is not modelled, so no game can read key material from it; detection
        // and file traffic on an emulated card never consult the keys, so an
        // accepted card behaves as an authenticated one. A card that did not
        // answer fails the call, exactly as an empty slot does on a console.
        Ok(Action::Return(if failed { 0 } else { 1 }))
    }
    /// Whole-kernel cancellation only: the runtime must stop the guest callback
    /// and its transport first. Cancellation never invokes that callback.
    pub fn cancel_all(&mut self) -> Result<(), Error> {
        if self.heap.is_active() {
            if self.jobs.values().any(|j| !self.owned(j.block)) {
                return Err(Error::Invalid("cancelled packet is not owned"));
            }
            for job in self.jobs.values() {
                if self.heap.free(job.block.address) != 0 {
                    return Err(Error::Invalid("cancelled packet release failed"));
                }
            }
        }
        self.jobs.clear();
        Ok(())
    }
    pub fn references_range(&self, base: u32, length: u32) -> bool {
        let Some(base) = physical(base) else {
            return false;
        };
        let refers = |h: Handler| {
            [h.pc, h.gp]
                .into_iter()
                .any(|p| p != 0 && physical(p).is_some_and(|p| overlap(base, length, p, 1)))
        };
        self.command.is_some_and(refers)
            || self.device_id.is_some_and(refers)
            || self
                .jobs
                .values()
                .any(|j| refers(j.handler) || overlap(base, length, j.block.address, j.block.size))
    }
}
impl Drop for Secrman {
    fn drop(&mut self) {
        // Destruction accompanies stopping this complete BIOS generation.
        if self.heap.is_active() {
            for job in self.jobs.values() {
                if self.owned(job.block) {
                    self.heap.free(job.block.address);
                }
            }
        }
    }
}
