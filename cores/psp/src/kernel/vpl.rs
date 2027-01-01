//! PSP variable pools with an 8-byte-unit allocator and guest-visible metadata.
//! Layout/order vectors: https://github.com/hrydgard/pspautotests/blob/master/tests/threads/vpl/order.expected
//! ABI: https://github.com/pspdev/pspsdk/blob/master/src/user/pspthreadman.h

use super::{Block, Kernel, KernelError, SyncCall, ThreadState, pointer, read_string, status};
use crate::{Cpu, Import, Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound::{Excluded, Unbounded};

const UNKNOWN: u32 = 0x8002_019c;
const NO_MEMORY: u32 = 0x8002_0190;
const SIZE: u32 = 0x8002_01b7;
const ADDRESS: u32 = 0x8002_00d3;
const BLOCK: u32 = 0x8002_01b6;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Vpls {
    pools: BTreeMap<u32, Vpl>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Vpl {
    name: String,
    attributes: u32,
    backing: Block,
    size: u32,
    free: BTreeMap<u32, u32>,
    allocated: BTreeMap<u32, u32>,
    allocated_bytes: u32,
    cursor: u32,
    waiters: VecDeque<u32>,
}

impl Vpl {
    fn new(
        name: String,
        attributes: u32,
        backing: Block,
        size: u32,
        memory: &mut Memory,
    ) -> Result<Self, MemoryError> {
        let first = backing.address + 24;
        let last = backing.address + size - 8;
        let pool = Self {
            name,
            attributes,
            backing,
            size,
            free: BTreeMap::from([(first, size - 32), (last, 0)]),
            allocated: BTreeMap::new(),
            allocated_bytes: 0,
            cursor: first,
            waiters: VecDeque::new(),
        };
        for (offset, value) in [
            (0, backing.address),
            (4, backing.address),
            (8, backing.address + 7),
            (12, size - 8),
        ] {
            memory.write_u32(backing.address + offset, value)?;
        }
        pool.control(memory)?;
        pool.free_header(first, memory)?;
        pool.free_header(last, memory)?;
        Ok(pool)
    }

    fn capacity(&self) -> u32 {
        self.size - 32
    }
    fn free_size(&self) -> u32 {
        self.capacity() - self.allocated_bytes
    }

    fn control(&self, memory: &mut Memory) -> Result<(), MemoryError> {
        memory.write_u32(self.backing.address + 16, self.allocated_bytes / 8)?;
        memory.write_u32(self.backing.address + 20, self.cursor)
    }

    fn free_header(&self, address: u32, memory: &mut Memory) -> Result<(), MemoryError> {
        let next = self
            .free
            .range((Excluded(address), Unbounded))
            .next()
            .or_else(|| self.free.first_key_value())
            .map(|(&address, _)| address)
            .unwrap();
        memory.write_u32(address, next)?;
        memory.write_u32(address + 4, self.free[&address] / 8)
    }

    fn allocate(&mut self, size: u32, memory: &mut Memory) -> Result<Option<u32>, MemoryError> {
        let Some(wanted) = size
            .checked_add(7)
            .map(|v| v & !7)
            .and_then(|v| v.checked_add(8))
        else {
            return Ok(None);
        };
        // Search after the remembered predecessor; carve allocations from a
        // free extent's upper end. The terminal zero-size node closes the ring.
        let found = self
            .free
            .range((Excluded(self.cursor), Unbounded))
            .chain(self.free.range(..=self.cursor))
            .find(|(_, size)| **size >= wanted)
            .map(|(&address, &size)| (address, size));
        let Some((start, available)) = found else {
            return Ok(None);
        };
        let previous = self
            .free
            .range(..start)
            .next_back()
            .or_else(|| self.free.last_key_value())
            .map(|(&address, _)| address)
            .unwrap();
        let remaining = available - wanted;
        let header = start + remaining;
        if remaining == 0 {
            self.free.remove(&start);
        } else {
            self.free.insert(start, remaining);
        }
        self.cursor = previous;
        self.allocated.insert(header, wanted);
        self.allocated_bytes += wanted;
        self.free_header(previous, memory)?;
        if remaining != 0 {
            self.free_header(start, memory)?;
        }
        memory.write_u32(header, self.backing.address + 8)?;
        memory.write_u32(header + 4, wanted / 8)?;
        self.control(memory)?;
        Ok(Some(header + 8))
    }

    fn release(&mut self, pointer: u32, memory: &mut Memory) -> Result<bool, MemoryError> {
        let Some(header) = pointer.checked_sub(8) else {
            return Ok(false);
        };
        let Some(&size) = self.allocated.get(&header) else {
            return Ok(false);
        };
        if memory.read_u32(header)? != self.backing.address + 8
            || memory.read_u32(header + 4)? != size / 8
        {
            return Ok(false);
        }
        let previous = self
            .free
            .range(..header)
            .next_back()
            .or_else(|| self.free.last_key_value())
            .map(|(&address, _)| address)
            .unwrap();
        let next = self
            .free
            .range((Excluded(header), Unbounded))
            .next()
            .map(|(&address, &size)| (address, size));
        self.allocated.remove(&header);
        self.allocated_bytes -= size;
        self.cursor = previous;
        let mut start = header;
        let mut length = size;
        if let Some((next, next_size)) = next
            && next_size != 0
            && header + length == next
        {
            self.free.remove(&next);
            length += next_size;
        }
        let previous_size = self.free[&previous];
        if previous_size != 0 && previous + previous_size == header {
            start = previous;
            length += previous_size;
        }
        self.free.insert(start, length);
        self.free_header(start, memory)?;
        if previous != start {
            self.free_header(previous, memory)?;
        }
        self.control(memory)?;
        Ok(true)
    }
}

impl Kernel {
    pub(super) fn vpl_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0x56c0_39b5
                    | 0x89b3_d48c
                    | 0xbed2_7435
                    | 0xec0a_693f
                    | 0xaf36_d708
                    | 0xb736_e9ff
                    | 0x1d37_1b8a
                    | 0x3981_0265
            )
    }

    pub(super) fn vpl_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        if import.nid == 0x56c0_39b5 {
            return self.vpl_create(a, memory);
        }
        let Some(pool) = self.synchronization.vpls.pools.get(&a[0]) else {
            return Ok(SyncCall::returned(UNKNOWN));
        };
        match import.nid {
            0xbed2_7435 | 0xec0a_693f | 0xaf36_d708 => {
                let callbacks = import.nid == 0xec0a_693f;
                if callbacks && !self.can_enable_wait_callbacks(self.current) {
                    return Ok(SyncCall::returned(0x8002_0064));
                }
                let result = self.vpl_allocate(a, import.nid == 0xaf36_d708, memory)?;
                if callbacks && result.reschedule {
                    self.enable_wait_callbacks(self.current);
                }
                Ok(result)
            }
            0xb736_e9ff => {
                if a[1] != 0 && memory.check_range(a[1], 1).is_err() {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                if !self
                    .synchronization
                    .vpls
                    .pools
                    .get_mut(&a[0])
                    .unwrap()
                    .release(a[1], memory)?
                {
                    return Ok(SyncCall::returned(BLOCK));
                }
                let waiters = self.vpl_waiters(a[0]);
                let fifo = self.synchronization.vpls.pools[&a[0]].attributes & 0x300 == 0;
                let mut reschedule = false;
                for thread in waiters {
                    let ThreadState::WaitingVpl { size, pointer, .. } =
                        *self.threads[&thread].effective_wait_state()
                    else {
                        unreachable!()
                    };
                    let address = self
                        .synchronization
                        .vpls
                        .pools
                        .get_mut(&a[0])
                        .unwrap()
                        .allocate(size, memory)?;
                    if let Some(address) = address {
                        memory.write_u32(pointer, address)?;
                        self.sync_wake(thread, 0, memory)?;
                        reschedule = true;
                    } else if fifo {
                        break;
                    }
                }
                let remaining = self.vpl_waiters(a[0]);
                self.synchronization
                    .vpls
                    .pools
                    .get_mut(&a[0])
                    .unwrap()
                    .waiters = remaining.into();
                Ok(SyncCall {
                    value: 0,
                    reschedule,
                })
            }
            0x89b3_d48c | 0x1d37_1b8a => {
                let cancel = import.nid == 0x1d37_1b8a;
                if cancel && !pointer(memory, a[1], true) {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                let waiters = self.vpl_waiters(a[0]);
                if cancel && a[1] != 0 {
                    memory.write_u32(a[1], waiters.len() as u32)?;
                }
                for thread in &waiters {
                    self.sync_wake(
                        *thread,
                        if cancel { 0x8002_01a9 } else { 0x8002_01b5 },
                        memory,
                    )?;
                }
                if cancel {
                    self.synchronization
                        .vpls
                        .pools
                        .get_mut(&a[0])
                        .unwrap()
                        .waiters
                        .clear();
                } else {
                    let pool = self.synchronization.vpls.pools.remove(&a[0]).unwrap();
                    self.allocator.release(pool.backing);
                }
                Ok(SyncCall {
                    value: 0,
                    reschedule: !waiters.is_empty(),
                })
            }
            0x3981_0265 => {
                let waiting = self.vpl_waiters(a[0]).len() as u32;
                Ok(SyncCall::returned(status(
                    memory,
                    a[1],
                    &pool.name,
                    &[pool.attributes, pool.capacity(), pool.free_size(), waiting],
                )?))
            }
            _ => Ok(SyncCall::returned(0x8002_0002)),
        }
    }

    fn vpl_create(&mut self, a: [u32; 6], memory: &mut Memory) -> Result<SyncCall, KernelError> {
        if a[0] == 0 {
            return Ok(SyncCall::returned(0x8002_0001));
        }
        if !(1..=6).contains(&a[1]) {
            return Ok(SyncCall::returned(0x8002_00d2));
        }
        if a[1] == 5 {
            return Ok(SyncCall::returned(0x8002_0002));
        } // Needs the distinct volatile partition allocator.
        if a[1] != 2 && a[1] != 6 {
            return Ok(SyncCall::returned(0x8002_00d1));
        }
        if a[2] & !0x43ff != 0 {
            return Ok(SyncCall::returned(0x8002_0191));
        }
        if a[3] == 0 {
            return Ok(SyncCall::returned(SIZE));
        }
        if a[3] > i32::MAX as u32 {
            return Ok(SyncCall::returned(NO_MEMORY));
        }
        if a[4] != 0 {
            if !pointer(memory, a[4], false) {
                return Ok(SyncCall::returned(ADDRESS));
            }
            if memory.read_u32(a[4])? > 4 {
                return Ok(SyncCall::returned(0x8002_0002));
            }
        }
        let Ok(name) = read_string(memory, a[0], 31) else {
            return Ok(SyncCall::returned(ADDRESS));
        };
        let requested = if a[3] <= 0x30 { 0x1000 } else { a[3] };
        let Some(size) = requested.checked_add(7).map(|size| size & !7) else {
            return Ok(SyncCall::returned(NO_MEMORY));
        };
        let Some(backing) = self.allocator.allocate(size, 256, a[2] & 0x4000 != 0, None) else {
            return Ok(SyncCall::returned(NO_MEMORY));
        };
        let pool = match Vpl::new(name, a[2], backing, size, memory) {
            Ok(pool) => pool,
            Err(error) => {
                self.allocator.release(backing);
                return Err(error.into());
            }
        };
        let id = self.uid();
        self.synchronization.vpls.pools.insert(id, pool);
        Ok(SyncCall::returned(id))
    }

    fn vpl_waiters(&self, id: u32) -> Vec<u32> {
        let pool = &self.synchronization.vpls.pools[&id];
        let mut waiters: Vec<_> = pool
            .waiters
            .iter()
            .copied()
            .filter(|thread| {
                matches!(self.threads.get(thread).map(|thread| thread.effective_wait_state()),
                Some(ThreadState::WaitingVpl { id: waiting, .. }) if *waiting == id)
            })
            .collect();
        if pool.attributes & 0x100 != 0 {
            waiters.sort_by_key(|thread| self.threads[thread].priority);
        }
        waiters
    }

    fn vpl_allocate(
        &mut self,
        a: [u32; 6],
        poll: bool,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let pool = &self.synchronization.vpls.pools[&a[0]];
        if a[1] == 0 || a[1] > pool.capacity() {
            return Ok(SyncCall::returned(SIZE));
        }
        if !pointer(memory, a[2], false) || (!poll && !pointer(memory, a[3], true)) {
            return Ok(SyncCall::returned(ADDRESS));
        }
        let waiters = self.vpl_waiters(a[0]);
        let blocked_by_fifo = !poll && pool.attributes & 0x300 == 0 && !waiters.is_empty();
        if !blocked_by_fifo
            && let Some(address) = self
                .synchronization
                .vpls
                .pools
                .get_mut(&a[0])
                .unwrap()
                .allocate(a[1], memory)?
        {
            memory.write_u32(a[2], address)?;
            return Ok(SyncCall::returned(0));
        }
        if poll {
            return Ok(SyncCall::returned(NO_MEMORY));
        }
        if !self.can_block_wait(self.current) {
            return Ok(SyncCall::returned(0x8002_01a7));
        }
        if a[3] != 0 && memory.read_u32(a[3])? == 0 {
            return Ok(SyncCall::returned(0x8002_01a8));
        }
        self.sync_set_timeout(a[3], memory)?;
        let pool = self.synchronization.vpls.pools.get_mut(&a[0]).unwrap();
        pool.waiters = waiters.into();
        pool.waiters.push_back(self.current);
        self.threads.get_mut(&self.current).unwrap().state = ThreadState::WaitingVpl {
            id: a[0],
            size: a[1],
            pointer: a[2],
        };
        Ok(SyncCall::scheduled())
    }

    pub(super) fn vpl_timeout(&mut self, id: u32, thread: u32) {
        if let Some(pool) = self.synchronization.vpls.pools.get_mut(&id) {
            pool.waiters.retain(|waiter| *waiter != thread);
        }
    }
}
