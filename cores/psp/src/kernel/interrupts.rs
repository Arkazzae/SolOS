//! Functional user subinterrupt delivery on the deterministic display clock.
//! Slot access/ABI cross-checks: PSPSDK pspintrman.h, uOFW interruptman.c,
//! and PSP hardware results in pspautotests/tests/intr.
//!
//! Vblank events generated while masked are skipped. Pending events coalesce
//! per slot; entry/exit latency and raw INTC latching are not cycle accurate.

use super::alarms::PendingAlarm;
use super::{Block, Kernel, KernelError, ThreadState, timers::PendingTimerHandler};
use crate::{Cpu, Import, Memory};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const CODE: u32 = 0x8002_0065;
const FOUND: u32 = 0x8002_0067;
const NOT_FOUND: u32 = 0x8002_0068;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Slot {
    entry: u32,
    argument: u32,
    gp: u32,
    enabled: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub(super) enum Source {
    Sub { interrupt: u32, sub: u32 },
    Timer { id: u32, generation: u64 },
    Alarm { id: u32, generation: u64 },
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Frame {
    pub(super) thread: u32,
    pub(super) context: Cpu,
    pub(super) source: Source,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Interrupts {
    slots: BTreeMap<(u32, u32), Slot>,
    pending: BTreeSet<(u32, u32)>,
    next_vblank: u64,
    pub(super) timers: VecDeque<PendingTimerHandler>,
    pub(super) alarms: VecDeque<PendingAlarm>,
    pub(super) frame: Option<Frame>,
    stack: Block,
}

impl Interrupts {
    pub(super) fn new(stack: Block) -> Self {
        Self {
            slots: BTreeMap::new(),
            pending: BTreeSet::new(),
            next_vblank: crate::devices::Devices::next_vblank(0),
            timers: VecDeque::new(),
            alarms: VecDeque::new(),
            frame: None,
            stack,
        }
    }
    fn access(interrupt: u32) -> u32 {
        match interrupt {
            25 | 30 => 0,
            4 | 6 | 7 | 10 | 12 | 15 | 16 | 17 | 18 | 19 | 20 | 21 | 22 | 23 | 24 | 26 | 31
            | 36 | 50 | 56 | 57 | 58 | 59 | 60 | 61 | 65 => CODE,
            67.. => CODE,
            _ => NOT_FOUND,
        }
    }
    fn valid(interrupt: u32, sub: u32, registration: bool) -> u32 {
        let access = Self::access(interrupt);
        if access != 0 {
            return access;
        }
        if sub >= 32 {
            return CODE;
        }
        if interrupt == 30 && sub >= 16 {
            if registration && ((18..=20).contains(&sub) || (24..=26).contains(&sub)) {
                return FOUND;
            }
            return CODE;
        }
        0
    }
    fn invoke(&mut self, import: &Import, cpu: &Cpu, memory: &Memory, gp: u32) -> u32 {
        let a = &cpu.r[4..8];
        let error = Self::valid(a[0], a[1], import.nid == 0xca04_a2b9);
        if error != 0 {
            return error;
        }
        let key = (a[0], a[1]);
        match import.nid {
            0xca04_a2b9 => {
                if a[2] != 0 && (a[2] & 3 != 0 || memory.check_range(a[2], 4).is_err()) {
                    return super::BAD_ADDRESS;
                }
                if self.slots.get(&key).is_some_and(|s| s.entry != 0) {
                    return FOUND;
                }
                let enabled = self.slots.get(&key).is_some_and(|s| s.enabled);
                self.slots.insert(
                    key,
                    Slot {
                        entry: a[2],
                        argument: a[3],
                        gp,
                        enabled,
                    },
                );
            }
            0xd61e_6961 => {
                if self.slots.get(&key).is_none_or(|s| s.entry == 0) {
                    return NOT_FOUND;
                }
                self.slots.remove(&key);
                self.pending.remove(&key);
            }
            0xfb8e_22ec => {
                let slot = self.slots.entry(key).or_insert(Slot {
                    entry: 0,
                    argument: 0,
                    gp: 0,
                    enabled: false,
                });
                slot.enabled = true;
                if slot.entry != 0 && self.frame.as_ref().is_some_and(|f| matches!(f.source, Source::Sub {interrupt,sub} if interrupt==a[0] && sub<a[1])) {
                    self.pending.insert(key);
                }
            }
            0x8a38_9411 => {
                if let Some(slot) = self.slots.get_mut(&key) {
                    slot.enabled = false;
                }
                self.pending.remove(&key);
            }
            _ => unreachable!(),
        }
        0
    }
    pub(super) fn advance(&mut self, now: u64, enabled: bool) {
        if now < self.next_vblank {
            return;
        }
        self.next_vblank = crate::devices::Devices::next_vblank(now);
        if enabled {
            for (&key, slot) in &self.slots {
                if key.0 == 30 && slot.enabled && slot.entry != 0 {
                    self.pending.insert(key);
                }
            }
        }
    }
    pub(super) fn deadline(&self) -> Option<u64> {
        self.slots
            .iter()
            .any(|(key, s)| key.0 == 30 && s.enabled && s.entry != 0)
            .then_some(self.next_vblank)
    }
    fn take(&mut self) -> Option<((u32, u32), Slot)> {
        while let Some(key) = self.pending.pop_first() {
            if let Some(slot) = self
                .slots
                .get(&key)
                .copied()
                .filter(|s| s.enabled && s.entry != 0)
            {
                return Some((key, slot));
            }
        }
        None
    }
}

impl Kernel {
    pub(crate) fn interrupt_forbids(import: &Import, cpu: &Cpu) -> bool {
        match import.library.as_str() {
            "ThreadManForUser" => matches!(
                import.nid,
                0x9ace_131e
                    | 0x8282_6f70
                    | 0x278c_0df5
                    | 0x840e_8133
                    | 0xcead_eb47
                    | 0x68da_9e36
                    | 0x4e3a_1105
                    | 0x6d21_2bac
                    | 0x402f_cf22
                    | 0x328c_546a
                    | 0xd979_e9bf
                    | 0xbed2_7435
                    | 0xec0a_693f
                    | 0xb011_b11f
                    | 0x5bf4_dd27
                    | 0xaa73_c935
                    | 0x809c_e29b
                    | 0x349d_6d6c
            ),
            "Kernel_Library" => matches!(import.nid, 0xbea4_6419 | 0x1fc6_4e09),
            "sceGe_user" => {
                (import.nid == 0xb287_bd61 && cpu.r[4] == 0)
                    || (import.nid == 0x0344_4eb4 && cpu.r[5] == 0)
            }
            "sceMpeg" | "sceMpeg_Library" => matches!(
                import.nid,
                0xb240a59e
                    | 0x0e3c2e9d
                    | 0x740fccd1
                    | 0x800c44df
                    | 0xf0eb1125
                    | 0xf2930c9c
                    | 0x31bd0272
            ),
            "sceAudio" => matches!(
                import.nid,
                0x136c_af51 | 0x13f5_92bc | 0x2d53_f36e | 0xe072_7056
            ),
            "sceDisplay" => matches!(
                import.nid,
                0x36cd_fade
                    | 0x8eb9_ec49
                    | 0x984c_27e7
                    | 0x46f1_86c3
                    | 0x0e20_f177
                    | 0x40f1_469c
                    | 0x77ed_8b3a
            ),
            "sceUmdUser" => matches!(import.nid, 0x8ef0_8fce | 0x5620_2973 | 0x4a9e_5e29),
            "IoFileMgrForUser" => {
                matches!(import.nid, 0xe23e_ec33 | 0x35db_d746)
                    || (import.nid == 0xcb05_f8d6 && cpu.r[5] == 0)
            }
            "sceCtrl" => matches!(import.nid, 0x1f80_3938 | 0x60b8_1f86),
            "sceSuspendForUser" => import.nid == 0x3e02_71d3,
            _ => false,
        }
    }
    pub(crate) fn intr_supports(import: &Import) -> bool {
        import.library == "InterruptManager"
            && matches!(
                import.nid,
                0xca04_a2b9 | 0xd61e_6961 | 0xfb8e_22ec | 0x8a38_9411
            )
    }
    pub(crate) fn intr_invoke(&mut self, import: &Import, cpu: &Cpu, memory: &Memory) -> u32 {
        let gp = self
            .modules
            .as_ref()
            .and_then(|m| m.lookup(cpu.r[6]))
            .and_then(|m| m.executable.gp)
            .unwrap_or(cpu.r[28]);
        self.interrupts.invoke(import, cpu, memory, gp)
    }
    pub(crate) fn advance_interrupts(&mut self) {
        self.interrupts
            .advance(self.clock_us, self.interrupts_enabled);
        // The clock, GE and scheduler can all poll in the same microsecond. A queue
        // stays ordered until a new event joins it, even while interrupts are masked.
        if self
            .timer_next_deadline()
            .is_some_and(|t| t <= self.clock_us)
        {
            let due = self.timers_poll(self.clock_us);
            self.interrupts.timers.extend(due);
            self.interrupts
                .timers
                .make_contiguous()
                .sort_by_key(|t| (t.deadline, t.id));
        }
        if self
            .alarm_next_deadline()
            .is_some_and(|t| t <= self.clock_us)
        {
            let due = self.alarms_poll(self.clock_us);
            self.interrupts.alarms.extend(due);
            self.interrupts
                .alarms
                .make_contiguous()
                .sort_by_key(|a| (a.deadline, a.id));
        }
    }
    fn prepare_interrupt(
        &mut self,
        cpu: &mut Cpu,
        source: Source,
        entry: u32,
        gp: u32,
        args: [u32; 4],
    ) -> bool {
        if self
            .threads
            .get(&self.current)
            .is_none_or(|t| matches!(t.state, ThreadState::Dormant | ThreadState::Exited))
        {
            let Some(id) = self
                .threads
                .values()
                .filter(|t| !matches!(t.state, ThreadState::Dormant | ThreadState::Exited))
                .min_by_key(|t| t.priority)
                .map(|t| t.id)
            else {
                return false;
            };
            self.current = id;
            *cpu = self.threads[&id].cpu.clone();
        }
        cpu.clear_reservation();
        let thread = self.threads.get_mut(&self.current).unwrap();
        if !matches!(thread.state, ThreadState::Running | ThreadState::Ready)
            && thread.callback_wait.is_none()
        {
            thread.callback_wait = Some(thread.state.clone());
        }
        thread.state = ThreadState::Running;
        self.interrupts.frame = Some(Frame {
            thread: self.current,
            context: cpu.clone(),
            source,
        });
        cpu.r[4..8].copy_from_slice(&args);
        cpu.r[25] = entry;
        cpu.r[28] = gp;
        cpu.r[29] = self.interrupts.stack.address + self.interrupts.stack.size - 96;
        cpu.r[31] = super::INTERRUPT_RETURN;
        cpu.jump(entry);
        true
    }
    pub(crate) fn dispatch_interrupts(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<bool, KernelError> {
        if !self.interrupts_enabled || self.interrupt_active() {
            return Ok(false);
        }
        if !self
            .threads
            .values()
            .any(|t| !matches!(t.state, ThreadState::Dormant | ThreadState::Exited))
        {
            return Ok(false);
        }
        self.advance_interrupts();
        while !self.interrupts.timers.is_empty() || !self.interrupts.alarms.is_empty() {
            let timer = self.interrupts.timers.front().map(|t| (t.deadline, t.id));
            let alarm = self.interrupts.alarms.front().map(|a| (a.deadline, a.id));
            if alarm.is_some() && (timer.is_none() || alarm <= timer) {
                let alarm = self.interrupts.alarms.pop_front().unwrap();
                if !self.alarm_pending_valid(alarm.id, alarm.generation) {
                    continue;
                }
                return Ok(self.prepare_interrupt(
                    cpu,
                    Source::Alarm {
                        id: alarm.id,
                        generation: alarm.generation,
                    },
                    alarm.entry,
                    alarm.gp,
                    [alarm.common, 0, 0, 0],
                ));
            }
            let timer = self.interrupts.timers.pop_front().unwrap();
            if !self.timer_pending_valid(timer.id, timer.generation) {
                continue;
            }
            let Some(actual) = self.timer_current_time(timer.id, self.clock_us) else {
                continue;
            };
            let base = self.interrupts.stack.address + self.interrupts.stack.size - 64;
            memory.load(base, &timer.scheduled.to_le_bytes())?;
            memory.load(base + 8, &actual.to_le_bytes())?;
            self.timer_set_running(Some(timer.id));
            return Ok(self.prepare_interrupt(
                cpu,
                Source::Timer {
                    id: timer.id,
                    generation: timer.generation,
                },
                timer.entry,
                timer.gp,
                [timer.id, base, base + 8, timer.common],
            ));
        }
        // GE IRQ callbacks share the global no-preemption rule.
        self.dispatch_ge_callback(cpu);
        if self.interrupt_active() {
            return Ok(true);
        }
        if let Some(((interrupt, sub), slot)) = self.interrupts.take() {
            return Ok(self.prepare_interrupt(
                cpu,
                Source::Sub { interrupt, sub },
                slot.entry,
                slot.gp,
                [sub, slot.argument, 0, 0],
            ));
        }
        Ok(false)
    }
    pub fn handle_interrupt_return(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        let frame = self
            .interrupts
            .frame
            .as_ref()
            .ok_or(KernelError::State("interrupt returned without a caller"))?;
        if frame.thread != self.current {
            return Err(KernelError::State("thread changed during an interrupt"));
        }
        if let Some(Frame {
            source: Source::Alarm { id, generation },
            ..
        }) = self.interrupts.frame.as_ref()
        {
            self.alarm_return(*id, *generation, cpu.r[2])?;
        }
        let frame = self
            .interrupts
            .frame
            .take()
            .ok_or(KernelError::State("interrupt returned without a caller"))?;
        if frame.thread != self.current {
            return Err(KernelError::State("thread changed during an interrupt"));
        }
        let result = cpu.r[2];
        if let Source::Timer { id, generation } = frame.source {
            self.timer_set_running(None);
            self.timer_return(id, generation, result, self.clock_us);
        }
        *cpu = frame.context;
        cpu.clear_reservation();
        // Run queued handlers before permitting another thread to preempt.
        if self.dispatch_interrupts(cpu, memory)? {
            return Ok(());
        }
        if self
            .callback_frames
            .iter()
            .any(|f| f.thread == self.current)
        {
            return self.poll_scheduler(cpu, memory);
        }
        self.dispatch_wait_callback(cpu, memory)?;
        if self
            .callback_frames
            .iter()
            .any(|f| f.thread == self.current)
        {
            return self.poll_scheduler(cpu, memory);
        }
        if let Some(state) = self
            .threads
            .get_mut(&self.current)
            .unwrap()
            .callback_wait
            .take()
        {
            if state == ThreadState::Ready {
                self.threads.get_mut(&self.current).unwrap().state = ThreadState::Running;
                self.resume_wait_result(cpu);
            } else {
                self.threads.get_mut(&self.current).unwrap().state = state;
                self.schedule(cpu, memory)?;
            }
        }
        self.poll_scheduler(cpu, memory)
    }
}
