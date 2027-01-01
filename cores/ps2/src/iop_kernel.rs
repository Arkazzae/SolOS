//! Stateful native IOP thread, semaphore and event kernel for our Rust BIOS.
//! This component never executes an instruction, accesses guest memory, allocates
//! guest stacks or publishes SIF readiness. A VM checks out one actual `Iop`
//! context and returns it with its branch/load pipeline intact.
//!
//! ABI references, independently implemented:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/threadman/src/thbase.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/threadman/src/thcommon.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/threadman/src/thsemap.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/threadman/src/thevent.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/kernel/include/kerr.h>
//! Unlike the unconditional SDK Suspend/Resume stubs, our BIOS implements real
//! suspend transitions, including suspended waiters. This is an explicit native
//! BIOS policy, not a claim of captured retail Suspend/Resume behavior.

use crate::iop::Iop;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub type ThreadId = u32;
pub type SemaphoreId = u32;
pub type EventId = u32;
pub type MbxId = u32;
pub const KE_OK: i32 = 0;
pub const KE_ERROR: i32 = -1;
pub const KE_ILLEGAL_CONTEXT: i32 = -100;
pub const KE_NO_MEMORY: i32 = -400;
pub const KE_ILLEGAL_ATTR: i32 = -401;
pub const KE_ILLEGAL_ENTRY: i32 = -402;
pub const KE_ILLEGAL_PRIORITY: i32 = -403;
pub const KE_ILLEGAL_STACK_SIZE: i32 = -404;
pub const KE_ILLEGAL_MODE: i32 = -405;
pub const KE_ILLEGAL_THID: i32 = -406;
pub const KE_UNKNOWN_THID: i32 = -407;
pub const KE_UNKNOWN_SEMID: i32 = -408;
pub const KE_UNKNOWN_EVFID: i32 = -409;
pub const KE_UNKNOWN_MBXID: i32 = -410;
pub const KE_DORMANT: i32 = -413;
pub const KE_NOT_DORMANT: i32 = -414;
pub const KE_NOT_SUSPEND: i32 = -415;
pub const KE_NOT_WAIT: i32 = -416;
pub const KE_CAN_NOT_WAIT: i32 = -417;
pub const KE_RELEASE_WAIT: i32 = -418;
pub const KE_SEMA_ZERO: i32 = -419;
pub const KE_SEMA_OVF: i32 = -420;
pub const KE_EVF_COND: i32 = -421;
pub const KE_EVF_MULTI: i32 = -422;
pub const KE_EVF_ILPAT: i32 = -423;
pub const KE_MBOX_NOMSG: i32 = -424;
pub const KE_WAIT_DELETE: i32 = -425;
pub const KE_ILLEGAL_SIZE: i32 = -432;
pub const TH_ASM: u32 = 0x0100_0000;
pub const TH_C: u32 = 0x0200_0000;
pub const TH_UMODE: u32 = 8;
pub const TH_NO_FILLSTACK: u32 = 0x0010_0000;
pub const TH_CLEAR_STACK: u32 = 0x0020_0000;
pub const SA_THPRI: u32 = 1;
pub const SA_IHTHPRI: u32 = 0x100;
pub const EA_MULTI: u32 = 2;
/// Message box attributes: waiters by thread priority, messages by their priority byte.
pub const MBA_THPRI: u32 = 1;
pub const MBA_MSPRI: u32 = 4;
pub const WEF_OR: u32 = 1;
pub const WEF_CLEAR: u32 = 0x10;
pub const THS_RUN: u32 = 1;
pub const THS_READY: u32 = 2;
pub const THS_WAIT: u32 = 4;
pub const THS_SUSPEND: u32 = 8;
pub const THS_DORMANT: u32 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    Completed(i32),
    Blocked,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Completion {
    pub result: i32,
    /// Full pre-clear event value, to be marshalled by the VM before resuming.
    pub event_bits: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ThreadConfig {
    pub entry: u32,
    pub gp: u32,
    pub stack_base: u32,
    /// Actual caller-owned allocation, not an unrounded allocation request.
    pub stack_size: u32,
    pub priority: u32,
    pub attr: u32,
    pub option: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WaitReason {
    Sleep,
    Delay { deadline: u64 },
    Semaphore(SemaphoreId),
    Event { id: EventId, bits: u32, mode: u32 },
    Mbx(MbxId),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ThreadState {
    Dormant,
    Ready,
    Running,
    Waiting(WaitReason),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadStatus {
    pub id: ThreadId,
    pub config: ThreadConfig,
    pub priority: u32,
    pub state: ThreadState,
    pub suspended: bool,
    pub wakeup_count: u32,
    pub status_bits: u32,
    pub context_checked_out: bool,
}
/// The only context currently owned by the VM. Return it before dispatching
/// again, even if a kernel call has put its thread to sleep or made it dormant.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Dispatch {
    pub thread_id: ThreadId,
    pub context: Iop,
    /// A deferred wait completion, including event output, for VM marshalling.
    pub completion: Option<Completion>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemaphoreStatus {
    pub attr: u32,
    pub option: u32,
    pub initial: u32,
    pub max: u32,
    pub current: u32,
    pub waiters: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MbxStatus {
    pub attr: u32,
    pub option: u32,
    pub waiters: usize,
    pub messages: usize,
    /// The next message to be received, 0 when there is none.
    pub top: u32,
}
/// What `ReceiveMbx` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MbxReceive {
    Message(u32),
    /// No message: the calling thread waits for one.
    Blocked,
    Error(i32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventStatus {
    pub attr: u32,
    pub option: u32,
    pub initial: u32,
    pub current: u32,
    pub waiters: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    Reversed { current: u64, requested: u64 },
    Overflow,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Thread {
    config: ThreadConfig,
    priority: u32,
    state: ThreadState,
    suspended: bool,
    context: Option<Iop>,
    wakeup_count: u16,
    completion: Option<Completion>,
    pending_result: Option<i32>,
    wait_order: u64,
    yield_back: bool,
    delete_on_return: bool,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Semaphore {
    attr: u32,
    option: u32,
    initial: u32,
    max: u32,
    count: u32,
    waiters: VecDeque<ThreadId>,
}
/// A message box: the guest's own message structures stay in guest memory, the kernel orders their
/// addresses (and their priority bytes) and the threads waiting for one.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Mbx {
    attr: u32,
    option: u32,
    messages: VecDeque<(u32, u32)>,
    waiters: VecDeque<ThreadId>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Event {
    attr: u32,
    option: u32,
    initial: u32,
    bits: u32,
    waiters: VecDeque<ThreadId>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Kernel {
    threads: BTreeMap<ThreadId, Thread>,
    semaphores: BTreeMap<SemaphoreId, Semaphore>,
    events: BTreeMap<EventId, Event>,
    mbxs: BTreeMap<MbxId, Mbx>,
    #[serde(with = "serde_big_array::BigArray")]
    ready: [VecDeque<ThreadId>; 127],
    // One bit per nonempty priority queue. Delay ordering is deadline,
    // then FIFO even for several expirations in one advance.
    ready_mask: u128,
    delays: BTreeSet<(u64, u64, ThreadId)>,
    current: Option<ThreadId>,
    next_id: u32,
    ticks: u64,
    wait_order: u64,
    deleted: VecDeque<ThreadConfig>,
    pub(crate) needs_reap: bool,
    /// Deferred event-result addresses only need attention when a waiter
    /// leaves an event queue, even if its thread is still suspended.
    pub(crate) event_wait_changed: bool,
    switches: u32,
}
impl Default for Kernel {
    fn default() -> Self {
        Self::new()
    }
}
impl Kernel {
    pub fn new() -> Self {
        Self {
            threads: BTreeMap::new(),
            semaphores: BTreeMap::new(),
            events: BTreeMap::new(),
            mbxs: BTreeMap::new(),
            ready: std::array::from_fn(|_| VecDeque::new()),
            ready_mask: 0,
            delays: BTreeSet::new(),
            current: None,
            next_id: 1,
            ticks: 0,
            wait_order: 0,
            deleted: VecDeque::new(),
            needs_reap: false,
            event_wait_changed: false,
            switches: 0,
        }
    }
    fn id(&mut self) -> Result<u32, i32> {
        if self.next_id > i32::MAX as u32 {
            return Err(KE_NO_MEMORY);
        }
        let id = self.next_id;
        self.next_id += 1;
        Ok(id)
    }
    fn resolve(&self, id: ThreadId) -> Result<ThreadId, i32> {
        let id = if id == 0 {
            self.current.ok_or(KE_ILLEGAL_CONTEXT)?
        } else {
            id
        };
        self.threads
            .contains_key(&id)
            .then_some(id)
            .ok_or(KE_UNKNOWN_THID)
    }
    fn running(&self) -> Result<ThreadId, i32> {
        let id = self.current.ok_or(KE_ILLEGAL_CONTEXT)?;
        let t = &self.threads[&id];
        if t.state != ThreadState::Running || t.suspended {
            return Err(KE_CAN_NOT_WAIT);
        }
        Ok(id)
    }
    fn unqueue(&mut self, id: ThreadId) {
        // A priority change unqueues before it sets the new priority.
        let priority = self.threads[&id].priority as usize;
        self.ready[priority].retain(|&x| x != id);
        if self.ready[priority].is_empty() {
            self.ready_mask &= !(1 << priority);
        }
    }
    fn queue(&mut self, id: ThreadId, front: bool) {
        let t = &self.threads[&id];
        if t.state != ThreadState::Ready || t.suspended || t.context.is_none() {
            return;
        }
        let priority = t.priority as usize;
        debug_assert!(!self.ready[priority].contains(&id));
        self.ready_mask |= 1 << priority;
        if front {
            self.ready[priority].push_front(id);
        } else {
            self.ready[priority].push_back(id);
        }
    }
    fn detach_wait(&mut self, id: ThreadId) {
        match self.threads[&id].state {
            ThreadState::Waiting(WaitReason::Delay { deadline }) => {
                self.delays
                    .remove(&(deadline, self.threads[&id].wait_order, id));
            }
            ThreadState::Waiting(WaitReason::Semaphore(s)) => {
                if let Some(s) = self.semaphores.get_mut(&s) {
                    s.waiters.retain(|&x| x != id);
                }
            }
            ThreadState::Waiting(WaitReason::Event { id: e, .. }) => {
                self.event_wait_changed = true;
                if let Some(e) = self.events.get_mut(&e) {
                    e.waiters.retain(|&x| x != id);
                }
            }
            ThreadState::Waiting(WaitReason::Mbx(m)) => {
                if let Some(m) = self.mbxs.get_mut(&m) {
                    m.waiters.retain(|&x| x != id);
                }
            }
            _ => {}
        }
    }
    fn complete_wait(&mut self, id: ThreadId, result: i32, event_bits: Option<u32>) {
        self.detach_wait(id);
        let t = self.threads.get_mut(&id).unwrap();
        t.state = ThreadState::Ready;
        t.completion = Some(Completion { result, event_bits });
        if let Some(context) = &mut t.context {
            context.r[2] = result as u32;
        } else {
            t.pending_result = Some(result);
        }
        t.yield_back = true;
        self.queue(id, false);
    }
    fn block(&mut self, id: ThreadId, reason: WaitReason) -> Result<(), i32> {
        self.wait_order = self.wait_order.checked_add(1).ok_or(KE_NO_MEMORY)?;
        if let WaitReason::Delay { deadline } = reason {
            self.delays.insert((deadline, self.wait_order, id));
        }
        let t = self.threads.get_mut(&id).unwrap();
        t.state = ThreadState::Waiting(reason);
        t.wait_order = self.wait_order;
        t.completion = None;
        t.pending_result = None;
        Ok(())
    }
    pub fn current_thread(&self) -> Option<ThreadId> {
        self.current
    }
    pub fn now(&self) -> u64 {
        self.ticks
    }
    pub fn create_thread(&mut self, config: ThreadConfig) -> Result<ThreadId, i32> {
        if config.attr & !(TH_ASM | TH_C | TH_UMODE | TH_NO_FILLSTACK | TH_CLEAR_STACK) != 0 {
            return Err(KE_ILLEGAL_ATTR);
        }
        if config.priority > 126 {
            return Err(KE_ILLEGAL_PRIORITY);
        }
        if config.entry & 3 != 0 {
            return Err(KE_ILLEGAL_ENTRY);
        }
        if config.stack_size < 0x130
            || (config.stack_base | config.stack_size) & 15 != 0
            || config.stack_base.checked_add(config.stack_size).is_none()
        {
            return Err(KE_ILLEGAL_STACK_SIZE);
        }
        let id = self.id()?;
        self.threads.insert(
            id,
            Thread {
                config,
                priority: config.priority,
                state: ThreadState::Dormant,
                suspended: false,
                context: None,
                wakeup_count: 0,
                completion: None,
                pending_result: None,
                wait_order: 0,
                yield_back: false,
                delete_on_return: false,
            },
        );
        Ok(id)
    }
    pub fn start_thread(&mut self, id: ThreadId, arg: u32, return_pc: u32) -> Result<(), i32> {
        if id == 0 {
            return Err(KE_ILLEGAL_THID);
        }
        let id = self.resolve(id)?;
        if return_pc & 3 != 0 {
            return Err(KE_ILLEGAL_ENTRY);
        }
        let t = self.threads.get_mut(&id).unwrap();
        if t.state != ThreadState::Dormant || self.current == Some(id) {
            return Err(KE_NOT_DORMANT);
        }
        let mut c = Iop::new(t.config.entry);
        c.status = 0x401 | ((t.config.attr & TH_UMODE) >> 2);
        c.r[4] = arg;
        c.r[28] = t.config.gp;
        c.r[29] = t.config.stack_base + t.config.stack_size - 0x20;
        c.r[30] = c.r[29];
        c.r[31] = return_pc;
        t.context = Some(c);
        t.state = ThreadState::Ready;
        t.suspended = false;
        t.priority = t.config.priority;
        t.wakeup_count = 0;
        t.completion = None;
        t.pending_result = None;
        t.delete_on_return = false;
        t.yield_back = false;
        self.queue(id, false);
        Ok(())
    }
    /// How many times a thread has been given the processor.
    pub fn switch_count(&self) -> u32 {
        self.switches
    }
    /// Dispatch and return of the same context at the head of the same FIFO
    /// cancel each other for an ordinary instruction. Borrow that context
    /// in place when the VM guarantees no scheduler or BIOS call is needed.
    pub(crate) fn dispatch_in_place(
        &mut self,
        id: ThreadId,
        eligible: impl FnOnce(&Iop) -> bool,
    ) -> Option<&mut Iop> {
        let priority = self.ready_mask.trailing_zeros() as usize;
        if self.current.is_some() || self.ready.get(priority)?.front() != Some(&id) {
            return None;
        }
        let thread = self.threads.get_mut(&id)?;
        let cpu = thread.context.as_mut()?;
        if thread.completion.is_some() || !eligible(cpu) {
            return None;
        }
        debug_assert_eq!(thread.state, ThreadState::Ready);
        debug_assert!(
            !thread.suspended && !thread.delete_on_return && thread.pending_result.is_none()
        );
        thread.yield_back = false;
        self.switches = self.switches.wrapping_add(1);
        Some(cpu)
    }

    pub fn dispatch(&mut self) -> Option<Dispatch> {
        if self.current.is_some() || self.ready_mask == 0 {
            return None;
        }
        let priority = self.ready_mask.trailing_zeros() as usize;
        let id = self.ready[priority].pop_front().unwrap();
        if self.ready[priority].is_empty() {
            self.ready_mask &= !(1 << priority);
        }
        let t = self.threads.get_mut(&id).unwrap();
        debug_assert!(t.state == ThreadState::Ready && !t.suspended);
        t.state = ThreadState::Running;
        t.yield_back = false;
        self.current = Some(id);
        self.switches = self.switches.wrapping_add(1);
        Some(Dispatch {
            thread_id: id,
            context: t.context.take().unwrap(),
            completion: t.completion.take(),
        })
    }
    pub fn return_context(&mut self, dispatch: Dispatch) -> Result<(), i32> {
        let id = dispatch.thread_id;
        if self.current != Some(id) {
            return Err(KE_ILLEGAL_CONTEXT);
        }
        let t = self.threads.get_mut(&id).ok_or(KE_UNKNOWN_THID)?;
        if t.context.is_some() {
            return Err(KE_ILLEGAL_CONTEXT);
        }
        self.current = None;
        if t.delete_on_return {
            let config = t.config;
            self.threads.remove(&id);
            self.deleted.push_back(config);
            self.needs_reap = true;
            return Ok(());
        }
        let mut context = dispatch.context;
        if let Some(result) = t.pending_result.take() {
            context.r[2] = result as u32;
        }
        context.r[0] = 0;
        t.context = Some(context);
        if t.state == ThreadState::Running {
            t.state = ThreadState::Ready;
        }
        let front = !t.yield_back;
        self.queue(id, front);
        Ok(())
    }
    /// Explicit FIFO rotation of the current thread, without blocking it.
    pub fn yield_current(&mut self) -> Result<(), i32> {
        let id = self.running()?;
        self.threads.get_mut(&id).unwrap().yield_back = true;
        Ok(())
    }
    pub fn should_preempt(&self) -> bool {
        let Some(id) = self.current else {
            return false;
        };
        let t = &self.threads[&id];
        t.state != ThreadState::Running
            || t.suspended
            || t.yield_back
            || self.ready_mask.trailing_zeros() < t.priority
    }
    pub fn thread_status(&self, id: ThreadId) -> Result<ThreadStatus, i32> {
        let id = self.resolve(id)?;
        let t = &self.threads[&id];
        let status_bits = if t.state == ThreadState::Dormant {
            THS_DORMANT
        } else {
            let base = match t.state {
                ThreadState::Running => THS_RUN,
                ThreadState::Ready => {
                    if t.suspended {
                        0
                    } else {
                        THS_READY
                    }
                }
                ThreadState::Waiting(_) => THS_WAIT,
                ThreadState::Dormant => unreachable!(),
            };
            base | if t.suspended { THS_SUSPEND } else { 0 }
        };
        Ok(ThreadStatus {
            id,
            config: t.config,
            priority: t.priority,
            state: t.state,
            suspended: t.suspended,
            wakeup_count: u32::from(t.wakeup_count),
            status_bits,
            context_checked_out: self.current == Some(id),
        })
    }
    /// The state of thread ID (0 for the current one), without building a
    /// whole [`ThreadStatus`]: the machine asks this every EE clock.
    pub fn thread_state(&self, id: ThreadId) -> Option<ThreadState> {
        Some(self.threads[&self.resolve(id).ok()?].state)
    }
    /// Whether a thread that is not suspended is ready or running.
    pub fn has_runnable_thread(&self) -> bool {
        // A checked-out context isn't in a ready queue. It may have blocked
        // and been woken by an interrupt before being returned.
        self.ready_mask != 0
            || self.current.is_some_and(|id| {
                let t = &self.threads[&id];
                !t.suspended && matches!(t.state, ThreadState::Ready | ThreadState::Running)
            })
    }

    pub fn thread_ids(&self) -> impl Iterator<Item = ThreadId> + '_ {
        self.threads.keys().copied()
    }
    pub fn semaphore_ids(&self) -> impl Iterator<Item = SemaphoreId> + '_ {
        self.semaphores.keys().copied()
    }
    pub fn event_ids(&self) -> impl Iterator<Item = EventId> + '_ {
        self.events.keys().copied()
    }
    pub fn mbx_ids(&self) -> impl Iterator<Item = MbxId> + '_ {
        self.mbxs.keys().copied()
    }
    /// A thread's saved PC and return address, for diagnostics; None while
    /// its context is out for a step (the VM has it).
    pub fn thread_pc(&self, id: ThreadId) -> Option<(u32, u32)> {
        let context = self
            .threads
            .get(&self.resolve(id).ok()?)?
            .context
            .as_ref()?;
        Some((context.pc, context.r[31]))
    }
    /// Immediate event outputs can be collected by the currently executing VM.
    /// Deferred completions are also delivered in the next Dispatch.
    pub fn take_completion(&mut self, id: ThreadId) -> Result<Option<Completion>, i32> {
        let id = self.resolve(id)?;
        Ok(self.threads.get_mut(&id).unwrap().completion.take())
    }
    pub fn delete_thread(&mut self, id: ThreadId) -> Result<(), i32> {
        if id == 0 {
            return Err(KE_ILLEGAL_THID);
        }
        let id = self.resolve(id)?;
        if self.threads[&id].state != ThreadState::Dormant || self.current == Some(id) {
            return Err(KE_NOT_DORMANT);
        }
        let t = self.threads.remove(&id).unwrap();
        self.deleted.push_back(t.config);
        self.needs_reap = true;
        Ok(())
    }
    /// VM must stop executing this context; ExitThread itself never returns.
    pub fn exit_thread(&mut self, delete: bool) -> Result<(), i32> {
        let id = self.running()?;
        let t = self.threads.get_mut(&id).unwrap();
        t.state = ThreadState::Dormant;
        self.needs_reap = true;
        t.suspended = false;
        t.completion = None;
        t.pending_result = None;
        t.delete_on_return = delete;
        Ok(())
    }
    /// The allocator owner reclaims these actual stack ranges after deletion.
    pub fn take_deleted_thread(&mut self) -> Option<ThreadConfig> {
        self.deleted.pop_front()
    }
    pub fn terminate_thread(&mut self, id: ThreadId) -> Result<(), i32> {
        if id == 0 {
            return Err(KE_ILLEGAL_THID);
        }
        let id = self.resolve(id)?;
        if self.threads[&id].state == ThreadState::Dormant {
            return Err(KE_DORMANT);
        }
        self.unqueue(id);
        self.detach_wait(id);
        let t = self.threads.get_mut(&id).unwrap();
        t.state = ThreadState::Dormant;
        self.needs_reap = true;
        t.suspended = false;
        t.completion = None;
        t.pending_result = None;
        Ok(())
    }
    pub fn change_priority(&mut self, id: ThreadId, priority: u32) -> Result<(), i32> {
        let id = self.resolve(id)?;
        if self.threads[&id].state == ThreadState::Dormant {
            return Err(KE_DORMANT);
        }
        let p = if priority == 0 {
            let c = self.current.ok_or(KE_ILLEGAL_CONTEXT)?;
            self.threads[&c].priority
        } else {
            priority
        };
        if p > 126 {
            return Err(KE_ILLEGAL_PRIORITY);
        }
        self.unqueue(id);
        let t = self.threads.get_mut(&id).unwrap();
        t.priority = p;
        if self.current == Some(id) {
            t.yield_back = true;
        }
        if let ThreadState::Waiting(WaitReason::Semaphore(semaphore)) = t.state
            && let Some(semaphore) = self.semaphores.get_mut(&semaphore)
            && semaphore.attr & SA_THPRI != 0
        {
            // A priority change reinserts after existing equal-priority
            // waiters, rather than retaining an obsolete position.
            semaphore.waiters.retain(|&waiter| waiter != id);
            semaphore.waiters.push_back(id);
        }
        self.queue(id, false);
        Ok(())
    }
    pub fn rotate_ready_queue(&mut self, priority: u32) -> Result<(), i32> {
        let p = if priority == 0 {
            let id = self.current.ok_or(KE_ILLEGAL_CONTEXT)?;
            self.threads[&id].priority
        } else {
            priority
        };
        if p > 126 {
            return Err(KE_ILLEGAL_PRIORITY);
        }
        if let Some(id) = self.current
            && self.threads[&id].priority == p
            && self.threads[&id].state == ThreadState::Running
        {
            self.threads.get_mut(&id).unwrap().yield_back = true;
        } else if let Some(id) = self.ready[p as usize].pop_front() {
            self.ready[p as usize].push_back(id);
        }
        Ok(())
    }
    pub fn sleep_thread(&mut self) -> CallOutcome {
        let id = match self.running() {
            Ok(id) => id,
            Err(e) => return CallOutcome::Completed(e),
        };
        let t = self.threads.get_mut(&id).unwrap();
        if t.wakeup_count != 0 {
            t.wakeup_count -= 1;
            return CallOutcome::Completed(KE_OK);
        }
        match self.block(id, WaitReason::Sleep) {
            Ok(()) => CallOutcome::Blocked,
            Err(e) => CallOutcome::Completed(e),
        }
    }
    pub fn wakeup_thread(&mut self, id: ThreadId) -> Result<(), i32> {
        if id == 0 || self.current == Some(id) {
            return Err(KE_ILLEGAL_THID);
        }
        self.wakeup_thread_interrupt(id)
    }
    /// The VM must validate interrupt context for the guest iWakeupThread ABI.
    /// Unlike normal WakeupThread, an interrupt may target the current thread,
    /// including its pending sleep while the context is still checked out.
    pub fn wakeup_thread_interrupt(&mut self, id: ThreadId) -> Result<(), i32> {
        if id == 0 {
            return Err(KE_ILLEGAL_THID);
        }
        let id = self.resolve(id)?;
        let t = &self.threads[&id];
        if t.state == ThreadState::Dormant {
            return Err(KE_DORMANT);
        }
        if t.state == ThreadState::Waiting(WaitReason::Sleep) {
            self.complete_wait(id, KE_OK, None);
        } else {
            let t = self.threads.get_mut(&id).unwrap();
            t.wakeup_count = t.wakeup_count.wrapping_add(1);
        }
        Ok(())
    }
    pub fn cancel_wakeup(&mut self, id: ThreadId) -> Result<u32, i32> {
        let id = self.resolve(id)?;
        let t = self.threads.get_mut(&id).unwrap();
        Ok(u32::from(std::mem::take(&mut t.wakeup_count)))
    }
    pub fn suspend_thread(&mut self, id: ThreadId) -> Result<(), i32> {
        let id = self.resolve(id)?;
        let t = &self.threads[&id];
        if t.state == ThreadState::Dormant {
            return Err(KE_DORMANT);
        }
        if t.suspended {
            return Err(KE_ERROR);
        }
        self.unqueue(id);
        let t = self.threads.get_mut(&id).unwrap();
        t.suspended = true;
        if t.state == ThreadState::Running {
            t.state = ThreadState::Ready;
        }
        Ok(())
    }
    pub fn resume_thread(&mut self, id: ThreadId) -> Result<(), i32> {
        let id = self.resolve(id)?;
        let t = self.threads.get_mut(&id).unwrap();
        if t.state == ThreadState::Dormant {
            return Err(KE_DORMANT);
        }
        if !t.suspended {
            return Err(KE_NOT_SUSPEND);
        }
        t.suspended = false;
        self.queue(id, false);
        Ok(())
    }
    pub fn release_wait(&mut self, id: ThreadId) -> Result<(), i32> {
        if id == 0 {
            return Err(KE_ILLEGAL_THID);
        }
        let id = self.resolve(id)?;
        if !matches!(self.threads[&id].state, ThreadState::Waiting(_)) {
            return Err(KE_NOT_WAIT);
        }
        self.complete_wait(id, KE_RELEASE_WAIT, None);
        Ok(())
    }
    /// Ticks are supplied by the machine's emulated IOP clock. A zero delay is
    /// an explicit scheduling yield; microsecond conversion belongs to the VM.
    pub fn delay_ticks(&mut self, ticks: u64) -> CallOutcome {
        let id = match self.running() {
            Ok(id) => id,
            Err(e) => return CallOutcome::Completed(e),
        };
        if ticks == 0 {
            self.threads.get_mut(&id).unwrap().yield_back = true;
            return CallOutcome::Completed(KE_OK);
        }
        let Some(deadline) = self.ticks.checked_add(ticks) else {
            return CallOutcome::Completed(KE_ILLEGAL_SIZE);
        };
        match self.block(id, WaitReason::Delay { deadline }) {
            Ok(()) => CallOutcome::Blocked,
            Err(e) => CallOutcome::Completed(e),
        }
    }
    pub fn next_deadline(&self) -> Option<u64> {
        self.delays.first().map(|d| d.0)
    }
    pub fn advance_to(&mut self, ticks: u64) -> Result<(), ClockError> {
        if ticks < self.ticks {
            return Err(ClockError::Reversed {
                current: self.ticks,
                requested: ticks,
            });
        }
        self.ticks = ticks;
        while let Some(&(deadline, _, id)) = self.delays.first()
            && deadline <= ticks
        {
            self.complete_wait(id, KE_OK, None);
        }
        Ok(())
    }
    pub fn advance_ticks(&mut self, ticks: u64) -> Result<(), ClockError> {
        let ticks = self.ticks.checked_add(ticks).ok_or(ClockError::Overflow)?;
        self.advance_to(ticks)
    }
    pub fn create_semaphore(
        &mut self,
        attr: u32,
        option: u32,
        initial: u32,
        max: u32,
    ) -> Result<SemaphoreId, i32> {
        if attr & !(SA_THPRI | SA_IHTHPRI) != 0 {
            return Err(KE_ILLEGAL_ATTR);
        }
        if max == 0 || max > i32::MAX as u32 || initial > max {
            return Err(KE_ILLEGAL_SIZE);
        }
        let id = self.id()?;
        self.semaphores.insert(
            id,
            Semaphore {
                attr,
                option,
                initial,
                max,
                count: initial,
                waiters: VecDeque::new(),
            },
        );
        Ok(id)
    }
    pub fn semaphore_status(&self, id: SemaphoreId) -> Result<SemaphoreStatus, i32> {
        let s = self.semaphores.get(&id).ok_or(KE_UNKNOWN_SEMID)?;
        Ok(SemaphoreStatus {
            attr: s.attr,
            option: s.option,
            initial: s.initial,
            max: s.max,
            current: s.count,
            waiters: s.waiters.len(),
        })
    }
    pub fn delete_semaphore(&mut self, id: SemaphoreId) -> Result<(), i32> {
        let s = self.semaphores.remove(&id).ok_or(KE_UNKNOWN_SEMID)?;
        for id in s.waiters {
            self.complete_wait(id, KE_WAIT_DELETE, None);
        }
        Ok(())
    }
    pub fn poll_semaphore(&mut self, id: SemaphoreId) -> Result<(), i32> {
        let s = self.semaphores.get_mut(&id).ok_or(KE_UNKNOWN_SEMID)?;
        if s.count == 0 {
            return Err(KE_SEMA_ZERO);
        }
        s.count -= 1;
        Ok(())
    }
    pub fn wait_semaphore(&mut self, id: SemaphoreId) -> CallOutcome {
        if !self.semaphores.contains_key(&id) {
            return CallOutcome::Completed(KE_UNKNOWN_SEMID);
        }
        let thread = match self.running() {
            Ok(id) => id,
            Err(e) => return CallOutcome::Completed(e),
        };
        let s = self.semaphores.get_mut(&id).unwrap();
        if s.count != 0 {
            s.count -= 1;
            return CallOutcome::Completed(KE_OK);
        }
        if let Err(e) = self.block(thread, WaitReason::Semaphore(id)) {
            return CallOutcome::Completed(e);
        }
        self.semaphores
            .get_mut(&id)
            .unwrap()
            .waiters
            .push_back(thread);
        CallOutcome::Blocked
    }
    pub fn signal_semaphore(&mut self, id: SemaphoreId) -> Result<(), i32> {
        let s = self.semaphores.get(&id).ok_or(KE_UNKNOWN_SEMID)?;
        let index = if s.attr & SA_THPRI != 0 {
            s.waiters
                .iter()
                .enumerate()
                .min_by_key(|&(i, id)| (self.threads[id].priority, i))
                .map(|(i, _)| i)
        } else {
            (!s.waiters.is_empty()).then_some(0)
        };
        if let Some(index) = index {
            let thread = self
                .semaphores
                .get_mut(&id)
                .unwrap()
                .waiters
                .remove(index)
                .unwrap();
            self.complete_wait(thread, KE_OK, None);
        } else {
            let s = self.semaphores.get_mut(&id).unwrap();
            if s.count == s.max {
                return Err(KE_SEMA_OVF);
            }
            s.count += 1;
        }
        Ok(())
    }
    pub fn create_mbx(&mut self, attr: u32, option: u32) -> Result<MbxId, i32> {
        if attr & !(MBA_THPRI | MBA_MSPRI) != 0 {
            return Err(KE_ILLEGAL_ATTR);
        }
        let id = self.id()?;
        self.mbxs.insert(
            id,
            Mbx {
                attr,
                option,
                messages: VecDeque::new(),
                waiters: VecDeque::new(),
            },
        );
        Ok(id)
    }
    pub fn delete_mbx(&mut self, id: MbxId) -> Result<(), i32> {
        let m = self.mbxs.remove(&id).ok_or(KE_UNKNOWN_MBXID)?;
        for waiter in m.waiters {
            self.complete_wait(waiter, KE_WAIT_DELETE, None);
        }
        Ok(())
    }
    pub fn mbx_status(&self, id: MbxId) -> Result<MbxStatus, i32> {
        let m = self.mbxs.get(&id).ok_or(KE_UNKNOWN_MBXID)?;
        Ok(MbxStatus {
            attr: m.attr,
            option: m.option,
            waiters: m.waiters.len(),
            messages: m.messages.len(),
            top: m.messages.front().map_or(0, |&(message, _)| message),
        })
    }
    /// SendMbx and iSendMbx. A thread waiting for a message gets this one (the first waiter, or
    /// the one of best priority with MBA_THPRI) and is returned so the caller can store the
    /// message where that thread asked for it; otherwise the message is queued, by its priority
    /// byte `priority` with MBA_MSPRI (before the first message of a greater number), else last.
    pub fn send_mbx(
        &mut self,
        id: MbxId,
        message: u32,
        priority: u32,
    ) -> Result<Option<ThreadId>, i32> {
        let m = self.mbxs.get(&id).ok_or(KE_UNKNOWN_MBXID)?;
        let index = if m.attr & MBA_THPRI != 0 {
            m.waiters
                .iter()
                .enumerate()
                .min_by_key(|&(i, id)| (self.threads[id].priority, i))
                .map(|(i, _)| i)
        } else {
            (!m.waiters.is_empty()).then_some(0)
        };
        let m = self.mbxs.get_mut(&id).unwrap();
        if let Some(index) = index {
            let waiter = m.waiters.remove(index).unwrap();
            self.complete_wait(waiter, KE_OK, None);
            return Ok(Some(waiter));
        }
        let at = if m.attr & MBA_MSPRI != 0 {
            m.messages
                .iter()
                .position(|&(_, queued)| priority < queued)
                .unwrap_or(m.messages.len())
        } else {
            m.messages.len()
        };
        m.messages.insert(at, (message, priority));
        Ok(None)
    }
    pub fn receive_mbx(&mut self, id: MbxId) -> MbxReceive {
        let Some(m) = self.mbxs.get_mut(&id) else {
            return MbxReceive::Error(KE_UNKNOWN_MBXID);
        };
        if let Some((message, _)) = m.messages.pop_front() {
            return MbxReceive::Message(message);
        }
        let thread = match self.running() {
            Ok(id) => id,
            Err(e) => return MbxReceive::Error(e),
        };
        if let Err(e) = self.block(thread, WaitReason::Mbx(id)) {
            return MbxReceive::Error(e);
        }
        self.mbxs.get_mut(&id).unwrap().waiters.push_back(thread);
        MbxReceive::Blocked
    }
    pub fn poll_mbx(&mut self, id: MbxId) -> Result<u32, i32> {
        let m = self.mbxs.get_mut(&id).ok_or(KE_UNKNOWN_MBXID)?;
        m.messages
            .pop_front()
            .map(|(message, _)| message)
            .ok_or(KE_MBOX_NOMSG)
    }
    pub fn create_event(&mut self, attr: u32, option: u32, bits: u32) -> Result<EventId, i32> {
        if attr & !EA_MULTI != 0 {
            return Err(KE_ILLEGAL_ATTR);
        }
        let id = self.id()?;
        self.events.insert(
            id,
            Event {
                attr,
                option,
                initial: bits,
                bits,
                waiters: VecDeque::new(),
            },
        );
        Ok(id)
    }
    pub fn event_status(&self, id: EventId) -> Result<EventStatus, i32> {
        let e = self.events.get(&id).ok_or(KE_UNKNOWN_EVFID)?;
        Ok(EventStatus {
            attr: e.attr,
            option: e.option,
            initial: e.initial,
            current: e.bits,
            waiters: e.waiters.len(),
        })
    }
    pub fn delete_event(&mut self, id: EventId) -> Result<(), i32> {
        let e = self.events.remove(&id).ok_or(KE_UNKNOWN_EVFID)?;
        for id in e.waiters {
            self.complete_wait(id, KE_WAIT_DELETE, None);
        }
        Ok(())
    }
    pub fn clear_event(&mut self, id: EventId, mask: u32) -> Result<(), i32> {
        let e = self.events.get_mut(&id).ok_or(KE_UNKNOWN_EVFID)?;
        e.bits &= mask;
        Ok(())
    }
    fn event_args(&self, id: EventId, bits: u32, mode: u32) -> Result<(), i32> {
        if mode & !(WEF_OR | WEF_CLEAR) != 0 {
            return Err(KE_ILLEGAL_MODE);
        }
        if bits == 0 {
            return Err(KE_EVF_ILPAT);
        }
        let e = self.events.get(&id).ok_or(KE_UNKNOWN_EVFID)?;
        if e.attr & EA_MULTI == 0 && !e.waiters.is_empty() {
            return Err(KE_EVF_MULTI);
        }
        Ok(())
    }
    fn matches_event(current: u32, bits: u32, mode: u32) -> bool {
        if mode & WEF_OR != 0 {
            current & bits != 0
        } else {
            current & bits == bits
        }
    }
    pub fn poll_event(&mut self, id: EventId, bits: u32, mode: u32) -> Result<u32, i32> {
        self.event_args(id, bits, mode)?;
        let e = self.events.get_mut(&id).unwrap();
        if !Self::matches_event(e.bits, bits, mode) {
            return Err(KE_EVF_COND);
        }
        let result = e.bits;
        if mode & WEF_CLEAR != 0 {
            e.bits = 0;
        }
        Ok(result)
    }
    pub fn wait_event(&mut self, id: EventId, bits: u32, mode: u32) -> CallOutcome {
        if let Err(e) = self.event_args(id, bits, mode) {
            return CallOutcome::Completed(e);
        }
        let thread = match self.running() {
            Ok(id) => id,
            Err(e) => return CallOutcome::Completed(e),
        };
        if let Ok(value) = self.poll_event(id, bits, mode) {
            self.threads.get_mut(&thread).unwrap().completion = Some(Completion {
                result: KE_OK,
                event_bits: Some(value),
            });
            return CallOutcome::Completed(KE_OK);
        }
        if let Err(e) = self.block(thread, WaitReason::Event { id, bits, mode }) {
            return CallOutcome::Completed(e);
        }
        self.events.get_mut(&id).unwrap().waiters.push_back(thread);
        CallOutcome::Blocked
    }
    pub fn set_event(&mut self, id: EventId, bits: u32) -> Result<(), i32> {
        let e = self.events.get_mut(&id).ok_or(KE_UNKNOWN_EVFID)?;
        if bits == 0 {
            return Ok(());
        }
        e.bits |= bits;
        let waiters: Vec<_> = e.waiters.iter().copied().collect();
        for thread in waiters {
            let ThreadState::Waiting(WaitReason::Event { bits, mode, .. }) =
                self.threads[&thread].state
            else {
                unreachable!()
            };
            let e = self.events.get_mut(&id).unwrap();
            if e.bits == 0 {
                break;
            }
            if Self::matches_event(e.bits, bits, mode) {
                let value = e.bits;
                if mode & WEF_CLEAR != 0 {
                    e.bits = 0;
                }
                self.complete_wait(thread, KE_OK, Some(value));
            }
        }
        Ok(())
    }
}
