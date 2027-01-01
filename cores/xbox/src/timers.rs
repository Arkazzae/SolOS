//! Explicit virtual-time timers and a queue of guest DPC calls.
//!
//! No host clock, CPU-step clock or native call through a guest pointer is used.
//! KTIMER/KDPC layout and ABI: nxdk's CC0 xboxkrnl.h. Timing/state behavior:
//! <https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/585c49a50af1255ab155099e06f24505f9c5a800/src/core/kernel/exports/EmuKrnlKi.cpp#L456-L550>
//! and <https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdm/nf-wdm-kesettimerex>.
//! Relative timers use interrupt time. Absolute timers track system-time changes.
//! The guest DueTime field contains the corresponding interrupt-time deadline.
//! Expired periodic timers are rearmed from the supplied current interrupt time,
//! coalescing missed intervals rather than inventing a burst of guest execution.
//! Timer waiters require a scheduler bridge; they are rejected explicitly here.

use crate::dispatcher::{DPC_SIZE, TIMER_SIZE};
use crate::memory::{Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};

pub const MAX_TIMERS: usize = 256;
pub const MAX_DPCS: usize = 256;
const TICKS_PER_MS: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Clocks {
    pub interrupt_100ns: u64,
    pub system_100ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestDpc {
    pub dpc: u32,
    pub routine: u32,
    pub context: u32,
    pub argument1: u32,
    pub argument2: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advance {
    pub expired: Vec<u32>,
    pub queued_dpcs: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TimerError {
    Memory(MemoryError),
    Invalid(&'static str),
    CorruptState(u32),
    UnsupportedWaiters(u32),
    ClockOverflow,
    NonmonotonicInterruptTime,
    LimitExceeded(&'static str),
}

impl From<MemoryError> for TimerError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl std::fmt::Display for TimerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "timer guest memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid timer operation: {reason}"),
            Self::CorruptState(address) => write!(f, "timer/DPC state mismatch at {address:#010x}"),
            Self::UnsupportedWaiters(address) => write!(
                f,
                "timer {address:#010x} has guest waiters requiring the scheduler bridge"
            ),
            Self::ClockOverflow => f.write_str("timer deadline overflows virtual time"),
            Self::NonmonotonicInterruptTime => f.write_str("interrupt time cannot move backwards"),
            Self::LimitExceeded(kind) => write!(f, "{kind} queue limit exceeded"),
        }
    }
}

impl std::error::Error for TimerError {}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Node<const N: usize> {
    address: u32,
    #[serde(with = "serde_big_array::BigArray")]
    physical: [u32; N],
}

impl<const N: usize> Node<N> {
    fn new(memory: &Memory, address: u32) -> Result<Self, TimerError> {
        if address == 0 || address & 3 != 0 || address.checked_add(N as u32).is_none() {
            return Err(TimerError::Invalid("null, unaligned or overflowing object"));
        }
        memory.read_bytes(address, &mut [0; N])?;
        let mut physical = [0; N];
        for (index, at) in physical.iter_mut().enumerate() {
            *at = memory.physical_address(address + index as u32)?;
        }
        Ok(Self { address, physical })
    }

    fn key(&self) -> u32 {
        self.physical[0]
    }
    fn validate(&self, memory: &Memory) -> Result<(), TimerError> {
        if Self::new(memory, self.address)?.physical != self.physical {
            return Err(TimerError::CorruptState(self.address));
        }
        Ok(())
    }
}

fn get32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn read<const N: usize>(memory: &Memory, address: u32) -> Result<[u8; N], TimerError> {
    let mut bytes = [0; N];
    memory.read_bytes(address, &mut bytes)?;
    Ok(bytes)
}

#[derive(Default)]
struct Writes {
    objects: BTreeMap<u32, (u32, Vec<u8>)>,
    occupied: BTreeMap<u32, u32>,
}

impl Writes {
    fn read<const N: usize>(&self, memory: &Memory, address: u32) -> Result<[u8; N], TimerError> {
        let key = memory.physical_address(address)?;
        if let Some((_, bytes)) = self.objects.get(&key) {
            return bytes
                .as_slice()
                .try_into()
                .map_err(|_| TimerError::Invalid("overlapping object types"));
        }
        read(memory, address)
    }

    fn put<const N: usize>(
        &mut self,
        memory: &Memory,
        address: u32,
        bytes: [u8; N],
    ) -> Result<(), TimerError> {
        let node = Node::<N>::new(memory, address)?;
        for physical in node.physical {
            if self
                .occupied
                .get(&physical)
                .is_some_and(|&owner| owner != node.key())
            {
                return Err(TimerError::Invalid("overlapping timer/DPC objects"));
            }
        }
        if self
            .objects
            .get(&node.key())
            .is_some_and(|(_, old)| old.len() != N)
        {
            return Err(TimerError::Invalid("overlapping object types"));
        }
        for physical in node.physical {
            self.occupied.insert(physical, node.key());
        }
        self.objects.insert(node.key(), (address, bytes.to_vec()));
        Ok(())
    }

    fn commit(self, memory: &mut Memory) -> Result<(), TimerError> {
        // Every byte was preflighted before the first write; mappings cannot
        // change concurrently in this single emulated CPU's memory object.
        for (address, bytes) in self.objects.values() {
            memory.check_write(*address, bytes.len())?;
        }
        for (_, (address, bytes)) in self.objects {
            memory.write_bytes(address, &bytes)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum Deadline {
    Relative(u64),
    Absolute(u64),
}

impl Deadline {
    fn interrupt_deadline(self, clocks: Clocks) -> Result<u64, TimerError> {
        match self {
            Self::Relative(at) => Ok(at),
            Self::Absolute(at) if at <= clocks.system_100ns => Ok(0),
            Self::Absolute(at) => clocks
                .interrupt_100ns
                .checked_add(at - clocks.system_100ns)
                .ok_or(TimerError::ClockOverflow),
        }
    }

    fn expired(self, clocks: Clocks) -> bool {
        match self {
            Self::Relative(at) => at <= clocks.interrupt_100ns,
            Self::Absolute(at) => at <= clocks.system_100ns,
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Timer {
    node: Node<TIMER_SIZE>,
    deadline: Deadline,
    interrupt_due: u64,
    period_ms: i32,
    dpc: u32,
    sequence: u64,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Timers {
    clocks: Clocks,
    timer_head: Node<8>,
    dpc_head: Node<8>,
    timers: Vec<Timer>,
    dpcs: VecDeque<Node<DPC_SIZE>>,
    sequence: u64,
    timer_limit: usize,
    dpc_limit: usize,
}

impl Timers {
    /// Both list heads are private, already-mapped kernel LIST_ENTRY storage.
    pub fn new(
        memory: &mut Memory,
        timer_head: u32,
        dpc_head: u32,
        clocks: Clocks,
    ) -> Result<Self, TimerError> {
        Self::with_limits(memory, timer_head, dpc_head, clocks, MAX_TIMERS, MAX_DPCS)
    }

    /// Select smaller queue bounds for a constrained machine/profile. Neither
    /// limit may exceed this implementation's fixed maximum.
    pub fn with_limits(
        memory: &mut Memory,
        timer_head: u32,
        dpc_head: u32,
        clocks: Clocks,
        timer_limit: usize,
        dpc_limit: usize,
    ) -> Result<Self, TimerError> {
        if timer_limit > MAX_TIMERS || dpc_limit > MAX_DPCS {
            return Err(TimerError::Invalid(
                "queue limit exceeds the supported maximum",
            ));
        }
        let timer_head = Node::new(memory, timer_head)?;
        let dpc_head = Node::new(memory, dpc_head)?;
        let mut writes = Writes::default();
        for head in [&timer_head, &dpc_head] {
            let mut bytes = [0; 8];
            put32(&mut bytes, 0, head.address);
            put32(&mut bytes, 4, head.address);
            writes.put(memory, head.address, bytes)?;
        }
        if timer_head.key() == dpc_head.key() {
            return Err(TimerError::Invalid("overlapping list heads"));
        }
        writes.commit(memory)?;
        Ok(Self {
            clocks,
            timer_head,
            dpc_head,
            timers: Vec::new(),
            dpcs: VecDeque::new(),
            sequence: 0,
            timer_limit,
            dpc_limit,
        })
    }

    pub fn clocks(&self) -> Clocks {
        self.clocks
    }
    /// The interrupt time of the earliest inserted timer: where an idle
    /// machine skips to.
    pub fn next_deadline(&self) -> Option<u64> {
        self.timers.iter().map(|timer| timer.interrupt_due).min()
    }

    pub fn timer_count(&self) -> usize {
        self.timers.len()
    }
    pub fn queued_dpc_count(&self) -> usize {
        self.dpcs.len()
    }

    pub fn pending_dpcs(&self, memory: &Memory) -> Result<Vec<GuestDpc>, TimerError> {
        self.validate(memory)?;
        self.dpcs
            .iter()
            .map(|node| {
                let bytes = read::<DPC_SIZE>(memory, node.address)?;
                Ok(GuestDpc {
                    dpc: node.address,
                    routine: get32(&bytes, 12),
                    context: get32(&bytes, 16),
                    argument1: get32(&bytes, 20),
                    argument2: get32(&bytes, 24),
                })
            })
            .collect()
    }

    fn validate(&self, memory: &Memory) -> Result<(), TimerError> {
        self.timer_head.validate(memory)?;
        self.dpc_head.validate(memory)?;
        self.validate_links(
            memory,
            self.timer_head.address,
            self.timers.iter().map(|timer| timer.node.address + 24),
        )?;
        self.validate_links(
            memory,
            self.dpc_head.address,
            self.dpcs.iter().map(|node| node.address + 4),
        )?;
        for timer in &self.timers {
            timer.node.validate(memory)?;
            let bytes = read::<TIMER_SIZE>(memory, timer.node.address)?;
            Self::timer_type(&bytes)?;
            let due = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
            if bytes[3] != 1
                || (bytes[1] != 0) != matches!(timer.deadline, Deadline::Absolute(_))
                || due != timer.interrupt_due
                || get32(&bytes, 32) != timer.dpc
                || get32(&bytes, 36) != timer.period_ms as u32
            {
                return Err(TimerError::CorruptState(timer.node.address));
            }
        }
        for node in &self.dpcs {
            node.validate(memory)?;
            let bytes = read::<DPC_SIZE>(memory, node.address)?;
            Self::dpc_type(&bytes)?;
            if bytes[2] != 1 {
                return Err(TimerError::CorruptState(node.address));
            }
        }
        Ok(())
    }

    fn validate_links(
        &self,
        memory: &Memory,
        head: u32,
        entries: impl Iterator<Item = u32>,
    ) -> Result<(), TimerError> {
        let entries: Vec<_> = entries.collect();
        let first = entries.first().copied().unwrap_or(head);
        let last = entries.last().copied().unwrap_or(head);
        if memory.read32(head)? != first || memory.read32(head + 4)? != last {
            return Err(TimerError::CorruptState(head));
        }
        for (index, &entry) in entries.iter().enumerate() {
            if memory.read32(entry)? != entries.get(index + 1).copied().unwrap_or(head)
                || memory.read32(entry + 4)? != index.checked_sub(1).map_or(head, |at| entries[at])
            {
                return Err(TimerError::CorruptState(entry));
            }
        }
        Ok(())
    }

    fn timer_type(bytes: &[u8]) -> Result<(), TimerError> {
        if !matches!(bytes[0], 8 | 9) || bytes[2] != (TIMER_SIZE / 4) as u8 {
            return Err(TimerError::Invalid("KTIMER is not initialized"));
        }
        Ok(())
    }

    fn dpc_type(bytes: &[u8]) -> Result<(), TimerError> {
        if u16::from_le_bytes([bytes[0], bytes[1]]) != 0x13 {
            return Err(TimerError::Invalid("KDPC is not initialized"));
        }
        Ok(())
    }

    fn empty_waiters(memory: &Memory, timer: u32, bytes: &[u8]) -> Result<(), TimerError> {
        let head = memory.physical_address(timer + 8)?;
        for offset in [8, 12] {
            if memory.physical_address(get32(bytes, offset)).ok() != Some(head) {
                return Err(TimerError::UnsupportedWaiters(timer));
            }
        }
        Ok(())
    }

    fn publish_lists(&self, memory: &Memory, writes: &mut Writes) -> Result<(), TimerError> {
        let timers: Vec<_> = self
            .timers
            .iter()
            .map(|timer| timer.node.address + 24)
            .collect();
        let dpcs: Vec<_> = self.dpcs.iter().map(|node| node.address + 4).collect();
        for (head, entries) in [
            (self.timer_head.address, &timers),
            (self.dpc_head.address, &dpcs),
        ] {
            let mut bytes = [0; 8];
            put32(&mut bytes, 0, entries.first().copied().unwrap_or(head));
            put32(&mut bytes, 4, entries.last().copied().unwrap_or(head));
            writes.put(memory, head, bytes)?;
        }
        for (index, timer) in self.timers.iter().enumerate() {
            let mut bytes = writes.read::<TIMER_SIZE>(memory, timer.node.address)?;
            put32(
                &mut bytes,
                24,
                timers
                    .get(index + 1)
                    .copied()
                    .unwrap_or(self.timer_head.address),
            );
            put32(
                &mut bytes,
                28,
                index
                    .checked_sub(1)
                    .map_or(self.timer_head.address, |at| timers[at]),
            );
            writes.put(memory, timer.node.address, bytes)?;
        }
        for (index, node) in self.dpcs.iter().enumerate() {
            let mut bytes = writes.read::<DPC_SIZE>(memory, node.address)?;
            put32(
                &mut bytes,
                4,
                dpcs.get(index + 1)
                    .copied()
                    .unwrap_or(self.dpc_head.address),
            );
            put32(
                &mut bytes,
                8,
                index
                    .checked_sub(1)
                    .map_or(self.dpc_head.address, |at| dpcs[at]),
            );
            writes.put(memory, node.address, bytes)?;
        }
        Ok(())
    }

    fn queue(
        &mut self,
        memory: &Memory,
        writes: &mut Writes,
        dpc: u32,
        argument1: u32,
        argument2: u32,
    ) -> Result<bool, TimerError> {
        let node = Node::<DPC_SIZE>::new(memory, dpc)?;
        if self
            .dpcs
            .iter()
            .any(|existing| existing.key() == node.key())
        {
            return Ok(false);
        }
        let mut bytes = writes.read::<DPC_SIZE>(memory, dpc)?;
        Self::dpc_type(&bytes)?;
        if bytes[2] != 0 {
            return Err(TimerError::CorruptState(dpc));
        }
        if self.dpcs.len() == self.dpc_limit {
            return Err(TimerError::LimitExceeded("DPC"));
        }
        bytes[2] = 1;
        put32(&mut bytes, 20, argument1);
        put32(&mut bytes, 24, argument2);
        writes.put(memory, dpc, bytes)?;
        self.dpcs.push_back(node);
        Ok(true)
    }

    fn expire(
        &mut self,
        memory: &Memory,
        writes: &mut Writes,
        mut timer: Timer,
        mut bytes: [u8; TIMER_SIZE],
    ) -> Result<bool, TimerError> {
        Self::empty_waiters(memory, timer.node.address, &bytes)?;
        bytes[3] = 0;
        put32(&mut bytes, 4, 1);
        if timer.period_ms != 0 {
            timer.interrupt_due = self
                .clocks
                .interrupt_100ns
                .checked_add(timer.period_ms as u64 * TICKS_PER_MS)
                .ok_or(TimerError::ClockOverflow)?;
            timer.deadline = Deadline::Relative(timer.interrupt_due);
            bytes[1] = 0;
            bytes[3] = 1;
            put64(&mut bytes, 16, timer.interrupt_due);
            self.timers.push(timer.clone());
        }
        writes.put(memory, timer.node.address, bytes)?;
        if timer.dpc != 0 {
            self.queue(
                memory,
                writes,
                timer.dpc,
                self.clocks.system_100ns as u32,
                (self.clocks.system_100ns >> 32) as u32,
            )
        } else {
            Ok(false)
        }
    }

    /// Set/reinsert a timer. Return its genuine old inserted state.
    pub fn set_timer(
        &mut self,
        memory: &mut Memory,
        address: u32,
        due: i64,
        period_ms: i32,
        dpc: u32,
    ) -> Result<bool, TimerError> {
        self.validate(memory)?;
        if period_ms < 0 {
            return Err(TimerError::Invalid("negative timer period"));
        }
        let node = Node::<TIMER_SIZE>::new(memory, address)?;
        let mut bytes = read::<TIMER_SIZE>(memory, address)?;
        Self::timer_type(&bytes)?;
        let old = self
            .timers
            .iter()
            .position(|timer| timer.node.key() == node.key());
        if (bytes[3] != 0) != old.is_some() {
            return Err(TimerError::CorruptState(address));
        }
        let deadline = if due < 0 {
            Deadline::Relative(
                self.clocks
                    .interrupt_100ns
                    .checked_add(due.unsigned_abs())
                    .ok_or(TimerError::ClockOverflow)?,
            )
        } else {
            Deadline::Absolute(due as u64)
        };
        let interrupt_due = deadline.interrupt_deadline(self.clocks)?;
        if dpc != 0 {
            Node::<DPC_SIZE>::new(memory, dpc)?;
            Self::dpc_type(&read::<DPC_SIZE>(memory, dpc)?)?;
        }
        let mut next = self.clone();
        if let Some(index) = old {
            next.timers.remove(index);
        }
        let sequence = next.sequence;
        next.sequence = sequence.checked_add(1).ok_or(TimerError::ClockOverflow)?;
        let timer = Timer {
            node,
            deadline,
            interrupt_due,
            period_ms,
            dpc,
            sequence,
        };
        bytes[1] = u8::from(matches!(deadline, Deadline::Absolute(_)));
        bytes[3] = 1;
        put32(&mut bytes, 4, 0);
        put64(&mut bytes, 16, interrupt_due);
        put32(&mut bytes, 32, dpc);
        put32(&mut bytes, 36, period_ms as u32);
        let mut writes = Writes::default();
        writes.put(memory, address, bytes)?;
        if deadline.expired(next.clocks) {
            next.expire(memory, &mut writes, timer, bytes)?;
        } else {
            next.timers.push(timer);
        }
        if next.timers.len() > self.timer_limit {
            return Err(TimerError::LimitExceeded("timer"));
        }
        next.timers
            .sort_by_key(|timer| (timer.interrupt_due, timer.sequence));
        next.publish_lists(memory, &mut writes)?;
        writes.commit(memory)?;
        *self = next;
        Ok(old.is_some())
    }

    /// Cancellation does not clear the signal state or discard an already
    /// queued DPC. A one-shot timer that has expired is no longer inserted.
    pub fn cancel(&mut self, memory: &mut Memory, address: u32) -> Result<bool, TimerError> {
        self.validate(memory)?;
        let node = Node::<TIMER_SIZE>::new(memory, address)?;
        let mut bytes = read::<TIMER_SIZE>(memory, address)?;
        Self::timer_type(&bytes)?;
        let Some(index) = self
            .timers
            .iter()
            .position(|timer| timer.node.key() == node.key())
        else {
            if bytes[3] != 0 {
                return Err(TimerError::CorruptState(address));
            }
            return Ok(false);
        };
        let mut next = self.clone();
        next.timers.remove(index);
        bytes[3] = 0;
        let mut writes = Writes::default();
        writes.put(memory, address, bytes)?;
        next.publish_lists(memory, &mut writes)?;
        writes.commit(memory)?;
        *self = next;
        Ok(true)
    }

    /// Publish clocks supplied by the emulator's timing model. Interrupt time
    /// must be monotonic; system time may move in either direction.
    pub fn advance_time(
        &mut self,
        memory: &mut Memory,
        clocks: Clocks,
    ) -> Result<Advance, TimerError> {
        self.validate(memory)?;
        if clocks.interrupt_100ns < self.clocks.interrupt_100ns {
            return Err(TimerError::NonmonotonicInterruptTime);
        }
        // Between expirations the queue links and due times usually stay
        // byte-identical. Keep validation and the same write preflight, but
        // avoid cloning the queues and staging every guest byte again.
        if self.timers.iter().all(|timer| {
            !timer.deadline.expired(clocks)
                && timer.deadline.interrupt_deadline(clocks) == Ok(timer.interrupt_due)
        }) {
            memory.check_write(self.timer_head.address, 8)?;
            memory.check_write(self.dpc_head.address, 8)?;
            for timer in &self.timers {
                memory.check_write(timer.node.address, TIMER_SIZE)?;
            }
            for dpc in &self.dpcs {
                memory.check_write(dpc.address, DPC_SIZE)?;
            }
            self.clocks = clocks;
            return Ok(Advance {
                expired: Vec::new(),
                queued_dpcs: 0,
            });
        }
        let mut next = self.clone();
        next.clocks = clocks;
        next.timers.clear();
        let mut writes = Writes::default();
        let mut advance = Advance {
            expired: Vec::new(),
            queued_dpcs: 0,
        };
        for mut timer in self.timers.clone() {
            let mut bytes = read::<TIMER_SIZE>(memory, timer.node.address)?;
            if timer.deadline.expired(clocks) {
                advance.expired.push(timer.node.address);
                advance.queued_dpcs +=
                    usize::from(next.expire(memory, &mut writes, timer, bytes)?);
            } else {
                timer.interrupt_due = timer.deadline.interrupt_deadline(clocks)?;
                put64(&mut bytes, 16, timer.interrupt_due);
                writes.put(memory, timer.node.address, bytes)?;
                next.timers.push(timer);
            }
        }
        next.timers
            .sort_by_key(|timer| (timer.interrupt_due, timer.sequence));
        next.publish_lists(memory, &mut writes)?;
        writes.commit(memory)?;
        *self = next;
        Ok(advance)
    }

    /// KeInsertQueueDpc; duplicate objects stay queued once and
    /// retain their original system arguments.
    pub fn queue_dpc(
        &mut self,
        memory: &mut Memory,
        dpc: u32,
        argument1: u32,
        argument2: u32,
    ) -> Result<bool, TimerError> {
        self.validate(memory)?;
        let mut next = self.clone();
        let mut writes = Writes::default();
        let inserted = next.queue(memory, &mut writes, dpc, argument1, argument2)?;
        next.publish_lists(memory, &mut writes)?;
        writes.commit(memory)?;
        *self = next;
        Ok(inserted)
    }

    /// Unlink and clear KDPC.Inserted before returning the real guest call.
    /// The scheduler must execute routine(dpc, context, argument1, argument2)
    /// at DISPATCH_LEVEL and preserve the interrupted guest context.
    pub fn take_dpc(&mut self, memory: &mut Memory) -> Result<Option<GuestDpc>, TimerError> {
        self.validate(memory)?;
        let Some(node) = self.dpcs.front() else {
            return Ok(None);
        };
        let mut bytes = read::<DPC_SIZE>(memory, node.address)?;
        let call = GuestDpc {
            dpc: node.address,
            routine: get32(&bytes, 12),
            context: get32(&bytes, 16),
            argument1: get32(&bytes, 20),
            argument2: get32(&bytes, 24),
        };
        bytes[2] = 0;
        let mut next = self.clone();
        next.dpcs.pop_front();
        let mut writes = Writes::default();
        writes.put(memory, node.address, bytes)?;
        next.publish_lists(memory, &mut writes)?;
        writes.commit(memory)?;
        *self = next;
        Ok(Some(call))
    }
}

/// KeCancelTimer before the first timer or DPC queue has been created.
pub(crate) fn validate_unqueued_timer(memory: &Memory, address: u32) -> Result<(), TimerError> {
    Node::<TIMER_SIZE>::new(memory, address)?;
    let bytes = read::<TIMER_SIZE>(memory, address)?;
    Timers::timer_type(&bytes)?;
    if bytes[3] != 0 {
        return Err(TimerError::CorruptState(address));
    }
    Ok(())
}

/// Kernel bootstrap preflight before lazy queue-head allocation. The returned
/// bit is checked against the kernel's own timer-queue state by the caller.
pub(crate) fn validate_set_request(
    memory: &Memory,
    clocks: Clocks,
    address: u32,
    due: i64,
    period_ms: i32,
    dpc: u32,
) -> Result<bool, TimerError> {
    if period_ms < 0 {
        return Err(TimerError::Invalid("negative timer period"));
    }
    Node::<TIMER_SIZE>::new(memory, address)?;
    let bytes = read::<TIMER_SIZE>(memory, address)?;
    Timers::timer_type(&bytes)?;
    memory.check_write(address, TIMER_SIZE)?;
    if due < 0 {
        clocks
            .interrupt_100ns
            .checked_add(due.unsigned_abs())
            .ok_or(TimerError::ClockOverflow)?;
    } else {
        Deadline::Absolute(due as u64).interrupt_deadline(clocks)?;
    }
    if dpc != 0 {
        Node::<DPC_SIZE>::new(memory, dpc)?;
        Timers::dpc_type(&read::<DPC_SIZE>(memory, dpc)?)?;
    }
    if due >= 0 && due as u64 <= clocks.system_100ns {
        Timers::empty_waiters(memory, address, &bytes)?;
        if dpc != 0 {
            memory.check_write(dpc, DPC_SIZE)?;
        }
    }
    Ok(bytes[3] != 0)
}
