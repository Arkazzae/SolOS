//! PSP byte-stream message pipes, including unbuffered rendezvous.
//! NIDs: https://github.com/pspdev/pspsdk/blob/master/src/user/ThreadManForUser.S
//! Hardware vectors: https://github.com/hrydgard/pspautotests/tree/master/tests/threads/msgpipe
//! Edge-case cross-check: https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelMsgPipe.cpp

use super::synchronization::SyncCall;
use super::{Block, Kernel, KernelError, ThreadState, read_string};
use crate::{Cpu, Import, Memory};
use std::collections::{BTreeMap, VecDeque};

const UNKNOWN: u32 = 0x8002_019e;
const ADDRESS: u32 = 0x8002_00d3;
const NO_MEMORY: u32 = 0x8002_0190;
const SIZE: u32 = 0x8002_01bc;
const MODE: u32 = 0x8002_0195;
const TIMEOUT: u32 = 0x8002_01a8;
const FULL: u32 = 0x8002_01b3;
const EMPTY: u32 = 0x8002_01b4;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct MessagePipes {
    objects: BTreeMap<u32, Pipe>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Pipe {
    name: String,
    attributes: u32,
    capacity: u32,
    backing: Option<Block>,
    used: u32,
    needs_pump: bool,
    senders: VecDeque<Wait>,
    receivers: VecDeque<Wait>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Wait {
    thread: u32,
    address: u32,
    size: u32,
    done: u32,
    asap: bool,
    result: u32,
    timeout: u32,
    deadline: Option<u64>,
}

impl Wait {
    fn remaining(&self) -> u32 {
        self.size - self.done
    }
    fn satisfied(&self) -> bool {
        self.done == self.size || (self.asap && self.done != 0)
    }
    fn progress(&mut self, size: u32, memory: &mut Memory) -> Result<(), KernelError> {
        self.done += size;
        if self.result != 0 {
            memory.write_u32(self.result, self.done)?;
        }
        Ok(())
    }
}

fn returned(value: u32) -> SyncCall {
    SyncCall {
        value,
        reschedule: false,
    }
}
fn pointer(memory: &Memory, address: u32, optional: bool) -> bool {
    (optional && address == 0) || (address != 0 && memory.read_u32(address).is_ok())
}
fn status(
    memory: &mut Memory,
    address: u32,
    pipe: &Pipe,
    senders: u32,
    receivers: u32,
) -> Result<u32, KernelError> {
    if !pointer(memory, address, false) {
        return Ok(ADDRESS);
    }
    if memory.read_u32(address)? == 0 {
        return Ok(0);
    }
    if memory.check_range(address, 56).is_err() {
        return Ok(ADDRESS);
    }
    let mut bytes = [0; 56];
    bytes[..4].copy_from_slice(&56u32.to_le_bytes());
    let name = pipe.name.as_bytes();
    let length = name.len().min(31);
    bytes[4..4 + length].copy_from_slice(&name[..length]);
    for (index, value) in [
        pipe.attributes,
        pipe.capacity,
        pipe.capacity - pipe.used,
        senders,
        receivers,
    ]
    .into_iter()
    .enumerate()
    {
        bytes[36 + index * 4..40 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    memory.load(address, &bytes)?;
    Ok(0)
}

impl Kernel {
    pub(super) fn msgpipe_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0x7c0d_c2a0
                    | 0xf0b7_da1c
                    | 0x876d_bfad
                    | 0x7c41_f2c2
                    | 0x884c_9f90
                    | 0x7482_9b76
                    | 0xfbfa_697d
                    | 0xdf52_098f
                    | 0x349b_864d
                    | 0x33be_4024
            )
    }

    pub(super) fn msgpipe_invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        if import.nid == 0x7c0d_c2a0 {
            return self.msgpipe_create(a, memory);
        }
        if matches!(
            import.nid,
            0x876d_bfad | 0x7c41_f2c2 | 0x884c_9f90 | 0x7482_9b76 | 0xfbfa_697d | 0xdf52_098f
        ) {
            return self.msgpipe_transfer(a, import.nid, memory);
        }
        let Some(pipe) = self.msgpipes.objects.get(&a[0]) else {
            return Ok(returned(UNKNOWN));
        };
        match import.nid {
            0xf0b7_da1c | 0x349b_864d => {
                let cancel = import.nid == 0x349b_864d;
                if cancel && (!pointer(memory, a[1], true) || !pointer(memory, a[2], true)) {
                    return Ok(returned(ADDRESS));
                }
                let mut pipe = self.msgpipes.objects.remove(&a[0]).unwrap();
                self.msgpipe_prune(a[0], &mut pipe);
                if cancel {
                    if a[1] != 0 {
                        memory.write_u32(a[1], pipe.senders.len() as u32)?;
                    }
                    if a[2] != 0 {
                        memory.write_u32(a[2], pipe.receivers.len() as u32)?;
                    }
                }
                let mut woke = false;
                for waiter in pipe.senders.drain(..).chain(pipe.receivers.drain(..)) {
                    woke |= self.msgpipe_wake(
                        &waiter,
                        if cancel { 0x8002_01a9 } else { 0x8002_01b5 },
                        memory,
                    )?;
                }
                if cancel {
                    pipe.used = 0;
                    self.msgpipes.objects.insert(a[0], pipe);
                } else if let Some(backing) = pipe.backing {
                    self.allocator.release(backing);
                }
                Ok(SyncCall {
                    value: 0,
                    reschedule: woke,
                })
            }
            0x33be_4024 => {
                let senders = pipe
                    .senders
                    .iter()
                    .filter(|w| self.msgpipe_waiting(w.thread, a[0], true))
                    .count() as u32;
                let receivers = pipe
                    .receivers
                    .iter()
                    .filter(|w| self.msgpipe_waiting(w.thread, a[0], false))
                    .count() as u32;
                Ok(returned(status(memory, a[1], pipe, senders, receivers)?))
            }
            _ => Ok(returned(0x8002_0002)),
        }
    }

    fn msgpipe_create(&mut self, a: [u32; 6], memory: &Memory) -> Result<SyncCall, KernelError> {
        if self.interrupt_active() {
            return Ok(returned(0x8002_0064));
        }
        if a[0] == 0 {
            return Ok(returned(NO_MEMORY));
        }
        if !(1..=6).contains(&a[1]) {
            return Ok(returned(0x8002_00d2));
        }
        if a[1] == 5 {
            return Ok(returned(0x8002_0002));
        } // Separate volatile allocator not modeled.
        if a[1] != 2 && a[1] != 6 {
            return Ok(returned(0x8002_00d1));
        }
        if a[2] & !0x51ff != 0 {
            return Ok(returned(0x8002_0191));
        }
        if a[4] != 0 && !pointer(memory, a[4], false) {
            return Ok(returned(ADDRESS));
        }
        // Hardware ignores the contents (including size) of creation options.
        let Ok(name) = read_string(memory, a[0], 31) else {
            return Ok(returned(ADDRESS));
        };
        if self.msgpipes.objects.len() >= 4096
            || self.next_uid == 0
            || self.next_uid >= i32::MAX as u32
        {
            return Ok(returned(NO_MEMORY));
        }
        let backing = if a[3] == 0 {
            None
        } else {
            if a[3] > i32::MAX as u32 {
                return Ok(returned(NO_MEMORY));
            }
            let Some(block) = self.allocator.allocate(a[3], 256, a[2] & 0x4000 != 0, None) else {
                return Ok(returned(NO_MEMORY));
            };
            Some(block)
        };
        let id = self.uid();
        self.msgpipes.objects.insert(
            id,
            Pipe {
                name,
                attributes: a[2],
                capacity: a[3],
                backing,
                used: 0,
                needs_pump: false,
                senders: VecDeque::new(),
                receivers: VecDeque::new(),
            },
        );
        Ok(returned(id))
    }

    fn msgpipe_waiting(&self, thread: u32, id: u32, send: bool) -> bool {
        matches!(self.threads.get(&thread).map(|t| t.effective_wait_state()), Some(ThreadState::WaitingMsgPipe { id: waiting, send: direction }) if *waiting == id && *direction == send)
    }

    fn msgpipe_prune(&self, id: u32, pipe: &mut Pipe) {
        let before = pipe.senders.len() + pipe.receivers.len();
        pipe.senders
            .retain(|w| self.msgpipe_waiting(w.thread, id, true));
        pipe.receivers
            .retain(|w| self.msgpipe_waiting(w.thread, id, false));
        pipe.needs_pump |= before != pipe.senders.len() + pipe.receivers.len();
        if pipe.attributes & 0x100 != 0 {
            pipe.senders
                .make_contiguous()
                .sort_by_key(|w| self.threads[&w.thread].priority);
        }
        if pipe.attributes & 0x1000 != 0 {
            pipe.receivers
                .make_contiguous()
                .sort_by_key(|w| self.threads[&w.thread].priority);
        }
    }

    fn msgpipe_wake(
        &mut self,
        waiter: &Wait,
        value: u32,
        memory: &mut Memory,
    ) -> Result<bool, KernelError> {
        if waiter.timeout != 0 {
            let remaining = waiter
                .deadline
                .unwrap()
                .saturating_sub(self.clock_us)
                .min(u32::MAX as u64) as u32;
            memory.write_u32(waiter.timeout, remaining)?;
        }
        Ok(self.complete_wait(waiter.thread, value))
    }

    fn msgpipe_buffer_send(
        pipe: &mut Pipe,
        sender: &mut Wait,
        count: u32,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        let bytes = memory.read_copy(sender.address + sender.done, count as usize)?;
        memory.load(pipe.backing.unwrap().address + pipe.used, &bytes)?;
        pipe.used += count;
        sender.progress(count, memory)
    }

    fn msgpipe_buffer_receive(
        pipe: &mut Pipe,
        receiver: &mut Wait,
        count: u32,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        let base = pipe.backing.unwrap().address;
        let bytes = memory.read_copy(base, count as usize)?;
        let rest = if pipe.used == count {
            Vec::new()
        } else {
            memory.read_copy(base + count, (pipe.used - count) as usize)?
        };
        memory.load(receiver.address + receiver.done, &bytes)?;
        if !rest.is_empty() {
            memory.load(base, &rest)?;
        }
        pipe.used -= count;
        receiver.progress(count, memory)
    }

    fn msgpipe_pump(&mut self, pipe: &mut Pipe, memory: &mut Memory) -> Result<bool, KernelError> {
        let mut woke = false;
        loop {
            let mut progress = false;
            if pipe.used != 0
                && let Some(mut receiver) = pipe.receivers.pop_front()
            {
                let count = pipe.used.min(receiver.remaining());
                Self::msgpipe_buffer_receive(pipe, &mut receiver, count, memory)?;
                if receiver.satisfied() {
                    woke |= self.msgpipe_wake(&receiver, 0, memory)?;
                } else {
                    pipe.receivers.push_front(receiver);
                }
                progress |= count != 0;
            }
            if pipe.used != pipe.capacity
                && let Some(mut sender) = pipe.senders.pop_front()
            {
                let count = (pipe.capacity - pipe.used).min(sender.remaining());
                Self::msgpipe_buffer_send(pipe, &mut sender, count, memory)?;
                if sender.satisfied() {
                    woke |= self.msgpipe_wake(&sender, 0, memory)?;
                } else {
                    pipe.senders.push_front(sender);
                }
                progress |= count != 0;
            }
            if !progress {
                return Ok(woke);
            }
        }
    }

    fn msgpipe_transfer(
        &mut self,
        a: [u32; 6],
        nid: u32,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let send = matches!(nid, 0x876d_bfad | 0x7c41_f2c2 | 0x884c_9f90);
        let poll = matches!(nid, 0x884c_9f90 | 0xdf52_098f);
        let callbacks = matches!(nid, 0x7c41_f2c2 | 0xfbfa_697d);
        if a[2] > i32::MAX as u32
            || (a[2] != 0 && (a[1] == 0 || memory.check_range(a[1], 1).is_err()))
        {
            return Ok(returned(ADDRESS));
        }
        if a[3] > 1 {
            return Ok(returned(MODE));
        }
        if !poll && self.interrupt_active() {
            return Ok(returned(0x8002_0064));
        }
        if callbacks && !self.can_enable_wait_callbacks(self.current) {
            return Ok(returned(0x8002_0064));
        }
        if !poll && !self.interrupts_enabled {
            return Ok(returned(0x8002_01a7));
        }
        let Some(pipe) = self.msgpipes.objects.get(&a[0]) else {
            return Ok(returned(UNKNOWN));
        };
        if pipe.capacity != 0 && a[2] > pipe.capacity {
            return Ok(returned(SIZE));
        }
        if (a[2] != 0 && memory.check_range(a[1], a[2] as usize).is_err())
            || !pointer(memory, a[4], true)
            || (!poll && !pointer(memory, a[5], true))
        {
            return Ok(returned(ADDRESS));
        }
        let duration = if !poll && a[5] != 0 {
            Some(memory.read_u32(a[5])?)
        } else {
            None
        };
        let mut pipe = self.msgpipes.objects.remove(&a[0]).unwrap();
        self.msgpipe_prune(a[0], &mut pipe);
        let woke = if pipe.needs_pump && pipe.capacity != 0 {
            pipe.needs_pump = false;
            self.msgpipe_pump(&mut pipe, memory)?
        } else {
            false
        };
        let mut result =
            self.msgpipe_transfer_inner(&mut pipe, a, send, poll, callbacks, duration, memory);
        if let Ok(call) = &mut result {
            call.reschedule |= woke;
        }
        self.msgpipes.objects.insert(a[0], pipe);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn msgpipe_transfer_inner(
        &mut self,
        pipe: &mut Pipe,
        a: [u32; 6],
        send: bool,
        poll: bool,
        callbacks: bool,
        duration: Option<u32>,
        memory: &mut Memory,
    ) -> Result<SyncCall, KernelError> {
        let mut request = Wait {
            thread: self.current,
            address: a[1],
            size: a[2],
            done: 0,
            asap: a[3] == 1,
            result: 0,
            timeout: if poll { 0 } else { a[5] },
            deadline: duration.map(|v| self.clock_us.saturating_add(u64::from(v))),
        };
        let available: u64 = if pipe.capacity == 0 {
            let peers = if send { &pipe.receivers } else { &pipe.senders };
            peers.iter().map(|w| u64::from(w.remaining())).sum()
        } else if send {
            if pipe.senders.is_empty() {
                u64::from(pipe.capacity - pipe.used)
            } else {
                0
            }
        } else {
            u64::from(pipe.used)
                + pipe
                    .senders
                    .iter()
                    .map(|w| u64::from(w.remaining()))
                    .sum::<u64>()
        };
        let immediate = request.size == 0
            || if request.asap {
                available != 0
            } else {
                available >= u64::from(request.size)
            };
        if !poll && !immediate && !self.can_block_wait(self.current) {
            return Ok(returned(0x8002_01a7));
        }
        let mut woke = false;
        if pipe.capacity == 0 {
            let peers = if send {
                &mut pipe.receivers
            } else {
                &mut pipe.senders
            };
            while request.remaining() != 0
                && let Some(mut peer) = peers.pop_front()
            {
                let count = request.remaining().min(peer.remaining());
                let (source, target) = if send {
                    (request.address + request.done, peer.address + peer.done)
                } else {
                    (peer.address + peer.done, request.address + request.done)
                };
                let bytes = memory.read_copy(source, count as usize)?;
                memory.load(target, &bytes)?;
                request.done += count;
                peer.progress(count, memory)?;
                if peer.satisfied() {
                    woke |= self.msgpipe_wake(&peer, 0, memory)?;
                } else {
                    peers.push_front(peer);
                }
            }
        } else if send {
            let free = pipe.capacity - pipe.used;
            if pipe.senders.is_empty() && (free >= request.remaining() || request.asap) {
                let count = free.min(request.remaining());
                if count != 0 {
                    Self::msgpipe_buffer_send(pipe, &mut request, count, memory)?;
                    woke |= self.msgpipe_pump(pipe, memory)?;
                }
            }
        } else {
            while pipe.used != 0 && request.remaining() != 0 {
                let count = pipe.used.min(request.remaining());
                Self::msgpipe_buffer_receive(pipe, &mut request, count, memory)?;
                woke |= self.msgpipe_pump(pipe, memory)?;
            }
        }
        if request.satisfied() {
            if a[4] != 0 {
                memory.write_u32(a[4], request.done)?;
            }
            return Ok(SyncCall {
                value: 0,
                reschedule: woke,
            });
        }
        if poll {
            // Hardware vectors prove the zero-buffer ASAP failure writes zero;
            // FULL failure otherwise preserves the result word. Partial FULL
            // polling effects follow the reference interpreter's stream model.
            if pipe.capacity == 0 && request.asap && a[4] != 0 {
                memory.write_u32(a[4], request.done)?;
            }
            return Ok(SyncCall {
                value: if send { FULL } else { EMPTY },
                reschedule: woke,
            });
        }
        if a[4] != 0 {
            memory.write_u32(a[4], request.done)?;
        }
        if duration.is_some_and(|v| v <= 2) {
            memory.write_u32(a[5], 0)?;
            return Ok(SyncCall {
                value: TIMEOUT,
                reschedule: woke,
            });
        }
        request.result = a[4];
        if send {
            pipe.senders.push_back(request);
        } else {
            pipe.receivers.push_back(request);
        }
        self.threads.get_mut(&self.current).unwrap().state =
            ThreadState::WaitingMsgPipe { id: a[0], send };
        if callbacks {
            self.enable_wait_callbacks(self.current);
        }
        Ok(SyncCall {
            value: 0,
            reschedule: true,
        })
    }

    pub(super) fn msgpipe_next_deadline(&self) -> Option<u64> {
        self.msgpipes
            .objects
            .iter()
            .flat_map(|(&id, pipe)| {
                pipe.senders
                    .iter()
                    .map(move |w| (id, true, w))
                    .chain(pipe.receivers.iter().map(move |w| (id, false, w)))
            })
            .filter(|(id, send, w)| self.msgpipe_waiting(w.thread, *id, *send))
            .filter_map(|(_, _, w)| w.deadline)
            .min()
    }

    pub(super) fn msgpipe_poll_timeouts(
        &mut self,
        memory: &mut Memory,
    ) -> Result<bool, KernelError> {
        let ids: Vec<_> = self.msgpipes.objects.keys().copied().collect();
        let mut woke = false;
        for id in ids {
            let mut pipe = self.msgpipes.objects.remove(&id).unwrap();
            self.msgpipe_prune(id, &mut pipe);
            for queue in [&mut pipe.senders, &mut pipe.receivers] {
                let mut kept = VecDeque::new();
                for waiter in queue.drain(..) {
                    if waiter.deadline.is_some_and(|d| d <= self.clock_us) {
                        pipe.needs_pump = true;
                        woke |= self.msgpipe_wake(&waiter, TIMEOUT, memory)?;
                    } else {
                        kept.push_back(waiter);
                    }
                }
                *queue = kept;
            }
            if pipe.needs_pump && pipe.capacity != 0 {
                pipe.needs_pump = false;
                woke |= self.msgpipe_pump(&mut pipe, memory)?;
            }
            self.msgpipes.objects.insert(id, pipe);
        }
        Ok(woke)
    }

    pub(super) fn msgpipe_release_thread(&mut self, thread: u32) {
        for pipe in self.msgpipes.objects.values_mut() {
            let before = pipe.senders.len() + pipe.receivers.len();
            pipe.senders.retain(|w| w.thread != thread);
            pipe.receivers.retain(|w| w.thread != thread);
            pipe.needs_pump |= before != pipe.senders.len() + pipe.receivers.len();
        }
    }
}
