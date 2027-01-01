//! Thread termination, dispatch suspension and measured stack high-water marks.
//!
//! NIDs/ABI: PSP SDK ThreadManForUser.S and pspthreadman.h. Hardware vectors:
//! https://github.com/hrydgard/pspautotests/tree/master/tests/threads/threads
//! (terminate, threadend, stackfree) and threads/scheduling/{dispatch,dispatchwake}.
//! uOFW's corresponding thread-control bodies remain TODO, so they are not
//! used as behavioral evidence. Stack scanning follows the observed 0xff
//! high-water behavior, without pretending to execute firmware's own frames.

use super::{Kernel, KernelError, ThreadState};
use crate::{Cpu, Import, Memory};

const TERMINATED: u32 = 0x8002_01ac;
const CONTEXT: u32 = 0x8002_0064;
const CANNOT_WAIT: u32 = 0x8002_01a7;
const ILLEGAL_THREAD: u32 = 0x8002_0197;
const UNKNOWN_THREAD: u32 = 0x8002_0198;
const NOT_WAIT: u32 = 0x8002_01a6;
const DORMANT: u32 = 0x8002_01a2;
const SUSPENDED: u32 = 0x8002_01a3;
const NOT_SUSPENDED: u32 = 0x8002_01a5;
const RELEASE_WAIT: u32 = 0x8002_01aa;

pub(crate) struct ThreadControlCall {
    pub value: u32,
    pub reschedule: bool,
}
impl ThreadControlCall {
    fn returned(value: u32) -> Self {
        Self {
            value,
            reschedule: false,
        }
    }
}

impl Kernel {
    pub(crate) fn start_guest_thread(
        &mut self,
        id: u32,
        length: u32,
        arguments: u32,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        if id == 0 {
            return Ok(ILLEGAL_THREAD);
        }
        let Some(thread) = self.threads.get(&id) else {
            return Ok(UNKNOWN_THREAD);
        };
        if !matches!(thread.state, ThreadState::Dormant | ThreadState::Exited) {
            return Ok(0x8002_01a4);
        }
        // Below the stack's top: the 256-byte thread area, the arguments (16-byte aligned) and 64 bytes the
        // PSP's kernel takes (PPSSPP's sceKernelThread, from pspautotests). Soulcalibur: Broken Destiny gives
        // its movie's stop thread a 512-byte stack and one word of arguments.
        let room = u64::from(length).div_ceil(16) * 16 + 256 + 64;
        if room > u64::from(thread.stack.size) {
            return Ok(0x8002_0190);
        }
        // Capture before refilling: a restart may use arguments in its old stack.
        let data = memory
            .read_copy(arguments, length as usize)
            .or_else(|error| {
                if length == 0 {
                    Ok(Vec::new())
                } else {
                    Err(error)
                }
            })?;
        let caller_priority = self.threads[&self.current].priority;
        let thread = self.threads.get_mut(&id).unwrap();
        if thread.attributes & 0x0010_0000 == 0 {
            memory.fill(thread.stack.address, thread.stack.size as usize, 0xff)?;
        }
        let mut context = Cpu::new(thread.entry);
        context.r[28] = thread.initial_gp;
        context.r[31] = super::THREAD_RETURN;
        super::initialize_thread_area(memory, &mut context, thread.stack, id)?;
        let argument = (thread.stack.address + thread.stack.size - 256 - length) & !15;
        memory.load(argument, &data)?;
        context.r[4] = length;
        context.r[5] = if length == 0 { 0 } else { argument };
        context.r[29] = argument - 64;
        thread.cpu = context;
        // A stopped thread only resets a priority better than its caller's.
        // Equal/worse priorities survive an ordinary exit and restart.
        // https://github.com/hrydgard/pspautotests/blob/master/tests/threads/threads/change.expected
        if thread.priority < caller_priority {
            thread.priority = thread.initial_priority;
        }
        thread.exit_status = 0x8002_01a4;
        thread.wakeup_count = 0;
        thread.state = ThreadState::Ready;
        if self.threads[&id].priority >= self.threads[&self.current].priority {
            // PSP StartThread on a worse/equal thread resumes dispatch; a
            // pre-created better thread stays deferred while it is suspended.
            self.dispatch_enabled = true;
        }
        Ok(0)
    }

    pub(crate) fn thread_control_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0x6164_03ba
                    | 0x383f_7bcc
                    | 0x3ad5_8b8c
                    | 0x27e2_2ec2
                    | 0x5208_9ca1
                    | 0xfccf_ad26
                    | 0x2c34_e053
                    | 0x9944_f31f
                    | 0x7515_6e8f
            )
    }

    pub fn dispatch_enabled(&self) -> bool {
        self.dispatch_enabled
    }

    pub(crate) fn thread_dispatch_allowed(&self) -> bool {
        self.dispatch_enabled && self.interrupts_enabled && !self.interrupt_active()
    }

    /// These blocking syscalls reject suspended dispatch even if an immediate
    /// acquisition would otherwise succeed. Poll/try variants remain usable.
    pub(crate) fn dispatch_forbids(&self, import: &Import, cpu: &Cpu) -> bool {
        match import.library.as_str() {
            "ThreadManForUser" => match import.nid {
                // WaitThreadEnd validates its self/zero UID before dispatch.
                0x278c_0df5 | 0x840e_8133 => cpu.r[4] != 0 && cpu.r[4] != self.current,
                0xaa73_c935 | 0x809c_e29b => self.compiled_sdk >= 0x0308_0000,
                nid => matches!(
                    nid,
                    0x9ace_131e
                        | 0x8282_6f70
                        | 0xcead_eb47
                        | 0x68da_9e36
                        | 0x4e3a_1105
                        | 0x6d21_2bac
                        | 0x402f_cf22
                        | 0x328c_546a
                        | 0xd979_e9bf
                        | 0xe728_2cb6
                        | 0xbed2_7435
                        | 0xec0a_693f
                        | 0xb011_b11f
                        | 0x5bf4_dd27
                        | 0x876d_bfad
                        | 0x7c41_f2c2
                        | 0x7482_9b76
                        | 0xfbfa_697d
                ),
            },
            "sceDisplay" => matches!(import.nid, 0x40f1_469c | 0x77ed_8b3a),
            "Kernel_Library" => matches!(import.nid, 0xbea4_6419 | 0x1fc6_4e09),
            _ => false,
        }
    }

    pub(crate) fn thread_control_invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
    ) -> Result<ThreadControlCall, KernelError> {
        let id = cpu.r[4];
        match import.nid {
            0xfccf_ad26 => {
                // SDK ThreadManForUser.S: sceKernelCancelWakeupThread.
                // The existing wakeup credits are discarded, not the wait itself.
                // UID 0 aliases the current thread; there is no context switch.
                // https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelThread.cpp
                let target = if id == 0 { self.current } else { id };
                let Some(thread) = self.threads.get_mut(&target) else {
                    return Ok(ThreadControlCall::returned(UNKNOWN_THREAD));
                };
                Ok(ThreadControlCall::returned(std::mem::take(
                    &mut thread.wakeup_count,
                )))
            }
            0x3ad5_8b8c | 0x27e2_2ec2 => {
                if self.interrupt_active() {
                    return Ok(ThreadControlCall::returned(CONTEXT));
                }
                if !self.interrupts_enabled {
                    return Ok(ThreadControlCall::returned(0x8002_0066));
                }
                if import.nid == 0x3ad5_8b8c {
                    let previous = u32::from(self.dispatch_enabled);
                    self.dispatch_enabled = false;
                    Ok(ThreadControlCall::returned(previous))
                } else {
                    self.dispatch_enabled = id != 0;
                    Ok(ThreadControlCall {
                        value: 0,
                        reschedule: self.dispatch_enabled,
                    })
                }
            }
            0x5208_9ca1 => {
                let id = if id == 0 { self.current } else { id };
                let Some(thread) = self.threads.get(&id) else {
                    return Ok(ThreadControlCall::returned(UNKNOWN_THREAD));
                };
                let start = thread.stack.address + 16;
                let size = thread.stack.size.saturating_sub(16) as usize;
                let mut free = 0;
                // Kernel-owned stack reservations are bounded mapped RAM.
                // Read in chunks without allocating a stack-sized host buffer.
                let mut chunk = [0; 256];
                while free < size {
                    let length = chunk.len().min(size - free);
                    memory.read_into(start + free as u32, &mut chunk[..length])?;
                    let unused = chunk[..length]
                        .iter()
                        .take_while(|&&byte| byte == 0xff)
                        .count();
                    free += unused;
                    if unused != length {
                        break;
                    }
                }
                Ok(ThreadControlCall::returned((free as u32) & !3))
            }
            0x2c34_e053 => {
                // sceKernelReleaseWaitThread: another thread's wait (on an object, a sleep, a delay)
                // ends with RELEASE_WAIT, as PPSSPP's sceKernelReleaseWaitThread has it.
                if id == 0 || id == self.current {
                    return Ok(ThreadControlCall::returned(ILLEGAL_THREAD));
                }
                let Some(thread) = self.threads.get(&id) else {
                    return Ok(ThreadControlCall::returned(UNKNOWN_THREAD));
                };
                if matches!(
                    thread.effective_wait_state(),
                    ThreadState::Dormant | ThreadState::Ready | ThreadState::Running | ThreadState::Exited
                ) {
                    return Ok(ThreadControlCall::returned(NOT_WAIT));
                }
                self.sync_forget_thread_wait(id, memory)?;
                self.devices.cancel_thread_waits(id);
                self.audio.cancel_thread(id);
                self.mpeg.cancel_thread(id);
                self.msgpipe_release_thread(id);
                self.complete_wait(id, RELEASE_WAIT);
                Ok(ThreadControlCall { value: 0, reschedule: true })
            }
            // sceKernelSuspendThread and sceKernelResumeThread: a suspended thread keeps its state (a
            // wait goes on, and can end) but does not run until resumed (PPSSPP's sceKernelThread).
            0x9944_f31f | 0x7515_6e8f => {
                if id == 0 || id == self.current {
                    return Ok(ThreadControlCall::returned(ILLEGAL_THREAD));
                }
                let Some(thread) = self.threads.get_mut(&id) else {
                    return Ok(ThreadControlCall::returned(UNKNOWN_THREAD));
                };
                if import.nid == 0x9944_f31f {
                    if matches!(thread.state, ThreadState::Dormant | ThreadState::Exited) {
                        return Ok(ThreadControlCall::returned(DORMANT));
                    }
                    if thread.suspended {
                        return Ok(ThreadControlCall::returned(SUSPENDED));
                    }
                    thread.suspended = true;
                    return Ok(ThreadControlCall::returned(0));
                }
                if !thread.suspended {
                    return Ok(ThreadControlCall::returned(NOT_SUSPENDED));
                }
                thread.suspended = false;
                Ok(ThreadControlCall { value: 0, reschedule: true })
            }
            0x6164_03ba | 0x383f_7bcc => {
                let delete = import.nid == 0x383f_7bcc;
                // PSP's modern TerminateThread context/dispatch checks precede
                // UID validation. TerminateDeleteThread checks self first.
                if !delete && self.compiled_sdk >= 0x0308_0000 {
                    if self.interrupt_active() {
                        return Ok(ThreadControlCall::returned(CONTEXT));
                    }
                    if !self.thread_dispatch_allowed() {
                        return Ok(ThreadControlCall::returned(CANNOT_WAIT));
                    }
                }
                if id == 0 || id == self.current {
                    return Ok(ThreadControlCall::returned(ILLEGAL_THREAD));
                }
                if delete && self.compiled_sdk >= 0x0308_0000 && !self.thread_dispatch_allowed() {
                    return Ok(ThreadControlCall::returned(CANNOT_WAIT));
                }
                let Some(thread) = self.threads.get(&id) else {
                    return Ok(ThreadControlCall::returned(UNKNOWN_THREAD));
                };
                if !delete && matches!(thread.state, ThreadState::Dormant | ThreadState::Exited) {
                    return Ok(ThreadControlCall::returned(0x8002_01a2));
                }
                self.finish_thread(id, TERMINATED, delete, memory)?;
                if let Some(thread) = self.threads.get_mut(&id) {
                    thread.priority = thread.initial_priority;
                }
                Ok(ThreadControlCall {
                    value: 0,
                    reschedule: true,
                })
            }
            _ => unreachable!(),
        }
    }

    /// Stop any target without borrowing/replacing the caller's live CPU.
    /// Registered callbacks survive a retained dormant thread; active frames,
    /// waits and timed work never survive a stop. Deletion retires its UIDs.
    pub(crate) fn finish_thread(
        &mut self,
        id: u32,
        status: u32,
        delete: bool,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        self.sync_forget_thread_wait(id, memory)?;
        let thread = self.threads.get_mut(&id).unwrap();
        let module_entry = thread.module_start.is_some();
        let delete = delete || module_entry;
        thread.exit_status = status;
        thread.state = ThreadState::Exited;
        thread.suspended = false;
        thread.callback_wait = None;
        thread.callbacks_enabled = false;
        thread.wait_result = None;
        self.ready_sequences.remove(&id);
        self.devices.cancel_thread_waits(id);
        self.audio.cancel_thread(id);
        self.mpeg.cancel_thread(id);
        self.mpeg_frames.remove(&id);
        self.msgpipe_release_thread(id);
        self.sync_release_thread_locks(id, memory)?;
        self.module_thread_finished(memory, id, status)?;
        self.function_frames.remove(&id);
        self.callback_frames.retain(|frame| frame.thread != id);
        if delete {
            self.callbacks.retain(|_, callback| callback.owner != id);
            if self
                .exit_callback
                .is_some_and(|callback| !self.callbacks.contains_key(&callback))
            {
                self.exit_callback = None;
            }
        }
        while self
            .ge_callback_actions
            .get(&id)
            .is_some_and(|actions| !actions.is_empty())
        {
            self.finish_ge_callback(id, memory)?;
        }
        self.ge_callback_actions.remove(&id);
        let waiting: Vec<_> = self
            .threads
            .values()
            .filter(|thread| *thread.effective_wait_state() == ThreadState::WaitingThread(id))
            .map(|thread| thread.id)
            .collect();
        for waiting in waiting {
            self.sync_wake(waiting, status, memory)?;
        }
        if delete {
            let thread = self.threads.remove(&id).unwrap();
            if thread.attributes & 0x0020_0000 != 0 {
                memory.fill(thread.stack.address, thread.stack.size as usize, 0)?;
            }
            self.allocator.release(thread.stack);
        }
        Ok(())
    }
}
