//! Native SIFMAN DMA requests using the actual IOP9 source-chain engine.
//!
//! Independently implemented against PS2SDK's IOP flavor, not its EE DMA
//! library: descriptors are snapshotted; every payload word remains a live
//! reference to IOP RAM. Hardware supplies ceil4 source reads and the link's
//! short-QW latch padding. Completion proves source acceptance by the FIFO,
//! not completion of the EE's separate destination DMA.
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifman/src/sifman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifman/include/sifman.h>
//!
//! Our profile accepts INT_I/INT_O and the redundant direction bit. Unlike the
//! primary implementation, which ignores SPR/BSN/TAG, it rejects those attrs.
//! Export 32 associates one callback with the request's tag bank. After actual
//! source acceptance, callbacks run in submission order in the SIF0 DMA IRQ
//! context, before another native bank starts. The BIOS owns guest execution
//! and interrupt entry; this component retains callback references until the
//! BIOS reports the actual return. The SDK stores function/argument, not GP;
//! our native BIOS additionally captures the submitting GP, like Intrman.
//! Init is confirmed by the shared transport owner after real IRQ/receiver
//! setup; requesting init here never resets a live shared DMA channel.
//! The low-level enqueue/start adapters retain their caller-owned hardware
//! setup contract; native export 5 separately waits while init is pending.

use crate::{Memory, MemoryError, iop::Bus, memory::ram_offset};
use std::{collections::VecDeque, fmt};

pub const TAG_BASE: u32 = 0x17000;
pub const TAG_BANK_STRIDE: u32 = 0x210;
pub const TAG_STORAGE_BYTES: u32 = TAG_BANK_STRIDE * 2;
pub const DESCRIPTORS_PER_BANK: usize = 32;
pub const INT_I: u32 = 2;
pub const INT_O: u32 = 4;
const RAM_LIMIT: u32 = 0x0080_0000;
const RAM_MIRROR: u32 = 0x0020_0000;
const DMA9: u32 = 0x1f80_1520;
const START: u32 = 1 << 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Descriptor {
    pub source: u32,
    pub destination: u32,
    pub size: i32,
    pub attributes: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidCount(i32),
    InvalidPointer {
        address: u32,
        bytes: u32,
    },
    InvalidSize(i32),
    UnsupportedAttributes(u32),
    UnsupportedOrdinal(u16),
    TagStorageOverlap {
        source: u32,
        bytes: u32,
    },
    ConcurrentOwner,
    InvalidCallbackInvocation,
    IncompleteSource {
        expected_madr: u32,
        actual_madr: u32,
        expected_tadr: u32,
        actual_tadr: u32,
        remaining: u32,
    },
    Memory(MemoryError),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "native IOP SIFMAN {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Transfer {
    source: u32,
    destination: u32,
    words: u32,
    qwc: u32,
    attributes: u32,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Batch {
    counter: u16,
    bank: u8,
    transfers: Vec<Transfer>,
    ids: Vec<u32>,
    callbacks: Vec<Callback>,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Active {
    batch: Batch,
    expected_madr: u32,
    expected_tadr: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub requests: usize,
    pub descriptors: usize,
    pub source_bytes: u64,
}
/// A function called as `void callback(void *argument)` inside the SIF0 IRQ.
/// `argument` is opaque and can be an integer rather than a RAM pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Callback {
    pub pc: u32,
    pub argument: u32,
    pub gp: u32,
    pub request_id: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InitState {
    Pending,
    Ready,
}
/// A checked-out callback remains owned by the broker until actual guest return.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallbackInvocation {
    pub callback: Callback,
    token: u64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub queued_requests: usize,
    pub queued_descriptors: usize,
    pub active_requests: usize,
    pub active_descriptors: usize,
    pub requests_submitted: u64,
    pub requests_completed: u64,
    pub requests_cancelled: u64,
    pub source_bytes_accepted: u64,
    pub queued_callbacks: usize,
    pub active_callbacks: usize,
    pub ready_callbacks: usize,
    pub inflight_callbacks: usize,
    pub callbacks_submitted: u64,
    pub callbacks_completed: u64,
    pub callbacks_cancelled: u64,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Broker {
    init_state: InitState,
    queued: Option<Batch>,
    active: Option<Active>,
    counter: u16,
    next_bank: u8,
    ready_callbacks: VecDeque<Callback>,
    inflight_callback: Option<CallbackInvocation>,
    callback_token: u64,
    totals: Snapshot,
}
impl Default for Broker {
    fn default() -> Self {
        Self::new()
    }
}

fn physical(address: u32) -> Option<u32> {
    match address {
        0..=0x007f_ffff => Some(address),
        0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => Some(address & 0x1fff_ffff),
        _ => None,
    }
}
fn overlap_mirror(source: u32, bytes: u32, base: u32, length: u32) -> bool {
    let mut position = source;
    let mut left = bytes;
    while left != 0 {
        let offset = position & (RAM_MIRROR - 1);
        let n = left.min(RAM_MIRROR - offset);
        if u64::from(offset) < u64::from(base) + u64::from(length)
            && u64::from(base) < u64::from(offset) + u64::from(n)
        {
            return true;
        }
        position += n;
        left -= n;
    }
    false
}
fn guest_word(memory: &Memory, address: u32) -> Result<u32, Error> {
    let source = physical(address)
        .filter(|&p| p & 3 == 0 && p <= RAM_LIMIT - 4)
        .ok_or(Error::InvalidPointer { address, bytes: 4 })?;
    Ok(memory.read_u32(0x1c00_0000 | (source & (RAM_MIRROR - 1)))?)
}
fn validate(descriptor: Descriptor) -> Result<Transfer, Error> {
    if descriptor.attributes & !7 != 0 {
        return Err(Error::UnsupportedAttributes(descriptor.attributes));
    }
    if descriptor.size < 0 {
        return Err(Error::InvalidSize(descriptor.size));
    }
    let words = (descriptor.size as u32).div_ceil(4);
    let qwc = words.div_ceil(4);
    if qwc > u16::MAX as u32 {
        return Err(Error::InvalidSize(descriptor.size));
    }
    let bytes = words * 4;
    let source = physical(descriptor.source)
        .filter(|&p| p & 3 == 0 && bytes <= RAM_LIMIT - p)
        .ok_or(Error::InvalidPointer {
            address: descriptor.source,
            bytes,
        })?;
    if overlap_mirror(source, bytes, TAG_BASE, TAG_STORAGE_BYTES) {
        return Err(Error::TagStorageOverlap {
            source: descriptor.source,
            bytes,
        });
    }
    // EE destination-chain hardware clears the low four address bits. Validate
    // supported direct aliases rather than masking MMIO/TLB addresses into RAM.
    if ram_offset(descriptor.destination & !15, qwc as usize * 16).is_none() {
        return Err(Error::InvalidPointer {
            address: descriptor.destination,
            bytes: qwc * 16,
        });
    }
    Ok(Transfer {
        source,
        destination: descriptor.destination & 0x1fff_ffff,
        words,
        qwc,
        attributes: descriptor.attributes,
    })
}

impl Broker {
    pub fn new() -> Self {
        Self {
            init_state: InitState::Pending,
            queued: None,
            active: None,
            counter: 0,
            next_bank: 0,
            ready_callbacks: VecDeque::new(),
            inflight_callback: None,
            callback_token: 0,
            totals: Snapshot::default(),
        }
    }
    /// Export 5 is void and idempotent once ready. A pending result means the
    /// caller must wait on the real owner's continuation, not report success.
    pub fn request_init(&self) -> InitState {
        self.init_state
    }
    /// Only the shared owner calls this, after actual receiver/IRQ setup.
    pub fn complete_init(&mut self) {
        self.init_state = InitState::Ready;
    }
    /// Export 29 reports the actual native initialization state.
    pub fn check_init(&self) -> i32 {
        i32::from(self.init_state == InitState::Ready)
    }
    pub fn snapshot(&self) -> Snapshot {
        let mut result = self.totals;
        if let Some(batch) = &self.queued {
            result.queued_requests = batch.ids.len();
            result.queued_descriptors = batch.transfers.len();
            result.queued_callbacks = batch.callbacks.len();
        }
        if let Some(active) = &self.active {
            result.active_requests = active.batch.ids.len();
            result.active_descriptors = active.batch.transfers.len();
            result.active_callbacks = active.batch.callbacks.len();
        }
        result.ready_callbacks = self.ready_callbacks.len();
        result.inflight_callbacks = usize::from(self.inflight_callback.is_some());
        result
    }
    pub fn owns_channel(&self) -> bool {
        self.active.is_some()
    }
    pub fn has_pending(&self) -> bool {
        self.queued.is_some()
    }
    pub fn references_range(&self, base: u32, length: u32) -> bool {
        let payload = self
            .queued
            .iter()
            .chain(self.active.iter().map(|a| &a.batch))
            .flat_map(|b| &b.transfers)
            .any(|t| overlap_mirror(t.source, t.words * 4, base, length));
        payload
            || self
                .queued
                .iter()
                .chain(self.active.iter().map(|a| &a.batch))
                .flat_map(|b| &b.callbacks)
                .chain(self.ready_callbacks.iter())
                .chain(self.inflight_callback.iter().map(|i| &i.callback))
                .any(|c| {
                    physical(c.pc).is_some_and(|p| overlap_mirror(p, 4, base, length))
                        || physical(c.argument).is_some_and(|p| overlap_mirror(p, 1, base, length))
                        || physical(c.gp).is_some_and(|p| overlap_mirror(p, 1, base, length))
                })
    }
    pub fn dma_stat(&self, id: u32) -> i32 {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.batch.ids.contains(&id))
        {
            0
        } else if self.queued.as_ref().is_some_and(|b| b.ids.contains(&id)) {
            1
        } else {
            -1
        }
    }
    fn available(&self) -> usize {
        DESCRIPTORS_PER_BANK - self.queued.as_ref().map_or(0, |q| q.transfers.len())
    }
    /// The import-7 ABI: metadata fields are copied atomically, source data is
    /// never copied. A full descriptor bank returns zero as the primary does.
    pub fn set_dma(&mut self, memory: &Memory, descriptors: u32, count: i32) -> Result<u32, Error> {
        self.set_dma_intr(memory, descriptors, count, 0, 0, 0)
    }
    /// Export 32. Like export 7, a full bank returns zero before dereferencing
    /// caller metadata. A null callback is exactly a plain DMA request.
    pub fn set_dma_intr(
        &mut self,
        memory: &Memory,
        descriptors: u32,
        count: i32,
        callback: u32,
        argument: u32,
        gp: u32,
    ) -> Result<u32, Error> {
        if count <= 0 {
            return Err(Error::InvalidCount(count));
        }
        if count as usize > self.available() {
            return Ok(0);
        }
        let mut decoded = Vec::with_capacity(count as usize);
        for i in 0..count as u32 {
            let at = descriptors
                .checked_add(i * 16)
                .ok_or(Error::InvalidPointer {
                    address: descriptors,
                    bytes: count as u32 * 16,
                })?;
            let field = |offset| -> Result<u32, Error> {
                guest_word(
                    memory,
                    at.checked_add(offset).ok_or(Error::InvalidPointer {
                        address: at,
                        bytes: 16,
                    })?,
                )
            };
            decoded.push(Descriptor {
                source: field(0)?,
                destination: field(4)?,
                size: field(8)? as i32,
                attributes: field(12)?,
            });
        }
        self.enqueue_intr(&decoded, callback, argument, gp)
    }
    pub fn enqueue(&mut self, descriptors: &[Descriptor]) -> Result<u32, Error> {
        self.enqueue_intr(descriptors, 0, 0, 0)
    }
    pub fn enqueue_intr(
        &mut self,
        descriptors: &[Descriptor],
        callback: u32,
        argument: u32,
        gp: u32,
    ) -> Result<u32, Error> {
        if descriptors.is_empty() {
            return Err(Error::InvalidCount(0));
        }
        if descriptors.len() > self.available() {
            return Ok(0);
        }
        let transfers = descriptors
            .iter()
            .copied()
            .map(validate)
            .collect::<Result<Vec<_>, _>>()?;
        if callback != 0 && !physical(callback).is_some_and(|p| p & 3 == 0 && p <= RAM_LIMIT - 4) {
            return Err(Error::InvalidPointer {
                address: callback,
                bytes: 4,
            });
        }
        let batch = self.queued.get_or_insert_with(|| Batch {
            counter: self.counter,
            bank: self.next_bank,
            transfers: Vec::new(),
            ids: Vec::new(),
            callbacks: Vec::new(),
        });
        let id = (u32::from(batch.counter) << 16)
            | ((batch.transfers.len() as u32) << 8)
            | descriptors.len() as u32;
        batch.transfers.extend(transfers);
        batch.ids.push(id);
        if callback != 0 {
            batch.callbacks.push(Callback {
                pc: callback,
                argument,
                gp,
                request_id: id,
            });
            self.totals.callbacks_submitted += 1;
        }
        self.totals.requests_submitted += 1;
        Ok(id)
    }
    /// Observe only our active owner. A channel stopped at an unexpected source
    /// cursor is an explicit aborted/overwritten transfer, never a completion.
    pub fn observe(&mut self, memory: &Memory) -> Result<Option<Completion>, Error> {
        let Some(active) = &self.active else {
            return Ok(None);
        };
        let channel = memory.iop_hardware.dma.channels[9];
        if channel.chcr & START != 0 {
            return Ok(None);
        }
        let remaining = memory.iop_hardware.dma.remaining(9);
        if channel.madr != active.expected_madr
            || channel.tadr != active.expected_tadr
            || remaining != 0
        {
            return Err(Error::IncompleteSource {
                expected_madr: active.expected_madr,
                actual_madr: channel.madr,
                expected_tadr: active.expected_tadr,
                actual_tadr: channel.tadr,
                remaining,
            });
        }
        let completion = Completion {
            requests: active.batch.ids.len(),
            descriptors: active.batch.transfers.len(),
            source_bytes: active
                .batch
                .transfers
                .iter()
                .map(|t| u64::from(t.words) * 4)
                .sum(),
        };
        self.totals.requests_completed += completion.requests as u64;
        self.totals.source_bytes_accepted += completion.source_bytes;
        let active = self.active.take().unwrap();
        self.ready_callbacks.extend(active.batch.callbacks);
        Ok(Some(completion))
    }
    /// Completed-bank callbacks must finish before its successor starts.
    pub fn callbacks_pending(&self) -> bool {
        !self.ready_callbacks.is_empty() || self.inflight_callback.is_some()
    }
    /// Only the BIOS's actual SIF0 IRQ dispatcher may begin execution. This
    /// method does not synthesize an interrupt or acknowledge hardware flags.
    pub fn begin_callback(&mut self) -> Option<CallbackInvocation> {
        if self.inflight_callback.is_some() {
            return None;
        }
        let callback = self.ready_callbacks.pop_front()?;
        self.callback_token = self.callback_token.wrapping_add(1);
        let invocation = CallbackInvocation {
            callback,
            token: self.callback_token,
        };
        self.inflight_callback = Some(invocation);
        Some(invocation)
    }
    pub fn finish_callback(&mut self, invocation: CallbackInvocation) -> Result<(), Error> {
        if self.inflight_callback != Some(invocation) {
            return Err(Error::InvalidCallbackInvocation);
        }
        self.inflight_callback = None;
        self.totals.callbacks_completed += 1;
        Ok(())
    }
    /// The arbiter calls this only after observing both native and RPC owner
    /// completions. It cannot take a channel still owned by RPC or hardware.
    pub fn start_next(&mut self, memory: &mut Memory, external_busy: bool) -> Result<bool, Error> {
        if self.active.is_some() {
            if external_busy {
                return Err(Error::ConcurrentOwner);
            }
            return Ok(false);
        }
        if self.callbacks_pending() {
            return Ok(false);
        }
        if external_busy || memory.iop_hardware.dma.channels[9].chcr & START != 0 {
            return Ok(false);
        }
        let Some(batch) = &self.queued else {
            return Ok(false);
        };
        let base = TAG_BASE + u32::from(batch.bank) * TAG_BANK_STRIDE;
        let mut tags = vec![0; batch.transfers.len() * 16 + 8];
        for (i, transfer) in batch.transfers.iter().enumerate() {
            let end = i + 1 == batch.transfers.len();
            let words = [
                transfer.source
                    | (u32::from(end) << 31)
                    | (u32::from(transfer.attributes & INT_I != 0) << 30),
                transfer.words,
                0x1000_0000 | transfer.qwc | (u32::from(transfer.attributes & INT_O != 0) << 31),
                transfer.destination,
            ];
            for (n, word) in words.into_iter().enumerate() {
                tags[i * 16 + n * 4..i * 16 + n * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        memory.load(0x1c00_0000 | base, &tags)?;
        let bcr = Bus::read32(memory, DMA9 + 4)?;
        Bus::write32(memory, DMA9 + 12, base)?;
        Bus::write32(memory, DMA9 + 4, (bcr & 0xffff_0000) | 0x20)?;
        Bus::write32(memory, DMA9 + 8, 0x0100_0701)?;
        let batch = self.queued.take().unwrap();
        let last = batch.transfers.last().unwrap();
        let expected_madr = last.source + last.words * 4;
        let expected_tadr = base + batch.transfers.len() as u32 * 16;
        self.active = Some(Active {
            batch,
            expected_madr,
            expected_tadr,
        });
        self.counter = self.counter.wrapping_add(1);
        self.next_bank ^= 1;
        Ok(true)
    }
    /// Reset cancellation is not successful completion. Only the native-owned
    /// channel can be stopped here; the caller owns whole-link FIFO reset.
    pub fn cancel(&mut self, memory: &mut Memory) -> Result<(), Error> {
        if self.active.is_some() {
            let control = memory.iop_hardware.dma.channels[9].chcr;
            Bus::write32(memory, DMA9 + 8, control & !START)?;
        }
        self.totals.requests_cancelled += self.active.as_ref().map_or(0, |a| a.batch.ids.len())
            as u64
            + self.queued.as_ref().map_or(0, |q| q.ids.len()) as u64;
        self.totals.callbacks_cancelled +=
            self.active.as_ref().map_or(0, |a| a.batch.callbacks.len()) as u64
                + self.queued.as_ref().map_or(0, |q| q.callbacks.len()) as u64
                + self.ready_callbacks.len() as u64
                + u64::from(self.inflight_callback.is_some());
        self.active = None;
        self.queued = None;
        self.ready_callbacks.clear();
        self.inflight_callback = None;
        self.callback_token = self.callback_token.wrapping_add(1);
        self.counter = self.counter.wrapping_add(1);
        Ok(())
    }
}
