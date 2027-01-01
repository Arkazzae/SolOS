//! Stateful event flags, fixed memory pools and (in mbx.rs) message boxes owned by the PSP user kernel.
//!
//! ABI: https://github.com/pspdev/pspsdk/blob/master/src/user/pspthreadman.h
//! NIDs: https://github.com/pspdev/pspsdk/blob/master/src/user/ThreadManForUser.S
//! Hardware cross-check: pspautotests threads/eventflag and threads/fpl.
//! Callback-aware event waits retain their logical wait while guest callbacks
//! execute, so signals and deadlines can complete it without overwriting v0.

use super::{Block, Kernel, KernelError, ThreadState, read_string};
use crate::{Cpu, Import, Memory};
use std::collections::{BTreeMap, VecDeque};

#[path = "mutexes.rs"]
mod mutexes;

#[path = "vpl.rs"]
mod vpl;

#[path = "mbx.rs"]
mod mbx;

const ADDRESS: u32 = 0x8002_00d3;
const ARGUMENT: u32 = 0x8002_00d2;
const NO_MEMORY: u32 = 0x8002_0190;
const ATTRIBUTE: u32 = 0x8002_0191;
const MODE: u32 = 0x8002_0195;
const EVENT_ID: u32 = 0x8002_019a;
const FPL_ID: u32 = 0x8002_019d;
const TIMEOUT: u32 = 0x8002_01a8;
const CANCEL: u32 = 0x8002_01a9;
const CONDITION: u32 = 0x8002_01af;
const MULTIPLE: u32 = 0x8002_01b0;
const PATTERN: u32 = 0x8002_01b1;
const DELETED: u32 = 0x8002_01b5;
const BLOCK: u32 = 0x8002_01b6;
const SIZE: u32 = 0x8002_01b7;
const NOT_IMPLEMENTED: u32 = 0x8002_0002;

#[derive(Debug)]
pub(crate) struct SyncCall {
    pub value: u32,
    pub reschedule: bool,
}

impl SyncCall {
    fn returned(value: u32) -> Self {
        Self {
            value,
            reschedule: false,
        }
    }
    fn scheduled() -> Self {
        Self {
            value: 0,
            reschedule: true,
        }
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Synchronization {
    mutexes: mutexes::Mutexes,
    vpls: vpl::Vpls,
    mbxs: mbx::Mbxs,
    events: BTreeMap<u32, EventFlag>,
    fpls: BTreeMap<u32, Fpl>,
    timeouts: BTreeMap<u32, Timeout>,
}

impl Synchronization {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct EventFlag {
    name: String,
    attributes: u32,
    initial: u32,
    bits: u32,
    waiters: VecDeque<u32>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Fpl {
    name: String,
    attributes: u32,
    block_size: u32,
    stride: u32,
    allocation: Block,
    used: Vec<bool>,
    next: usize,
    waiters: VecDeque<u32>,
}

impl Fpl {
    fn free_index(&self) -> Option<usize> {
        (0..self.used.len())
            .map(|n| (self.next + n) % self.used.len())
            .find(|&i| !self.used[i])
    }
    fn take(&mut self, index: usize) -> u32 {
        self.used[index] = true;
        self.next = (index + 1) % self.used.len();
        self.allocation.address + index as u32 * self.stride
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Timeout {
    deadline: u64,
    pointer: u32,
}

fn pointer(memory: &Memory, address: u32, optional: bool) -> bool {
    (optional && address == 0) || (address != 0 && memory.read_u32(address).is_ok())
}

fn matches(pattern: u32, bits: u32, mode: u32) -> bool {
    if mode & 1 != 0 {
        pattern & bits != 0
    } else {
        pattern & bits == bits
    }
}

fn clear(pattern: &mut u32, bits: u32, mode: u32) {
    if mode & 0x20 != 0 {
        *pattern &= !bits;
    }
    if mode & 0x10 != 0 {
        *pattern = 0;
    }
}

fn status(
    memory: &mut Memory,
    address: u32,
    name: &str,
    words: &[u32],
) -> Result<u32, KernelError> {
    if !pointer(memory, address, false) {
        return Ok(ADDRESS);
    }
    // These PSP status calls use zero as no-write, and any nonzero size
    // requests the native structure rather than a caller-provided byte count.
    if memory.read_u32(address)? == 0 {
        return Ok(0);
    }
    let size = 36 + words.len() * 4;
    if memory.check_range(address, size).is_err() {
        return Ok(ADDRESS);
    }
    let mut bytes = vec![0; size];
    bytes[..4].copy_from_slice(&(size as u32).to_le_bytes());
    let name = name.as_bytes();
    let length = name.len().min(31);
    bytes[4..4 + length].copy_from_slice(&name[..length]);
    for (i, value) in words.iter().enumerate() {
        bytes[36 + i * 4..40 + i * 4].copy_from_slice(&value.to_le_bytes());
    }
    memory.load(address, &bytes)?;
    Ok(0)
}

impl Kernel {
    pub(crate) fn sync_forget_thread_wait(
        &mut self,
        id: u32,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        if let Some(thread) = self.threads.get(&id) {
            match *thread.effective_wait_state() {
                ThreadState::WaitingMutex { id: mutex, .. } => {
                    self.mutex_timeout(mutex, id, memory)?
                }
                ThreadState::WaitingVpl { id: pool, .. } => self.vpl_timeout(pool, id),
                _ => (),
            }
        }
        self.mbx_forget(id);
        self.synchronization.timeouts.remove(&id);
        for event in self.synchronization.events.values_mut() {
            event.waiters.retain(|thread| *thread != id);
        }
        for pool in self.synchronization.fpls.values_mut() {
            pool.waiters.retain(|thread| *thread != id);
        }
        for semaphore in self.semaphores.values_mut() {
            semaphore.waiters.retain(|thread| *thread != id);
        }
        Ok(())
    }

    pub(crate) fn sync_supports(import: &Import) -> bool {
        if Self::mutex_supports(import) || Self::vpl_supports(import) || Self::mbx_supports(import) {
            return true;
        }
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0x55c2_0a00
                    | 0xef9e_4c70
                    | 0x1fb1_5a32
                    | 0x8123_46e4
                    | 0x402f_cf22
                    | 0x328c_546a
                    | 0x30fd_48f0
                    | 0xcd20_3292
                    | 0xa66b_0120
                    | 0xc07b_b470
                    | 0xed14_10e0
                    | 0xd979_e9bf
                    | 0x623a_e665
                    | 0xf641_4a71
                    | 0xa8aa_591f
                    | 0xd819_9e4c
            )
    }

    pub(crate) fn sync_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        if Self::mutex_supports(import) {
            return self.mutex_invoke(import, cpu, memory);
        }
        if Self::vpl_supports(import) {
            return self.vpl_invoke(import, cpu, memory);
        }
        if Self::mbx_supports(import) {
            return self.mbx_invoke(import, cpu, memory);
        }
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        match import.nid {
            0x55c2_0a00 => {
                if a[0] == 0 {
                    return Ok(SyncCall::returned(0x8002_0001));
                }
                if a[1] & 0x100 != 0 || a[1] >= 0x300 {
                    return Ok(SyncCall::returned(ATTRIBUTE));
                }
                let Ok(name) = read_string(memory, a[0], 31) else {
                    return Ok(SyncCall::returned(ADDRESS));
                };
                if a[3] != 0 {
                    if !pointer(memory, a[3], false) {
                        return Ok(SyncCall::returned(ADDRESS));
                    }
                    if memory.read_u32(a[3])? > 4 {
                        return Ok(SyncCall::returned(NOT_IMPLEMENTED));
                    }
                }
                let id = self.uid();
                self.synchronization.events.insert(
                    id,
                    EventFlag {
                        name,
                        attributes: a[1],
                        initial: a[2],
                        bits: a[2],
                        waiters: VecDeque::new(),
                    },
                );
                Ok(SyncCall::returned(id))
            }
            0x402f_cf22 | 0x328c_546a | 0x30fd_48f0 => {
                let callbacks = import.nid == 0x328c_546a;
                if callbacks && !self.can_enable_wait_callbacks(self.current) {
                    return Ok(SyncCall::returned(0x8002_0064));
                }
                let result = self.event_wait(a, import.nid == 0x30fd_48f0, memory)?;
                if callbacks && result.reschedule {
                    self.enable_wait_callbacks(self.current);
                }
                Ok(result)
            }
            0x8123_46e4 => {
                let Some(event) = self.synchronization.events.get_mut(&a[0]) else {
                    return Ok(SyncCall::returned(EVENT_ID));
                };
                // ClearEventFlag takes the bits to retain.
                event.bits &= a[1];
                Ok(SyncCall::returned(0))
            }
            0x1fb1_5a32 => self.event_set(a[0], a[1], memory),
            0xef9e_4c70 | 0xcd20_3292 => {
                let Some(event) = self.synchronization.events.get(&a[0]) else {
                    return Ok(SyncCall::returned(EVENT_ID));
                };
                let cancel = import.nid == 0xcd20_3292;
                if cancel && !pointer(memory, a[2], true) {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                let waiters: Vec<_> = event
                    .waiters
                    .iter()
                    .copied()
                    .filter(|id| self.event_waiting(*id, a[0]))
                    .collect();
                let bits = if cancel { a[1] } else { event.bits };
                if cancel && a[2] != 0 {
                    memory.write_u32(a[2], waiters.len() as u32)?;
                }
                for id in &waiters {
                    if let ThreadState::WaitingEvent { pointer, .. } =
                        *self.threads[id].effective_wait_state()
                        && pointer != 0
                    {
                        memory.write_u32(pointer, bits)?;
                    }
                    self.sync_wake(*id, if cancel { CANCEL } else { DELETED }, memory)?;
                }
                if cancel {
                    let event = self.synchronization.events.get_mut(&a[0]).unwrap();
                    event.bits = bits;
                    event.waiters.clear();
                } else {
                    self.synchronization.events.remove(&a[0]);
                }
                Ok(SyncCall {
                    value: 0,
                    reschedule: !waiters.is_empty(),
                })
            }
            0xa66b_0120 => {
                let Some(event) = self.synchronization.events.get(&a[0]) else {
                    return Ok(SyncCall::returned(EVENT_ID));
                };
                let count = event
                    .waiters
                    .iter()
                    .filter(|&&id| self.event_waiting(id, a[0]))
                    .count() as u32;
                Ok(SyncCall::returned(status(
                    memory,
                    a[1],
                    &event.name,
                    &[event.attributes, event.initial, event.bits, count],
                )?))
            }
            0xc07b_b470 => self.fpl_create(a, memory),
            0xd979_e9bf | 0x623a_e665 => self.fpl_allocate(a, import.nid == 0x623a_e665, memory),
            0xf641_4a71 => self.fpl_free(a[0], a[1], memory),
            0xed14_10e0 | 0xa8aa_591f => {
                let Some(pool) = self.synchronization.fpls.get(&a[0]) else {
                    return Ok(SyncCall::returned(FPL_ID));
                };
                let cancel = import.nid == 0xa8aa_591f;
                if cancel && !pointer(memory, a[1], true) {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                let waiters: Vec<_> = pool
                    .waiters
                    .iter()
                    .copied()
                    .filter(|id| self.fpl_waiting(*id, a[0]))
                    .collect();
                if cancel && a[1] != 0 {
                    memory.write_u32(a[1], waiters.len() as u32)?;
                }
                for id in &waiters {
                    self.sync_wake(*id, if cancel { CANCEL } else { DELETED }, memory)?;
                }
                if cancel {
                    self.synchronization
                        .fpls
                        .get_mut(&a[0])
                        .unwrap()
                        .waiters
                        .clear();
                } else {
                    let pool = self.synchronization.fpls.remove(&a[0]).unwrap();
                    self.allocator.release(pool.allocation);
                }
                Ok(SyncCall {
                    value: 0,
                    reschedule: !waiters.is_empty(),
                })
            }
            0xd819_9e4c => {
                let Some(pool) = self.synchronization.fpls.get(&a[0]) else {
                    return Ok(SyncCall::returned(FPL_ID));
                };
                let waiting = pool
                    .waiters
                    .iter()
                    .filter(|&&id| self.fpl_waiting(id, a[0]))
                    .count() as u32;
                let free = pool.used.iter().filter(|&&used| !used).count() as u32;
                Ok(SyncCall::returned(status(
                    memory,
                    a[1],
                    &pool.name,
                    &[
                        pool.attributes,
                        pool.block_size,
                        pool.used.len() as u32,
                        free,
                        waiting,
                    ],
                )?))
            }
            _ => Ok(SyncCall::returned(NOT_IMPLEMENTED)),
        }
    }

    fn event_waiting(&self, thread: u32, event: u32) -> bool {
        matches!(self.threads.get(&thread).map(|t| t.effective_wait_state()), Some(ThreadState::WaitingEvent { id, .. }) if *id == event)
    }
    fn fpl_waiting(&self, thread: u32, pool: u32) -> bool {
        matches!(self.threads.get(&thread).map(|t| t.effective_wait_state()), Some(ThreadState::WaitingFpl { id, .. }) if *id == pool)
    }

    fn event_wait(
        &mut self,
        a: [u32; 6],
        poll: bool,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        if a[2] & !0x31 != 0 || (poll && a[2] & 0x30 == 0x30) {
            return Ok(SyncCall::returned(MODE));
        }
        if a[1] == 0 {
            return Ok(SyncCall::returned(PATTERN));
        }
        let Some(event) = self.synchronization.events.get(&a[0]) else {
            return Ok(SyncCall::returned(EVENT_ID));
        };
        if !pointer(memory, a[3], true) || (!poll && !pointer(memory, a[4], true)) {
            return Ok(SyncCall::returned(ADDRESS));
        }
        if matches(event.bits, a[1], a[2]) {
            if a[3] != 0 {
                memory.write_u32(a[3], event.bits)?;
            }
            clear(
                &mut self.synchronization.events.get_mut(&a[0]).unwrap().bits,
                a[1],
                a[2],
            );
            return Ok(SyncCall::returned(0));
        }
        let waiters: VecDeque<_> = event
            .waiters
            .iter()
            .copied()
            .filter(|id| self.event_waiting(*id, a[0]))
            .collect();
        let multiple = event.attributes & 0x200 != 0;
        if poll && a[3] != 0 {
            memory.write_u32(a[3], event.bits)?;
        }
        if !multiple && !waiters.is_empty() {
            return Ok(SyncCall::returned(MULTIPLE));
        }
        if poll {
            return Ok(SyncCall::returned(CONDITION));
        }
        if !self.can_block_wait(self.current) {
            return Ok(SyncCall::returned(0x8002_01a7));
        }
        if a[4] != 0 && memory.read_u32(a[4])? == 0 {
            return Ok(SyncCall::returned(TIMEOUT));
        }
        self.sync_set_timeout(a[4], memory)?;
        let event = self.synchronization.events.get_mut(&a[0]).unwrap();
        event.waiters = waiters;
        event.waiters.push_back(self.current);
        self.threads.get_mut(&self.current).unwrap().state = ThreadState::WaitingEvent {
            id: a[0],
            bits: a[1],
            mode: a[2],
            pointer: a[3],
        };
        Ok(SyncCall::scheduled())
    }

    fn event_set(
        &mut self,
        id: u32,
        bits: u32,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let Some(event) = self.synchronization.events.get_mut(&id) else {
            return Ok(SyncCall::returned(EVENT_ID));
        };
        event.bits |= bits;
        let waiters: Vec<_> = event.waiters.iter().copied().collect();
        let mut reschedule = false;
        for thread in waiters {
            if !self.event_waiting(thread, id) {
                continue;
            }
            let ThreadState::WaitingEvent {
                bits,
                mode,
                pointer,
                ..
            } = *self.threads[&thread].effective_wait_state()
            else {
                unreachable!()
            };
            let pattern = self.synchronization.events[&id].bits;
            if !matches(pattern, bits, mode) {
                continue;
            }
            if pointer != 0 {
                memory.write_u32(pointer, pattern)?;
            }
            clear(
                &mut self.synchronization.events.get_mut(&id).unwrap().bits,
                bits,
                mode,
            );
            self.sync_wake(thread, 0, memory)?;
            reschedule = true;
        }
        let remaining = self.synchronization.events[&id]
            .waiters
            .iter()
            .copied()
            .filter(|thread| self.event_waiting(*thread, id))
            .collect();
        self.synchronization.events.get_mut(&id).unwrap().waiters = remaining;
        Ok(SyncCall {
            value: 0,
            reschedule,
        })
    }

    fn fpl_create(&mut self, a: [u32; 6], memory: &Memory) -> Result<SyncCall, KernelError> {
        if a[0] == 0 {
            return Ok(SyncCall::returned(NO_MEMORY));
        }
        if !(1..=6).contains(&a[1]) {
            return Ok(SyncCall::returned(ARGUMENT));
        }
        if a[1] != 2 && a[1] != 6 {
            return Ok(SyncCall::returned(0x8002_00d1));
        }
        if a[2] & !0x41ff != 0 {
            return Ok(SyncCall::returned(ATTRIBUTE));
        }
        if a[3] == 0 || a[4] == 0 {
            return Ok(SyncCall::returned(SIZE));
        }
        let Ok(name) = read_string(memory, a[0], 31) else {
            return Ok(SyncCall::returned(ADDRESS));
        };
        let mut alignment = 4;
        if a[5] != 0 {
            if !pointer(memory, a[5], false) {
                return Ok(SyncCall::returned(ADDRESS));
            }
            let size = memory.read_u32(a[5])?;
            if size > 8 {
                return Ok(SyncCall::returned(NOT_IMPLEMENTED));
            }
            if size >= 4 {
                if memory.check_range(a[5], 8).is_err() {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                alignment = memory.read_u32(a[5] + 4)?;
            }
            if alignment != 0 && !alignment.is_power_of_two() {
                return Ok(SyncCall::returned(ARGUMENT));
            }
            alignment = alignment.max(4);
        }
        let Some(stride) = a[3]
            .checked_add(alignment - 1)
            .map(|v| v & !(alignment - 1))
        else {
            return Ok(SyncCall::returned(SIZE));
        };
        let Some(total) = stride.checked_mul(a[4]) else {
            return Ok(SyncCall::returned(SIZE));
        };
        let Some(allocation) =
            self.allocator
                .allocate(total, alignment.max(256), a[2] & 0x4000 != 0, None)
        else {
            return Ok(SyncCall::returned(NO_MEMORY));
        };
        let id = self.uid();
        self.synchronization.fpls.insert(
            id,
            Fpl {
                name,
                attributes: a[2],
                block_size: a[3],
                stride,
                allocation,
                used: vec![false; a[4] as usize],
                next: 0,
                waiters: VecDeque::new(),
            },
        );
        Ok(SyncCall::returned(id))
    }

    fn fpl_allocate(
        &mut self,
        a: [u32; 6],
        poll: bool,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let Some(pool) = self.synchronization.fpls.get(&a[0]) else {
            return Ok(SyncCall::returned(FPL_ID));
        };
        if !pointer(memory, a[1], false) || (!poll && !pointer(memory, a[2], true)) {
            return Ok(SyncCall::returned(ADDRESS));
        }
        if let Some(index) = pool.free_index() {
            let address = self
                .synchronization
                .fpls
                .get_mut(&a[0])
                .unwrap()
                .take(index);
            memory.write_u32(a[1], address)?;
            return Ok(SyncCall::returned(0));
        }
        if poll {
            return Ok(SyncCall::returned(NO_MEMORY));
        }
        if !self.can_block_wait(self.current) {
            return Ok(SyncCall::returned(0x8002_01a7));
        }
        if a[2] != 0 && memory.read_u32(a[2])? == 0 {
            return Ok(SyncCall::returned(TIMEOUT));
        }
        self.sync_set_timeout(a[2], memory)?;
        let pool = self.synchronization.fpls.get_mut(&a[0]).unwrap();
        pool.waiters.retain(|id| *id != self.current);
        pool.waiters.push_back(self.current);
        self.threads.get_mut(&self.current).unwrap().state = ThreadState::WaitingFpl {
            id: a[0],
            pointer: a[1],
        };
        Ok(SyncCall::scheduled())
    }

    fn fpl_free(
        &mut self,
        id: u32,
        address: u32,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let Some(pool) = self.synchronization.fpls.get(&id) else {
            return Ok(SyncCall::returned(FPL_ID));
        };
        let Some(offset) = address.checked_sub(pool.allocation.address) else {
            return Ok(SyncCall::returned(BLOCK));
        };
        let index = (offset / pool.stride) as usize;
        if offset % pool.stride != 0 || index >= pool.used.len() || !pool.used[index] {
            return Ok(SyncCall::returned(BLOCK));
        }
        let mut waiters: Vec<_> = pool
            .waiters
            .iter()
            .copied()
            .filter(|thread| self.fpl_waiting(*thread, id))
            .collect();
        if pool.attributes & 0x100 != 0 {
            waiters.sort_by_key(|thread| self.threads[thread].priority);
        }
        self.synchronization.fpls.get_mut(&id).unwrap().used[index] = false;
        let Some(thread) = waiters.first().copied() else {
            self.synchronization
                .fpls
                .get_mut(&id)
                .unwrap()
                .waiters
                .clear();
            return Ok(SyncCall::returned(0));
        };
        let ThreadState::WaitingFpl { pointer, .. } = *self.threads[&thread].effective_wait_state()
        else {
            unreachable!()
        };
        let pool = self.synchronization.fpls.get_mut(&id).unwrap();
        let index = pool.free_index().unwrap();
        let address = pool.take(index);
        memory.write_u32(pointer, address)?;
        pool.waiters = waiters.into_iter().skip(1).collect();
        self.sync_wake(thread, 0, memory)?;
        Ok(SyncCall::scheduled())
    }

    pub(crate) fn sync_set_timeout(
        &mut self,
        address: u32,
        memory: &Memory,
    ) -> Result<(), KernelError> {
        self.synchronization.timeouts.remove(&self.current);
        if address != 0 {
            self.synchronization.timeouts.insert(
                self.current,
                Timeout {
                    deadline: self
                        .clock_us
                        .saturating_add(memory.read_u32(address)? as u64),
                    pointer: address,
                },
            );
        }
        Ok(())
    }

    pub(crate) fn sync_wake(
        &mut self,
        id: u32,
        value: u32,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        if let Some(timeout) = self.synchronization.timeouts.remove(&id) {
            let remaining = timeout
                .deadline
                .saturating_sub(self.clock_us)
                .min(u32::MAX as u64) as u32;
            memory.write_u32(timeout.pointer, remaining)?;
        }
        self.complete_wait(id, value);
        Ok(())
    }

    /// Earliest live wait deadline, used by the parent scheduler when idle.
    pub(crate) fn sync_next_deadline(&self) -> Option<u64> {
        self.synchronization
            .timeouts
            .iter()
            .filter(|(id, _)| self.sync_waiting(**id))
            .map(|(_, timeout)| timeout.deadline)
            .min()
    }

    fn sync_waiting(&self, id: u32) -> bool {
        matches!(
            self.threads.get(&id).map(|t| t.effective_wait_state()),
            Some(
                ThreadState::WaitingEvent { .. }
                    | ThreadState::WaitingFpl { .. }
                    | ThreadState::WaitingSema { .. }
                    | ThreadState::WaitingThread(_)
                    | ThreadState::WaitingMutex { .. }
                    | ThreadState::WaitingVpl { .. }
                    | ThreadState::WaitingMbx { .. }
            )
        )
    }

    /// Completes expired waits with the timeout error and actual output data.
    pub(crate) fn sync_poll_timeouts(&mut self, memory: &mut Memory) -> Result<bool, KernelError> {
        let ids: Vec<_> = self.synchronization.timeouts.keys().copied().collect();
        let mut reschedule = false;
        for id in ids {
            if !self.sync_waiting(id) {
                self.synchronization.timeouts.remove(&id);
                continue;
            }
            if self.synchronization.timeouts[&id].deadline > self.clock_us {
                continue;
            }
            match *self.threads[&id].effective_wait_state() {
                ThreadState::WaitingEvent {
                    id: event, pointer, ..
                } => {
                    if pointer != 0 {
                        memory.write_u32(pointer, self.synchronization.events[&event].bits)?;
                    }
                    self.synchronization
                        .events
                        .get_mut(&event)
                        .unwrap()
                        .waiters
                        .retain(|thread| *thread != id);
                }
                ThreadState::WaitingFpl { id: pool, .. } => {
                    self.synchronization
                        .fpls
                        .get_mut(&pool)
                        .unwrap()
                        .waiters
                        .retain(|thread| *thread != id);
                }
                ThreadState::WaitingSema { id: semaphore, .. } => {
                    if let Some(semaphore) = self.semaphores.get_mut(&semaphore) {
                        semaphore.waiters.retain(|thread| *thread != id);
                    }
                }
                ThreadState::WaitingThread(_) => {}
                ThreadState::WaitingMutex { id: mutex, .. } => {
                    self.mutex_timeout(mutex, id, memory)?
                }
                ThreadState::WaitingVpl { id: pool, .. } => self.vpl_timeout(pool, id),
                ThreadState::WaitingMbx { .. } => self.mbx_forget(id),
                _ => unreachable!(),
            }
            self.sync_wake(id, TIMEOUT, memory)?;
            reschedule = true;
        }
        Ok(reschedule)
    }
}
