//! Initial EE kernel HLE for direct ELF boot. No BIOS image or host I/O.
//!
//! ABI/layout references (not implementation dependencies):
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/startup/src/crt0.c
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/startup/include/startup.h
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/include/kernel.h
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/include/syscallnr.h
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/getkernel.c
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/alarm.c
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/include/osd_config.h
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/include/sifdma.h
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/include/deci2.h
//! - https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/deci2.c
//! - https://github.com/rickgaiser/kernelloader/blob/master/TGE/sbios/sifdma.c
//! - https://github.com/rickgaiser/kernelloader/blob/master/TGE/sbios/cache.S
//! - https://github.com/rickgaiser/kernelloader/blob/master/TGE/sbios/misc.c
//! - https://github.com/jpd002/Play-/blob/master/Source/ee/PS2OS.cpp
//!
//! Scheduling is deterministic at syscall and interrupt-return boundaries.
//! Device time and IRQ conditions come from the machine bus. There is no
//! preemptive time slice, firmware patch body emulation or guest-visible saved
//! thread context record yet. Unsupported services report their number/arguments.
//! Guest buffers use the CPU data-cache/translation view; private DMA staging
//! remains physical RAM. D-cache and COP0 are machine state across scheduling.
//! FlushCache0 follows open TGE SBIOS writeback+invalidate,1/3 discard data,2
//! leaves data unchanged. Instruction fetch has no retained instruction cache;
//! this functional BIOS does not claim Sony firmware register clobbers/timing.

use crate::memory::{RAM_SIZE, ram_offset};
use crate::{Cpu, CpuError, Executable, Memory, MemoryError};
use std::{collections::VecDeque, fmt};

const CONTEXT_RESERVE: u32 = 0x2a0;
const BOOT_PAGE: u32 = 4096;
const BOOT_ALLOCATION: u32 = 0x8000; // args/table/stubs, SIF descriptors, 16 KiB IRQ stack
const DISPATCHER: u32 = 0x2f0;
const INTERRUPT_RETURN: i32 = -0x4000;
const ARGUMENT_BYTES: usize = 324;
const MAX_THREADS: usize = 256;
const MAX_SEMAPHORES: usize = 256;
const SIF_TAGS: usize = 31;
const SIF_TX: u32 = 0x1000_c400;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct SifBatch {
    id: u32,
    first: usize,
    tags: usize,
}

impl SifBatch {
    fn contains(self, index: usize) -> bool {
        (index + SIF_TAGS - self.first) % SIF_TAGS < self.tags
    }

    fn last(self) -> usize {
        (self.first + self.tags - 1) % SIF_TAGS
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SifDma {
    tag_base: u32,
    staging_base: u32,
    cursor: usize,
    generation: u16,
    used: usize,
    active: Option<SifBatch>,
    queued: VecDeque<SifBatch>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SifTransfer {
    source: u32, // physical EE address, bit31 selects scratchpad
    destination: u32,
    qwc: u32,
    attr: u32,
    prefix: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelError {
    Memory(MemoryError),
    Cpu(CpuError),
    Invalid { number: i32, reason: &'static str },
    Unsupported { number: i32, args: [u32; 5] },
    NoRunnableThread,
    Exited { status: i32 },
}

impl From<MemoryError> for KernelError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl From<CpuError> for KernelError {
    fn from(error: CpuError) -> Self {
        match error {
            CpuError::Memory(error) => Self::Memory(error),
            error => Self::Cpu(error),
        }
    }
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::Cpu(error) => error.fmt(f),
            Self::Invalid { number, reason } => {
                write!(f, "invalid EE kernel syscall {number:#x}: {reason}")
            }
            Self::Unsupported { number, args } => write!(
                f,
                "unsupported EE kernel syscall {number:#x}, args={args:#010x?}"
            ),
            Self::NoRunnableThread => write!(
                f,
                "EE kernel has no runnable thread (no interrupt/timer source implemented)"
            ),
            Self::Exited { status } => write!(f, "EE program already exited with status {status}"),
        }
    }
}

impl std::error::Error for KernelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory(error) => Some(error),
            Self::Cpu(error) => Some(error),
            _ => None,
        }
    }
}

/// One EE thread as diagnostics see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadInfo {
    pub id: usize,
    pub priority: u32,
    /// running, ready, dormant, sleeping or semaphore.
    pub state: &'static str,
    /// The semaphore it waits on.
    pub semaphore: Option<u32>,
    pub suspended: bool,
    pub wakeups: u32,
    /// Its saved PC and return address; None for the running thread, whose
    /// registers are the CPU's.
    pub pc: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum State {
    Running,
    Ready,
    Dormant,
    Sleeping,
    Semaphore(u32),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Thread {
    context: Cpu,
    state: State,
    entry: u32,
    stack: u32,
    stack_size: u32,
    gp: u32,
    initial_priority: u32,
    priority: u32,
    attr: u32,
    option: u32,
    wakeups: u32,
    /// SuspendThread's: not run, whatever its state, until ResumeThread.
    suspended: bool,
    heap_end: u32,
    order: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Semaphore {
    count: u32,
    initial: u32,
    maximum: u32,
    attr: u32,
    option: u32,
    waiting: VecDeque<usize>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Handler {
    cause: u32,
    address: u32,
    arg: u32,
    gp: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Handlers {
    entries: Vec<Option<Handler>>,
    queue: VecDeque<usize>,
}

impl Handlers {
    fn new() -> Self {
        Self {
            entries: (0..129).map(|_| None).collect(),
            queue: VecDeque::new(),
        }
    }
    fn add(&mut self, handler: Handler, next: i32) -> Option<usize> {
        let position = match next {
            0 => 0,
            -1 => self.queue.len(),
            id if id > 0 => self.queue.iter().position(|&n| n == id as usize)?,
            _ => return None,
        };
        let id = (1..129).find(|&id| self.entries[id].is_none())?;
        self.entries[id] = Some(handler);
        self.queue.insert(position, id);
        Some(id)
    }
    fn remove(&mut self, cause: u32, id: usize) -> Option<i32> {
        if self.entries.get(id)?.as_ref()?.cause != cause {
            return None;
        }
        self.entries[id] = None;
        self.queue.retain(|&entry| entry != id);
        Some(
            self.entries
                .iter()
                .flatten()
                .filter(|handler| handler.cause == cause)
                .count() as i32,
        )
    }
    fn for_cause(&self, cause: u32) -> VecDeque<Handler> {
        self.queue
            .iter()
            .filter_map(|&id| self.entries[id].filter(|handler| handler.cause == cause))
            .collect()
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Interrupt {
    saved: Cpu,
    was_blocked: bool,
    remaining: VecDeque<Handler>,
}

/// kputs reads at most this much of its string.
const KPUTS_BYTES: usize = 4096;
/// The EE console keeps its newest bytes.
const CONSOLE_BYTES: usize = 64 * 1024;

/// Registered DECI2 endpoint. This initial model has no attached debugger
/// transport: sends report NOROUTE and receives report WOULDBLOCK.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Deci2Endpoint {
    pub protocol: u16,
    pub option: u32,
    pub handler: u32,
    pub user_area: u32,
    pub locked: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Kernel {
    occupied: Vec<(u32, u32, u32)>, // physical start, file end, memory end
    boot_region: (u32, u32),
    thread_return: u32,
    custom_return: u32,
    #[serde(with = "serde_big_array::BigArray")]
    custom_syscalls: [u32; 256],
    intc_handlers: Handlers,
    dmac_handlers: Handlers,
    legacy_timer_handler: Option<usize>,
    interrupt_return: u32,
    interrupt: Option<Interrupt>,
    pub interrupt_dispatches: u64,
    arguments: Vec<Vec<u8>>,
    threads: Vec<Option<Thread>>,
    semaphores: Vec<Option<Semaphore>>,
    current: usize,
    order: u64,
    exit_status: Option<i32>,
    calls: u64,
    cache_flushes: u64,
    osd_config: u32,
    /// The handlers a game set for exceptions, by cause code: 1–3 (TLB
    /// modified, load, store) through SetVTLBRefillHandler, 4–13 (address and
    /// bus errors, breakpoint, reserved instruction, coprocessor, overflow,
    /// trap) through SetVCommonHandler; 0 for none.
    exception_handlers: [u32; 14],
    osd_extended: [u8; 4],
    sif_system: [u32; 3],
    sif_dma: SifDma,
    deci2: Vec<Option<Deci2Endpoint>>,
    /// What kputs printed, the newest CONSOLE_BYTES, and how much in all.
    console: Vec<u8>,
    console_written: u64,
}

fn invalid(number: i32, reason: &'static str) -> KernelError {
    KernelError::Invalid { number, reason }
}

fn reg(cpu: &Cpu, index: usize) -> u32 {
    cpu.r[index] as u32
}

// An EE kernel scalar return writes low 64 bits and preserves the high half.
fn result(cpu: &mut Cpu, value: i32) {
    cpu.r[2] = (cpu.r[2] & (!0u128 << 64)) | u128::from(value as i64 as u64);
}

fn pointer(cpu: &mut Cpu, index: usize, value: u32) {
    cpu.r[index] = (cpu.r[index] & (!0u128 << 64)) | u128::from(value);
}

fn overlaps(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 < a.1 && b.0 < b.1 && a.0 < b.1 && b.0 < a.1
}

impl Kernel {
    /// Boot args are NUL-separated byte strings. An optional final NUL is
    /// accepted; empty input means argc=0. The guest sargs allocation is 324B.
    pub fn boot(
        cpu: &mut Cpu,
        memory: &mut Memory,
        exec: &Executable,
        args: &[u8],
    ) -> Result<Self, KernelError> {
        let arguments = parse_arguments(args)?;
        let mut occupied = Vec::new();
        memory.check_range(exec.entry, 4)?;
        for segment in &exec.segments {
            if segment.file_size > segment.memory_size {
                return Err(invalid(0, "executable file range exceeds its allocation"));
            }
            let start = ram_offset(segment.address, segment.memory_size as usize)
                .ok_or(invalid(0, "executable segment is outside RAM"))?
                as u32;
            occupied.push((
                start,
                start + segment.file_size,
                start + segment.memory_size,
            ));
        }
        if occupied
            .iter()
            .any(|&(start, _, end)| overlaps((DISPATCHER, DISPATCHER + 28), (start, end)))
        {
            return Err(invalid(
                0,
                "executable overlaps the kernel syscall dispatcher",
            ));
        }
        occupied.push((DISPATCHER, DISPATCHER + 28, DISPATCHER + 28));
        let used: Vec<_> = occupied
            .iter()
            .map(|&(start, _, end)| (start, end))
            .collect();
        // The kernel's low RAM keeps boot arguments out of legal retail
        // stacks that extend all the way to 0x02000000.
        let boot_base = free_region(&used, 0x0007_0000, BOOT_ALLOCATION)
            .or_else(|| free_region(&used, RAM_SIZE as u32, BOOT_ALLOCATION))
            .ok_or(invalid(
                0,
                "no RAM page is available for boot arguments and trampolines",
            ))?;
        let boot_end = boot_base + BOOT_ALLOCATION;
        let mut bytes = vec![0; BOOT_ALLOCATION as usize];
        // sargs_start: process id, then the argc/argv/payload block.
        let packed = pack_arguments(boot_base + 4, &arguments)?;
        bytes[4..4 + packed.len()].copy_from_slice(&packed);
        let thread_return = boot_base + 0x400;
        let process_return = boot_base + 0x420;
        let custom_return = boot_base + 0x440;
        let interrupt_return = boot_base + 0x480;
        // Guest functions returning normally enter real HLE syscalls.
        for (offset, words) in [
            (0x400, [0x2403_0023u32, 0x0000_000c, 0x0000_000d, 0]),
            (
                0x420,
                [0x0040_2021u32, 0x2403_0004, 0x0000_000c, 0x0000_000d],
            ),
        ] {
            for (index, word) in words.into_iter().enumerate() {
                bytes[offset + index * 4..offset + index * 4 + 4]
                    .copy_from_slice(&word.to_le_bytes());
            }
        }
        // Custom syscall handlers execute real guest code, returning through
        // a frame that restores the original RA and the post-SYSCALL PC.
        for (index, word) in [0xdfbf_0020u32, 0x8fba_0030, 0x27bd_0040, 0x0340_0008, 0]
            .into_iter()
            .enumerate()
        {
            bytes[0x440 + index * 4..0x444 + index * 4].copy_from_slice(&word.to_le_bytes());
        }
        for (index, word) in [0x2403_c000u32, 0x0000_000c, 0x0000_000d]
            .into_iter()
            .enumerate()
        {
            bytes[0x480 + index * 4..0x484 + index * 4].copy_from_slice(&word.to_le_bytes());
        }
        let table = (boot_base + 0x800) | 0x8000_0000;
        for index in 0..256usize {
            let address = (boot_base + 0x1000 + (index as u32) * 16) | 0x8000_0000;
            bytes[0x800 + index * 4..0x804 + index * 4].copy_from_slice(&address.to_le_bytes());
            for (at, word) in [0x2403_0000 | index as u32, 0x0000_000c, 0x03e0_0008, 0]
                .into_iter()
                .enumerate()
            {
                let offset = 0x1000 + index * 16 + at * 4;
                bytes[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        // Slot31 is the permanent NEXT around the 31 usable EE DMA tags.
        let sif_tag_base = boot_base + 0x2000;
        let wrap = (2u128 << 28) | (u128::from(sif_tag_base) << 32);
        bytes[0x21f0..0x2200].copy_from_slice(&wrap.to_le_bytes());
        let mut dispatcher = Vec::new();
        for word in [
            0x3c1a_0000 | (table >> 16),
            0x0003_d880,
            0x375a_0000 | (table & 0xffff),
            0x035b_d021,
            0x8f5a_0000,
            0x0340_0008,
            0,
        ] {
            dispatcher.extend_from_slice(&word.to_le_bytes());
        }
        memory.load(boot_base, &bytes)?;
        memory.load(DISPATCHER, &dispatcher)?;
        // Direct executable HLE begins after firmware initialization, not in
        // the reset ERL state. INTC/DMAC masks are enabled in CP0; individual
        // device lines retain their real hardware masks.
        cpu.cop0.r[12] = (cpu.cop0.r[12] & !6) | 0x10c01;
        cpu.jump(exec.entry);
        pointer(cpu, 4, boot_base);
        pointer(cpu, 28, exec.gp.unwrap_or(0));
        pointer(cpu, 29, boot_end - 0x20);
        pointer(cpu, 30, boot_end - 0x20);
        pointer(cpu, 31, process_return);
        let mut threads: Vec<Option<Thread>> = (0..MAX_THREADS).map(|_| None).collect();
        threads[1] = Some(Thread {
            context: cpu.clone(),
            state: State::Running,
            entry: exec.entry,
            stack: boot_base,
            stack_size: BOOT_ALLOCATION,
            gp: exec.gp.unwrap_or(0),
            initial_priority: 0,
            priority: 0,
            attr: 0,
            option: 0,
            wakeups: 0,
            suspended: false,
            heap_end: 0,
            order: 0,
        });
        Ok(Self {
            occupied,
            boot_region: (boot_base, boot_end),
            thread_return,
            custom_return,
            custom_syscalls: [0; 256],
            intc_handlers: Handlers::new(),
            dmac_handlers: Handlers::new(),
            legacy_timer_handler: None,
            interrupt_return,
            interrupt: None,
            interrupt_dispatches: 0,
            arguments,
            threads,
            semaphores: (0..MAX_SEMAPHORES).map(|_| None).collect(),
            current: 1,
            order: 0,
            exit_status: None,
            calls: 0,
            cache_flushes: 0,
            // Modern OSD2, English, 4:3, RGB, SPDIF enabled, UTC. These are
            // explicit HLE defaults, not a read from a console's NVRAM.
            osd_config: (1 << 16) | (1 << 13) | (1 << 4),
            exception_handlers: [0; 14],
            osd_extended: [0; 4],
            sif_system: [0; 3],
            sif_dma: SifDma {
                tag_base: sif_tag_base,
                staging_base: boot_base + 0x2200,
                cursor: SIF_TAGS - 1,
                generation: u16::MAX,
                used: 0,
                active: None,
                queued: VecDeque::new(),
            },
            deci2: (0..17).map(|_| None).collect(),
            console: Vec::new(),
            console_written: 0,
        })
    }

    pub fn exit_status(&self) -> Option<i32> {
        self.exit_status
    }
    pub fn syscalls(&self) -> u64 {
        self.calls
    }
    pub fn in_interrupt(&self) -> bool {
        self.interrupt.is_some()
    }
    pub fn interrupt_dispatches(&self) -> u64 {
        self.interrupt_dispatches
    }
    /// The handler a game set for exceptions of CAUSE, if any.
    pub fn exception_handler(&self, cause: u32) -> Option<u32> {
        let handler = *self.exception_handlers.get(cause as usize)?;
        (handler != 0).then_some(handler)
    }
    pub fn cache_flushes(&self) -> u64 {
        self.cache_flushes
    }
    /// Every thread that exists, by id.
    pub fn threads(&self) -> Vec<ThreadInfo> {
        self.threads
            .iter()
            .enumerate()
            .filter_map(|(id, t)| {
                let t = t.as_ref()?;
                let (state, semaphore) = match t.state {
                    State::Running => ("running", None),
                    State::Ready => ("ready", None),
                    State::Dormant => ("dormant", None),
                    State::Sleeping => ("sleeping", None),
                    State::Semaphore(id) => ("semaphore", Some(id)),
                };
                Some(ThreadInfo {
                    id,
                    priority: t.priority,
                    state,
                    semaphore,
                    suspended: t.suspended,
                    wakeups: t.wakeups,
                    pc: (t.state != State::Running).then(|| (t.context.pc, t.context.r[31] as u32)),
                })
            })
            .collect()
    }
    /// Saved register context for thread `id`, if present.
    pub fn thread_context(&self, id: usize) -> Option<&Cpu> {
        self.threads.get(id)?.as_ref().map(|t| &t.context)
    }
    /// Snapshot of every registered semaphore: (count, maximum, waiters).
    pub fn semaphores(&self) -> Vec<Option<(u32, u32, Vec<usize>)>> {
        self.semaphores
            .iter()
            .map(|s| s.as_ref().map(|s| (s.count, s.maximum, s.waiting.iter().copied().collect())))
            .collect()
    }
    /// Active INTC handlers: (cause, address, arg).
    pub fn intc_handlers(&self) -> Vec<(u32, u32, u32)> {
        self.intc_handlers
            .queue
            .iter()
            .filter_map(|&id| self.intc_handlers.entries[id])
            .map(|h| (h.cause, h.address, h.arg))
            .collect()
    }
    /// Active DMAC handlers: (cause, address, arg).
    pub fn dmac_handlers(&self) -> Vec<(u32, u32, u32)> {
        self.dmac_handlers
            .queue
            .iter()
            .filter_map(|&id| self.dmac_handlers.entries[id])
            .map(|h| (h.cause, h.address, h.arg))
            .collect()
    }
    /// The EE console kputs writes to: its newest bytes and how many in all.
    pub fn console(&self) -> (&[u8], u64) {
        (&self.console, self.console_written)
    }
    pub fn deci2_endpoint(&self, id: u32) -> Option<&Deci2Endpoint> {
        self.deci2.get(id as usize).and_then(Option::as_ref)
    }
    /// Software SIF registers belong to the EE command/RPC library. An IOP
    /// reset/real protocol event can update them explicitly through this API.
    pub fn sif_system_register(&self, number: u32) -> Option<u32> {
        let index = number.checked_sub(0x8000_0000)? as usize;
        self.sif_system.get(index).copied()
    }
    pub fn set_sif_system_register(&mut self, number: u32, value: u32) -> bool {
        let Some(index) = number.checked_sub(0x8000_0000).map(|index| index as usize) else {
            return false;
        };
        let Some(register) = self.sif_system.get_mut(index) else {
            return false;
        };
        *register = value;
        true
    }
    pub fn osd_config(&self) -> u32 {
        self.osd_config
    }
    pub fn set_osd_config(&mut self, config: u32) {
        self.osd_config = config;
    }
    pub fn current_thread(&self) -> u32 {
        self.current as u32
    }

    pub(crate) fn sif_dma_idle(&self) -> bool {
        self.sif_dma.active.is_none() && self.sif_dma.queued.is_empty()
    }

    /// Maintain the kernel-owned SIF1 source chains. Completion means that the
    /// real DMA6 channel accepted the stream, not that the IOP executed a command
    /// or returned an RPC response. Global DMA enable/suspend remain bus state.
    ///
    /// Batches use the published 31-slot ring and generation/start/count ID.
    /// This HLE conservatively releases a batch's slots together and queues
    /// subsequent batches, rather than patching a live hardware chain in place.
    pub fn advance_sif_dma(&mut self, memory: &mut Memory) -> Result<(), KernelError> {
        if self.sif_dma_idle() {
            return Ok(());
        }
        for _ in 0..=SIF_TAGS {
            let channel = memory.hardware.dma[6];
            if let Some(batch) = self.sif_dma.active {
                if channel.chcr & 0x100 != 0 || channel.qwc != 0 {
                    return Ok(());
                }
                let final_next = self.sif_dma.tag_base + (batch.last() as u32 + 1) * 16;
                if channel.chcr >> 28 & 7 == 0 && channel.tadr == final_next {
                    self.sif_dma.used -= batch.tags;
                    self.sif_dma.active = None;
                } else {
                    // TIE stops at an INT_I-marked intermediate REF. Preserve
                    // its real DMAC interrupt and continue the remaining chain.
                    let previous = channel.tadr.checked_sub(self.sif_dma.tag_base + 16);
                    let own_tag = previous
                        .filter(|offset| offset % 16 == 0)
                        .map(|offset| (offset / 16) as usize)
                        .is_some_and(|index| index < SIF_TAGS && batch.contains(index));
                    if own_tag && channel.chcr & 0xf000_0080 == 0xb000_0080 {
                        memory.write_u32(SIF_TX, channel.chcr | 0x100)?;
                        continue;
                    }
                    // An external stop or register rewrite is not evidence of
                    // completion. Leave the ID pending until hardware resumes.
                    return Ok(());
                }
            }
            if channel.chcr & 0x100 != 0 || channel.qwc != 0 {
                return Ok(());
            }
            let Some(batch) = self.sif_dma.queued.front().copied() else {
                return Ok(());
            };
            memory.write_u32(SIF_TX + 0x10, 0)?;
            memory.write_u32(SIF_TX + 0x20, 0)?;
            memory.write_u32(
                SIF_TX + 0x30,
                self.sif_dma.tag_base + batch.first as u32 * 16,
            )?;
            self.sif_dma.queued.pop_front();
            self.sif_dma.active = Some(batch);
            // SIF1 has a fixed source direction. TTE=0: the complete 16-byte
            // IOP destination tag is ordinary payload, ahead of rounded data.
            memory.write_u32(SIF_TX, 0x184)?;
        }
        Ok(())
    }

    fn sif_dma_status(&self, id: u32) -> i32 {
        if self.sif_dma.active.is_some_and(|batch| batch.id == id) {
            0
        } else if let Some(index) = self.sif_dma.queued.iter().position(|batch| batch.id == id) {
            index as i32 + 1
        } else {
            -1
        }
    }

    fn set_sif_dma(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
        number: i32,
    ) -> Result<u32, KernelError> {
        let count = reg(cpu, 5) as i32;
        if count <= 0 || count as usize > SIF_TAGS {
            return Ok(0);
        }
        let address = reg(cpu, 4);
        if address & 3 != 0 {
            return Err(invalid(
                number,
                "SIF DMA descriptor array is not aligned RAM",
            ));
        }
        cpu.check_guest(memory, address, count as usize * 16, false)?;
        let mut transfers = Vec::with_capacity(count as usize);
        let mut needed = 0;
        for index in 0..count as u32 {
            let descriptor = address + index * 16;
            let bytes = cpu.read_guest(memory, descriptor, 16)?;
            let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let source = word(0);
            let destination = word(4);
            let size = word(8) as i32;
            let attr = word(12);
            if size < 0 || destination & 3 != 0 {
                return Err(invalid(
                    number,
                    "negative SIF size or unaligned IOP destination",
                ));
            }
            // Public ps2sdk attributes: INT_I, INT_O and ERT. The separate
            // undocumented DMATAG mode has no established source-buffer ABI.
            if attr & !0x46 != 0 {
                return Err(KernelError::Unsupported {
                    number,
                    args: std::array::from_fn(|i| reg(cpu, 4 + i)),
                });
            }
            let qwc = (size as u32).div_ceil(16);
            if qwc > 7 + u32::from(u16::MAX) {
                return Err(invalid(number, "SIF transfer exceeds two-tag QWC capacity"));
            }
            let rounded = qwc as usize * 16;
            let translated = if rounded == 0 {
                0
            } else {
                cpu.guest_physical(source, false)?
            };
            let physical = if rounded == 0 {
                0
            } else if source & 15 != 0 {
                return Err(invalid(number, "SIF source is not quadword aligned"));
            } else if let Some(offset) = ram_offset(translated, rounded) {
                offset as u32
            } else if (0x7000_0000..0x7000_4000).contains(&translated)
                && rounded <= (0x7000_4000 - translated) as usize
            {
                0x8000_0000 | (translated & 0x3fff)
            } else {
                return Err(invalid(
                    number,
                    "rounded SIF source is outside RAM/scratchpad",
                ));
            };
            // A REF tag needs a physically contiguous backing. TLB mappings
            // may span pages, so validate each boundary before queue mutation.
            let mut offset = 0usize;
            while offset < rounded {
                let va = source
                    .checked_add(offset as u32)
                    .ok_or(invalid(number, "SIF source virtual range overflows"))?;
                if cpu.guest_physical(va, false)? != translated + offset as u32 {
                    return Err(invalid(number, "SIF source is not physically contiguous"));
                }
                offset += (4096 - (va as usize & 4095)).min(rounded - offset);
            }
            // The inline copy sees the dirty bytes of the processor's data cache but allocates no
            // line in it: a line pulled in here would hold the old bytes after the reply data,
            // which goes to RAM, arrives (Gradius V read an old RPC argument that way).
            let prefix = if qwc == 0 {
                Vec::new()
            } else {
                cpu.peek_guest(memory, source, qwc.min(7) as usize * 16)?
            };
            needed += if qwc > 7 { 2 } else { 1 };
            transfers.push(SifTransfer {
                source: physical,
                destination,
                qwc,
                attr,
                prefix,
            });
        }
        // Validate every descriptor and snapshot every inline source before
        // changing either the ring or the guest-visible return value.
        self.advance_sif_dma(memory)?;
        if needed > SIF_TAGS - self.sif_dma.used {
            return Ok(0);
        }
        let first = (self.sif_dma.cursor + 1) % SIF_TAGS;
        let generation = self.sif_dma.generation.wrapping_add(u16::from(first == 0));
        let id = (u32::from(generation) << 16) | (first as u32) << 8 | needed as u32;
        let mut slot = first;
        for (index, transfer) in transfers.iter().enumerate() {
            let staging = self.sif_dma.staging_base + slot as u32 * 128;
            let destination = transfer.destination & 0x00ff_ffff
                | if transfer.attr & 4 != 0 { 1 << 30 } else { 0 }
                | if transfer.attr & 0x40 != 0 {
                    1 << 31
                } else {
                    0
                };
            let header = u128::from(destination) | (u128::from(transfer.qwc * 4) << 32);
            memory.write_u128(staging, header)?;
            memory.load(staging + 16, &transfer.prefix)?;
            let terminal_id = if index + 1 == transfers.len() { 0 } else { 3 };
            let irq = if transfer.attr & 2 != 0 {
                1u128 << 31
            } else {
                0
            };
            if transfer.qwc > 7 {
                let tag = 8 | (3u128 << 28) | (u128::from(staging) << 32);
                memory.write_u128(self.sif_dma.tag_base + slot as u32 * 16, tag)?;
                slot = (slot + 1) % SIF_TAGS;
                let tag = u128::from(transfer.qwc - 7)
                    | (terminal_id << 28)
                    | irq
                    | (u128::from(transfer.source + 112) << 32);
                memory.write_u128(self.sif_dma.tag_base + slot as u32 * 16, tag)?;
            } else {
                let tag = u128::from(transfer.qwc + 1)
                    | (terminal_id << 28)
                    | irq
                    | (u128::from(staging) << 32);
                memory.write_u128(self.sif_dma.tag_base + slot as u32 * 16, tag)?;
            }
            slot = (slot + 1) % SIF_TAGS;
        }
        // Account for every physical wrap, including a two-tag descriptor.
        self.sif_dma.generation = self
            .sif_dma
            .generation
            .wrapping_add(((self.sif_dma.cursor + needed) / SIF_TAGS) as u16);
        self.sif_dma.cursor = (first + needed - 1) % SIF_TAGS;
        self.sif_dma.used += needed;
        self.sif_dma.queued.push_back(SifBatch {
            id,
            first,
            tags: needed,
        });
        self.advance_sif_dma(memory)?;
        Ok(id)
    }

    pub fn invoke(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        if let Some(status) = self.exit_status {
            return Err(KernelError::Exited { status });
        }
        let number = reg(cpu, 3) as i32;
        if number == INTERRUPT_RETURN
            && cpu.pc == self.interrupt_return + 8
            && self.interrupt.is_some()
        {
            return self.finish_interrupt(cpu);
        }
        if self.threads[self.current].is_none()
            && matches!(number, 0x20 | 0x2b | -0x2c | 0x3c | 0x3d | 0x3e)
        {
            return Err(invalid(number, "service requires a current thread"));
        }
        if self.interrupt.is_some() && matches!(number, 0x23 | 0x24 | 0x32 | 0x44) {
            return Err(invalid(number, "blocking service called from an interrupt"));
        }
        if let Some(index) = number
            .checked_abs()
            .map(|v| v as usize)
            .filter(|&i| i < self.custom_syscalls.len())
        {
            let address = self.custom_syscalls[index];
            if address == u32::MAX {
                return Err(KernelError::Unsupported {
                    number,
                    args: std::array::from_fn(|i| reg(cpu, 4 + i)),
                });
            }
            if address != 0 {
                let stack = reg(cpu, 29)
                    .checked_sub(64)
                    .ok_or(invalid(number, "custom syscall stack underflows"))?;
                if stack & 15 != 0 {
                    return Err(invalid(number, "custom syscall stack is unaligned"));
                }
                cpu.check_guest_code(memory, address)?;
                let mut frame = [0; 64];
                frame[32..40].copy_from_slice(&(cpu.r[31] as u64).to_le_bytes());
                frame[48..52].copy_from_slice(&cpu.pc.to_le_bytes());
                cpu.write_guest(memory, stack, &frame)?;
                pointer(cpu, 29, stack);
                pointer(cpu, 31, self.custom_return);
                pointer(cpu, 3, index as u32);
                cpu.jump(address);
                self.calls += 1;
                return Ok(());
            }
        }
        let mut rotate = false;
        match number {
            0x02 => {
                // ps2sdk SetGsCrt(s16 interlace, s16 mode, s16 field).
                // The supported analog presets program real GS mode bits;
                // the nominal clock generator consumes those same registers.
                let interlace = reg(cpu, 4) as u16 as i16;
                let mode = reg(cpu, 5) as u16 as i16;
                let field = reg(cpu, 6) as u16 as i16;
                if !(0..=1).contains(&interlace) || !(0..=1).contains(&field) {
                    return Err(invalid(0x02, "interlace and field must be zero or one"));
                }
                if !matches!(mode, 2 | 3) {
                    return Err(KernelError::Unsupported {
                        number,
                        args: std::array::from_fn(|index| reg(cpu, 4 + index)),
                    });
                }
                // Analog values from ps2sdk graph_mode.c smode1_values, with
                // PRST/SINT released and the existing RGB/YCrCb selection kept.
                // Custom SYNCH/SYNCV/PLL programming is outside this model.
                let smode1 = 4
                    | (32 << 3)
                    | (1 << 10)
                    | ((mode as u64) << 13)
                    | (4 << 21)
                    | (1 << 30)
                    | (1 << 32)
                    | (1 << 33)
                    | (1 << 34)
                    | (memory.gs.read_hw(0x10).unwrap() & (1 << 25));
                memory.write_u64(0x1200_0010, smode1)?;
                memory.write_u64(0x1200_0020, interlace as u64 | ((field as u64) << 1))?;
                // Void ABI: no manufactured scalar return value.
            }
            0x04 => {
                self.exit_status = Some(reg(cpu, 4) as i32);
                self.calls += 1;
                return Ok(());
            }
            0x0d | 0x0e => {
                // SetVTLBRefillHandler / SetVCommonHandler(cause, handler), as
                // Play! answers them: the handler is kept and its address
                // returned. Delivering an exception to it is not done yet; a
                // TLB miss or an address error still stops the machine.
                let (cause, handler) = (reg(cpu, 4), reg(cpu, 5));
                let causes = if number == 0x0d { 1..=3 } else { 4..=13 };
                if !causes.contains(&cause) || cause == 8 {
                    return Err(invalid(
                        number,
                        "exception handler for a cause it does not take",
                    ));
                }
                if handler != 0 {
                    if handler & 3 != 0 {
                        return Err(invalid(number, "exception handler is unaligned"));
                    }
                    cpu.check_guest_code(memory, handler)?;
                }
                self.exception_handlers[cause as usize] = handler;
                result(cpu, handler as i32);
            }
            0x10 | 0x12 => self.add_handler(cpu, memory, number == 0x12)?,
            0x11 | 0x13 => self.remove_handler(cpu, number == 0x13),
            0x14 | -0x1a => self.interrupt_mask(cpu, memory, false, true)?,
            0x15 | -0x1b => self.interrupt_mask(cpu, memory, false, false)?,
            0x16 | -0x1c => self.interrupt_mask(cpu, memory, true, true)?,
            0x17 | -0x1d => self.interrupt_mask(cpu, memory, true, false)?,
            0x20 => self.create_thread(cpu, memory)?,
            0x21 => self.delete_thread(cpu),
            0x22 => self.start_thread(cpu),
            0x23 | 0x24 => {
                self.threads[self.current].as_mut().unwrap().state = State::Dormant;
                if number == 0x24 {
                    self.threads[self.current] = None;
                }
            }
            0x29 | -0x2a => self.change_priority(cpu),
            0x2b | -0x2c => {
                let priority = reg(cpu, 4);
                if priority > 127 {
                    result(cpu, -1);
                } else {
                    result(cpu, priority as i32);
                    rotate = self.threads[self.current].as_ref().unwrap().priority == priority;
                    if !rotate
                        && let Some(id) = self
                            .threads
                            .iter()
                            .enumerate()
                            .filter_map(|(id, t)| {
                                t.as_ref()
                                    .filter(|t| {
                                        t.state == State::Ready
                                            && !t.suspended
                                            && t.priority == priority
                                    })
                                    .map(|t| (id, t.order))
                            })
                            .min_by_key(|(_, order)| *order)
                            .map(|(id, _)| id)
                    {
                        self.ready(id);
                    }
                }
            }
            0x2f | -0x2f => result(cpu, self.current as i32),
            0x30 | -0x31 => self.thread_status(cpu, memory)?,
            0x32 => {
                result(cpu, self.current as i32);
                let thread = self.threads[self.current].as_mut().unwrap();
                if thread.wakeups != 0 {
                    thread.wakeups -= 1;
                } else {
                    thread.state = State::Sleeping;
                }
            }
            0x33 | -0x34 => self.wakeup(cpu),
            0x35 | -0x36 => {
                if let Some(thread) = self
                    .threads
                    .get_mut(reg(cpu, 4) as usize)
                    .and_then(Option::as_mut)
                {
                    result(cpu, thread.wakeups as i32);
                    thread.wakeups = 0;
                } else {
                    result(cpu, -1);
                }
            }
            0x37 | -0x38 => self.suspend(cpu, number < 0, true),
            0x39 | -0x3a => self.suspend(cpu, number < 0, false),
            0x3c => self.setup_thread(cpu, memory)?,
            0x3d => self.setup_heap(cpu)?,
            0x3e => result(
                cpu,
                self.threads[self.current].as_ref().unwrap().heap_end as i32,
            ),
            0x40 => self.create_semaphore(cpu, memory)?,
            0x41 | -0x49 => self.delete_semaphore(cpu),
            0x42 | -0x43 => self.signal_semaphore(cpu),
            0x44 | 0x45 | -0x46 => self.wait_semaphore(cpu, number == 0x44),
            0x47 | -0x48 => self.semaphore_status(cpu, memory)?,
            0x4a => self.osd_config = cpu.read_guest_u32(memory, reg(cpu, 4))?,
            0x4b => cpu.write_guest_u32(memory, reg(cpu, 4), self.osd_config)?,
            0x6e | 0x6f => {
                let (address, size, offset) =
                    (reg(cpu, 4), reg(cpu, 5) as usize, reg(cpu, 6) as usize);
                if offset > self.osd_extended.len() || size > self.osd_extended.len() - offset {
                    return Err(invalid(
                        number,
                        "only the documented four-byte OSD2 record is implemented",
                    ));
                }
                if size != 0 {
                    if number == 0x6e {
                        self.osd_extended[offset..offset + size]
                            .copy_from_slice(&cpu.read_guest(memory, address, size)?);
                    } else {
                        cpu.write_guest(
                            memory,
                            address,
                            &self.osd_extended[offset..offset + size],
                        )?;
                    }
                }
            }
            // KSeg0(mode): the cache mode of the KSEG0 window, Config's K0 field.
            0x60 => cpu.cop0.r[16] = (cpu.cop0.r[16] & !7) | (reg(cpu, 4) & 7),
            // EnableCache/DisableCache(which): bit 0 is the data cache (Config.DC, bit 16), bit 1
            // the instruction cache (Config.IC, bit 17). Lines a disabled data cache holds stay
            // where they are, as on the console; the SDK's FlushCache is the way to write them out.
            0x61 | 0x62 => {
                let bits = (reg(cpu, 4) & 3) << 16;
                if number == 0x61 {
                    cpu.cop0.r[16] |= bits;
                } else {
                    cpu.cop0.r[16] &= !bits;
                }
            }
            0x63 | -0x67 => {
                let Some(value) = cpu.cop0.read(reg(cpu, 4) as usize) else {
                    return Err(invalid(number, "unknown COP0 register"));
                };
                result(cpu, value as i32);
            }
            0x64 | -0x68 => {
                if reg(cpu, 4) > 3 {
                    return Err(invalid(number, "unknown cache operation"));
                }
                // SDK operation 0 writes back D-cache; our native BIOS follows
                // the open TGE SBIOS full-bank DXWBIN sequence. Operations
                // 1/3 explicitly discard D-cache. Instruction fetch has no
                // retained cache state, so instruction-only2 leaves D intact.
                // TagLo/TagHi and the void return value remain unchanged.
                match reg(cpu, 4) {
                    0 => cpu
                        .dcache
                        .flush(memory, true)
                        .map_err(|error| KernelError::Cpu(CpuError::Cache { pc: cpu.pc, error }))?,
                    1 | 3 => cpu
                        .dcache
                        .flush(memory, false)
                        .map_err(|error| KernelError::Cpu(CpuError::Cache { pc: cpu.pc, error }))?,
                    2 => (),
                    _ => unreachable!(),
                }
                self.cache_flushes += 1;
            }
            0x6b => {
                memory.write_u32(0x1000_c000, 0)?;
                memory.write_u32(0x1000_c020, 0)?;
            }
            0x76 | -0x76 => {
                self.advance_sif_dma(memory)?;
                result(cpu, self.sif_dma_status(reg(cpu, 4)));
            }
            0x77 | -0x77 => {
                let id = self.set_sif_dma(cpu, memory, number)?;
                result(cpu, id as i32);
            }
            // ps2sdk kernel.h: enable SIF0 receive in destination-chain mode.
            // The bus keeps STR pending until real IOP data arrives.
            0x78 | -0x78 => {
                memory.write_u32(0x1000_c000, 0)?;
                memory.write_u32(0x1000_c020, 0)?;
                memory.write_u32(0x1000_c000, 0x184)?;
            }
            0x70 | -0x70 => {
                let value = memory.read_u64(0x1200_1010)?;
                cpu.r[2] = (cpu.r[2] & !u128::from(u64::MAX)) | u128::from(value);
            }
            0x71 | -0x71 => {
                memory.write_u64(0x1200_1010, cpu.r[4] as u64)?;
                // Play! sc_GsPutIMR and ps2tek define the write effect without
                // a scalar result. Preserve v0 rather than inventing success.
                if memory.gs.interrupt {
                    memory.gs.interrupt = false;
                    memory.hardware.intc_stat |= 1;
                }
            }
            0x7c => self.deci2_call(cpu, memory)?,
            0x79 | 0x7a => {
                let (register, value) = (reg(cpu, 4), reg(cpu, 5));
                if (1..=4).contains(&register) {
                    let address = 0x1000_f200 + (register - 1) * 16;
                    if number == 0x79 {
                        memory.write_u32(address, value)?;
                        result(cpu, 0);
                    } else {
                        result(cpu, memory.read_u32(address)? as i32);
                    }
                } else if let Some(current) = self.sif_system_register(register) {
                    if number == 0x79 {
                        self.set_sif_system_register(register, value);
                        result(cpu, 0);
                    } else {
                        result(cpu, current as i32);
                    }
                } else {
                    return Err(invalid(number, "unknown SIF register id"));
                }
            }
            0x74 => {
                let (index, address) = (reg(cpu, 4) as usize, reg(cpu, 5));
                if address & 3 != 0 {
                    return Err(invalid(number, "custom handler is unaligned"));
                }
                if address != 0 {
                    cpu.check_guest_code(memory, address)?;
                }
                if index == 0x12c {
                    if let Some(id) = self.legacy_timer_handler.take() {
                        self.intc_handlers.remove(12, id);
                    }
                    if address != 0 {
                        let id = self
                            .intc_handlers
                            .add(
                                Handler {
                                    cause: 12,
                                    address,
                                    arg: 0,
                                    gp: reg(cpu, 28),
                                },
                                0,
                            )
                            .ok_or(invalid(number, "INTC handler table is full"))?;
                        self.legacy_timer_handler = Some(id);
                        if memory.read_u32(0x1000_f010)? & (1 << 12) == 0 {
                            memory.write_u32(0x1000_f010, 1 << 12)?;
                        }
                    }
                } else if index < 256 {
                    let builtin = (self.boot_region.0 + 0x1000 + index as u32 * 16) | 0x8000_0000;
                    cpu.write_guest(
                        memory,
                        (self.boot_region.0 + 0x800 + (index as u32) * 4) | 0x8000_0000,
                        &address.to_le_bytes(),
                    )?;
                    self.custom_syscalls[index] = if address == 0 {
                        u32::MAX
                    } else if ram_offset(address, 4) == ram_offset(builtin, 4) {
                        0
                    } else {
                        address
                    };
                } else {
                    return Err(invalid(number, "custom syscall index is unsupported"));
                }
                result(cpu, 0);
            }
            0x7f => result(cpu, RAM_SIZE as i32),
            _ => {
                return Err(KernelError::Unsupported {
                    number,
                    args: std::array::from_fn(|i| reg(cpu, 4 + i)),
                });
            }
        }
        self.calls += 1;
        if self.interrupt.is_some() {
            Ok(())
        } else {
            self.schedule(cpu, rotate)
        }
    }

    /// Called before a guest instruction. Device status is acknowledged only
    /// for a selected, enabled cause, following EE kernel W1C dispatch.
    pub fn poll_interrupt(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<bool, KernelError> {
        if self.exit_status.is_some() {
            return Ok(false);
        }
        self.advance_sif_dma(memory)?;
        cpu.cop0.r[13] = (cpu.cop0.r[13] & !0xc00) | memory.hardware.irq_lines();
        if self.interrupt.is_some() || cpu.in_delay_slot() || !cpu.cop0.interrupt_pending() {
            return Ok(false);
        }
        let dmac = cpu.cop0.r[12] & cpu.cop0.r[13] & (1 << 11) != 0;
        let pending = if dmac {
            memory.hardware.dma_stat & (memory.hardware.dma_stat >> 16) & 0x63ff
        } else {
            (memory.hardware.intc_stat & !memory.hardware.intc_dispatched)
                & memory.hardware.intc_mask
        };
        if pending == 0 {
            return Ok(false);
        }
        let cause = if dmac {
            31 - pending.leading_zeros()
        } else {
            pending.trailing_zeros()
        };
        let mut callbacks = if dmac {
            self.dmac_handlers.for_cause(cause)
        } else {
            self.intc_handlers.for_cause(cause)
        };
        if dmac {
            memory.write_u32(0x1000_e010, 1 << cause)?;
        } else if cause == 2 || cause == 3 {
            memory.hardware.intc_dispatched |= 1 << cause;
        } else {
            memory.write_u32(0x1000_f000, 1 << cause)?;
        }
        let Some(handler) = callbacks.pop_front() else {
            return Ok(false);
        };
        let was_blocked = self.threads[self.current]
            .as_ref()
            .is_none_or(|thread| thread.state != State::Running);
        self.interrupt = Some(Interrupt {
            saved: cpu.clone(),
            was_blocked,
            remaining: callbacks,
        });
        cpu.cop0.r[12] = (cpu.cop0.r[12] | 2) & !1;
        cpu.cop0.r[14] = cpu.pc;
        pointer(cpu, 29, self.boot_region.1 - 0x20);
        self.interrupt_dispatches += 1;
        self.begin_handler(cpu, handler);
        Ok(true)
    }

    pub fn has_runnable_thread(&self) -> bool {
        self.interrupt.is_some()
            || self.threads.iter().flatten().any(|thread| {
                matches!(thread.state, State::Running | State::Ready) && !thread.suspended
            })
    }

    fn begin_handler(&self, cpu: &mut Cpu, handler: Handler) {
        pointer(cpu, 4, handler.cause);
        pointer(cpu, 5, handler.arg);
        pointer(cpu, 28, handler.gp);
        pointer(cpu, 31, self.interrupt_return);
        cpu.jump(handler.address);
    }

    fn finish_interrupt(&mut self, cpu: &mut Cpu) -> Result<(), KernelError> {
        let frame = self.interrupt.as_mut().unwrap();
        if reg(cpu, 2) as i32 >= 0
            && let Some(handler) = frame.remaining.pop_front()
        {
            self.begin_handler(cpu, handler);
            return Ok(());
        }
        let frame = self.interrupt.take().unwrap();
        let cop0 = cpu.cop0.clone();
        let dcache = std::mem::take(&mut cpu.dcache);
        let system_mode = cpu.system_mode();
        let restored = if frame.was_blocked {
            self.threads[self.current]
                .as_ref()
                .map(|thread| thread.context.clone())
                .unwrap_or(frame.saved)
        } else {
            frame.saved
        };
        *cpu = restored;
        cpu.cop0 = cop0;
        cpu.dcache = dcache;
        cpu.set_system_mode(system_mode);
        cpu.cop0.r[12] = (cpu.cop0.r[12] & !6) | 1;
        self.schedule(cpu, false)
    }

    fn add_handler(
        &mut self,
        cpu: &mut Cpu,
        memory: &Memory,
        dmac: bool,
    ) -> Result<(), KernelError> {
        let (cause, address, next, arg) =
            (reg(cpu, 4), reg(cpu, 5), reg(cpu, 6) as i32, reg(cpu, 7));
        if cause >= 15 || (dmac && (0x63ff & (1 << cause) == 0)) || address == 0 || address & 3 != 0
        {
            result(cpu, -1);
            return Ok(());
        }
        cpu.check_guest_code(memory, address)?;
        let handler = Handler {
            cause,
            address,
            arg,
            gp: reg(cpu, 28),
        };
        let table = if dmac {
            &mut self.dmac_handlers
        } else {
            &mut self.intc_handlers
        };
        result(cpu, table.add(handler, next).map_or(-1, |id| id as i32));
        Ok(())
    }

    fn remove_handler(&mut self, cpu: &mut Cpu, dmac: bool) {
        let table = if dmac {
            &mut self.dmac_handlers
        } else {
            &mut self.intc_handlers
        };
        let id = reg(cpu, 5) as usize;
        let removed = table.remove(reg(cpu, 4), id);
        if !dmac && removed.is_some() && self.legacy_timer_handler == Some(id) {
            self.legacy_timer_handler = None;
        }
        result(cpu, removed.unwrap_or(-1));
    }

    fn interrupt_mask(
        &mut self,
        cpu: &mut Cpu,
        memory: &mut Memory,
        dmac: bool,
        enabled: bool,
    ) -> Result<(), KernelError> {
        let cause = reg(cpu, 4);
        if cause >= 15 || (dmac && (0x63ff & (1 << cause) == 0)) {
            result(cpu, -1);
            return Ok(());
        }
        let address = if dmac { 0x1000_e010 } else { 0x1000_f010 };
        let bit = 1 << if dmac { cause + 16 } else { cause };
        let was_enabled = memory.read_u32(address)? & bit != 0;
        if was_enabled != enabled {
            memory.write_u32(address, bit)?;
        }
        result(cpu, i32::from(was_enabled != enabled));
        Ok(())
    }

    fn deci2_call(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        let (function, address) = (reg(cpu, 4) as i32, reg(cpu, 5));
        if function == 1 {
            let raw = cpu.read_guest(memory, address, 16)?;
            let word = |offset| u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap());
            let protocol = word(0) as u16;
            if self
                .deci2
                .iter()
                .flatten()
                .any(|endpoint| endpoint.protocol == protocol)
            {
                result(cpu, -3);
                return Ok(()); // DECI2_ERR_ALREADYUSE.
            }
            let Some(id) = (1..self.deci2.len()).find(|&id| self.deci2[id].is_none()) else {
                result(cpu, -4);
                return Ok(()); // DECI2_ERR_MFILE.
            };
            let (option, handler, user_area) = (word(4), word(8), word(12));
            if handler & 3 != 0
                || (handler != 0 && cpu.check_guest_code(memory, handler).is_err())
                || (user_area != 0 && cpu.check_guest(memory, user_area, 1, false).is_err())
            {
                result(cpu, -5);
                return Ok(()); // DECI2_ERR_INVALADDR.
            }
            self.deci2[id] = Some(Deci2Endpoint {
                protocol,
                option,
                handler,
                user_area,
                locked: false,
            });
            result(cpu, id as i32);
            return Ok(());
        }
        if function == 0x10 {
            // kputs({string}). With no debugger attached the text goes to the
            // EE's console, kept here as the IOP's stdio keeps its own; 0 is
            // our firmware's answer.
            let pointer = cpu.read_guest_u32(memory, address)?;
            let mut text = Vec::new();
            while text.len() < KPUTS_BYTES {
                let byte = cpu.read_guest(memory, pointer.wrapping_add(text.len() as u32), 1)?[0];
                if byte == 0 {
                    break;
                }
                text.push(byte);
            }
            self.console_written += text.len() as u64;
            self.console.extend_from_slice(&text);
            let excess = self.console.len().saturating_sub(CONSOLE_BYTES);
            self.console.drain(..excess);
            result(cpu, 0);
            return Ok(());
        }
        if !matches!(function, 2 | 3 | 4 | -5 | -6 | -7 | -8 | -9) {
            return Err(KernelError::Unsupported {
                number: 0x7c,
                args: std::array::from_fn(|index| reg(cpu, 4 + index)),
            });
        }
        let id = cpu.read_guest_u32(memory, address)? as usize;
        let Some(endpoint) = self.deci2.get_mut(id).and_then(Option::as_mut) else {
            result(cpu, -2);
            return Ok(()); // DECI2_ERR_INVALSOCK.
        };
        match function {
            2 => {
                self.deci2[id] = None;
                result(cpu, 0);
            }
            3 | -7 => {
                cpu.check_guest(memory, address, 8, false)?; // Socket id and destination.
                result(cpu, -10); // DECI2_ERR_NOROUTE: no attached debugger.
            }
            4 => {
                result(cpu, 0);
            } // No incoming event, no callback/completion.
            -5 | -6 => {
                let raw = cpu.read_guest(memory, address, 12)?;
                let pointer = u32::from_le_bytes(raw[4..8].try_into().unwrap());
                let length = u32::from_le_bytes(raw[8..12].try_into().unwrap()) & 0xffff;
                if length != 0
                    && cpu
                        .check_guest(memory, pointer, length as usize, false)
                        .is_err()
                {
                    result(cpu, -5);
                } else {
                    result(cpu, if function == -5 { -7 } else { -10 });
                }
            }
            -8 => {
                if endpoint.locked {
                    result(cpu, -8);
                } else {
                    endpoint.locked = true;
                    result(cpu, 0);
                }
            }
            -9 => {
                if !endpoint.locked {
                    result(cpu, -9);
                } else {
                    endpoint.locked = false;
                    result(cpu, 0);
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn setup_thread(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        let (gp, requested, size, args, root) = (
            reg(cpu, 4),
            reg(cpu, 5),
            reg(cpu, 6),
            reg(cpu, 7),
            reg(cpu, 8),
        );
        if size < CONTEXT_RESERVE + 0x20 && !(size == 0 && requested != u32::MAX) {
            return Err(invalid(
                0x3c,
                "stack is smaller than the kernel context reserve",
            ));
        }
        let base = if requested == u32::MAX {
            let mut used: Vec<_> = self.occupied.iter().map(|&(s, _, e)| (s, e)).collect();
            used.push(self.boot_region);
            for (id, t) in self.threads.iter().enumerate() {
                if id != self.current
                    && let Some(t) = t
                {
                    let physical = ram_offset(t.stack, t.stack_size as usize).unwrap() as u32;
                    used.push((physical, physical + t.stack_size));
                }
            }
            free_region(&used, RAM_SIZE as u32 - BOOT_PAGE, size)
                .ok_or(invalid(0x3c, "no nonoverlapping RAM range for the stack"))?
        } else {
            ram_offset(requested, size as usize).ok_or(invalid(0x3c, "stack is outside RAM"))?
                as u32
        };
        let stack = if requested == u32::MAX {
            base
        } else {
            requested
        };
        let top = stack
            .checked_add(size)
            .ok_or(invalid(0x3c, "stack range overflows"))?;
        if base & 15 != 0 || top & 15 != 0 {
            return Err(invalid(0x3c, "stack is not 16-byte aligned"));
        }
        let stack_range = if size == 0 {
            (
                base.checked_sub(CONTEXT_RESERVE)
                    .ok_or(invalid(0x3c, "fixed stack top has no room for a context"))?,
                base,
            )
        } else {
            (base, base + size)
        };
        if overlaps(stack_range, self.boot_region)
            || self
                .occupied
                .iter()
                .any(|&(s, f, _)| overlaps(stack_range, (s, f)))
        {
            return Err(invalid(
                0x3c,
                "stack overlaps boot data or executable file bytes",
            ));
        }
        if args & 3 != 0 {
            return Err(invalid(0x3c, "argument buffer is unaligned"));
        }
        let packed = pack_arguments(args, &self.arguments)?;
        cpu.check_guest(memory, args, packed.len(), true)?;
        if root != 0 {
            cpu.check_guest_code(memory, root)?;
        }
        cpu.write_guest(memory, args, &packed)?;
        let thread = self.threads[self.current].as_mut().unwrap();
        thread.stack = stack;
        thread.stack_size = size;
        thread.gp = gp;
        thread.priority = 0;
        thread.initial_priority = 0;
        pointer(cpu, 2, top - CONTEXT_RESERVE);
        pointer(cpu, 28, gp);
        if root != 0 {
            pointer(cpu, 31, root);
        }
        Ok(())
    }

    fn setup_heap(&mut self, cpu: &mut Cpu) -> Result<(), KernelError> {
        let (base, size) = (reg(cpu, 4), reg(cpu, 5));
        let thread = self.threads[self.current].as_mut().unwrap();
        let start = ram_offset(base, 0).ok_or(invalid(0x3d, "heap start is outside RAM"))? as u32;
        let stack = ram_offset(thread.stack, thread.stack_size as usize).unwrap() as u32;
        let end = if size == u32::MAX {
            stack
        } else {
            start
                .checked_add(size)
                .ok_or(invalid(0x3d, "heap size overflows"))?
        };
        if end < start
            || end > RAM_SIZE as u32
            || overlaps((start, end), (stack, stack + thread.stack_size))
        {
            return Err(invalid(0x3d, "heap reaches outside RAM or into the stack"));
        }
        if overlaps((start, end), self.boot_region) {
            return Err(invalid(0x3d, "heap overlaps kernel boot data"));
        }
        // SetupHeap records a boundary, without initializing or allocating
        // memory. Retail games deliberately reuse ELF overlay storage here.
        let virtual_end = if size == u32::MAX {
            thread.stack
        } else {
            base.checked_add(size)
                .ok_or(invalid(0x3d, "heap virtual end overflows"))?
        };
        thread.heap_end = virtual_end;
        pointer(cpu, 2, virtual_end);
        Ok(())
    }

    fn create_thread(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        let bytes = cpu.read_guest(memory, reg(cpu, 4), 36)?;
        let w = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (entry, stack, size, gp, priority, attr, option) =
            (w(4), w(8), w(12), w(16), w(20), w(28), w(32));
        let Some(base) = ram_offset(stack, size as usize).map(|v| v as u32) else {
            result(cpu, -1);
            return Ok(());
        };
        if entry & 3 != 0
            || cpu.check_guest_code(memory, entry).is_err()
            || size < CONTEXT_RESERVE + 0x20
            || stack & 15 != 0
            || size & 15 != 0
            // 0 is the highest of the EE's 128 priorities (libcdvd's
            // sceCdInitEeCB(0, ...) asks for it).
            || priority > 127
            || overlaps((base, base + size), self.boot_region)
        {
            result(cpu, -1);
            return Ok(());
        }
        let Some(id) = (1..MAX_THREADS).find(|&id| self.threads[id].is_none()) else {
            result(cpu, -1);
            return Ok(());
        };
        let mut context = Cpu::new(entry);
        context.set_system_mode(cpu.system_mode());
        pointer(&mut context, 28, gp);
        pointer(&mut context, 29, stack + size - 0x20);
        pointer(&mut context, 30, stack + size - 0x20);
        pointer(&mut context, 31, self.thread_return);
        self.threads[id] = Some(Thread {
            context,
            state: State::Dormant,
            entry,
            stack,
            stack_size: size,
            gp,
            initial_priority: priority,
            priority,
            attr,
            option,
            wakeups: 0,
            suspended: false,
            heap_end: self.threads[self.current].as_ref().unwrap().heap_end,
            order: 0,
        });
        result(cpu, id as i32);
        Ok(())
    }

    fn delete_thread(&mut self, cpu: &mut Cpu) {
        let id = reg(cpu, 4) as usize;
        if id != self.current
            && self
                .threads
                .get(id)
                .and_then(Option::as_ref)
                .is_some_and(|t| t.state == State::Dormant)
        {
            self.threads[id] = None;
            result(cpu, id as i32);
        } else {
            result(cpu, -1);
        }
    }

    fn start_thread(&mut self, cpu: &mut Cpu) {
        let (id, arg) = (reg(cpu, 4) as usize, reg(cpu, 5));
        let Some(thread) = self.threads.get_mut(id).and_then(Option::as_mut) else {
            result(cpu, -1);
            return;
        };
        if thread.state != State::Dormant {
            result(cpu, -1);
            return;
        }
        let mut context = Cpu::new(thread.entry);
        context.set_system_mode(cpu.system_mode());
        pointer(&mut context, 4, arg);
        pointer(&mut context, 28, thread.gp);
        pointer(&mut context, 29, thread.stack + thread.stack_size - 0x20);
        pointer(&mut context, 30, thread.stack + thread.stack_size - 0x20);
        pointer(&mut context, 31, self.thread_return);
        thread.context = context;
        thread.priority = thread.initial_priority;
        thread.wakeups = 0;
        thread.suspended = false;
        self.ready(id);
        result(cpu, id as i32);
    }

    fn change_priority(&mut self, cpu: &mut Cpu) {
        let raw = reg(cpu, 4) as usize;
        let id = if raw == 0 { self.current } else { raw };
        let priority = reg(cpu, 5);
        if priority > 127 {
            result(cpu, -1);
            return;
        }
        if let Some(thread) = self.threads.get_mut(id).and_then(Option::as_mut) {
            let old = thread.priority;
            thread.priority = priority;
            result(cpu, old as i32);
            if thread.state == State::Ready {
                self.ready(id);
            }
        } else {
            result(cpu, -1);
        }
    }

    fn thread_status(&self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        let raw = reg(cpu, 4) as usize;
        let id = if raw == 0 { self.current } else { raw };
        let target = reg(cpu, 5);
        if id >= MAX_THREADS {
            result(cpu, -1);
            return Ok(());
        }
        let Some(thread) = self.threads.get(id).and_then(Option::as_ref) else {
            result(cpu, 0);
            return Ok(());
        };
        let (status, wait, wait_id) = match thread.state {
            State::Running => (1, 0, 0),
            State::Ready => (2, 0, 0),
            State::Dormant => (16, 0, 0),
            State::Sleeping => (4, 1, 0),
            State::Semaphore(id) => (4, 2, id),
        };
        // SUSPEND (8) instead of READY, WAITSUSPEND (12) while waiting.
        let status = match (thread.suspended, status) {
            (true, 1 | 2) => 8,
            (true, 4) => 12,
            _ => status,
        };
        if target != 0 {
            let mut bytes = Vec::with_capacity(48);
            for word in [
                status,
                thread.entry,
                thread.stack,
                thread.stack_size,
                thread.gp,
                thread.initial_priority,
                thread.priority,
                thread.attr,
                thread.option,
                wait,
                wait_id,
                thread.wakeups,
            ] {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            cpu.write_guest(memory, target, &bytes)?;
        }
        result(cpu, status as i32);
        Ok(())
    }

    fn wakeup(&mut self, cpu: &mut Cpu) {
        let id = reg(cpu, 4) as usize;
        if id == self.current || id == 0 {
            result(cpu, -1);
            return;
        }
        let Some(thread) = self.threads.get_mut(id).and_then(Option::as_mut) else {
            result(cpu, -1);
            return;
        };
        if thread.state == State::Dormant {
            result(cpu, -1);
            return;
        }
        if thread.state == State::Sleeping {
            self.ready(id);
        } else {
            thread.wakeups = thread.wakeups.saturating_add(1);
        }
        result(cpu, id as i32);
    }

    /// SuspendThread/ResumeThread (SUSPEND false) and their i forms: the
    /// thread's id, or -1 for 0, a missing or dormant thread, one already
    /// so, and the caller itself outside an interrupt, as with WakeupThread.
    fn suspend(&mut self, cpu: &mut Cpu, interrupt: bool, suspend: bool) {
        let id = reg(cpu, 4) as usize;
        if id == 0 || id == self.current && !interrupt {
            result(cpu, -1);
            return;
        }
        let Some(thread) = self.threads.get_mut(id).and_then(Option::as_mut) else {
            result(cpu, -1);
            return;
        };
        if thread.state == State::Dormant || thread.suspended == suspend {
            result(cpu, -1);
            return;
        }
        thread.suspended = suspend;
        result(cpu, id as i32);
    }

    fn create_semaphore(&mut self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        let bytes = cpu.read_guest(memory, reg(cpu, 4), 24)?;
        let w = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let (maximum, initial, attr, option) = (w(4), w(8), w(16), w(20));
        if maximum == 0 || maximum > i32::MAX as u32 || initial > maximum {
            result(cpu, -1);
            return Ok(());
        }
        let Some(id) = (0..MAX_SEMAPHORES).find(|&id| self.semaphores[id].is_none()) else {
            result(cpu, -1);
            return Ok(());
        };
        self.semaphores[id] = Some(Semaphore {
            count: initial,
            initial,
            maximum,
            attr,
            option,
            waiting: VecDeque::new(),
        });
        result(cpu, id as i32);
        Ok(())
    }

    fn delete_semaphore(&mut self, cpu: &mut Cpu) {
        let id = reg(cpu, 4) as usize;
        let Some(semaphore) = self.semaphores.get_mut(id).and_then(Option::take) else {
            result(cpu, -1);
            return;
        };
        for waiter in semaphore.waiting {
            result(&mut self.threads[waiter].as_mut().unwrap().context, -1);
            self.ready(waiter);
        }
        result(cpu, id as i32);
    }

    fn signal_semaphore(&mut self, cpu: &mut Cpu) {
        let id = reg(cpu, 4) as usize;
        let Some(semaphore) = self.semaphores.get_mut(id).and_then(Option::as_mut) else {
            result(cpu, -1);
            return;
        };
        if let Some(waiter) = semaphore.waiting.pop_front() {
            result(
                &mut self.threads[waiter].as_mut().unwrap().context,
                id as i32,
            );
            self.ready(waiter);
        } else if semaphore.count < semaphore.maximum {
            semaphore.count += 1;
        } else {
            result(cpu, -1);
            return;
        }
        result(cpu, id as i32);
    }

    fn wait_semaphore(&mut self, cpu: &mut Cpu, blocking: bool) {
        let id = reg(cpu, 4) as usize;
        let Some(semaphore) = self.semaphores.get_mut(id).and_then(Option::as_mut) else {
            result(cpu, -1);
            return;
        };
        if semaphore.count != 0 {
            semaphore.count -= 1;
            result(cpu, id as i32);
        } else if blocking {
            result(cpu, id as i32);
            self.threads[self.current].as_mut().unwrap().state = State::Semaphore(id as u32);
            semaphore.waiting.push_back(self.current);
        } else {
            result(cpu, -1);
        }
    }

    fn semaphore_status(&self, cpu: &mut Cpu, memory: &mut Memory) -> Result<(), KernelError> {
        let id = reg(cpu, 4) as usize;
        let Some(semaphore) = self.semaphores.get(id).and_then(Option::as_ref) else {
            result(cpu, -1);
            return Ok(());
        };
        let mut bytes = Vec::with_capacity(24);
        for word in [
            semaphore.count,
            semaphore.maximum,
            semaphore.initial,
            semaphore.waiting.len() as u32,
            semaphore.attr,
            semaphore.option,
        ] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        cpu.write_guest(memory, reg(cpu, 5), &bytes)?;
        result(cpu, id as i32);
        Ok(())
    }

    fn ready(&mut self, id: usize) {
        self.order += 1;
        let thread = self.threads[id].as_mut().unwrap();
        thread.order = self.order;
        thread.state = State::Ready;
    }

    fn schedule(&mut self, cpu: &mut Cpu, rotate: bool) -> Result<(), KernelError> {
        let best = self
            .threads
            .iter()
            .enumerate()
            .filter_map(|(id, t)| {
                t.as_ref()
                    .filter(|t| t.state == State::Ready && !t.suspended)
                    .map(|t| (id, t.priority, t.order))
            })
            .min_by_key(|&(id, priority, order)| (priority, order, id));
        let running = self.threads[self.current]
            .as_ref()
            .filter(|t| t.state == State::Running && !t.suspended);
        if let Some(thread) = running
            && !rotate
            && best.is_none_or(|(_, priority, _)| priority >= thread.priority)
        {
            return Ok(());
        }
        if let Some(thread) = self.threads[self.current].as_mut() {
            thread.context = cpu.clone();
            if thread.state == State::Running {
                self.ready(self.current);
            }
        }
        let next = self
            .threads
            .iter()
            .enumerate()
            .filter_map(|(id, t)| {
                t.as_ref()
                    .filter(|t| t.state == State::Ready && !t.suspended)
                    .map(|t| (id, t.priority, t.order))
            })
            .min_by_key(|&(id, priority, order)| (priority, order, id))
            .map(|(id, _, _)| id)
            .ok_or(KernelError::NoRunnableThread)?;
        self.current = next;
        let thread = self.threads[next].as_mut().unwrap();
        thread.state = State::Running;
        let cop0 = cpu.cop0.clone();
        let dcache = std::mem::take(&mut cpu.dcache);
        let system_mode = cpu.system_mode();
        *cpu = thread.context.clone();
        cpu.cop0 = cop0;
        cpu.dcache = dcache;
        cpu.set_system_mode(system_mode);
        Ok(())
    }
}

fn parse_arguments(args: &[u8]) -> Result<Vec<Vec<u8>>, KernelError> {
    if args.is_empty() {
        return Ok(Vec::new());
    }
    let args = args.strip_suffix(&[0]).unwrap_or(args);
    let arguments: Vec<_> = args
        .split(|&byte| byte == 0)
        .map(|arg| arg.to_vec())
        .collect();
    let payload = arguments.iter().map(|a| a.len() + 1).sum::<usize>();
    if arguments.len() > 16
        || payload > 256
        || payload + 4 + (arguments.len() + 1) * 4 > ARGUMENT_BYTES
    {
        return Err(invalid(0, "arguments exceed the SDK sargs buffer"));
    }
    Ok(arguments)
}

fn pack_arguments(base: u32, args: &[Vec<u8>]) -> Result<Vec<u8>, KernelError> {
    let width = 4 + (args.len() + 1) * 4 + args.iter().map(|a| a.len() + 1).sum::<usize>();
    base.checked_add(width as u32)
        .ok_or(invalid(0x3c, "argument buffer overflows"))?;
    let mut bytes = vec![0; width];
    bytes[..4].copy_from_slice(&(args.len() as u32).to_le_bytes());
    let mut at = 4 + (args.len() + 1) * 4;
    for (index, arg) in args.iter().enumerate() {
        bytes[4 + index * 4..8 + index * 4].copy_from_slice(&(base + at as u32).to_le_bytes());
        bytes[at..at + arg.len()].copy_from_slice(arg);
        at += arg.len() + 1;
    }
    Ok(bytes)
}

fn free_region(used: &[(u32, u32)], top: u32, size: u32) -> Option<u32> {
    let mut top = top & !15;
    loop {
        let base = top.checked_sub(size)? & !15;
        if let Some(&(start, _)) = used
            .iter()
            .filter(|&&range| overlaps((base, top), range))
            .min_by_key(|&&(start, _)| start)
        {
            top = start & !15;
        } else {
            return Some(base);
        }
    }
}
