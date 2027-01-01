//! Host-side PSP user kernel. Services have state and side effects; an unknown
//! import remains an error instead of a successful placeholder.
//!
//! ABI/NID references:
//! <https://github.com/pspdev/pspsdk/blob/master/src/user/ThreadManForUser.S>
//! <https://github.com/pspdev/pspsdk/blob/master/src/user/SysMemUserForUser.S>
//! <https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/ErrorCodes.h>

use crate::ge::{Ge, GeError, GeStop, ListStatus};
use crate::memory::{USER_BASE, USER_END};
use crate::{Cpu, Import, LoadedSegment, Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};

#[path = "kernel/alarms.rs"]
mod alarms;
#[path = "kernel/dmac.rs"]
mod dmac;

#[path = "kernel/callbacks.rs"]
mod callbacks;
use callbacks::{Callback, CallbackFrame};

#[path = "kernel/interrupts.rs"]
mod interrupts;
#[path = "kernel/message_pipes.rs"]
mod message_pipes;
#[path = "kernel/module_services.rs"]
mod module_services;
#[path = "kernel/mpeg.rs"]
mod mpeg;
#[path = "kernel/network.rs"]
mod network;
#[path = "kernel/registry.rs"]
mod registry;
#[path = "kernel/rtc.rs"]
mod rtc;
#[path = "kernel/synchronization.rs"]
mod synchronization;
#[path = "kernel/thread_control.rs"]
mod thread_control;
#[path = "kernel/timers.rs"]
mod timers;
#[path = "kernel/utility_modules.rs"]
mod utility_modules;
pub use utility_modules::UtilityModules;

#[path = "kernel/utilities.rs"]
mod utilities;

pub use module_services::ModuleCall;

#[derive(Debug)]
pub enum KernelError {
    Memory(MemoryError),
    Graphics(GeError),
    Audio(crate::audio::AudioError),
    Sas(crate::sas::SasError),
    Savedata(crate::savedata::SavedataError),
    Message(crate::msgdialog::MessageError),
    Keyboard(crate::osk::KeyboardError),
    Gamedata(crate::gamedata::GamedataError),
    Font(crate::font::FontError),
    Mpeg(crate::mpeg::MpegError),
    Atrac(crate::atrac::AtracError),
    Mp3(crate::mp3::Mp3Error),
    State(&'static str),
}
impl From<MemoryError> for KernelError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl From<GeError> for KernelError {
    fn from(error: GeError) -> Self {
        Self::Graphics(error)
    }
}
impl From<crate::audio::AudioError> for KernelError {
    fn from(error: crate::audio::AudioError) -> Self {
        Self::Audio(error)
    }
}
impl From<crate::sas::SasError> for KernelError {
    fn from(error: crate::sas::SasError) -> Self {
        Self::Sas(error)
    }
}
impl From<crate::savedata::SavedataError> for KernelError {
    fn from(error: crate::savedata::SavedataError) -> Self {
        Self::Savedata(error)
    }
}
impl From<crate::gamedata::GamedataError> for KernelError {
    fn from(error: crate::gamedata::GamedataError) -> Self {
        Self::Gamedata(error)
    }
}
impl From<crate::font::FontError> for KernelError {
    fn from(error: crate::font::FontError) -> Self {
        Self::Font(error)
    }
}
impl From<crate::osk::KeyboardError> for KernelError {
    fn from(error: crate::osk::KeyboardError) -> Self {
        Self::Keyboard(error)
    }
}
impl From<crate::msgdialog::MessageError> for KernelError {
    fn from(error: crate::msgdialog::MessageError) -> Self {
        Self::Message(error)
    }
}
impl From<crate::mpeg::MpegError> for KernelError {
    fn from(error: crate::mpeg::MpegError) -> Self {
        Self::Mpeg(error)
    }
}

impl From<crate::atrac::AtracError> for KernelError {
    fn from(error: crate::atrac::AtracError) -> Self {
        Self::Atrac(error)
    }
}
impl From<crate::mp3::Mp3Error> for KernelError {
    fn from(error: crate::mp3::Mp3Error) -> Self {
        Self::Mp3(error)
    }
}
impl std::fmt::Display for KernelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::Graphics(error) => error.fmt(f),
            Self::Audio(error) => error.fmt(f),
            Self::Sas(error) => error.fmt(f),
            Self::Savedata(error) => error.fmt(f),
            Self::Message(error) => error.fmt(f),
            Self::Keyboard(error) => error.fmt(f),
            Self::Gamedata(error) => error.fmt(f),
            Self::Font(error) => error.fmt(f),
            Self::Mpeg(error) => error.fmt(f),
            Self::Atrac(error) => error.fmt(f),
            Self::Mp3(error) => error.fmt(f),
            Self::State(message) => write!(f, "invalid PSP kernel state: {message}"),
        }
    }
}
impl std::error::Error for KernelError {}

pub const THREAD_RETURN: u32 = 0x0800_0100;
pub const CALLBACK_RETURN: u32 = 0x0800_0104;
pub const MODULE_FUNCTION_RETURN: u32 = 0x0800_0108;
pub const INTERRUPT_RETURN: u32 = 0x0800_010c;
pub const MPEG_CALLBACK_RETURN: u32 = 0x0800_0110;
pub const IMPORT_SYSCALL_BASE: u32 = 0x10000;
/// The console owner's nickname, in the system settings and the registry.
pub(crate) const OWNER_NAME: &str = "Sol";
const BAD_ARGUMENT: u32 = 0x8002_00d2;
const BAD_ADDRESS: u32 = 0x8002_00d3;
const NO_MEMORY: u32 = 0x8002_00d9;
const UNKNOWN_UID: u32 = 0x8002_00cb;
const UNKNOWN_THREAD: u32 = 0x8002_0198;
const NOT_DORMANT: u32 = 0x8002_01a4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Block {
    pub address: u32,
    pub size: u32,
}

/// Free user RAM, independent of UIDs. All allocations are aligned and the
/// occupied executable ranges (including BSS) are excluded at construction.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Allocator {
    free: BTreeMap<u32, u32>,
}

impl Allocator {
    pub fn new(segments: &[LoadedSegment]) -> Self {
        let mut result = Self {
            free: BTreeMap::from([(USER_BASE, USER_END - USER_BASE)]),
        };
        for segment in segments {
            let start = segment.address.max(USER_BASE);
            let end = segment.address.saturating_add(segment.size).min(USER_END);
            if start < end {
                result.reserve(start, end - start);
            }
        }
        result
    }

    fn reserve(&mut self, address: u32, size: u32) -> bool {
        let Some(end) = address.checked_add(size) else {
            return false;
        };
        let candidate = self
            .free
            .range(..=address)
            .next_back()
            .map(|(&a, &s)| (a, s));
        let Some((start, available)) = candidate else {
            return false;
        };
        let limit = start + available;
        if size == 0 || end > limit {
            return false;
        }
        self.free.remove(&start);
        if start < address {
            self.free.insert(start, address - start);
        }
        if end < limit {
            self.free.insert(end, limit - end);
        }
        true
    }

    pub fn allocate(
        &mut self,
        size: u32,
        alignment: u32,
        high: bool,
        fixed: Option<u32>,
    ) -> Option<Block> {
        if size == 0 || !alignment.is_power_of_two() {
            return None;
        }
        let size = size.checked_add(255)? & !255;
        let candidates: Vec<_> = self.free.iter().map(|(&a, &s)| (a, s)).collect();
        let find = |&(start, available): &(u32, u32)| {
            let address = if let Some(address) = fixed {
                address
            } else if high {
                start.checked_add(available)?.checked_sub(size)? & !(alignment - 1)
            } else {
                start.checked_add(alignment - 1)? & !(alignment - 1)
            };
            let end = address.checked_add(size)?;
            (address >= start && address & (alignment - 1) == 0 && end <= start + available)
                .then_some(address)
        };
        let address = if high {
            candidates.iter().rev().find_map(find)
        } else {
            candidates.iter().find_map(find)
        }?;
        self.reserve(address, size)
            .then_some(Block { address, size })
    }

    pub fn release(&mut self, block: Block) {
        let mut address = block.address;
        let mut size = block.size;
        if let Some((&before, &length)) = self.free.range(..address).next_back()
            && before + length == address
        {
            self.free.remove(&before);
            address = before;
            size += length;
        }
        if let Some(length) = self.free.remove(&(address + size)) {
            size += length;
        }
        self.free.insert(address, size);
    }

    pub fn total(&self) -> u32 {
        self.free.values().sum()
    }
    pub fn largest(&self) -> u32 {
        self.free.values().copied().max().unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ThreadState {
    Dormant,
    Ready,
    Running,
    Sleeping,
    WaitingThread(u32),
    WaitingModule(u32),
    WaitingEvent {
        id: u32,
        bits: u32,
        mode: u32,
        pointer: u32,
    },
    WaitingFpl {
        id: u32,
        pointer: u32,
    },
    WaitingMsgPipe {
        id: u32,
        send: bool,
    },
    WaitingVpl {
        id: u32,
        size: u32,
        pointer: u32,
    },
    WaitingMbx {
        id: u32,
        pointer: u32,
    },
    WaitingMutex {
        id: u32,
        count: u32,
    },
    WaitingSema {
        id: u32,
        count: u32,
    },
    Delayed(u64),
    Exited,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Thread {
    pub id: u32,
    pub name: String,
    pub priority: u32,
    pub initial_priority: u32,
    pub initial_gp: u32,
    pub wakeup_count: u32,
    /// CPU-active emulated microseconds; idle scheduler fast-forward is excluded.
    pub run_time_us: u64,
    pub intr_preempt_count: u32,
    pub thread_preempt_count: u32,
    pub release_count: u32,
    pub attributes: u32,
    pub entry: u32,
    pub state: ThreadState,
    pub stack: Block,
    pub exit_status: u32,
    pub cpu: Cpu,
    pub module_start: Option<ModuleStartWait>,
    pub callback_wait: Option<ThreadState>,
    pub callbacks_enabled: bool,
    pub wait_result: Option<u32>,
    /// sceKernelSuspendThread: the thread does not run, whatever its state, until resumed.
    pub suspended: bool,
}

impl Thread {
    pub fn effective_wait_state(&self) -> &ThreadState {
        self.callback_wait.as_ref().unwrap_or(&self.state)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModuleStartWait {
    pub module: u32,
    pub parent: u32,
    pub status_pointer: u32,
    pub starting: bool,
    pub self_unload: Option<u32>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HleCall {
    pub thread: u32,
    pub library: String,
    pub nid: u32,
    pub args: [u32; 6],
    pub result: u32,
}

#[derive(Clone, Debug)]
/// The PSP's counts are signed and unchecked at creation: a negative count, or one above the maximum, is a
/// semaphore too (pspautotests threads/semaphores/create).
#[derive(serde::Serialize, serde::Deserialize)]
struct Semaphore {
    name: String,
    attributes: u32,
    initial: i32,
    count: i32,
    maximum: i32,
    waiters: VecDeque<u32>,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct GeCallback {
    list: u32,
    entry: u32,
    signal: u32,
    argument: u32,
    resume: bool,
    finish: bool,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct FunctionFrame {
    gp: u32,
    ra: u32,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Kernel {
    msgpipes: message_pipes::MessagePipes,
    pub io: crate::io::Io,
    #[serde(skip)]
    pub console_crypto: crate::console_crypto::ConsoleCrypto,
    pub audio: crate::audio::Audio,
    pub sas: crate::sas::Sas,
    pub savedata: crate::savedata::Savedata,
    pub msgdialog: crate::msgdialog::MsgDialog,
    pub osk: crate::osk::Osk,
    pub gamedata: crate::gamedata::Gamedata,
    pub fonts: crate::font::Fonts,
    utility_dialog_kind: Option<crate::HostRequestKind>,
    pub mpeg: crate::mpeg::Mpeg,
    pub atrac: crate::atrac::Atrac,
    pub mp3: crate::mp3::Mp3,
    mpeg_frames: BTreeMap<u32, mpeg::Frame>,
    pub utility_modules: UtilityModules,
    pub(crate) timers: timers::Timers,
    pub(crate) alarms: alarms::Alarms,
    interrupts: interrupts::Interrupts,
    pub devices: crate::devices::Devices,
    pub modules: Option<crate::modules::ModuleManager>,
    pub(crate) module_imports_dirty: bool,
    pub last_module_error: Option<String>,
    pub(crate) synchronization: synchronization::Synchronization,
    pub ge: Ge,
    ge_callbacks: BTreeMap<u32, [u32; 4]>,
    ge_list_callbacks: BTreeMap<u32, u32>,
    ge_pending: VecDeque<GeCallback>,
    ge_callback_actions: BTreeMap<u32, Vec<GeCallback>>,
    ge_finish_barriers: std::collections::BTreeSet<u32>,
    ge_finish_expected: std::collections::BTreeSet<u32>,
    allocator: Allocator,
    segments: Vec<LoadedSegment>,
    blocks: BTreeMap<u32, Block>,
    threads: BTreeMap<u32, Thread>,
    semaphores: BTreeMap<u32, Semaphore>,
    callbacks: BTreeMap<u32, Callback>,
    callback_frames: Vec<CallbackFrame>,
    function_frames: BTreeMap<u32, Vec<FunctionFrame>>,
    exit_callback: Option<u32>,
    current: u32,
    ready_sequences: BTreeMap<u32, u64>,
    next_ready_sequence: u64,
    next_uid: u32,
    gp: u32,
    pub compiled_sdk: u32,
    pub compiler_version: u32,
    pub interrupts_enabled: bool,
    dispatch_enabled: bool,
    reschedule_pending: bool,
    pub language: u32,
    pub confirm_button: u32,
    umd_popup: u32,
    pub clock_us: u64,
    pub rtc_epoch_seconds: u64,
    pub rtc_timezone_minutes: i32,
    /// Microseconds already accumulated at virtual boot, independent of UTC.
    /// Fresh virtual consoles start at zero; the host can restore a prior base.
    pub rtc_accumulative_base_us: u64,
    /// Synthetic virtual-console identity; never derived from host hardware.
    pub open_psid: [u8; 16],
    /// Stable synthetic locally administered unicast MAC; no host hardware ID.
    network_mac: [u8; 6],
    /// The network library's memory pool once sceNetInit ran: the console stays offline.
    net_pool: Option<u32>,
    /// Whether sceNetAdhocInit and sceNetAdhocctlInit ran: ad hoc play is never connected.
    adhoc: (bool, bool),
    /// sceNetAdhocctlAddHandler's handlers and their arguments, by ID; never called, as nothing connects.
    adhoc_handlers: BTreeMap<u32, (u32, u32)>,
    registry: registry::Registry,
    clock_remainder: u32,
    /// No delayed thread is due before this time. Only HLE calls delay threads, and each one clears it.
    delay_floor: u64,
    clock_frequency_mhz: u32,
    pub exit_status: Option<u32>,
    #[serde(skip)]
    calls: VecDeque<HleCall>,
    /// How many times each library's NID was called, for diagnostics.
    #[serde(skip)]
    call_counts: BTreeMap<(String, u32), u64>,
}

impl Kernel {
    pub fn boot(
        cpu: &mut Cpu,
        memory: &mut Memory,
        segments: &[LoadedSegment],
        gp: u32,
    ) -> Result<Self, &'static str> {
        let mut allocator = Allocator::new(segments);
        let stack = allocator
            .allocate(64 * 1024, 256, true, None)
            .ok_or("no memory for module start stack")?;
        let interrupt_stack = allocator
            .allocate(8192, 256, true, None)
            .ok_or("no memory for interrupt stack")?;
        memory
            .fill(interrupt_stack.address, interrupt_stack.size as usize, 0)
            .map_err(|_| "invalid interrupt stack")?;
        memory
            .fill(stack.address, stack.size as usize, 0xff)
            .map_err(|_| "invalid module start stack")?;
        cpu.r[28] = gp;
        cpu.r[29] = stack.address + stack.size - 512;
        cpu.r[31] = THREAD_RETURN;
        initialize_thread_area(memory, cpu, stack, 1).map_err(|_| "invalid thread local area")?;
        let argument = b"disc0:/PSP_GAME/SYSDIR/EBOOT.BIN\0";
        let argument_address = cpu.r[26] - 64;
        memory
            .load(argument_address, argument)
            .map_err(|_| "invalid module arguments")?;
        cpu.r[4] = argument.len() as u32;
        cpu.r[5] = argument_address;
        let thread = Thread {
            id: 1,
            name: "module_start".into(),
            priority: 0x20,
            initial_priority: 0x20,
            initial_gp: gp,
            wakeup_count: 0,
            run_time_us: 0,
            intr_preempt_count: 0,
            thread_preempt_count: 0,
            release_count: 0,
            attributes: 0x8000_00ff,
            entry: cpu.pc,
            state: ThreadState::Running,
            stack,
            exit_status: NOT_DORMANT,
            cpu: cpu.clone(),
            module_start: None,
            callback_wait: None,
            callbacks_enabled: false,
            wait_result: None,
            suspended: false,
        };
        Ok(Self {
            io: crate::io::Io::new(),
            console_crypto: crate::console_crypto::ConsoleCrypto::default(),
            audio: crate::audio::Audio::new(),
            sas: crate::sas::Sas::new(),
            savedata: crate::savedata::Savedata::new(),
            msgdialog: crate::msgdialog::MsgDialog::new(),
            osk: crate::osk::Osk::new(),
            gamedata: crate::gamedata::Gamedata::new(),
            fonts: crate::font::Fonts::new(),
            utility_dialog_kind: None,
            mpeg: crate::mpeg::Mpeg::new(),
            atrac: crate::atrac::Atrac::new(),
            mp3: crate::mp3::Mp3::new(),
            mpeg_frames: BTreeMap::new(),
            utility_modules: UtilityModules::new(),
            timers: timers::Timers::new(),
            alarms: alarms::Alarms::default(),
            interrupts: interrupts::Interrupts::new(interrupt_stack),
            devices: crate::devices::Devices::new(),
            modules: None,
            module_imports_dirty: false,
            last_module_error: None,
            synchronization: synchronization::Synchronization::new(),
            msgpipes: message_pipes::MessagePipes::default(),
            ge: Ge::new(),
            ge_callbacks: BTreeMap::new(),
            ge_list_callbacks: BTreeMap::new(),
            ge_pending: VecDeque::new(),
            ge_callback_actions: BTreeMap::new(),
            ge_finish_barriers: std::collections::BTreeSet::new(),
            ge_finish_expected: std::collections::BTreeSet::new(),
            allocator,
            segments: segments.to_vec(),
            blocks: BTreeMap::new(),
            threads: BTreeMap::from([(1, thread)]),
            semaphores: BTreeMap::new(),
            callbacks: BTreeMap::new(),
            callback_frames: Vec::new(),
            function_frames: BTreeMap::new(),
            exit_callback: None,
            current: 1,
            ready_sequences: BTreeMap::new(),
            next_ready_sequence: 0,
            next_uid: 0x100,
            gp,
            compiled_sdk: 0,
            compiler_version: 0,
            interrupts_enabled: true,
            dispatch_enabled: true,
            reschedule_pending: false,
            language: 1,
            confirm_button: 1,
            umd_popup: 0,
            clock_us: 0,
            rtc_epoch_seconds: 946_684_800,
            rtc_timezone_minutes: 0,
            rtc_accumulative_base_us: 0,
            open_psid: *b"SOL-PSP-1000-001",
            network_mac: [0x02, 0x53, 0x4f, 0x4c, 0x00, 0x01],
            net_pool: None,
            adhoc: (false, false),
            adhoc_handlers: BTreeMap::new(),
            registry: registry::Registry::default(),
            clock_remainder: 0,
            delay_floor: 0,
            clock_frequency_mhz: 222,
            exit_status: None,
            calls: VecDeque::new(),
            call_counts: BTreeMap::new(),
        })
    }

    pub fn threads(&self) -> impl Iterator<Item = &Thread> {
        self.threads.values()
    }
    pub fn current_thread(&self) -> u32 {
        self.current
    }
    pub fn calls(&self) -> &VecDeque<HleCall> {
        &self.calls
    }
    /// Every HLE call since boot, counted by library and NID.
    pub fn call_counts(&self) -> &BTreeMap<(String, u32), u64> {
        &self.call_counts
    }

    /// Functional timing at the configured clock, one instruction per cycle until a
    /// pipeline/cache timing model replaces it. Time still advances in loops
    /// that poll a clock without invoking DelayThread.
    /// How many cycles `advance_cycles` may be given at once with the same effect as one at a time: up to the
    /// one that reaches the next microsecond. One while a new clock frequency is still to be applied or a
    /// delayed thread is due (each cycle then has work of its own).
    pub fn quiet_cycles(&self) -> u64 {
        let frequency = (self.devices.cpu_clock_hz / 1_000_000).max(1);
        if frequency != self.clock_frequency_mhz || self.clock_us >= self.delay_floor {
            return 1;
        }
        u64::from(frequency.saturating_sub(self.clock_remainder).max(1))
    }

    pub fn advance_cycles(&mut self, cycles: u32) {
        let old_clock = self.clock_us;
        let frequency = (self.devices.cpu_clock_hz / 1_000_000).max(1);
        if frequency != self.clock_frequency_mhz {
            self.clock_remainder = (u64::from(self.clock_remainder) * u64::from(frequency)
                / u64::from(self.clock_frequency_mhz)) as u32;
            self.clock_frequency_mhz = frequency;
        }
        let total = u64::from(self.clock_remainder) + u64::from(cycles);
        if total < u64::from(frequency) {
            // Within the same microsecond, as for nearly every instruction.
            self.clock_remainder = total as u32;
            self.wake_delayed();
            return;
        }
        self.clock_us += total / u64::from(frequency);
        self.clock_remainder = (total % u64::from(frequency)) as u32;
        if self.clock_us != old_clock {
            if !self.interrupt_active()
                && let Some(thread) = self.threads.get_mut(&self.current)
                && thread.state == ThreadState::Running
            {
                thread.run_time_us = thread.run_time_us.wrapping_add(self.clock_us - old_clock);
            }
            self.audio.advance(self.clock_us);
            self.io.advance(self.clock_us);
            self.collect_io_callbacks();
            self.advance_interrupts();
        }
        self.wake_delayed();
    }

    fn collect_io_callbacks(&mut self) {
        for (id, argument) in self.io.take_callback_notifications() {
            if let Some(callback) = self.callbacks.get_mut(&id) {
                callback.notifications = callback.notifications.saturating_add(1);
                callback.last_argument = argument;
            }
        }
    }

    fn wake_delayed(&mut self) {
        // This runs after every instruction: look at the threads only once one can be due.
        if self.clock_us < self.delay_floor {
            return;
        }
        let ids: Vec<_> = self.threads.values()
            .filter(|thread| matches!(thread.effective_wait_state(), ThreadState::Delayed(deadline) if *deadline <= self.clock_us))
            .map(|thread| thread.id).collect();
        for id in ids {
            self.complete_wait(id, 0);
        }
        self.delay_floor = self.threads.values()
            .filter_map(|thread| match thread.effective_wait_state() {
                ThreadState::Delayed(deadline) => Some(*deadline),
                _ => None,
            })
            .min()
            .unwrap_or(u64::MAX);
    }

    pub fn running(&self) -> bool {
        self.threads
            .get(&self.current)
            .is_some_and(|thread| thread.state == ThreadState::Running)
    }

    fn uid(&mut self) -> u32 {
        let id = self.next_uid;
        self.next_uid += 1;
        id
    }

    fn interrupt_active(&self) -> bool {
        self.interrupts.frame.is_some()
            || self.callback_frames.iter().any(|frame| frame.callback == 0)
    }

    fn utility_dialog_busy(&mut self) -> bool {
        if self.gamedata.is_busy(self.clock_us) {
            return true;
        }
        match self.utility_dialog_kind {
            Some(crate::HostRequestKind::Savedata) => self.savedata.get_status(self.clock_us) != 0,
            Some(crate::HostRequestKind::Message) => self.msgdialog.is_busy(self.clock_us),
            Some(crate::HostRequestKind::Keyboard) => self.osk.is_busy(self.clock_us),
            None => false,
        }
    }
    pub fn supports(import: &Import) -> bool {
        if crate::atrac::Atrac::supports(import) || crate::mp3::Mp3::supports(import) {
            return true;
        }
        if crate::mpeg::Mpeg::supports(import) {
            return true;
        }
        if crate::msgdialog::MsgDialog::supports(import)
            || crate::osk::Osk::supports(import)
            || crate::gamedata::Gamedata::supports(import)
            || crate::font::Fonts::supports(import)
        {
            return true;
        }
        if crate::savedata::Savedata::supports(import) {
            return true;
        }
        if Self::network_supports(import) {
            return true;
        }
        if Self::dmac_supports(import) {
            return true;
        }
        if Self::thread_control_supports(import) {
            return true;
        }
        if Self::msgpipe_supports(import) {
            return true;
        }
        if Self::intr_supports(import) {
            return true;
        }
        if Self::alarms_supports(import) {
            return true;
        }
        if Self::timers_supports(import) {
            return true;
        }
        if crate::sas::Sas::supports(import) {
            return true;
        }
        if crate::audio::Audio::supports(import) {
            return true;
        }
        if Self::rtc_supports(import) || Self::utility_module_supports(import) {
            return true;
        }
        if Self::callback_supports(import) {
            return true;
        }
        if Self::utilities_supports(import) {
            return true;
        }
        if Self::sync_supports(import) {
            return true;
        }
        if Self::module_supports(import) {
            return true;
        }
        if crate::devices::Devices::supports(import) {
            return true;
        }
        if crate::io::Io::supports(import) {
            return true;
        }
        match import.library.as_str() {
            "sceGe_user" => matches!(
                import.nid,
                0xe47e_40e4
                    | 0x1f67_52ad
                    | 0xdc93_cfef
                    | 0x57c8_945b
                    | 0x438a_385a
                    | 0x0bf6_08fb
                    | 0xab49_e76a
                    | 0x1c0d_95a6
                    | 0x5fb8_6ab0
                    | 0xe0d6_8148
                    | 0x0344_4eb4
                    | 0xb287_bd61
                    | 0xa4fc_06a4
                    | 0x05db_22ce
                    | 0x4c06_e472
                    | 0xe66c_b92e
                    | 0xb779_05ea
            ),
            "SysMemUserForUser" => matches!(
                import.nid,
                0x7591_c7db
                    | 0x3420_61e5
                    | 0xebd5_c3e6
                    | 0x315a_d3a0
                    | 0x057e_7380
                    | 0x91de_343c
                    | 0x7893_f79a
                    | 0x3566_9d4c
                    | 0x1b42_17bc
                    | 0x358c_a1bb
                    | 0xf77d_77cb
                    | 0xfc11_4573
                    | 0x3fc9_ae6a
                    | 0xa291_f107
                    | 0xf919_f628
                    | 0x237d_bd4f
                    | 0xb6d6_1d02
                    | 0x9d9a_5ba1
            ),
            "ThreadManForUser" => matches!(
                import.nid,
                0x446d_8de6
                    | 0xf475_845d
                    | 0xaa73_c935
                    | 0x809c_e29b
                    | 0x9fa0_3cd3
                    | 0x293b_45b8
                    | 0x94aa_61ee
                    | 0x71bc_9871
                    | 0x9ace_131e
                    | 0x8282_6f70
                    | 0xd59e_ad2f
                    | 0x278c_0df5
                    | 0x840e_8133
                    | 0xcead_eb47
                    | 0x68da_9e36
                    | 0x369e_d59d
                    | 0x82bc_5777
                    | 0xdb73_8f35
                    | 0xea74_8e31
                    | 0xd6da_4ba1
                    | 0x28b6_489c
                    | 0x3f53_e640
                    | 0x4e3a_1105
                    | 0x6d21_2bac
                    | 0x58b1_f937
                    | 0xbc6f_ebc5
                    | 0x9123_54a7
                    | 0xe81c_af8f
                    | 0xedba_5844
                    | 0xc11b_a8c4
                    | 0x349d_6d6c
            ),
            "LoadExecForUser" => matches!(import.nid, 0x0557_2a5f | 0x2ac9_954b | 0x4ac5_7943),
            "ModuleMgrForUser" => import.nid == 0xd8b7_3127,
            "Kernel_Library" => matches!(
                import.nid,
                0x0929_68f4 | 0x5f10_d406 | 0x3b84_732d | 0x47a0_b729 | 0xb552_49d2
            ),
            "sceImpose" => matches!(
                import.nid,
                0x36aa_6e91 | 0x24fd_7bcf | 0x7218_9c48 | 0xe088_7bc8
            ),
            "sceUtility" => matches!(import.nid, 0xa5da_2406 | 0x34b7_8343),
            "sceOpenPSID" => import.nid == 0xc69b_ebce,
            "scePspNpDrm_user" | "sceNpDrm" => crate::io::Io::supports_npdrm(import.nid),
            "sceReg" => registry::supports(import.nid),
            _ => false,
        }
    }

    /// Runs an implemented service at its syscall boundary. CPU already points
    /// back to the caller, because the syscall was the JR's delay slot.
    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        self.delay_floor = 0;
        let args: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        let was_running = self
            .threads
            .get(&self.current)
            .is_some_and(|thread| thread.state == ThreadState::Running);
        let mut result = 0;
        let mut schedule = false;
        let mut finish = None;
        let mut check_callbacks = false;
        let mut deferred = false;
        match (import.library.as_str(), import.nid) {
            ("sceDisplay", 0x40f1_469c | 0x77ed_8b3a) if (args[0] as i32) <= 0 => {
                result = 0x8000_01fe
            }
            // Multi validates its count before dispatch/context guards.
            // PPSSPP sceDisplay.cpp matches this order for the firmware ABI.
            ("sceDisplay", 0x40f1_469c | 0x77ed_8b3a) if !self.dispatch_enabled => {
                result = 0x8002_01a7
            }
            _ if self.interrupt_active() && Self::interrupt_forbids(import, cpu) => {
                result = 0x8002_0064
            }
            _ if !self.interrupt_active()
                && (!self.dispatch_enabled || !self.interrupts_enabled)
                && self.dispatch_forbids(import, cpu) =>
            {
                result = 0x8002_01a7;
            }
            _ if crate::atrac::Atrac::supports(import) => {
                result = self.atrac.invoke(import, cpu, memory)?;
            }
            _ if crate::mp3::Mp3::supports(import) => {
                result = self.mp3.invoke(import, cpu, memory)?;
            }
            _ if crate::mpeg::Mpeg::supports(import) => {
                if import.nid == 0xb240a59e && self.mpeg_frames.contains_key(&self.current) {
                    result = 0x80618005;
                } else if import.nid == 0xb240a59e && !self.can_block_wait(self.current) {
                    result = if self.interrupt_active() {
                        0x8002_0064
                    } else {
                        0x8002_01a7
                    };
                } else {
                    self.mpeg.set_clock(self.clock_us);
                    let call = self.mpeg.invoke(import, cpu, memory, self.current)?;
                    match call {
                        crate::mpeg::MpegCall::Return { value } => result = value,
                        crate::mpeg::MpegCall::GuestCallback(action) => {
                            self.begin_mpeg_callback(
                                cpu,
                                action,
                                HleCall {
                                    thread: self.current,
                                    library: import.library.clone(),
                                    nid: import.nid,
                                    args,
                                    result: 0,
                                },
                            )?;
                            deferred = true;
                        }
                    }
                }
            }
            _ if Self::thread_control_supports(import) => {
                let call = self.thread_control_invoke(import, cpu, memory)?;
                result = call.value;
                schedule |= call.reschedule;
            }
            _ if Self::intr_supports(import) => result = self.intr_invoke(import, cpu, memory),
            _ if Self::alarms_supports(import) => {
                result = self.alarms_invoke(import, cpu, memory)?
            }
            _ if Self::timers_supports(import) => {
                let call = self.timers_invoke(import, cpu, memory)?;
                result = call.value;
                schedule |= call.reschedule;
            }
            _ if crate::savedata::Savedata::supports(import) => {
                let initializing = import.nid == 0x50c4_cd57;
                if initializing && self.utility_dialog_busy() {
                    result = 0x8011_0001;
                } else if !initializing
                    && self.utility_dialog_kind != Some(crate::HostRequestKind::Savedata)
                {
                    result = 0x8011_0005;
                } else {
                    result = self.savedata.invoke_with_console(
                        import,
                        cpu,
                        memory,
                        &mut self.io,
                        crate::savedata::CryptoContext {
                            console: &mut self.console_crypto,
                            sdk: self.compiled_sdk,
                        },
                        self.clock_us,
                    )?;
                    if initializing && result == 0 {
                        self.utility_dialog_kind = Some(crate::HostRequestKind::Savedata);
                    }
                }
            }
            _ if crate::msgdialog::MsgDialog::supports(import) => {
                let initializing = import.nid == 0x2ad8_e239;
                if initializing && self.utility_dialog_busy() {
                    result = 0x8011_0001;
                } else if !initializing
                    && self.utility_dialog_kind != Some(crate::HostRequestKind::Message)
                {
                    result = 0x8011_0005;
                } else {
                    result = self.msgdialog.invoke(import, cpu, memory, self.clock_us)?;
                    if initializing && result == 0 {
                        self.utility_dialog_kind = Some(crate::HostRequestKind::Message);
                    }
                }
            }
            _ if crate::font::Fonts::supports(import) => result = self.fonts.invoke(import, cpu, memory)?,
            _ if crate::gamedata::Gamedata::supports(import) => {
                if import.nid == 0x24ac_31eb && self.utility_dialog_busy() {
                    result = 0x8011_0001;
                } else {
                    result = self.gamedata.invoke(import, cpu, memory, self.io.filesystem_mut(), self.clock_us)?;
                    self.io.refresh_filesystem_metadata();
                }
            }
            _ if crate::osk::Osk::supports(import) => {
                let initializing = import.nid == 0xf626_9b82;
                if initializing && self.utility_dialog_busy() {
                    result = 0x8011_0001;
                } else if !initializing && self.utility_dialog_kind != Some(crate::HostRequestKind::Keyboard) {
                    result = crate::osk::WRONG_TYPE;
                } else {
                    result = self.osk.invoke(import, cpu, memory, self.clock_us)?;
                    if initializing && result == 0 {
                        self.utility_dialog_kind = Some(crate::HostRequestKind::Keyboard);
                    }
                }
            }
            _ if crate::sas::Sas::supports(import) => {
                result = self.sas.invoke(import, cpu, memory)?;
            }
            _ if crate::audio::Audio::supports(import) => {
                let allowed = self.can_block_wait(self.current);
                let call = self.audio.invoke_with_wait_allowed(
                    import,
                    cpu,
                    memory,
                    self.clock_us,
                    self.current,
                    allowed,
                )?;
                result = call.value;
                if let Some(deadline) = call.wait_until {
                    if call.retry {
                        cpu.jump(import.stub);
                    }
                    self.threads.get_mut(&self.current).unwrap().state =
                        ThreadState::Delayed(deadline);
                    schedule = true;
                }
            }
            ("sceOpenPSID", 0xc69b_ebce) => {
                if args[0] == 0 || memory.check_range(args[0], 16).is_err() {
                    result = BAD_ADDRESS;
                } else {
                    memory.load(args[0], &self.open_psid)?;
                }
            }
            _ if Self::rtc_supports(import) => result = self.rtc_invoke(import, cpu, memory)?,
            _ if Self::utility_module_supports(import) => {
                result = self.utility_module_invoke(import, cpu)
            }
            _ if Self::callback_supports(import) => {
                let call = self.callback_invoke(import, cpu, memory)?;
                result = call.value;
                schedule |= call.reschedule;
                check_callbacks = call.check_callbacks;
            }
            _ if Self::dmac_supports(import) => {
                result = self.dmac_invoke(import, cpu, memory)?;
            }
            _ if Self::network_supports(import) => {
                result = self.network_invoke(import, cpu, memory)?
            }
            _ if Self::utilities_supports(import) => {
                result = self.utilities_invoke(import, cpu, memory)?
            }
            _ if Self::msgpipe_supports(import) => {
                let call = self.msgpipe_invoke(import, cpu, memory)?;
                result = call.value;
                schedule |= call.reschedule;
                if matches!(import.nid, 0x7c41_f2c2 | 0xfbfa_697d)
                    && result & 0x8000_0000 == 0
                    && self.threads[&self.current].state == ThreadState::Running
                {
                    check_callbacks = true;
                }
            }
            _ if Self::sync_supports(import) => {
                let call = self.sync_invoke(import, cpu, memory)?;
                result = call.value;
                schedule |= call.reschedule;
            }
            _ if Self::module_supports(import) => {
                let call = self.module_invoke(import, cpu, memory)?;
                result = call.value;
                schedule |= call.reschedule;
                if let Some(status) = call.finish {
                    finish = Some((status, true));
                }
            }
            _ if crate::devices::Devices::supports(import) => {
                let callback_uid = match (import.library.as_str(), import.nid) {
                    ("sceUmdUser", 0xaee7_404d) => Some(args[0]),
                    ("scePower", 0x04b7_766e) => Some(args[1]),
                    _ => None,
                };
                let invalid_callback =
                    callback_uid.is_some_and(|id| !self.callbacks.contains_key(&id));
                let wait_callback = matches!(
                    (import.library.as_str(), import.nid),
                    ("sceDisplay", 0x8eb9_ec49 | 0x46f1_86c3 | 0x77ed_8b3a)
                        | ("sceUmdUser", 0x4a9e_5e29)
                );
                let can_wait = self.can_block_wait(self.current);
                let device_result =
                    if wait_callback && !self.can_enable_wait_callbacks(self.current) {
                        crate::devices::DeviceResult::Return(0x8002_0064)
                    } else if invalid_callback {
                        crate::devices::DeviceResult::Return(0x8002_01a1)
                    } else {
                        self.devices.invoke_with_wait_allowed(
                            import,
                            cpu,
                            memory,
                            self.clock_us,
                            self.current,
                            can_wait,
                        )?
                    };
                match device_result {
                    crate::devices::DeviceResult::Return(value) => result = value,
                    crate::devices::DeviceResult::WaitUntil(deadline) => {
                        if !self.can_block_wait(self.current) {
                            result = 0x8002_01a7;
                        } else {
                            cpu.jump(import.stub);
                            self.threads.get_mut(&self.current).unwrap().state =
                                ThreadState::Delayed(deadline);
                            if wait_callback {
                                self.enable_wait_callbacks(self.current);
                            }
                            schedule = true;
                        }
                    }
                }
                for (id, status) in self.devices.take_callback_notifications() {
                    if let Some(callback) = self.callbacks.get_mut(&id) {
                        callback.notifications = callback.notifications.saturating_add(1);
                        callback.last_argument = status;
                    }
                }
            }
            ("sceGe_user", 0xb779_05ea) => {
                result = self
                    .ge
                    .set_edram_translation(memory, args[0])
                    .unwrap_or(0x8000_01fe);
            }
            ("sceGe_user", 0xe47e_40e4) => result = 0x0400_0000,
            ("sceGe_user", 0x1f67_52ad) => result = 0x0020_0000,
            ("sceGe_user", 0xdc93_cfef) => {
                result = self.ge.get_command(args[0]).unwrap_or(BAD_ARGUMENT);
            }
            ("sceGe_user", 0xe66c_b92e) => {
                if args[1] != 0 {
                    if args[1] & 3 != 0 || memory.check_range(args[1], 32).is_err() {
                        result = BAD_ADDRESS;
                    } else if let Some(stack) = self.ge.get_stack(args[0] as usize, memory)? {
                        for (index, word) in stack.iter().enumerate() {
                            memory.write_u32(args[1] + index as u32 * 4, *word)?;
                        }
                        result = self.ge.stack_depth() as u32;
                    } else {
                        result = BAD_ARGUMENT;
                    }
                } else {
                    result = self.ge.stack_depth() as u32;
                }
            }
            ("sceGe_user", 0x57c8_945b) => {
                let matrix = self.ge.matrix(args[0])?;
                memory.check_range(args[1], matrix.len() * 4)?;
                for (index, value) in matrix.iter().enumerate() {
                    memory.write_u32(args[1] + index as u32 * 4, value.to_bits())?;
                }
            }
            ("sceGe_user", 0x438a_385a) => {
                memory.check_range(args[0], 2048)?;
                for (index, value) in self.ge.save_context().iter().enumerate() {
                    memory.write_u32(args[0] + index as u32 * 4, *value)?;
                }
            }
            ("sceGe_user", 0x0bf6_08fb) => {
                memory.check_range(args[0], 2048)?;
                let mut context = [0; 512];
                for (index, word) in context.iter_mut().enumerate() {
                    *word = memory.read_u32(args[0] + index as u32 * 4)?;
                }
                self.ge.restore_context(&context);
            }
            ("sceGe_user", 0xa4fc_06a4) => {
                if let Some(id) = (0..16).find(|id| !self.ge_callbacks.contains_key(id)) {
                    let callbacks = [
                        memory.read_u32(args[0])?,
                        memory.read_u32(args[0] + 4)?,
                        memory.read_u32(args[0] + 8)?,
                        memory.read_u32(args[0] + 12)?,
                    ];
                    self.ge_callbacks.insert(id, callbacks);
                    result = id;
                } else {
                    result = NO_MEMORY;
                }
            }
            ("sceGe_user", 0x05db_22ce) => {
                if self.ge_callbacks.remove(&args[0]).is_none() {
                    result = UNKNOWN_UID;
                }
            }
            ("sceGe_user", 0xab49_e76a | 0x1c0d_95a6) => {
                result = self.enqueue_ge(import.nid == 0x1c0d_95a6, args, memory)?;
            }
            ("sceGe_user", 0xe0d6_8148) => {
                self.ge.update_stall(args[0], args[1])?;
                self.run_ge(memory, 4096)?;
            }
            ("sceGe_user", 0x5fb8_6ab0) => {
                self.ge.cancel(args[0])?;
            }
            ("sceGe_user", 0x4c06_e472) => {
                if let Some(id) = self.ge.current_list_id() {
                    self.ge.resume(id)?;
                    self.run_ge(memory, 4096)?;
                }
            }
            ("sceGe_user", 0x0344_4eb4 | 0xb287_bd61) => {
                self.run_ge(memory, 16384)?;
                let status = if import.nid == 0x0344_4eb4 {
                    self.ge.list_status(args[0])?
                } else if self.ge.is_idle() {
                    ListStatus::Done
                } else {
                    self.ge.list_status(self.ge.current_list_id().unwrap())?
                };
                let mode = if import.nid == 0x0344_4eb4 {
                    args[1]
                } else {
                    args[0]
                };
                let finish_pending = if import.nid == 0xb287_bd61 {
                    !self.ge_finish_barriers.is_empty()
                } else {
                    self.ge_finish_barriers.contains(&args[0])
                };
                if mode == 0
                    && (finish_pending
                        || !matches!(status, ListStatus::Done | ListStatus::Cancelled))
                {
                    if !self.can_block_wait(self.current) {
                        result = 0x8002_01a7;
                    } else {
                        cpu.jump(import.stub);
                        self.threads.get_mut(&self.current).unwrap().state =
                            ThreadState::Delayed(self.clock_us + 10);
                        schedule = true;
                    }
                } else {
                    result = status as u32;
                }
            }
            ("IoFileMgrForUser" | "StdioForUser", _) if crate::io::Io::supports(import) => {
                let callback_uid = if import.nid == 0xa12a_0514 && args[1] != 0 {
                    Some(args[1])
                } else if import.nid == 0x54f5_fb11
                    && matches!(args[1], 0x0241_5821 | 0x0201_5804)
                    && args[3] >= 4
                    && args[2] & 3 == 0
                    && memory.check_range(args[2], 4).is_ok()
                {
                    Some(memory.read_u32(args[2])?)
                } else {
                    None
                };
                let callback_wait = import.nid == 0x35db_d746;
                if callback_wait && !self.can_enable_wait_callbacks(self.current) {
                    result = 0x8002_0064;
                } else if callback_uid.is_some_and(|id| !self.callbacks.contains_key(&id)) {
                    result = 0x8002_01a1;
                } else {
                    let allowed = self.can_block_wait(self.current);
                    let call = self
                        .io
                        .invoke_at(import, cpu, memory, self.clock_us, allowed)?;
                    result = call.value;
                    if let Some(deadline) = call.wait_until {
                        cpu.jump(import.stub);
                        self.threads.get_mut(&self.current).unwrap().state =
                            ThreadState::Delayed(deadline);
                        if callback_wait {
                            self.enable_wait_callbacks(self.current);
                        }
                        schedule = true;
                    } else if callback_wait && result & 0x8000_0000 == 0 {
                        check_callbacks = true;
                    }
                }
                self.collect_io_callbacks();
            }

            (
                "SysMemUserForUser",
                0x7591_c7db | 0x3420_61e5 | 0xebd5_c3e6 | 0x315a_d3a0 | 0x057e_7380 | 0x91de_343c
                | 0x7893_f79a | 0x3566_9d4c | 0x1b42_17bc | 0x358c_a1bb,
            ) => self.compiled_sdk = args[0],
            ("SysMemUserForUser", 0xf77d_77cb) => self.compiler_version = args[0],
            ("SysMemUserForUser", 0xfc11_4573) => result = self.compiled_sdk,
            ("SysMemUserForUser", 0x3fc9_ae6a) => result = 0x0606_0010,
            ("SysMemUserForUser", 0xa291_f107) => result = self.allocator.largest(),
            ("SysMemUserForUser", 0xf919_f628) => result = self.allocator.total(),
            ("SysMemUserForUser", 0x237d_bd4f) => {
                if args[0] != 2 || args[3] == 0 || args[2] > 4 {
                    result = BAD_ARGUMENT;
                } else {
                    let alignment = if args[2] >= 3 { args[4] } else { 256 };
                    let fixed = (args[2] == 2).then_some(args[4]);
                    if let Some(block) =
                        self.allocator
                            .allocate(args[3], alignment, matches!(args[2], 1 | 4), fixed)
                    {
                        let id = self.uid();
                        self.blocks.insert(id, block);
                        result = id;
                    } else {
                        result = NO_MEMORY;
                    }
                }
            }
            ("SysMemUserForUser", 0xb6d6_1d02) => {
                if let Some(block) = self.blocks.remove(&args[0]) {
                    self.allocator.release(block);
                } else {
                    result = UNKNOWN_UID;
                }
            }
            ("SysMemUserForUser", 0x9d9a_5ba1) => {
                result = self.blocks.get(&args[0]).map_or(UNKNOWN_UID, |b| b.address)
            }
            ("ThreadManForUser", 0x446d_8de6) => {
                let name = read_string(memory, args[0], 32)?;
                if args[1] & 3 != 0
                    || memory.check_range(args[1], 4).is_err()
                    || !(8..=0x77).contains(&args[2])
                {
                    result = BAD_ARGUMENT;
                } else if let Some(stack) =
                    self.allocator.allocate(args[3].max(0x200), 256, true, None)
                {
                    if args[4] & 0x0010_0000 == 0 {
                        memory.fill(stack.address, stack.size as usize, 0xff)?;
                    }
                    let id = self.uid();
                    let mut context = Cpu::new(args[1]);
                    context.r[28] = self
                        .modules
                        .as_ref()
                        .and_then(|modules| modules.lookup(args[1]))
                        .and_then(|module| module.executable.gp)
                        .unwrap_or(self.gp);
                    context.r[29] = stack.address + stack.size - 512;
                    context.r[31] = THREAD_RETURN;
                    initialize_thread_area(memory, &mut context, stack, id)?;
                    self.dispatch_enabled = true;
                    schedule = true;
                    self.threads.insert(
                        id,
                        Thread {
                            id,
                            name,
                            priority: args[2],
                            initial_priority: args[2],
                            initial_gp: context.r[28],
                            wakeup_count: 0,
                            run_time_us: 0,
                            intr_preempt_count: 0,
                            thread_preempt_count: 0,
                            release_count: 0,
                            attributes: args[4] | 0x8000_00ff,
                            entry: args[1],
                            state: ThreadState::Dormant,
                            stack,
                            exit_status: 0x8002_01a2,
                            cpu: context,
                            module_start: None,
                            callback_wait: None,
                            callbacks_enabled: false,
                            wait_result: None,
                            suspended: false,
                        },
                    );
                    result = id;
                } else {
                    result = NO_MEMORY;
                }
            }
            ("ThreadManForUser", 0xf475_845d) => {
                result = self.start_guest_thread(args[0], args[1], args[2], memory)?;
                if result == 0 {
                    schedule =
                        self.threads[&args[0]].priority < self.threads[&self.current].priority;
                }
            }
            ("ThreadManForUser", 0xaa73_c935 | 0x809c_e29b) => {
                finish = Some((args[0], import.nid == 0x809c_e29b))
            }
            ("ThreadManForUser", 0x9fa0_3cd3) => {
                if args[0] == 0 || args[0] == self.current {
                    result = NOT_DORMANT;
                } else if let Some(thread) = self.threads.get(&args[0]) {
                    if matches!(thread.state, ThreadState::Dormant | ThreadState::Exited) {
                        self.finish_thread(args[0], 0x8002_01ac, true, memory)?;
                    } else {
                        result = NOT_DORMANT;
                    }
                } else {
                    result = UNKNOWN_THREAD;
                }
            }
            ("ThreadManForUser", 0x293b_45b8) => result = self.current,
            ("ThreadManForUser", 0x94aa_61ee) => result = self.threads[&self.current].priority,
            ("ThreadManForUser", 0x71bc_9871) => {
                let id = if args[0] == 0 { self.current } else { args[0] };
                let priority = if args[1] == 0 {
                    self.threads[&self.current].priority
                } else {
                    args[1]
                };
                if let Some(thread) = self.threads.get_mut(&id) {
                    // Hardware checks the stopped state before the priority
                    // range, and priority zero aliases the caller's priority.
                    // https://github.com/hrydgard/pspautotests/blob/master/tests/threads/threads/change.c
                    if matches!(thread.state, ThreadState::Dormant | ThreadState::Exited) {
                        result = 0x8002_01a2;
                    } else if !(8..=0x77).contains(&priority) {
                        result = 0x8002_0193;
                    } else {
                        thread.priority = priority;
                        schedule = true;
                    }
                } else {
                    result = UNKNOWN_THREAD;
                }
            }
            ("ThreadManForUser", 0xea74_8e31) => {
                let thread = self.threads.get_mut(&self.current).unwrap();
                thread.attributes = (thread.attributes & !args[0]) | args[1];
            }
            ("ThreadManForUser", 0x9123_54a7) => {
                let priority = if args[0] == 0 {
                    self.threads[&self.current].priority
                } else {
                    args[0]
                };
                if !(8..=0x77).contains(&priority) {
                    result = BAD_ARGUMENT;
                } else if priority == self.threads[&self.current].priority {
                    schedule = true;
                } else {
                    self.refresh_ready_sequences();
                    if let Some(id) = self
                        .threads
                        .values()
                        .filter(|t| t.state == ThreadState::Ready && t.priority == priority)
                        .min_by_key(|t| self.ready_sequences[&t.id])
                        .map(|t| t.id)
                    {
                        self.next_ready_sequence += 1;
                        self.ready_sequences.insert(id, self.next_ready_sequence);
                    }
                    schedule = priority < self.threads[&self.current].priority;
                }
            }
            ("ThreadManForUser", 0xd6da_4ba1) => {
                if args[0] == 0 {
                    result = 0x8002_0001;
                } else if args[1] >= 0x200 {
                    result = 0x8002_0191;
                } else {
                    let name = read_string(memory, args[0], 31)?;
                    let id = self.uid();
                    self.semaphores.insert(
                        id,
                        Semaphore {
                            name,
                            attributes: args[1],
                            initial: args[2] as i32,
                            count: args[2] as i32,
                            maximum: args[3] as i32,
                            waiters: VecDeque::new(),
                        },
                    );
                    result = id;
                }
            }
            ("ThreadManForUser", 0x28b6_489c) => {
                if self.semaphores.remove(&args[0]).is_some() {
                    let ids: Vec<_> = self.threads.values().filter(|thread| matches!(thread.effective_wait_state(), ThreadState::WaitingSema {id,..} if *id == args[0])).map(|t| t.id).collect();
                    for id in ids {
                        self.sync_wake(id, 0x8002_01b5, memory)?;
                        schedule = true;
                    }
                } else {
                    result = UNKNOWN_UID;
                }
            }
            ("ThreadManForUser", 0x3f53_e640) => {
                let mut waking = Vec::new();
                let waiting: Vec<_> = self
                    .threads
                    .values()
                    .filter(|t| matches!(t.effective_wait_state(), ThreadState::WaitingSema { id, .. } if *id == args[0]))
                    .map(|t| t.id)
                    .collect();
                if let Some(semaphore) = self.semaphores.get_mut(&args[0]) {
                    semaphore.waiters.retain(|id| waiting.contains(id));
                    // The waiting threads count against the maximum (SEMA_OVF).
                    let signal = args[1] as i32;
                    if i64::from(semaphore.count) + i64::from(signal) - semaphore.waiters.len() as i64
                        > i64::from(semaphore.maximum)
                    {
                        result = 0x8002_01ae;
                    } else {
                        semaphore.count += signal;
                        let mut waiters: Vec<_> = semaphore.waiters.iter().copied().collect();
                        if semaphore.attributes & 0x100 != 0 {
                            waiters.sort_by_key(|id| self.threads[id].priority);
                        }
                        for id in waiters {
                            if let Some(thread) = self.threads.get(&id)
                                && let ThreadState::WaitingSema { count, .. } =
                                    *thread.effective_wait_state()
                            {
                                if count as i32 > semaphore.count {
                                    break;
                                }
                                semaphore.count -= count as i32;
                                semaphore.waiters.retain(|&waiting| waiting != id);
                                waking.push(id);
                            }
                        }
                    }
                } else {
                    result = UNKNOWN_UID;
                }
                for id in waking {
                    self.sync_wake(id, 0, memory)?;
                    schedule = true;
                }
            }
            ("ThreadManForUser", 0x4e3a_1105 | 0x6d21_2bac | 0x58b1_f937) => {
                let callback = import.nid == 0x6d21_2bac;
                let poll = import.nid == 0x58b1_f937;
                if callback && !self.can_enable_wait_callbacks(self.current) {
                    result = 0x8002_0064;
                } else if !poll
                    && args[2] != 0
                    && (args[2] & 3 != 0 || memory.check_range(args[2], 4).is_err())
                {
                    result = BAD_ADDRESS;
                } else if args[1] as i32 <= 0 {
                    result = 0x8002_01bd;
                } else if let Some(semaphore) = self.semaphores.get(&args[0]) {
                    let wanted = args[1] as i32;
                    // A count is taken at once only when no thread waits before this one.
                    let queued = semaphore.waiters.iter().any(|&id| {
                        id != self.current
                            && self.threads.get(&id).is_some_and(|t| {
                                matches!(t.effective_wait_state(), ThreadState::WaitingSema { id, .. } if *id == args[0])
                            })
                    });
                    if !poll && wanted > semaphore.maximum {
                        result = 0x8002_01bd;
                    } else if wanted <= semaphore.count && !queued {
                        self.semaphores.get_mut(&args[0]).unwrap().count -= wanted;
                    } else if poll {
                        result = 0x8002_01ad;
                    } else if !self.can_block_wait(self.current) {
                        result = 0x8002_01a7;
                    } else if args[2] != 0 && memory.read_u32(args[2])? == 0 {
                        result = 0x8002_01a8;
                    } else {
                        self.sync_set_timeout(args[2], memory)?;
                        self.semaphores
                            .get_mut(&args[0])
                            .unwrap()
                            .waiters
                            .push_back(self.current);
                        self.threads.get_mut(&self.current).unwrap().state =
                            ThreadState::WaitingSema {
                                id: args[0],
                                count: args[1],
                            };
                        if callback {
                            self.enable_wait_callbacks(self.current);
                        }
                        schedule = true;
                    }
                } else {
                    result = UNKNOWN_UID;
                }
            }
            ("ThreadManForUser", 0xbc6f_ebc5) => {
                if let Some(semaphore) = self.semaphores.get(&args[0]) {
                    let length = memory.read_u32(args[1])?.min(56) as usize;
                    let mut status = [0u8; 56];
                    status[..4].copy_from_slice(&56u32.to_le_bytes());
                    let name = semaphore.name.as_bytes();
                    let size = name.len().min(31);
                    status[4..4 + size].copy_from_slice(&name[..size]);
                    for (offset, value) in [(36, semaphore.attributes), (40, semaphore.initial as u32), (44, semaphore.count as u32), (48, semaphore.maximum as u32), (52, self.threads.values().filter(|t| matches!(t.effective_wait_state(), ThreadState::WaitingSema { id, .. } if *id == args[0])).count() as u32)] {
                        status[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                    }
                    memory.load(args[1], &status[..length])?;
                } else {
                    result = UNKNOWN_UID;
                }
            }
            ("ThreadManForUser", 0x9ace_131e | 0x8282_6f70) => {
                let callback = import.nid == 0x8282_6f70;
                if callback && !self.can_enable_wait_callbacks(self.current) {
                    result = 0x8002_0064;
                } else if !self.can_block_wait(self.current) {
                    result = 0x8002_01a7;
                } else if self.threads[&self.current].wakeup_count != 0 {
                    self.threads.get_mut(&self.current).unwrap().wakeup_count -= 1;
                } else {
                    self.threads.get_mut(&self.current).unwrap().state = ThreadState::Sleeping;
                    if callback {
                        self.enable_wait_callbacks(self.current);
                    }
                    schedule = true;
                }
            }
            ("ThreadManForUser", 0xd59e_ad2f) => {
                if args[0] == self.current {
                    result = 0x8002_0197;
                } else if let Some(thread) = self.threads.get_mut(&args[0]) {
                    if *thread.effective_wait_state() == ThreadState::Sleeping {
                        self.complete_wait(args[0], 0);
                        schedule = true;
                    } else {
                        thread.wakeup_count = thread.wakeup_count.wrapping_add(1);
                    }
                } else {
                    result = UNKNOWN_THREAD;
                }
            }
            ("ThreadManForUser", 0x278c_0df5 | 0x840e_8133) => {
                let callback = import.nid == 0x840e_8133;
                if callback && !self.can_enable_wait_callbacks(self.current) {
                    result = 0x8002_0064;
                } else if args[0] == 0 || args[0] == self.current {
                    result = 0x8002_0197;
                } else if args[1] != 0
                    && (args[1] & 3 != 0 || memory.check_range(args[1], 4).is_err())
                {
                    result = BAD_ADDRESS;
                } else if let Some(thread) = self.threads.get(&args[0]) {
                    if matches!(thread.state, ThreadState::Exited | ThreadState::Dormant) {
                        result = thread.exit_status;
                        check_callbacks = callback;
                    } else if !self.can_block_wait(self.current) {
                        result = 0x8002_01a7;
                    } else if args[1] != 0 && memory.read_u32(args[1])? == 0 {
                        result = 0x8002_01a8;
                    } else {
                        self.sync_set_timeout(args[1], memory)?;
                        self.threads.get_mut(&self.current).unwrap().state =
                            ThreadState::WaitingThread(args[0]);
                        if callback {
                            self.enable_wait_callbacks(self.current);
                        }
                        schedule = true;
                    }
                } else {
                    result = UNKNOWN_THREAD;
                }
            }
            ("ThreadManForUser", 0xcead_eb47 | 0x68da_9e36) => {
                let callback = import.nid == 0x68da_9e36;
                if callback && !self.can_enable_wait_callbacks(self.current) {
                    result = 0x8002_0064;
                } else if !self.can_block_wait(self.current) {
                    result = 0x8002_01a7;
                } else {
                    self.threads.get_mut(&self.current).unwrap().state =
                        ThreadState::Delayed(self.clock_us.saturating_add(u64::from(args[0])));
                    if callback {
                        self.enable_wait_callbacks(self.current);
                    }
                    schedule = true;
                }
            }
            ("ThreadManForUser", 0x369e_d59d) => result = self.clock_us as u32,
            ("ThreadManForUser", 0x82bc_5777) => {
                result = self.clock_us as u32;
                cpu.r[3] = (self.clock_us >> 32) as u32;
            }
            ("ThreadManForUser", 0xdb73_8f35) => {
                if args[0] == 0 {
                    result = BAD_ADDRESS;
                } else {
                    memory.load(args[0], &self.clock_us.to_le_bytes())?;
                }
            }
            ("LoadExecForUser", 0x0557_2a5f | 0x2ac9_954b) => {
                self.exit_status = Some(if import.nid == 0x0557_2a5f {
                    0
                } else {
                    args[0]
                })
            }
            ("LoadExecForUser", 0x4ac5_7943) => {
                if self.callbacks.contains_key(&args[0]) {
                    self.exit_callback = Some(args[0]);
                } else {
                    result = UNKNOWN_UID;
                }
            }
            ("ModuleMgrForUser", 0xd8b7_3127) => {
                let address = args[0] & 0x3fff_ffff;
                result = if self
                    .segments
                    .iter()
                    .any(|s| address >= s.address && address < s.address + s.size)
                {
                    0x10
                } else {
                    0x8002_012e
                };
            }
            ("Kernel_Library", 0x0929_68f4) => {
                result = u32::from(self.interrupts_enabled);
                self.interrupts_enabled = false;
            }
            ("Kernel_Library", 0x5f10_d406 | 0x3b84_732d) => {
                self.interrupts_enabled = args[0] & 1 != 0
            }
            ("Kernel_Library", 0x47a0_b729) => result = u32::from(args[0] & 1 == 0),
            ("Kernel_Library", 0xb552_49d2) => result = u32::from(self.interrupts_enabled),
            ("sceImpose", 0x24fd_7bcf) => {
                memory.write_u32(args[0], self.language)?;
                memory.write_u32(args[1], self.confirm_button)?;
            }
            ("sceImpose", 0x36aa_6e91) => {
                if args[0] > 11 || args[1] > 1 {
                    result = BAD_ARGUMENT;
                } else {
                    self.language = args[0];
                    self.confirm_button = args[1];
                }
            }
            ("sceImpose", 0x7218_9c48) => {
                if args[0] > 1 {
                    result = BAD_ARGUMENT;
                } else {
                    self.umd_popup = args[0];
                }
            }
            ("sceImpose", 0xe088_7bc8) => result = self.umd_popup,
            ("scePspNpDrm_user" | "sceNpDrm", nid) => result = self.io.npdrm(nid, args, memory)?,
            ("sceReg", nid) => result = self.registry_call(nid, args, memory)?,
            ("sceUtility", 0xa5da_2406) => {
                let value = match args[0] {
                    2 => Some(0),
                    3 => Some(1),
                    4 => Some(2),
                    5..=7 => Some(0),
                    8 => Some(self.language),
                    9 => Some(self.confirm_button),
                    _ => None,
                };
                if let Some(value) = value {
                    memory.write_u32(args[1], value)?;
                } else {
                    result = 0x8011_0103;
                }
            }
            // GetSystemParamString(id, buffer, size): the nickname (1) is the console owner's, as the
            // registry has it; it and its terminator must fit, and the rest of the buffer is zeroed.
            ("sceUtility", 0x34b7_8343) => {
                let size = args[2] as i32;
                if size > 0 && memory.check_range(args[1], size as usize).is_err() {
                    result = u32::MAX;
                } else if args[0] != 1 {
                    result = 0x8011_0103;
                } else if size <= OWNER_NAME.len() as i32 {
                    result = 0x8011_0102;
                } else {
                    let mut bytes = OWNER_NAME.as_bytes().to_vec();
                    bytes.resize(size as usize, 0);
                    memory.load(args[1], &bytes)?;
                }
            }
            _ => unreachable!("Psp only dispatches imports that Kernel::supports accepts"),
        }
        if was_running
            && let Some(thread) = self.threads.get_mut(&self.current)
            && !matches!(
                thread.state,
                ThreadState::Running
                    | ThreadState::Ready
                    | ThreadState::Dormant
                    | ThreadState::Exited
            )
        {
            thread.release_count = thread.release_count.wrapping_add(1);
        }
        if !deferred {
            cpu.r[2] = result;
            self.record_hle_call(HleCall {
                thread: self.current,
                library: import.library.clone(),
                nid: import.nid,
                args,
                result,
            });
        }
        if let Some((status, delete)) = finish {
            self.finish_current(cpu, status, delete, memory)?;
        } else {
            if check_callbacks {
                self.start_callback(cpu);
            }
            self.dispatch_interrupts(cpu, memory)?;
            schedule |= self.callbacks_prepare_ready();
            self.reschedule_pending |= schedule;
            if self.reschedule_pending && self.thread_dispatch_allowed() {
                self.reschedule_pending = false;
                self.schedule(cpu, memory)?;
            }
        }
        Ok(())
    }

    pub fn handle_return(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        self.finish_current(cpu, cpu.r[2], false, memory)
    }

    fn enqueue_ge(
        &mut self,
        head: bool,
        args: [u32; 6],
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        let (context, count, stacks) = if args[3] == 0 {
            (None, 0, None)
        } else {
            if args[3] & 3 != 0 || memory.check_range(args[3], 8).is_err() {
                return Ok(BAD_ADDRESS);
            }
            let size = memory.read_u32(args[3])?;
            if size != 8 && size != 16 {
                return Ok(BAD_ARGUMENT);
            }
            if memory.check_range(args[3], size as usize).is_err() {
                return Ok(BAD_ADDRESS);
            }
            let context = memory.read_u32(args[3] + 4)?;
            let (count, stacks) = if size == 16 {
                (
                    memory.read_u32(args[3] + 8)?,
                    memory.read_u32(args[3] + 12)?,
                )
            } else {
                (0, 0)
            };
            (
                (context != 0).then_some(context),
                count,
                (stacks != 0).then_some(stacks),
            )
        };
        if count >= 256 || (count != 0 && stacks.is_none()) {
            return Ok(BAD_ARGUMENT);
        }
        if args[0] & 3 != 0 || args[1] & 3 != 0 {
            return Ok(BAD_ADDRESS);
        }
        if memory.check_range(args[0], 4).is_err()
            || context.is_some_and(|address| {
                address & 3 != 0 || memory.check_range(address, 2048).is_err()
            })
            || stacks.is_some_and(|address| {
                address & 3 != 0 || memory.check_range(address, count as usize * 32).is_err()
            })
        {
            return Ok(BAD_ADDRESS);
        }
        let id = if head {
            self.ge.enqueue_head(args[0], args[1])?
        } else {
            self.ge.enqueue(args[0], args[1])?
        };
        self.ge.configure_list(id, context, count, stacks)?;
        if self.ge_callbacks.contains_key(&args[2]) {
            self.ge_list_callbacks.insert(id, args[2]);
        }
        self.run_ge(memory, 4096)?;
        Ok(id)
    }

    fn run_ge(&mut self, memory: &mut Memory, budget: usize) -> Result<(), GeError> {
        if !self.ge_finish_barriers.is_empty() {
            return Ok(());
        }
        // Callback registrations may change while an enqueued list is stalled.
        // Keep FINISH acknowledgement consistent with the handler used at dispatch.
        for (&id, callback_id) in &self.ge_list_callbacks {
            let enabled = self
                .ge_callbacks
                .get(callback_id)
                .is_some_and(|callback| callback[2] != 0);
            self.ge.set_finish_callback(id, enabled)?;
            if enabled {
                self.ge_finish_expected.insert(id);
            } else {
                self.ge_finish_expected.remove(&id);
            }
        }
        let mut left = budget;
        while left != 0 {
            let run = self.ge.run(memory, left)?;
            left -= run.commands;
            match run.reason {
                GeStop::Finished { id, signal } | GeStop::Signal { id, signal, .. } => {
                    let finish = matches!(run.reason, GeStop::Finished { .. });
                    let resume = matches!(run.reason, GeStop::Signal { behavior: 1, .. });
                    let offset = if finish { 2 } else { 0 };
                    let callback = self
                        .ge_list_callbacks
                        .get(&id)
                        .and_then(|cb| self.ge_callbacks.get(cb))
                        .copied();
                    if let Some(callback) = callback.filter(|callback| callback[offset] != 0) {
                        self.ge_pending.push_back(GeCallback {
                            list: id,
                            entry: callback[offset],
                            signal: u32::from(signal),
                            argument: callback[offset + 1],
                            resume,
                            finish,
                        });
                        if finish {
                            self.ge_finish_barriers.insert(id);
                            break;
                        }
                        if resume {
                            break;
                        }
                    } else {
                        if resume {
                            self.ge.resume(id)?;
                        }
                        if finish && self.ge_finish_expected.remove(&id) {
                            self.ge.complete_finish(id, memory)?;
                        }
                    }
                    if finish {
                        self.ge_list_callbacks.remove(&id);
                    }
                }
                _ => break,
            }
            if run.commands == 0 {
                break;
            }
        }
        Ok(())
    }

    fn dispatch_ge_callback(&mut self, cpu: &mut Cpu) {
        if !self.interrupts_enabled
            || self
                .callback_frames
                .iter()
                .any(|frame| frame.thread == self.current && frame.callback == 0)
        {
            return;
        }
        if let Some(action) = self.ge_pending.pop_front() {
            cpu.clear_reservation();
            if let Some(thread) = self.threads.get_mut(&self.current)
                && !matches!(thread.state, ThreadState::Running | ThreadState::Ready)
                && thread.callback_wait.is_none()
            {
                thread.callback_wait = Some(thread.state.clone());
                thread.state = ThreadState::Running;
            }
            if let Some(thread) = self.threads.get_mut(&self.current) {
                thread.state = ThreadState::Running;
            }
            self.callback_frames.push(CallbackFrame {
                thread: self.current,
                callback: 0,
                context: cpu.clone(),
            });
            self.ge_callback_actions
                .entry(self.current)
                .or_default()
                .push(action);
            cpu.r[4] = action.signal;
            cpu.r[5] = action.argument;
            cpu.r[25] = action.entry;
            cpu.r[28] = self
                .modules
                .as_ref()
                .and_then(|modules| modules.lookup(action.entry))
                .and_then(|module| module.executable.gp)
                .unwrap_or(cpu.r[28]);
            cpu.r[31] = CALLBACK_RETURN;
            cpu.jump(action.entry);
        }
    }

    fn finish_ge_callback(&mut self, thread: u32, memory: &Memory) -> Result<(), GeError> {
        if let Some(action) = self
            .ge_callback_actions
            .get_mut(&thread)
            .and_then(|actions| actions.pop())
        {
            if action.resume {
                self.ge.resume(action.list)?;
            }
            if action.finish {
                self.ge.complete_finish(action.list, memory)?;
                self.ge_finish_barriers.remove(&action.list);
                self.ge_finish_expected.remove(&action.list);
                self.ge_list_callbacks.remove(&action.list);
            }
        }
        Ok(())
    }

    pub fn pump_ge(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        self.run_ge(memory, 256)?;
        self.dispatch_interrupts(cpu, memory)?;
        Ok(())
    }

    pub fn enter_module_function(&mut self, cpu: &mut Cpu, entry: u32, gp: u32) {
        self.function_frames
            .entry(self.current)
            .or_default()
            .push(FunctionFrame {
                gp: cpu.r[28],
                ra: cpu.r[31],
            });
        cpu.r[25] = entry;
        cpu.r[28] = gp;
        cpu.r[31] = MODULE_FUNCTION_RETURN;
        cpu.jump(entry);
    }

    pub fn return_module_function(&mut self, cpu: &mut Cpu) -> Result<(), KernelError> {
        let frame = self
            .function_frames
            .get_mut(&self.current)
            .and_then(|frames| frames.pop())
            .ok_or(KernelError::State(
                "module function returned without a caller",
            ))?;
        cpu.r[28] = frame.gp;
        cpu.r[31] = frame.ra;
        cpu.jump(frame.ra);
        Ok(())
    }

    fn finish_current(
        &mut self,
        cpu: &mut Cpu,
        status: u32,
        delete: bool,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        if !self.dispatch_enabled {
            return Err(KernelError::State(
                "thread return/legacy exit with dispatch suspended is unmeasured",
            ));
        }
        self.threads.get_mut(&self.current).unwrap().cpu = cpu.clone();
        self.finish_thread(self.current, status, delete, memory)?;
        self.schedule(cpu, memory)?;
        if self
            .threads
            .values()
            .all(|thread| matches!(thread.state, ThreadState::Exited | ThreadState::Dormant))
        {
            self.exit_status = Some(status);
        }
        Ok(())
    }

    fn refresh_ready_sequences(&mut self) {
        self.ready_sequences.retain(|id, _| {
            self.threads
                .get(id)
                .is_some_and(|thread| thread.state == ThreadState::Ready)
        });
        let mut missing: Vec<_> = self
            .threads
            .values()
            .filter(|thread| {
                thread.state == ThreadState::Ready
                    && thread.id != self.current
                    && !self.ready_sequences.contains_key(&thread.id)
            })
            .map(|thread| thread.id)
            .collect();
        if self
            .threads
            .get(&self.current)
            .is_some_and(|thread| thread.state == ThreadState::Ready)
            && !self.ready_sequences.contains_key(&self.current)
        {
            missing.push(self.current);
        }
        for id in missing {
            self.next_ready_sequence += 1;
            self.ready_sequences.insert(id, self.next_ready_sequence);
        }
    }

    fn next_ready_thread(&mut self) -> Option<u32> {
        self.refresh_ready_sequences();
        self.threads
            .values()
            .filter(|thread| thread.state == ThreadState::Ready && !thread.suspended)
            .min_by_key(|thread| (thread.priority, self.ready_sequences[&thread.id]))
            .map(|thread| thread.id)
    }

    fn schedule(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        self.schedule_inner(cpu, memory, false)
    }

    fn schedule_inner(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
        from_interrupt: bool,
    ) -> Result<(), KernelError> {
        if !self.thread_dispatch_allowed() {
            self.reschedule_pending = true;
            self.msgpipe_poll_timeouts(memory)?;
            self.sync_poll_timeouts(memory)?;
            self.dispatch_interrupts(cpu, memory)?;
            return Ok(());
        }
        let old = self.current;
        let preempted = self
            .threads
            .get(&old)
            .is_some_and(|thread| thread.state == ThreadState::Running);
        cpu.clear_reservation();
        self.msgpipe_poll_timeouts(memory)?;
        self.sync_poll_timeouts(memory)?;
        if let Some(thread) = self.threads.get_mut(&self.current) {
            thread.cpu = cpu.clone();
            if thread.state == ThreadState::Running {
                thread.state = ThreadState::Ready;
            }
        }
        if self
            .threads
            .values()
            .all(|thread| matches!(thread.state, ThreadState::Dormant | ThreadState::Exited))
        {
            return Ok(());
        }
        self.callbacks_prepare_ready();
        if self.dispatch_interrupts(cpu, memory)? {
            return Ok(());
        }
        let mut next = self.next_ready_thread();
        let mut drained_at = None;
        while next.is_none() {
            let Some(deadline) = self
                .threads
                .values()
                .filter_map(|t| {
                    if let ThreadState::Delayed(d) = t.effective_wait_state() {
                        Some(*d)
                    } else {
                        None
                    }
                })
                .chain(self.sync_next_deadline())
                .chain(self.msgpipe_next_deadline())
                .chain(self.io.next_async_deadline())
                .chain(
                    self.interrupts_enabled
                        .then(|| self.interrupts.deadline())
                        .flatten(),
                )
                .chain(
                    self.interrupts_enabled
                        .then(|| self.timer_next_deadline())
                        .flatten(),
                )
                .chain(
                    self.interrupts_enabled
                        .then(|| self.alarm_next_deadline())
                        .flatten(),
                )
                .min()
            else {
                break;
            };
            let wake_at = self.clock_us.max(deadline);
            // Drain already-due events once (including DelayThread(0)). A
            // stale deadline must not make an idle scheduler spin forever.
            if drained_at == Some(wake_at) {
                break;
            }
            drained_at = Some(wake_at);
            self.clock_us = wake_at;
            self.audio.advance(self.clock_us);
            self.io.advance(self.clock_us);
            self.collect_io_callbacks();
            self.advance_interrupts();
            self.msgpipe_poll_timeouts(memory)?;
            self.sync_poll_timeouts(memory)?;
            self.wake_delayed();
            self.callbacks_prepare_ready();
            if self.dispatch_interrupts(cpu, memory)? {
                return Ok(());
            }
            next = self.next_ready_thread();
            // A completed I/O request may have no waiting thread or callback.
            // Reconsider the remaining deadlines before reporting Waiting.
        }
        if let Some(id) = next {
            if id != old
                && preempted
                && let Some(thread) = self.threads.get_mut(&old)
            {
                if from_interrupt {
                    thread.intr_preempt_count = thread.intr_preempt_count.wrapping_add(1);
                } else {
                    thread.thread_preempt_count = thread.thread_preempt_count.wrapping_add(1);
                }
            }
            self.ready_sequences.remove(&id);
            self.current = id;
            let thread = self.threads.get_mut(&id).unwrap();
            thread.state = ThreadState::Running;
            *cpu = thread.cpu.clone();
            cpu.clear_reservation();
            self.resume_wait_result(cpu);
            self.dispatch_wait_callback(cpu, memory)?;
        }
        Ok(())
    }

    pub fn poll_scheduler(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<(), KernelError> {
        self.io.advance(self.clock_us);
        self.collect_io_callbacks();
        if self.dispatch_interrupts(cpu, memory)? {
            return Ok(());
        }
        self.reschedule_pending |= self.msgpipe_poll_timeouts(memory)?;
        self.reschedule_pending |= self.sync_poll_timeouts(memory)?;
        self.reschedule_pending |= self.callbacks_prepare_ready();
        if self.reschedule_pending && self.thread_dispatch_allowed() {
            self.reschedule_pending = false;
            self.schedule_inner(cpu, memory, true)?;
        }
        Ok(())
    }
}

// The user thread area occupies 256 bytes at the stack top. Sony's C runtime
// accesses it through k0; it must survive ordinary argument/stack writes.
fn initialize_thread_area(
    memory: &mut Memory,
    cpu: &mut Cpu,
    stack: Block,
    id: u32,
) -> Result<(), MemoryError> {
    let address = stack.address + stack.size - 256;
    cpu.fpu.fcr31 = 0x0000_0e00;
    cpu.r[25] = cpu.pc;
    cpu.r[26] = address;
    memory.fill(address, 256, 0)?;
    memory.write_u32(address + 0xc0, id)?;
    memory.write_u32(address + 0xc8, stack.address)?;
    memory.write_u32(address + 0xf8, u32::MAX)?;
    memory.write_u32(address + 0xfc, u32::MAX)?;
    memory.write_u32(stack.address, id)?;
    Ok(())
}

pub fn read_string(memory: &Memory, address: u32, limit: usize) -> Result<String, MemoryError> {
    let mut bytes = Vec::new();
    for offset in 0..limit {
        let byte = memory.read_u8(address.wrapping_add(offset as u32))?;
        if byte == 0 {
            break;
        }
        bytes.push(byte);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
