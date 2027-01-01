//! Guest callbacks suspend a logical wait without completing it. A signal or
//! timeout during the callback records the wait result separately from the
//! callback's live CPU, then delivers it when the saved caller resumes.
//!
//! ABI and context restrictions:
//! https://github.com/pspdev/pspsdk/blob/master/src/user/pspthreadman.h
//! https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelThread.cpp

use super::{CALLBACK_RETURN, Kernel, KernelError, ThreadState, read_string};
use crate::{Cpu, Import, Memory};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Callback {
    pub(super) owner: u32,
    pub(super) entry: u32,
    pub(super) argument: u32,
    pub(super) notifications: u32,
    pub(super) last_argument: u32,
    pub(super) gp: u32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct CallbackFrame {
    pub(super) thread: u32,
    /// Zero denotes the separate GE interrupt callback path.
    pub(super) callback: u32,
    pub(super) context: Cpu,
}

pub(crate) struct CallbackCall {
    pub value: u32,
    pub reschedule: bool,
    pub check_callbacks: bool,
}

fn waiting(state: &ThreadState) -> bool {
    !matches!(
        state,
        ThreadState::Dormant | ThreadState::Ready | ThreadState::Running | ThreadState::Exited
    )
}

impl Kernel {
    pub(crate) fn callback_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0xe81c_af8f | 0xedba_5844 | 0xc11b_a8c4 | 0x349d_6d6c
            )
    }

    pub(crate) fn callback_invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &Memory,
    ) -> Result<CallbackCall, KernelError> {
        let a = &cpu.r[4..10];
        let mut value = 0;
        let mut check_callbacks = false;
        match import.nid {
            0xe81c_af8f => {
                if read_string(memory, a[0], 32).is_err()
                    || a[1] & 3 != 0
                    || memory.check_range(a[1], 4).is_err()
                {
                    value = super::BAD_ADDRESS;
                } else {
                    let id = self.uid();
                    self.callbacks.insert(
                        id,
                        Callback {
                            owner: self.current,
                            entry: a[1],
                            argument: a[2],
                            notifications: 0,
                            last_argument: 0,
                            gp: cpu.r[28],
                        },
                    );
                    value = id;
                }
            }
            0xedba_5844 => {
                if self.callbacks.remove(&a[0]).is_none() {
                    value = super::UNKNOWN_UID;
                }
                if self.exit_callback == Some(a[0]) {
                    self.exit_callback = None;
                }
            }
            0xc11b_a8c4 => {
                if let Some(callback) = self.callbacks.get_mut(&a[0]) {
                    callback.notifications = callback.notifications.saturating_add(1);
                    callback.last_argument = a[1];
                } else {
                    value = super::UNKNOWN_UID;
                }
            }
            0x349d_6d6c => {
                if self
                    .callback_frames
                    .iter()
                    .any(|f| f.thread == self.current)
                {
                    // CheckCallback from callback/interrupt context is illegal.
                    value = 0x8002_0064;
                } else {
                    check_callbacks = self.pending_callback(self.current).is_some();
                    value = u32::from(check_callbacks);
                }
            }
            _ => unreachable!(),
        }
        Ok(CallbackCall {
            value,
            reschedule: self.callbacks_prepare_ready(),
            check_callbacks,
        })
    }

    fn pending_callback(&self, owner: u32) -> Option<u32> {
        self.callbacks.iter().find_map(|(&id, callback)| {
            (callback.owner == owner
                && callback.notifications != 0
                && !self
                    .callback_frames
                    .iter()
                    .any(|frame| frame.callback == id))
            .then_some(id)
        })
    }

    /// Blocking inside a callback needs separate nested wait contexts. Reject
    /// it explicitly until that stack exists; immediate acquisitions still work.
    pub(crate) fn can_block_wait(&self, id: u32) -> bool {
        self.dispatch_enabled
            && self.interrupts_enabled
            && !self.interrupt_active()
            && self
                .threads
                .get(&id)
                .is_some_and(|thread| thread.callback_wait.is_none())
            && !self.callback_frames.iter().any(|f| f.thread == id)
    }

    pub(crate) fn can_enable_wait_callbacks(&self, id: u32) -> bool {
        self.can_block_wait(id) && !self.callback_frames.iter().any(|f| f.thread == id)
    }

    pub(crate) fn enable_wait_callbacks(&mut self, id: u32) {
        if let Some(thread) = self.threads.get_mut(&id) {
            thread.callbacks_enabled = true;
        }
    }

    /// Does not overwrite a running callback's v0 or lose a completion when
    /// the scheduler saves the current CPU after polling timeouts.
    pub(crate) fn complete_wait(&mut self, id: u32, value: u32) -> bool {
        let Some(thread) = self.threads.get_mut(&id) else {
            return false;
        };
        if !waiting(thread.effective_wait_state()) {
            return false;
        }
        if let Some(state) = &mut thread.callback_wait {
            *state = ThreadState::Ready;
        } else {
            thread.state = ThreadState::Ready;
            thread.cpu.r[2] = value;
        }
        thread.wait_result = Some(value);
        thread.callbacks_enabled = false;
        self.reschedule_pending = true;
        true
    }

    pub(crate) fn resume_wait_result(&mut self, cpu: &mut Cpu) {
        if let Some(thread) = self.threads.get_mut(&self.current)
            && thread.callback_wait.is_none()
            && let Some(result) = thread.wait_result.take()
        {
            cpu.r[2] = result;
            thread.cpu.r[2] = result;
        }
    }

    /// Promote callback-enabled waiters into the ordinary ready queue. Their
    /// logical object wait remains visible to signals, deletion and timeouts.
    pub(crate) fn callbacks_prepare_ready(&mut self) -> bool {
        // Nothing below can change a thread unless a callback has a notification (then `pending` can be
        // true) or a thread is parked in a callback wait (then it may be released): this runs every 256
        // instructions, and nearly always has neither.
        if self.callbacks.values().all(|callback| callback.notifications == 0)
            && self.threads.values().all(|thread| thread.callback_wait.is_none())
        {
            return false;
        }
        let ids: Vec<_> = self.threads.keys().copied().collect();
        let mut changed = false;
        for id in ids {
            if self.callback_frames.iter().any(|f| f.thread == id)
                || self
                    .interrupts
                    .frame
                    .as_ref()
                    .is_some_and(|f| f.thread == id)
            {
                continue;
            }
            let pending = self.pending_callback(id).is_some();
            let mutex_ready = self.mutex_callback_wait_ready(id);
            let thread = self.threads.get_mut(&id).unwrap();
            if thread.callback_wait.is_some() && !pending {
                if mutex_ready {
                    // Its last pending callback may have been deleted before
                    // dispatch. Let the owner finish the lock instead of
                    // parking forever on an already available mutex.
                    if !matches!(thread.state, ThreadState::Ready | ThreadState::Running) {
                        thread.state = ThreadState::Ready;
                        changed = true;
                    }
                } else {
                    let state = thread.callback_wait.take().unwrap();
                    if thread.state != ThreadState::Exited {
                        thread.state = state;
                        changed = true;
                    }
                }
            } else if pending && thread.callbacks_enabled && waiting(&thread.state) {
                thread.callback_wait = Some(thread.state.clone());
                thread.state = ThreadState::Ready;
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn dispatch_wait_callback(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        if self
            .threads
            .get(&self.current)
            .is_some_and(|t| t.callback_wait.is_some())
            && !self
                .callback_frames
                .iter()
                .any(|f| f.thread == self.current)
        {
            if self.start_callback(cpu) {
                return Ok(());
            }
            self.mutex_resume_callback_wait(memory)?;
            let thread = self.threads.get_mut(&self.current).unwrap();
            if thread.callback_wait == Some(ThreadState::Ready) {
                thread.callback_wait = None;
                thread.state = ThreadState::Running;
                self.resume_wait_result(cpu);
            }
        }
        Ok(())
    }

    pub(crate) fn start_callback(&mut self, cpu: &mut Cpu) -> bool {
        if !self.interrupts_enabled
            || self.interrupt_active()
            || self
                .callback_frames
                .iter()
                .any(|f| f.thread == self.current)
        {
            return false;
        }
        let Some(id) = self.pending_callback(self.current) else {
            return false;
        };
        let callback = self.callbacks.get_mut(&id).unwrap();
        cpu.clear_reservation();
        self.callback_frames.push(CallbackFrame {
            thread: self.current,
            callback: id,
            context: cpu.clone(),
        });
        cpu.r[4] = callback.notifications;
        cpu.r[5] = callback.last_argument;
        cpu.r[6] = callback.argument;
        cpu.r[25] = callback.entry;
        cpu.r[28] = self
            .modules
            .as_ref()
            .and_then(|modules| modules.lookup(callback.entry))
            .and_then(|module| module.executable.gp)
            .unwrap_or(callback.gp);
        cpu.r[31] = CALLBACK_RETURN;
        cpu.jump(callback.entry);
        callback.notifications = 0;
        true
    }

    pub fn handle_callback_return(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        let index = self
            .callback_frames
            .iter()
            .rposition(|frame| frame.thread == self.current)
            .ok_or(KernelError::State("callback returned without a caller"))?;
        let frame = self.callback_frames.remove(index);
        if frame.callback != 0 && cpu.r[2] != 0 {
            self.callbacks.remove(&frame.callback);
            if self.exit_callback == Some(frame.callback) {
                self.exit_callback = None;
            }
        }
        *cpu = frame.context;
        cpu.clear_reservation();
        if frame.callback == 0 {
            self.finish_ge_callback(self.current, memory)?;
            if self
                .callback_frames
                .iter()
                .any(|f| f.thread == self.current)
            {
                return Ok(());
            }
        }
        let check_callbacks = frame.callback != 0
            || self
                .threads
                .get(&self.current)
                .is_some_and(|thread| thread.callback_wait.is_some() && thread.callbacks_enabled);
        if check_callbacks && self.start_callback(cpu) {
            return Ok(());
        }
        self.mutex_resume_callback_wait(memory)?;
        let thread = self.threads.get_mut(&self.current).unwrap();
        if let Some(state) = thread.callback_wait.take() {
            if state == ThreadState::Ready {
                thread.state = ThreadState::Running;
                self.resume_wait_result(cpu);
            } else {
                thread.state = state;
                self.schedule(cpu, memory)?;
            }
        }
        Ok(())
    }
}
