//! PSP message boxes: queues of guest packets linked through each packet's first word into a ring whose
//! head the kernel keeps, and receivers that wait, with a timeout, for the next packet.
//!
//! NIDs: https://github.com/pspdev/pspsdk/blob/master/src/user/ThreadManForUser.S
//! Behaviour cross-check: https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelMbx.cpp
//! (its pspautotests threads/mbx vectors).

use super::{Kernel, KernelError, SyncCall, ThreadState, pointer, read_string, status};
use crate::{Cpu, Import, Memory};
use std::collections::{BTreeMap, VecDeque};

const UNKNOWN: u32 = 0x8002_019b;
const NO_MESSAGE: u32 = 0x8002_01b2;
const DUPLICATE: u32 = 0x8002_01c9;
const ADDRESS: u32 = 0x8002_00d3;
const ATTRIBUTE: u32 = 0x8002_0191;
const ERROR: u32 = 0x8002_0001;
const CANNOT_WAIT: u32 = 0x8002_01a7;
const TIMEOUT: u32 = 0x8002_01a8;
const CANCEL: u32 = 0x8002_01a9;
const DELETED: u32 = 0x8002_01b5;
/// Receivers wake in thread priority order rather than first come.
const THREAD_PRIORITY: u32 = 0x100;
/// Packets queue by their priority byte (offset 4, lower first) rather than in the order sent.
const MESSAGE_PRIORITY: u32 = 0x400;

const CREATE: u32 = 0x8125_221d;
const DELETE: u32 = 0x8625_5ada;
const SEND: u32 = 0xe9b3_061e;
const RECEIVE: u32 = 0x1826_0574;
const RECEIVE_CB: u32 = 0xf398_6382;
const POLL: u32 = 0x0d81_716a;
const CANCEL_RECEIVE: u32 = 0x87d4_dd36;
const REFER: u32 = 0xa8e8_c846;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Mbxs {
    boxes: BTreeMap<u32, Mbx>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Mbx {
    name: String,
    attributes: u32,
    /// The first packet; the last packet's link points back to it. Zero when empty.
    head: u32,
    count: u32,
    waiters: VecDeque<u32>,
}

/// A packet's link, if the packet is a word-aligned address in memory.
fn link(memory: &Memory, packet: u32) -> Option<u32> {
    (packet & 3 == 0).then(|| memory.read_u32(packet).ok()).flatten()
}

impl Mbx {
    /// Takes the head packet into `out`, as the PSP unlinks it: the last packet links to the second.
    fn take(&mut self, out: u32, memory: &mut Memory) -> Result<u32, KernelError> {
        let first = self.head;
        let mut last = first;
        let mut steps = 0;
        loop {
            let Some(next) = link(memory, last) else {
                return Ok(ADDRESS);
            };
            if next == first {
                break;
            }
            last = next;
            steps += 1;
            if steps > self.count {
                return Ok(ADDRESS);
            }
        }
        if last == first {
            if self.count > 1 {
                return Ok(DUPLICATE);
            }
            self.head = 0;
        } else {
            let second = memory.read_u32(first)?;
            memory.write_u32(last, second)?;
            self.head = second;
        }
        memory.write_u32(out, first)?;
        self.count -= 1;
        Ok(0)
    }

    /// Links `packet` into the ring: last, or before the first packet of a higher priority byte.
    fn queue(&mut self, packet: u32, memory: &mut Memory) -> Result<u32, KernelError> {
        if self.count == 0 {
            memory.write_u32(packet, packet)?;
            self.head = packet;
            self.count = 1;
            return Ok(0);
        }
        let (mut previous, mut next) = (0, self.head);
        for _ in 0..self.count {
            if next == packet {
                return Ok(DUPLICATE);
            }
            let Some(after) = link(memory, next) else {
                return Ok(ADDRESS);
            };
            previous = next;
            next = after;
        }
        if self.attributes & MESSAGE_PRIORITY != 0 {
            let priority = memory.read_u8(packet + 4)?;
            for index in 0..self.count {
                if priority < memory.read_u8(next + 4)? {
                    memory.write_u32(packet, next)?;
                    memory.write_u32(previous, packet)?;
                    if index == 0 {
                        self.head = packet;
                    }
                    self.count += 1;
                    return Ok(0);
                }
                previous = next;
                next = memory.read_u32(next)?;
            }
        }
        memory.write_u32(previous, packet)?;
        memory.write_u32(packet, self.head)?;
        self.count += 1;
        Ok(0)
    }
}

impl Kernel {
    pub(super) fn mbx_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                CREATE | DELETE | SEND | RECEIVE | RECEIVE_CB | POLL | CANCEL_RECEIVE | REFER
            )
    }

    pub(super) fn mbx_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        if import.nid == CREATE {
            if a[0] == 0 {
                return Ok(SyncCall::returned(ERROR));
            }
            if a[1] & !(THREAD_PRIORITY | MESSAGE_PRIORITY | 0xff) != 0 {
                return Ok(SyncCall::returned(ATTRIBUTE));
            }
            let Ok(name) = read_string(memory, a[0], 31) else {
                return Ok(SyncCall::returned(ADDRESS));
            };
            let id = self.uid();
            self.synchronization.mbxs.boxes.insert(
                id,
                Mbx {
                    name,
                    attributes: a[1],
                    head: 0,
                    count: 0,
                    waiters: VecDeque::new(),
                },
            );
            return Ok(SyncCall::returned(id));
        }
        let Some(mbx) = self.synchronization.mbxs.boxes.get(&a[0]) else {
            return Ok(SyncCall::returned(UNKNOWN));
        };
        match import.nid {
            SEND => self.mbx_send(a[0], a[1], memory),
            RECEIVE | RECEIVE_CB => {
                let callbacks = import.nid == RECEIVE_CB;
                if callbacks && !self.can_enable_wait_callbacks(self.current) {
                    return Ok(SyncCall::returned(0x8002_0064));
                }
                let result = self.mbx_receive(a, memory)?;
                if callbacks && result.reschedule {
                    self.enable_wait_callbacks(self.current);
                }
                Ok(result)
            }
            POLL => {
                if mbx.count == 0 {
                    return Ok(SyncCall::returned(NO_MESSAGE));
                }
                if !pointer(memory, a[1], false) {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                let mbx = self.synchronization.mbxs.boxes.get_mut(&a[0]).unwrap();
                Ok(SyncCall::returned(mbx.take(a[1], memory)?))
            }
            DELETE | CANCEL_RECEIVE => {
                let cancel = import.nid == CANCEL_RECEIVE;
                if cancel && !pointer(memory, a[1], true) {
                    return Ok(SyncCall::returned(ADDRESS));
                }
                let waiters = self.mbx_waiters(a[0]);
                if cancel && a[1] != 0 {
                    memory.write_u32(a[1], waiters.len() as u32)?;
                }
                for thread in &waiters {
                    self.sync_wake(*thread, if cancel { CANCEL } else { DELETED }, memory)?;
                }
                if cancel {
                    self.synchronization.mbxs.boxes.get_mut(&a[0]).unwrap().waiters.clear();
                } else {
                    self.synchronization.mbxs.boxes.remove(&a[0]);
                }
                Ok(SyncCall {
                    value: 0,
                    reschedule: !waiters.is_empty(),
                })
            }
            REFER => {
                if !pointer(memory, a[1], false) {
                    return Ok(SyncCall::returned(u32::MAX));
                }
                let waiting = self.mbx_waiters(a[0]).len() as u32;
                let mbx = &self.synchronization.mbxs.boxes[&a[0]];
                Ok(SyncCall::returned(status(
                    memory,
                    a[1],
                    &mbx.name,
                    &[mbx.attributes, waiting, mbx.count, mbx.head],
                )?))
            }
            _ => unreachable!(),
        }
    }

    /// The threads still waiting on a box, in the order they wake.
    fn mbx_waiters(&self, id: u32) -> Vec<u32> {
        let mbx = &self.synchronization.mbxs.boxes[&id];
        let mut waiters: Vec<_> = mbx
            .waiters
            .iter()
            .copied()
            .filter(|thread| {
                matches!(self.threads.get(thread).map(|t| t.effective_wait_state()),
                    Some(ThreadState::WaitingMbx { id: waiting, .. }) if *waiting == id)
            })
            .collect();
        if mbx.attributes & THREAD_PRIORITY != 0 {
            waiters.sort_by_key(|thread| self.threads[thread].priority);
        }
        waiters
    }

    /// A packet goes straight to the first receiver when the box is empty, or into the queue.
    fn mbx_send(&mut self, id: u32, packet: u32, memory: &mut Memory) -> Result<SyncCall, KernelError> {
        if memory.check_range(packet, 8).is_err() {
            return Ok(SyncCall::returned(u32::MAX));
        }
        if self.synchronization.mbxs.boxes[&id].count == 0
            && let Some(&thread) = self.mbx_waiters(id).first()
        {
            let ThreadState::WaitingMbx { pointer, .. } = *self.threads[&thread].effective_wait_state() else {
                unreachable!()
            };
            let mbx = self.synchronization.mbxs.boxes.get_mut(&id).unwrap();
            mbx.waiters.retain(|waiter| *waiter != thread);
            memory.write_u32(pointer, packet)?;
            self.sync_wake(thread, 0, memory)?;
            return Ok(SyncCall::scheduled());
        }
        let mbx = self.synchronization.mbxs.boxes.get_mut(&id).unwrap();
        Ok(SyncCall::returned(mbx.queue(packet, memory)?))
    }

    fn mbx_receive(&mut self, a: [u32; 6], memory: &mut Memory) -> Result<SyncCall, KernelError> {
        if !pointer(memory, a[1], false) || !pointer(memory, a[2], true) {
            return Ok(SyncCall::returned(ADDRESS));
        }
        let mbx = self.synchronization.mbxs.boxes.get_mut(&a[0]).unwrap();
        if mbx.count > 0 {
            return Ok(SyncCall::returned(mbx.take(a[1], memory)?));
        }
        let current = self.current;
        mbx.waiters.retain(|thread| *thread != current);
        if !self.can_block_wait(current) {
            return Ok(SyncCall::returned(CANNOT_WAIT));
        }
        if a[2] != 0 && memory.read_u32(a[2])? == 0 {
            return Ok(SyncCall::returned(TIMEOUT));
        }
        self.sync_set_timeout(a[2], memory)?;
        self.synchronization.mbxs.boxes.get_mut(&a[0]).unwrap().waiters.push_back(current);
        self.threads.get_mut(&current).unwrap().state = ThreadState::WaitingMbx {
            id: a[0],
            pointer: a[1],
        };
        Ok(SyncCall::scheduled())
    }

    /// Forgets a thread's wait on a box (its timeout, or the thread's end).
    pub(super) fn mbx_forget(&mut self, thread: u32) {
        for mbx in self.synchronization.mbxs.boxes.values_mut() {
            mbx.waiters.retain(|waiter| *waiter != thread);
        }
    }
}
