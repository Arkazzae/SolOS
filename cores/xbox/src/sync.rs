//! Xbox RTL critical sections: guest counters plus real scheduler wait queues.
//!
//! Layout: nxdk lib/xboxkrnl/xboxdef.h. Operation semantics are documented in
//! Cxbx-Reloaded EmuKrnlRtl.cpp (ordinals 277, 291, 294 and 306). The owner is
//! the guest KTHREAD address, not its numeric thread ID or an object handle.
//! A final leave hands ownership directly to one FIFO waiter, modeling the
//! permitted interleaving where that waiter's Enter finishes before the
//! releasing thread runs again. The caller must actually block/wake contexts;
//! an Enter returning Blocked has not granted access to the protected data.

use crate::memory::{Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};

pub const CRITICAL_SECTION_SIZE: usize = 0x1c;
const LOCK: usize = 0x10;
const RECURSION: usize = 0x14;
const OWNER: usize = 0x18;
const MAX_WAITERS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnterOutcome {
    Acquired,
    Blocked { owner: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CriticalSection {
    pub lock_count: i32,
    pub recursion_count: u32,
    pub owning_thread: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SyncError {
    Memory(MemoryError),
    Invalid(&'static str),
    NotOwner {
        section: u32,
        owner: u32,
        caller: u32,
    },
}

impl From<MemoryError> for SyncError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "critical-section memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid critical section: {reason}"),
            Self::NotOwner {
                section,
                owner,
                caller,
            } => write!(
                f,
                "thread {caller:#010x} does not own critical section {section:#010x} (owner {owner:#010x})"
            ),
        }
    }
}

impl std::error::Error for SyncError {}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct CriticalSections {
    /// Physical key so the cached kernel alias cannot create a second lock.
    queues: BTreeMap<u32, VecDeque<u32>>,
    waiting: BTreeMap<u32, u32>,
}

fn get(bytes: &[u8; CRITICAL_SECTION_SIZE], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn put(bytes: &mut [u8; CRITICAL_SECTION_SIZE], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn bytes(memory: &Memory, address: u32) -> Result<[u8; CRITICAL_SECTION_SIZE], SyncError> {
    if address == 0
        || address & 3 != 0
        || address.checked_add(CRITICAL_SECTION_SIZE as u32).is_none()
    {
        return Err(SyncError::Invalid("address or alignment"));
    }
    let mut bytes = [0; CRITICAL_SECTION_SIZE];
    memory.read_bytes(address, &mut bytes)?;
    Ok(bytes)
}

fn state(data: &[u8; CRITICAL_SECTION_SIZE]) -> Result<CriticalSection, SyncError> {
    if data[0] != 1 || data[2] != 4 || get(data, 4) > 1 {
        return Err(SyncError::Invalid(
            "not an initialized synchronization event",
        ));
    }
    let value = CriticalSection {
        lock_count: get(data, LOCK) as i32,
        recursion_count: get(data, RECURSION),
        owning_thread: get(data, OWNER),
    };
    if value.lock_count < -1
        || value.recursion_count > i32::MAX as u32
        || (value.owning_thread == 0 && (value.recursion_count != 0 || value.lock_count != -1))
        || (value.owning_thread != 0
            && (value.recursion_count == 0 || value.lock_count < value.recursion_count as i32 - 1))
    {
        return Err(SyncError::Invalid("owner, recursion or lock count"));
    }
    Ok(value)
}

pub fn inspect(memory: &Memory, address: u32) -> Result<CriticalSection, SyncError> {
    state(&bytes(memory, address)?)
}

impl CriticalSections {
    pub fn initialize(&mut self, memory: &mut Memory, address: u32) -> Result<(), SyncError> {
        let key = memory.physical_address(address)?;
        if self.queues.get(&key).is_some_and(|queue| !queue.is_empty()) {
            return Err(SyncError::Invalid("reinitialization while threads wait"));
        }
        bytes(memory, address)?;
        let mut data = [0; CRITICAL_SECTION_SIZE];
        data[0] = 1; // SynchronizationEvent.
        data[2] = 4; // sizeof(KEVENT) / sizeof(ULONG).
        put(&mut data, 8, address + 8);
        put(&mut data, 12, address + 8);
        put(&mut data, LOCK, u32::MAX);
        memory.write_bytes(address, &data)?;
        self.queues.remove(&key);
        Ok(())
    }

    pub fn enter(
        &mut self,
        memory: &mut Memory,
        address: u32,
        thread: u32,
    ) -> Result<EnterOutcome, SyncError> {
        if thread == 0 {
            return Err(SyncError::Invalid("null KTHREAD"));
        }
        if self.waiting.contains_key(&thread) {
            return Err(SyncError::Invalid("thread is already blocked"));
        }
        let mut data = bytes(memory, address)?;
        let value = state(&data)?;
        let count = value
            .lock_count
            .checked_add(1)
            .ok_or(SyncError::Invalid("lock count overflow"))?;
        put(&mut data, LOCK, count as u32);
        if count == 0 {
            put(&mut data, RECURSION, 1);
            put(&mut data, OWNER, thread);
            memory.write_bytes(address, &data)?;
            return Ok(EnterOutcome::Acquired);
        }
        if value.owning_thread == thread {
            let recursion = value
                .recursion_count
                .checked_add(1)
                .filter(|&n| n <= i32::MAX as u32)
                .ok_or(SyncError::Invalid("recursion overflow"))?;
            put(&mut data, RECURSION, recursion);
            memory.write_bytes(address, &data)?;
            return Ok(EnterOutcome::Acquired);
        }
        if self.waiting.len() >= MAX_WAITERS {
            return Err(SyncError::Invalid("wait queue limit"));
        }
        memory.write_bytes(address, &data)?;
        let key = memory.physical_address(address)?;
        self.queues.entry(key).or_default().push_back(thread);
        self.waiting.insert(thread, key);
        Ok(EnterOutcome::Blocked {
            owner: value.owning_thread,
        })
    }

    pub fn try_enter(
        &mut self,
        memory: &mut Memory,
        address: u32,
        thread: u32,
    ) -> Result<bool, SyncError> {
        if thread == 0 {
            return Err(SyncError::Invalid("null KTHREAD"));
        }
        if self.waiting.contains_key(&thread) {
            return Err(SyncError::Invalid("thread is already blocked"));
        }
        let value = inspect(memory, address)?;
        if value.lock_count == -1 || value.owning_thread == thread {
            return self.enter(memory, address, thread).map(|_| true);
        }
        Ok(false)
    }

    /// Return the KTHREAD whose blocked Enter has completed. The scheduler
    /// must make that context runnable, without executing Enter a second time.
    pub fn leave(
        &mut self,
        memory: &mut Memory,
        address: u32,
        thread: u32,
    ) -> Result<Option<u32>, SyncError> {
        let mut data = bytes(memory, address)?;
        let value = state(&data)?;
        if thread == 0 || value.owning_thread != thread {
            return Err(SyncError::NotOwner {
                section: address,
                owner: value.owning_thread,
                caller: thread,
            });
        }
        let count = value
            .lock_count
            .checked_sub(1)
            .ok_or(SyncError::Invalid("lock count underflow"))?;
        let recursion = value.recursion_count - 1;
        let key = memory.physical_address(address)?;
        let next = if recursion == 0 {
            self.queues.get(&key).and_then(|q| q.front().copied())
        } else {
            None
        };
        if recursion == 0 && (next.is_some() != (count >= 0)) {
            return Err(SyncError::Invalid(
                "guest count and scheduler wait queue disagree",
            ));
        }
        put(&mut data, LOCK, count as u32);
        put(
            &mut data,
            RECURSION,
            if next.is_some() { 1 } else { recursion },
        );
        put(
            &mut data,
            OWNER,
            if recursion != 0 {
                thread
            } else {
                next.unwrap_or(0)
            },
        );
        if recursion == 0 {
            put(&mut data, 4, 0);
        } // Synchronization event consumed by the woken waiter.
        memory.write_bytes(address, &data)?;
        if let Some(next) = next {
            let queue = self
                .queues
                .get_mut(&key)
                .expect("front above implies a queue");
            queue.pop_front();
            if queue.is_empty() {
                self.queues.remove(&key);
            }
            self.waiting.remove(&next);
        }
        Ok(next)
    }

    pub fn waiting_on(&self, thread: u32) -> Option<u32> {
        self.waiting.get(&thread).copied()
    }

    /// Scheduler preflight before a final Leave mutates the guest object.
    pub fn next_waiter(&self, memory: &Memory, address: u32) -> Result<Option<u32>, SyncError> {
        Ok(self
            .queues
            .get(&memory.physical_address(address)?)
            .and_then(|queue| queue.front().copied()))
    }
}
