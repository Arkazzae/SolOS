//! Mutex and lightweight-mutex ownership, queues and guest workareas.
//! ABI/NIDs cross-check: PSP SDK ThreadManForUser.S, Kernel_Library.S and
//! https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelMutex.cpp.
//! Kernel_Library CB NID 1FC64E09:
//! https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelInterrupt.cpp

use super::{Kernel, KernelError, SyncCall, ThreadState, pointer, read_string, status};
use crate::{Cpu, Import, Memory};
use std::collections::{BTreeMap, VecDeque};

const COUNT: u32 = 0x8002_01bd;
const ADDRESS: u32 = 0x8002_00d3;
const NO_WAIT: u32 = 0x8002_01a7;
const ATTRIBUTE: u32 = 0x8002_0191;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Mutexes {
    objects: BTreeMap<u32, Mutex>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Mutex {
    name: String,
    attributes: u32,
    initial: u32,
    count: u32,
    owner: u32,
    workarea: Option<u32>,
    waiters: VecDeque<u32>,
}

fn error(lightweight: bool, offset: u32) -> u32 {
    0x8002_01c3 + if lightweight { 7 } else { 0 } + offset
}
fn area_valid(memory: &Memory, area: u32) -> bool {
    area != 0 && area & 3 == 0 && memory.check_range(area, 32).is_ok()
}
fn valid_count(count: u32, attributes: u32, allow_zero: bool) -> bool {
    count <= i32::MAX as u32
        && (allow_zero || count != 0)
        && (attributes & 0x200 != 0 || count <= 1)
}

impl Kernel {
    pub(crate) fn mutex_wait_type(&self, id: u32) -> u32 {
        if self
            .synchronization
            .mutexes
            .objects
            .get(&id)
            .is_some_and(|mutex| mutex.workarea.is_some())
        {
            14
        } else {
            13
        }
    }

    pub(super) fn mutex_supports(import: &Import) -> bool {
        match import.library.as_str() {
            "ThreadManForUser" => matches!(
                import.nid,
                0xb7d0_98c6
                    | 0xf817_0fbe
                    | 0xb011_b11f
                    | 0x5bf4_dd27
                    | 0x0ddc_d2c9
                    | 0x6b30_100f
                    | 0x87d9_223c
                    | 0xa9c2_cb9a
                    | 0x19cf_f145
                    | 0x6010_7536
                    | 0x4c14_5944
            ),
            "Kernel_Library" => matches!(
                import.nid,
                0xbea4_6419 | 0x1fc6_4e09 | 0xdc69_2ee3 | 0x3743_1849 | 0x15b6_446b | 0xc173_4599
            ),
            _ => false,
        }
    }

    pub(super) fn mutex_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        if matches!(import.nid, 0xb7d0_98c6 | 0x19cf_f145) {
            return self.mutex_create(a, import.nid == 0x19cf_f145, memory);
        }
        let lightweight =
            import.library == "Kernel_Library" || matches!(import.nid, 0x6010_7536 | 0x4c14_5944);
        let id = if lightweight && import.nid != 0x4c14_5944 {
            match self.mutex_from_area(a[0], memory) {
                Ok(id) => id,
                Err(error) => return Ok(SyncCall::returned(error)),
            }
        } else {
            a[0]
        };
        let Some(mutex) = self.synchronization.mutexes.objects.get(&id) else {
            return Ok(SyncCall::returned(error(lightweight, 0)));
        };
        if mutex.workarea.is_some() != lightweight {
            return Ok(SyncCall::returned(error(lightweight, 0)));
        }
        match import.nid {
            0xb011_b11f | 0x5bf4_dd27 | 0x0ddc_d2c9 | 0xbea4_6419 | 0x1fc6_4e09 | 0xdc69_2ee3 | 0x3743_1849 => {
                let callbacks = matches!(import.nid, 0x5bf4_dd27 | 0x1fc6_4e09);
                if callbacks && !self.can_enable_wait_callbacks(self.current) {
                    return Ok(SyncCall::returned(0x8002_0064));
                }
                if import.nid == 0x5bf4_dd27
                    && let Some(call) =
                        self.mutex_wait_for_ready_callbacks(id, a[1], a[2], memory)?
                {
                    return Ok(call);
                }
                let result = self.mutex_lock(
                    id,
                    a[1],
                    a[2],
                    matches!(import.nid, 0x0ddc_d2c9 | 0xdc69_2ee3 | 0x3743_1849),
                    memory,
                )?;
                if callbacks && result.reschedule {
                    self.enable_wait_callbacks(self.current);
                }
                Ok(result)
            }
            0x6b30_100f | 0x15b6_446b => {
                if !valid_count(a[1], mutex.attributes, false) {
                    return Ok(SyncCall::returned(COUNT));
                }
                if mutex.count == 0 || mutex.owner != self.current {
                    return Ok(SyncCall::returned(error(lightweight, 2)));
                }
                if a[1] > mutex.count {
                    return Ok(SyncCall::returned(error(lightweight, 4)));
                }
                let mutex = self.synchronization.mutexes.objects.get_mut(&id).unwrap();
                mutex.count -= a[1];
                let reschedule = if mutex.count == 0 {
                    self.mutex_handoff(id, memory)?
                } else {
                    self.mutex_update_area(id, memory)?;
                    false
                };
                Ok(SyncCall {
                    value: 0,
                    reschedule,
                })
            }
            0xf817_0fbe | 0x6010_7536 | 0x87d9_223c => {
                let cancel = import.nid == 0x87d9_223c;
                if cancel
                    && (!pointer(memory, a[2], true)
                        || (a[1] as i32 > 0 && !valid_count(a[1], mutex.attributes, true)))
                {
                    return Ok(SyncCall::returned(if !pointer(memory, a[2], true) {
                        ADDRESS
                    } else {
                        COUNT
                    }));
                }
                let waiters = self.mutex_waiters(id);
                if cancel && a[2] != 0 {
                    memory.write_u32(a[2], waiters.len() as u32)?;
                }
                for thread in &waiters {
                    self.sync_wake(
                        *thread,
                        if cancel { 0x8002_01a9 } else { 0x8002_01b5 },
                        memory,
                    )?;
                }
                if cancel {
                    let mutex = self.synchronization.mutexes.objects.get_mut(&id).unwrap();
                    mutex.waiters.clear();
                    mutex.count = if a[1] as i32 <= 0 { 0 } else { a[1] };
                    mutex.owner = if mutex.count == 0 {
                        u32::MAX
                    } else {
                        self.current
                    };
                } else {
                    let mutex = self.synchronization.mutexes.objects.remove(&id).unwrap();
                    if let Some(area) = mutex.workarea {
                        memory.write_u32(area, 0)?;
                        memory.write_u32(area + 4, u32::MAX)?;
                        memory.write_u32(area + 12, 0)?;
                        memory.write_u32(area + 16, u32::MAX)?;
                    }
                }
                Ok(SyncCall {
                    value: 0,
                    reschedule: !waiters.is_empty(),
                })
            }
            0xa9c2_cb9a | 0xc173_4599 | 0x4c14_5944 => {
                let workarea = mutex.workarea;
                if let Some(area) = workarea
                    && let Err(error) = self.mutex_from_area(area, memory)
                {
                    return Ok(SyncCall::returned(error));
                }
                let mutex = &self.synchronization.mutexes.objects[&id];
                let waiting = self.mutex_waiters(id).len() as u32;
                let words = if let Some(area) = workarea {
                    vec![
                        mutex.attributes,
                        id,
                        area,
                        mutex.initial,
                        mutex.count,
                        mutex.owner,
                        waiting,
                    ]
                } else {
                    vec![
                        mutex.attributes,
                        mutex.initial,
                        mutex.count,
                        mutex.owner,
                        waiting,
                    ]
                };
                Ok(SyncCall::returned(status(
                    memory,
                    a[1],
                    &mutex.name,
                    &words,
                )?))
            }
            _ => Ok(SyncCall::returned(0x8002_0002)),
        }
    }

    fn mutex_create(
        &mut self,
        a: [u32; 6],
        lightweight: bool,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let offset = usize::from(lightweight);
        let (name, attributes, count, options) =
            (a[offset], a[offset + 1], a[offset + 2], a[offset + 3]);
        if name == 0 {
            return Ok(SyncCall::returned(0x8002_0001));
        }
        if attributes & !(if lightweight { 0x3ff } else { 0xbff }) != 0 {
            return Ok(SyncCall::returned(ATTRIBUTE));
        }
        if attributes & 0x800 != 0 {
            return Ok(SyncCall::returned(0x8002_0002));
        }
        if !valid_count(count, attributes, true) {
            return Ok(SyncCall::returned(COUNT));
        }
        if lightweight && !area_valid(memory, a[0]) {
            return Ok(SyncCall::returned(ADDRESS));
        }
        if options != 0 {
            if !pointer(memory, options, false) {
                return Ok(SyncCall::returned(ADDRESS));
            }
            if memory.read_u32(options)? > 4 {
                return Ok(SyncCall::returned(0x8002_0002));
            }
        }
        let Ok(name) = read_string(memory, name, 31) else {
            return Ok(SyncCall::returned(ADDRESS));
        };
        let id = self.uid();
        let owner = if count != 0 {
            self.current
        } else if lightweight {
            0
        } else {
            u32::MAX
        };
        if lightweight {
            memory.fill(a[0], 32, 0)?;
            memory.write_u32(a[0], count)?;
            memory.write_u32(a[0] + 4, owner)?;
            memory.write_u32(a[0] + 8, attributes)?;
            memory.write_u32(a[0] + 16, id)?;
        }
        self.synchronization.mutexes.objects.insert(
            id,
            Mutex {
                name,
                attributes,
                initial: count,
                count,
                owner,
                workarea: lightweight.then_some(a[0]),
                waiters: VecDeque::new(),
            },
        );
        Ok(SyncCall::returned(if lightweight { 0 } else { id }))
    }

    fn mutex_from_area(&mut self, area: u32, memory: &Memory) -> Result<u32, u32> {
        if !area_valid(memory, area) {
            return Err(ADDRESS);
        }
        let id = memory.read_u32(area + 16).map_err(|_| ADDRESS)?;
        let Some(mutex) = self.synchronization.mutexes.objects.get_mut(&id) else {
            return Err(error(true, 0));
        };
        if mutex
            .workarea
            .is_none_or(|original| original & 0x3fff_ffff != area & 0x3fff_ffff)
        {
            return Err(error(true, 0));
        }
        // Lightweight fast paths run in guest code: the workarea is authoritative.
        mutex.count = memory.read_u32(area).map_err(|_| ADDRESS)?;
        mutex.owner = memory.read_u32(area + 4).map_err(|_| ADDRESS)?;
        mutex.attributes = memory.read_u32(area + 8).map_err(|_| ADDRESS)?;
        if mutex.count > i32::MAX as u32 {
            return Err(COUNT);
        }
        Ok(id)
    }

    fn mutex_waiters(&self, id: u32) -> Vec<u32> {
        let mutex = &self.synchronization.mutexes.objects[&id];
        let mut waiters: Vec<_> = mutex
            .waiters
            .iter()
            .copied()
            .filter(|thread| {
                matches!(self.threads.get(thread).map(|thread| thread.effective_wait_state()),
                Some(ThreadState::WaitingMutex { id: waiting, .. }) if *waiting == id)
            })
            .collect();
        if mutex.attributes & 0x100 != 0 {
            waiters.sort_by_key(|thread| self.threads[thread].priority);
        }
        waiters
    }

    fn mutex_lock(
        &mut self,
        id: u32,
        count: u32,
        timeout: u32,
        poll: bool,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let mutex = &self.synchronization.mutexes.objects[&id];
        let lightweight = mutex.workarea.is_some();
        if !valid_count(count, mutex.attributes, false) {
            return Ok(SyncCall::returned(COUNT));
        }
        if mutex.count == 0 || mutex.owner == self.current {
            if mutex.count != 0 && mutex.attributes & 0x200 == 0 {
                return Ok(SyncCall::returned(error(lightweight, 5)));
            }
            let Some(total) = mutex
                .count
                .checked_add(count)
                .filter(|total| *total <= i32::MAX as u32)
            else {
                return Ok(SyncCall::returned(error(lightweight, 3)));
            };
            let mutex = self.synchronization.mutexes.objects.get_mut(&id).unwrap();
            mutex.count = total;
            mutex.owner = self.current;
            self.mutex_update_area(id, memory)?;
            return Ok(SyncCall::returned(0));
        }
        if poll {
            return Ok(SyncCall::returned(error(lightweight, 1)));
        }
        if !pointer(memory, timeout, true) {
            return Ok(SyncCall::returned(ADDRESS));
        }
        if !self.can_block_wait(self.current) {
            return Ok(SyncCall::returned(NO_WAIT));
        }
        if timeout != 0 && memory.read_u32(timeout)? == 0 {
            return Ok(SyncCall::returned(0x8002_01a8));
        }
        self.sync_set_timeout(timeout, memory)?;
        let mutex = self.synchronization.mutexes.objects.get_mut(&id).unwrap();
        mutex.waiters.retain(|thread| *thread != self.current);
        mutex.waiters.push_back(self.current);
        self.threads.get_mut(&self.current).unwrap().state =
            ThreadState::WaitingMutex { id, count };
        self.mutex_update_area(id, memory)?;
        Ok(SyncCall::scheduled())
    }

    /// LockMutexCB runs an already-ready callback before acquiring an otherwise
    /// available mutex. A callback may let another thread acquire it meanwhile.
    /// https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelMutex.cpp
    fn mutex_wait_for_ready_callbacks(
        &mut self,
        id: u32,
        count: u32,
        timeout: u32,
        memory: &mut Memory,
    ) -> Result<Option<SyncCall>, KernelError> {
        if !self
            .callbacks
            .values()
            .any(|callback| callback.owner == self.current && callback.notifications != 0)
        {
            return Ok(None);
        }
        let mutex = &self.synchronization.mutexes.objects[&id];
        if !valid_count(count, mutex.attributes, false)
            || (mutex.count != 0 && mutex.owner != self.current)
            || (mutex.count != 0 && mutex.attributes & 0x200 == 0)
            || mutex
                .count
                .checked_add(count)
                .is_none_or(|total| total > i32::MAX as u32)
        {
            return Ok(None); // Ordinary validation or contended waiting applies.
        }
        if !pointer(memory, timeout, true) {
            return Ok(Some(SyncCall::returned(ADDRESS)));
        }
        self.sync_set_timeout(timeout, memory)?;
        let mutex = self.synchronization.mutexes.objects.get_mut(&id).unwrap();
        mutex.waiters.retain(|thread| *thread != self.current);
        mutex.waiters.push_back(self.current);
        let thread = self.threads.get_mut(&self.current).unwrap();
        // Suspend the logical wait before the scheduler checks a zero timeout:
        // completion must not discard this already-ready callback invocation.
        thread.callback_wait = Some(ThreadState::WaitingMutex { id, count });
        thread.callbacks_enabled = true;
        // The parent counts ordinary waits from their physical state. Here it
        // remains runnable for the callback, so account for this wait once.
        thread.release_count = thread.release_count.wrapping_add(1);
        Ok(Some(SyncCall::scheduled()))
    }

    /// Called after user callback notifications have been drained, before the
    /// saved wait is restored. Completed/deleted/timed-out waits do nothing.
    pub(crate) fn mutex_callback_wait_ready(&self, thread: u32) -> bool {
        let Some(waiter) = self.threads.get(&thread) else {
            return false;
        };
        let ThreadState::WaitingMutex { id, .. } = *waiter.effective_wait_state() else {
            return false;
        };
        self.synchronization
            .mutexes
            .objects
            .get(&id)
            .is_some_and(|mutex| mutex.count == 0 || mutex.owner == thread)
    }

    pub(crate) fn mutex_resume_callback_wait(
        &mut self,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        let ThreadState::WaitingMutex { id, count } =
            *self.threads[&self.current].effective_wait_state()
        else {
            return Ok(());
        };
        let Some(mutex) = self.synchronization.mutexes.objects.get(&id) else {
            return Ok(());
        };
        if mutex.count != 0 && mutex.owner != self.current {
            return Ok(());
        }
        let result = self.mutex_lock(id, count, 0, true, memory)?;
        self.mutex_timeout(id, self.current, memory)?;
        self.sync_wake(self.current, result.value, memory)
    }

    fn mutex_update_area(&mut self, id: u32, memory: &mut Memory) -> Result<(), KernelError> {
        let waiting = self.mutex_waiters(id).len() as u32;
        let mutex = &self.synchronization.mutexes.objects[&id];
        if let Some(area) = mutex.workarea {
            memory.write_u32(area, mutex.count)?;
            memory.write_u32(area + 4, mutex.owner)?;
            memory.write_u32(area + 12, waiting)?;
        }
        Ok(())
    }

    fn mutex_handoff(&mut self, id: u32, memory: &mut Memory) -> Result<bool, KernelError> {
        let waiters = self.mutex_waiters(id);
        let mutex = self.synchronization.mutexes.objects.get_mut(&id).unwrap();
        mutex.count = 0;
        mutex.owner = if mutex.workarea.is_some() {
            0
        } else {
            u32::MAX
        };
        mutex.waiters = waiters.iter().skip(1).copied().collect();
        if let Some(&thread) = waiters.first() {
            let ThreadState::WaitingMutex { count, .. } =
                *self.threads[&thread].effective_wait_state()
            else {
                unreachable!()
            };
            mutex.count = count;
            mutex.owner = thread;
            self.sync_wake(thread, 0, memory)?;
        }
        self.mutex_update_area(id, memory)?;
        Ok(!waiters.is_empty())
    }

    pub(super) fn mutex_timeout(
        &mut self,
        id: u32,
        thread: u32,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        if let Some(mutex) = self.synchronization.mutexes.objects.get_mut(&id) {
            mutex.waiters.retain(|waiter| *waiter != thread);
            self.mutex_update_area(id, memory)?;
        }
        Ok(())
    }

    /// Normal PSP mutexes are released when their owning thread exits.
    pub(crate) fn sync_release_thread_locks(
        &mut self,
        thread: u32,
        memory: &mut Memory,
    ) -> Result<bool, KernelError> {
        let owned: Vec<_> = self
            .synchronization
            .mutexes
            .objects
            .iter()
            .filter(|(_, mutex)| mutex.workarea.is_none() && mutex.owner == thread)
            .map(|(&id, _)| id)
            .collect();
        let mut reschedule = false;
        for id in owned {
            reschedule |= self.mutex_handoff(id, memory)?;
        }
        Ok(reschedule)
    }
}
