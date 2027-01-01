//! Executable startup with guest threads and a partial Xbox kernel HLE.

use crate::cpu::{Cpu, CpuError, IF, StepOutcome};
use crate::exports::{Bindings, BootProfile, ExportError, Exports, HardwareProfile};
use crate::kernel::{
    BOOTSTRAP_RETURN, DPC_RETURN, INTERRUPT_RETURN, KPCR_ADDRESS, Kernel, KernelError,
    KernelOutcome, SYNCH_RETURN, THREAD_RETURN,
};
use crate::kernel_image::{self, KernelImageError};
use crate::memory::{Memory, MemoryError};
use crate::nv2a::{Error as GpuError, Method};
use crate::pgraph::{Effect, Error as PgraphError, Pgraph};
use crate::sections::{Error as SectionError, Sections};
use crate::timers::{Advance, Clocks, GuestDpc};
use crate::xbe::{self, Executable, LoadError};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

const STACK_TOP: u32 = 0x0400_0000;
const QUANTUM: u32 = 500;
/// Virtual time: one instruction is one clock of the 733.33 MHz Pentium
/// III, so 100 ns (the kernel's time unit) is 220/3 instructions.
const INSTRUCTIONS_PER_100NS: (u64, u64) = (220, 3);

#[derive(Debug)]
pub enum BootError {
    Executable(LoadError),
    Memory(MemoryError),
    Kernel(KernelError),
    Exports(ExportError),
    KernelImage(KernelImageError),
    Sections(SectionError),
    Invalid(&'static str),
}

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Executable(error) => write!(f, "{error}"),
            Self::Memory(error) => write!(f, "{error}"),
            Self::Kernel(error) => write!(f, "{error}"),
            Self::Exports(error) => write!(f, "{error}"),
            Self::KernelImage(error) => write!(f, "{error}"),
            Self::Sections(error) => write!(f, "{error}"),
            Self::Invalid(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for BootError {}

impl From<MemoryError> for BootError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

pub struct LoadedImage {
    pub cpu: Cpu,
    pub memory: Memory,
    pub stack_base: u32,
    pub stack_limit: u32,
}

/// Load a previously parsed image, without installing an Xbox runtime.
/// Keeping this separate preserves the original bounded entry-point probe.
pub fn load_image(exe: &Executable, bytes: &[u8]) -> Result<LoadedImage, BootError> {
    load_image_base(exe, bytes, true)
}

fn load_image_base(
    exe: &Executable,
    bytes: &[u8],
    all_sections: bool,
) -> Result<LoadedImage, BootError> {
    let mut memory = Memory::new();
    if !all_sections {
        memory.reserve_image(exe.base, exe.image_size, exe.header_size)?;
    }
    memory.map_virtual_zeroed(exe.base, exe.header_size)?;
    let headers = bytes
        .get(..exe.header_size as usize)
        .ok_or(BootError::Invalid("truncated XBE headers"))?;
    memory.write_bytes(exe.base, headers)?;
    if all_sections {
        for section in &exe.sections {
            memory.map_virtual_zeroed(section.virtual_address, section.virtual_size)?;
            if section.raw_size != 0 {
                let start = section.raw_offset as usize;
                let end = start
                    .checked_add(section.raw_size as usize)
                    .ok_or(BootError::Invalid("raw section range overflows"))?;
                let data = bytes
                    .get(start..end)
                    .ok_or(BootError::Invalid("truncated XBE section"))?;
                memory.write_bytes(section.virtual_address, data)?;
            }
        }
    }
    let size = if exe.stack_size == 0 {
        64 * 1024
    } else {
        exe.stack_size
    };
    if size > 4 * 1024 * 1024 {
        return Err(BootError::Invalid(
            "XBE requests more than the 4 MiB stack limit",
        ));
    }
    let stack_limit = STACK_TOP - size.max(0x3000);
    if u64::from(exe.base) + u64::from(exe.image_size) > u64::from(stack_limit & !4095) {
        return Err(BootError::Invalid("XBE image overlaps initial stack"));
    }
    memory.map_virtual_zeroed(stack_limit, STACK_TOP - stack_limit)?;
    Ok(LoadedImage {
        cpu: Cpu::new(exe.entry, STACK_TOP - 16),
        memory,
        stack_base: STACK_TOP,
        stack_limit,
    })
}

#[derive(Debug)]
pub enum StopReason {
    BudgetExhausted,
    Idle,
    Finished,
    Halted,
    Interrupt(u8),
    Cpu(CpuError),
    Kernel(KernelError),
    Gpu(GpuError),
    Pgraph(PgraphError),
    DpcPending(GuestDpc),
    Usb(crate::ohci::Error),
    /// The AC'97 controller's DMA failed.
    Audio(crate::aci::Error),
    Apu(crate::apu::Error),
}

impl StopReason {
    pub fn name(&self) -> &'static str {
        match self {
            Self::BudgetExhausted => "budget_exhausted",
            Self::Idle => "idle",
            Self::Finished => "finished",
            Self::Halted => "halted",
            Self::Interrupt(_) => "software_interrupt",
            Self::Cpu(_) => "cpu_error",
            Self::Kernel(_) | Self::DpcPending(_) => "kernel_error",
            Self::Gpu(_) | Self::Pgraph(_) => "gpu_error",
            Self::Usb(_) => "usb_error",
            Self::Audio(_) => "audio_error",
            Self::Apu(_) => "apu_error",
        }
    }
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Interrupt(number) => write!(f, "interrupt {number:#x}"),
            Self::Cpu(error) => write!(f, "{error}"),
            Self::Kernel(error) => write!(f, "{error}"),
            Self::Gpu(error) => write!(f, "{error}"),
            Self::Pgraph(error) => write!(f, "{error}"),
            Self::Usb(error) => write!(f, "{error}"),
            Self::Audio(error) => write!(f, "{error}"),
            Self::Apu(error) => write!(f, "{error}"),
            Self::DpcPending(call) => write!(
                f,
                "guest DPC {:#010x} to {:#010x} awaits an execution context (not implemented)",
                call.dpc, call.routine
            ),
            reason => write!(f, "{}", reason.name()),
        }
    }
}

#[derive(Debug)]
pub enum TimeError {
    Kernel(KernelError),
    Exports(ExportError),
}

impl std::fmt::Display for TimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Kernel(error) => write!(f, "{error}"),
            Self::Exports(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for TimeError {}

/// Visits to one instruction, with every register as before and no write in between, after which
/// the guest is taken to be waiting for something to change.
const SPIN_VISITS: u32 = 32;

/// A guest loop that does not change anything: where it started, its registers there, and the
/// writes the guest had made when it was last there.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Spin {
    anchor: u32,
    registers: [u32; 8],
    eflags: u32,
    writes: u64,
    visits: u32,
    /// Steps since the anchor was last visited.
    since: u32,
}

/// A step is a bounded interpreter operation (or one kernel transition),
/// not a claimed Pentium III clock count.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Machine {
    pub executable: Executable,
    pub memory: Memory,
    pub kernel: Kernel,
    pub exports: Bindings,
    pub steps: u64,
    /// The one time-stamp counter of the uniprocessor: thread contexts carry
    /// a copy, so the machine hands the current value to whichever runs.
    pub tsc: u64,
    pub kernel_calls: BTreeMap<u32, u64>,
    pub gpu_methods: BTreeMap<u16, u64>,
    pub gpu_clears: u64,
    pub gpu_color_clear_pixels: u64,
    pub gpu_zeta_clear_pixels: u64,
    /// FLIP_INCREMENT_WRITEs: frames the title finished.
    pub gpu_flips: u64,
    /// Methods trapped to the CPU (Direct3D's software methods).
    pub gpu_traps: u64,
    /// Begin/end draws counted by the survey and their vertices (nothing is drawn).
    pub gpu_draws: u64,
    pub gpu_draw_vertices: u64,
    pub gpu_draw_pixels: u64,
    /// Times a guest spinning on one unchanging NV2A register was taken on to the next event.
    pub spin_skips: u64,
    spin: Spin,
    /// With a capture on: every PGRAPH method executed, in order, up to a limit.
    #[serde(skip)]
    capture: Option<(Vec<Method>, usize)>,
    /// Vertical blanks the display has begun (60 a second of virtual time).
    pub refreshes: u64,
    /// Service routines run, by bus level.
    pub interrupts: BTreeMap<u32, u64>,
    /// Latched (edge-triggered) lines: the level seen at the last poll and
    /// an edge not yet delivered.
    line_seen: [bool; 16],
    edge_pending: [bool; 16],
    pgraph: Pgraph,
    pending_gpu: VecDeque<Method>,
    /// The command at the head already passed validation and is waiting
    /// for the display to release its buffer.
    waiting_for_flip: bool,
    /// Terminal diagnostic fault; interrupt-driven PFIFO recovery is not yet
    /// modeled. Retrying a failed run must not execute another CPU instruction.
    #[serde(skip)]
    pfifo_fault: Option<GpuError>,
    quantum: u32,
    // Host-only executable code, profiling and runtime options.
    #[serde(skip)]
    jit: crate::jit::Jit,
}

impl Machine {
    pub fn load_xbe(bytes: &[u8]) -> Result<Self, BootError> {
        Self::load_xbe_with_profile(bytes, HardwareProfile::emulated_retail())
    }

    pub fn load_xbe_with_profile(
        bytes: &[u8],
        profile: HardwareProfile,
    ) -> Result<Self, BootError> {
        Self::load_xbe_with_boot(bytes, profile, BootProfile::emulated_optical())
    }

    /// Fresh launch with an explicit guest image identity. This metadata
    /// does not attach optical media or expose a host filesystem path.
    pub fn load_xbe_with_boot(
        bytes: &[u8],
        profile: HardwareProfile,
        boot_profile: BootProfile,
    ) -> Result<Self, BootError> {
        let executable = xbe::parse(bytes).map_err(BootError::Executable)?;
        let mut loaded = load_image_base(&executable, bytes, false)?;
        let mut sections =
            Sections::new(&executable, Arc::from(bytes)).map_err(BootError::Sections)?;
        sections
            .preload(&mut loaded.memory)
            .map_err(BootError::Sections)?;
        kernel_image::install(&mut loaded.memory).map_err(BootError::KernelImage)?;
        // Physical page 0 is RAM the kernel leaves to the title's libraries:
        // XPP (the USB/peripheral library) keeps a private pool in it, at
        // 0x80000020..0x80001000.
        loaded.memory.map_zeroed(0x8000_0000, 0x1000)?;
        // The NV2A instance memory is RAM the kernel reserves at boot.
        loaded.memory.map_zeroed(
            crate::contiguous::PHYSICAL_WINDOW + crate::contiguous::INSTANCE_END
                - crate::contiguous::INSTANCE_SIZE,
            crate::contiguous::INSTANCE_SIZE,
        )?;
        let mut kernel = Kernel::new(
            &mut loaded.memory,
            loaded.cpu,
            loaded.stack_base,
            loaded.stack_limit,
        )
        .map_err(BootError::Kernel)?;
        kernel
            .install_sections(sections)
            .map_err(BootError::Kernel)?;
        let exports = Exports::bind_with_boot(
            &executable,
            &mut loaded.memory,
            &mut kernel,
            profile,
            boot_profile,
        )
        .map_err(BootError::Exports)?;
        kernel.av_pack = profile.av_pack;
        loaded.memory.enable_nv2a();
        loaded.memory.enable_ohci();
        loaded.memory.enable_apu();
        loaded.memory.enable_aci();
        Ok(Self {
            executable,
            memory: loaded.memory,
            kernel,
            exports,
            steps: 0,
            tsc: 0,
            kernel_calls: BTreeMap::new(),
            gpu_methods: BTreeMap::new(),
            gpu_clears: 0,
            gpu_color_clear_pixels: 0,
            gpu_zeta_clear_pixels: 0,
            gpu_flips: 0,
            gpu_traps: 0,
            gpu_draws: 0,
            gpu_draw_vertices: 0,
            gpu_draw_pixels: 0,
            spin_skips: 0,
            spin: Spin::default(),
            capture: None,
            refreshes: 0,
            interrupts: BTreeMap::new(),
            line_seen: [false; 16],
            edge_pending: [false; 16],
            pgraph: Pgraph::new(),
            pending_gpu: VecDeque::new(),
            waiting_for_flip: false,
            pfifo_fault: None,
            quantum: 0,
            jit: crate::jit::Jit::default(),
        })
    }

    /// Accept begin/end draws and count their vertices instead of stopping at the first
    /// one (see `Pgraph::set_survey`); nothing is drawn.
    pub fn set_draw_survey(&mut self, on: bool) {
        self.pgraph.set_survey(on);
    }

    /// Carry out draws (implies the survey); see `Pgraph::set_render`.
    pub fn set_render(&mut self, on: bool) {
        self.pgraph.set_render(on);
    }

    /// The survey's first draws.
    pub fn draw_log(&self) -> &[crate::pgraph::DrawRecord] {
        self.pgraph.draw_log()
    }

    /// Keep every PGRAPH method executed from now on (at most `limit`), for `capture`.
    pub fn start_gpu_capture(&mut self, limit: usize) {
        self.capture = Some((Vec::new(), limit));
    }

    /// The methods kept so far and whether the limit cut them off.
    pub fn gpu_capture(&self) -> Option<(&[Method], bool)> {
        self.capture
            .as_ref()
            .map(|(log, limit)| (log.as_slice(), log.len() >= *limit))
    }

    pub fn kernel_ordinal(&self) -> Option<u32> {
        let pc = self.kernel.cpu.eip;
        if pc & !0x1ff != 0x8000_0000 {
            return None;
        }
        let ordinal = pc & 0x1ff;
        self.exports
            .function_imports
            .contains(&ordinal)
            .then_some(ordinal)
    }

    fn kernel_outcome(outcome: KernelOutcome) -> Option<StopReason> {
        match outcome {
            KernelOutcome::Continue => None,
            KernelOutcome::Idle => Some(StopReason::Idle),
            KernelOutcome::Finished => Some(StopReason::Finished),
        }
    }

    /// Opt in to the experimental Linux/AArch64 recompiler. Returns the
    /// actual enabled state. Unsupported hosts always use the interpreter.
    pub fn set_jit(&mut self, enabled: bool) -> bool {
        self.jit.set_enabled(enabled)
    }

    /// Attach an optional host renderer. Its resources stay out of snapshots.
    pub fn set_renderer(&mut self, renderer: Box<dyn crate::pgraph::Renderer>) {
        self.pgraph.set_renderer(renderer);
    }

    pub fn renderer_stats(&self) -> crate::pgraph::RendererStats {
        self.pgraph.renderer_stats()
    }

    pub fn jit_stats(&self) -> crate::jit::JitStats {
        self.jit.stats()
    }

    pub fn step(&mut self) -> Result<(), StopReason> {
        self.step_bounded(1).map(|_| ())
    }

    fn step_bounded(&mut self, budget: u64) -> Result<u32, StopReason> {
        if !self.pending_gpu.is_empty() {
            self.apply_gpu_methods()?;
        }
        if let Some(error) = &self.pfifo_fault {
            return Err(StopReason::Gpu(error.clone()));
        }
        let mut quiet = self.deliver_interrupts()?;
        // Queued DPCs run once interrupts are on and IRQL is below DISPATCH,
        // or when no thread runs at all.
        if self.kernel.has_pending_dpcs()
            && !self.kernel.in_dpc()
            && !self.kernel.in_interrupt()
            && (self.kernel.current_thread_id().is_none()
                || (self.kernel.cpu.eflags & IF != 0
                    && self
                        .memory
                        .read8(KPCR_ADDRESS + 0x24)
                        .map_err(|error| StopReason::Kernel(KernelError::Memory(error)))?
                        < 2))
        {
            quiet = false;
            self.kernel
                .deliver_dpc(&mut self.memory)
                .map_err(StopReason::Kernel)?;
        }
        if self.kernel.current_thread_id().is_none()
            && !self.kernel.in_dpc()
            && !self.kernel.in_interrupt()
        {
            quiet = false;
            let outcome = self
                .kernel
                .schedule(&mut self.memory)
                .map_err(StopReason::Kernel)?;
            if let Some(reason) = Self::kernel_outcome(outcome) {
                return Err(reason);
            }
        }
        let mut retired = 1;
        let pc = self.kernel.cpu.eip;
        let outcome = if matches!(
            pc,
            BOOTSTRAP_RETURN | THREAD_RETURN | DPC_RETURN | INTERRUPT_RETURN | SYNCH_RETURN
        ) {
            self.kernel
                .dispatch_return(&mut self.memory)
                .map_err(StopReason::Kernel)?
        } else if let Some(ordinal) = self.kernel_ordinal() {
            *self.kernel_calls.entry(ordinal).or_default() += 1;
            let outcome = self
                .kernel
                .dispatch(ordinal, &mut self.memory)
                .map_err(StopReason::Kernel)?;
            let stall = self.kernel.take_stall();
            if stall != 0 {
                // 733.33 instructions per microsecond.
                self.tsc = self.tsc.saturating_add(stall * 2200 / 3);
                self.sync_time()?;
            }
            outcome
        } else {
            self.kernel.cpu.tsc = self.tsc;
            self.memory.set_guest_access(true);
            let native = if self.jit.stats().enabled {
                // A native block cannot write guest RAM, touch devices, change
                // IF or branch before its last instruction. Only coalesce
                // steps where the intervening machine polls would be inert.
                let limit = if budget > 1
                    && quiet
                    && !self.kernel.has_pending_dpcs()
                    && self.gpu_poll_is_idle()
                {
                    let until_sync = QUANTUM - (self.steps % u64::from(QUANTUM)) as u32;
                    let until_schedule = QUANTUM.saturating_sub(self.quantum).max(1);
                    let until_anchor = 65u32.saturating_sub(self.spin.since).max(1);
                    budget.min(u64::from(until_sync.min(until_schedule).min(until_anchor))) as u32
                } else {
                    1
                };
                self.jit.execute(&mut self.kernel.cpu, &self.memory, limit, self.spin.anchor)
            } else {
                None
            };
            let outcome = if let Some(count) = native {
                // No interior PC is the active spin anchor, nor can the
                // anchor change before the final (normally polled) step.
                self.spin.since += count - 1;
                retired = count;
                Ok(StepOutcome::Continue)
            } else {
                self.kernel.cpu.step(&mut self.memory)
            };
            self.memory.set_guest_access(false);
            let outcome = outcome.map_err(StopReason::Cpu)?;
            self.tsc = self.kernel.cpu.tsc;
            match outcome {
                StepOutcome::Continue => KernelOutcome::Continue,
                StepOutcome::Halted => {
                    self.steps += 1;
                    return Err(StopReason::Halted);
                }
                StepOutcome::Interrupt(number) => {
                    self.steps += 1;
                    return Err(StopReason::Interrupt(number));
                }
            }
        };
        self.steps += u64::from(retired);
        self.quantum = self.quantum.saturating_add(retired);
        self.pump_gpu()?;
        if self.steps.is_multiple_of(u64::from(QUANTUM)) {
            self.sync_time()?;
        }
        if let Some(reason) = Self::kernel_outcome(outcome) {
            return Err(reason);
        }
        // Timer-style preemption cannot interrupt a uniprocessor critical
        // region with interrupts disabled or at DISPATCH_LEVEL and above.
        // Explicit waits/yields/termination still go through the kernel.
        if self.quantum >= QUANTUM
            && self.kernel.cpu.eflags & IF != 0
            && self
                .memory
                .read8(KPCR_ADDRESS + 0x24)
                .map_err(|error| StopReason::Kernel(KernelError::Memory(error)))?
                < 2
        {
            self.quantum = 0;
            let outcome = self
                .kernel
                .schedule(&mut self.memory)
                .map_err(StopReason::Kernel)?;
            if let Some(reason) = Self::kernel_outcome(outcome) {
                return Err(reason);
            }
        }
        self.skip_spin()?;
        Ok(retired)
    }

    /// A guest that returns to one instruction with the same registers and no write of its own
    /// since (Direct3D waiting for the GPU's progress to show in memory, while the GPU waits for
    /// the next vertical blank) cannot go on any differently until something outside it changes:
    /// carry the virtual time on to the next event.
    fn skip_spin(&mut self) -> Result<(), StopReason> {
        let cpu = &self.kernel.cpu;
        let (pc, writes) = (cpu.eip, self.memory.guest_writes());
        let spin = &mut self.spin;
        if pc == spin.anchor && spin.since <= 64 {
            if cpu.regs == spin.registers && cpu.eflags == spin.eflags && writes == spin.writes {
                spin.visits += 1;
            } else {
                spin.registers = cpu.regs;
                spin.eflags = cpu.eflags;
                spin.writes = writes;
                spin.visits = 0;
            }
            spin.since = 1;
        } else if spin.since >= 64 {
            // Not back within the window: watch from here instead.
            spin.anchor = pc;
            spin.registers = cpu.regs;
            spin.eflags = cpu.eflags;
            spin.writes = writes;
            spin.visits = 0;
            spin.since = 1;
        } else {
            spin.since += 1;
        }
        if spin.visits >= SPIN_VISITS {
            spin.visits = 0;
            if self.skip_to_next_timer()? {
                self.spin_skips += 1;
            }
        }
        Ok(())
    }

    /// The interrupt lines: USB0 (bus level 1), the NV2A (level 3), the APU
    /// (level 5) and the AC'97 controller (level 6), in priority order (a
    /// lower level has a higher IRQL).
    fn interrupt_lines(&self) -> [(u32, bool); 4] {
        [
            (1, self.memory.ohci().is_some_and(|usb| usb.irq())),
            (3, self.memory.nv2a().is_some_and(|gpu| gpu.irq_pending())),
            (5, self.memory.apu().is_some_and(|apu| apu.irq())),
            (6, self.memory.aci().is_some_and(|aci| aci.irq())),
        ]
    }

    /// Runs the service routine of the highest asserted line whose IRQL is
    /// above the current one, with interrupts enabled; when no thread runs
    /// (the idle loop) any connected line is taken. A level-sensitive line
    /// is taken again for as long as it stays asserted; a latched one once
    /// per rising edge. Lines nothing is connected to stay masked.
    /// Returns true only if all lines are quiet and there is no pending edge.
    fn deliver_interrupts(&mut self) -> Result<bool, StopReason> {
        let kernel_error = |error: KernelError| StopReason::Kernel(error);
        let memory_error = |error: MemoryError| StopReason::Kernel(KernelError::Memory(error));
        let lines = self.interrupt_lines();
        for (level, asserted) in lines {
            let seen = std::mem::replace(&mut self.line_seen[level as usize], asserted);
            if asserted && !seen {
                self.edge_pending[level as usize] = true;
            }
        }
        // Most instructions see no interrupt. Only read guest KINTERRUPT
        // objects for asserted lines and edges still awaiting delivery.
        if !lines
            .iter()
            .any(|&(level, high)| high || self.edge_pending[level as usize])
        {
            return Ok(true);
        }
        let idle = self.kernel.current_thread_id().is_none()
            && !self.kernel.in_dpc()
            && !self.kernel.in_interrupt();
        let irql = self
            .memory
            .read8(KPCR_ADDRESS + 0x24)
            .map_err(memory_error)?;
        let enabled = self.kernel.cpu.eflags & IF != 0;
        for (level, asserted) in lines {
            if !asserted && !self.edge_pending[level as usize] {
                continue;
            }
            let Some((object_irql, latched)) = self
                .kernel
                .interrupt_connection(&self.memory, level)
                .map_err(kernel_error)?
            else {
                continue;
            };
            let raised = if latched {
                self.edge_pending[level as usize]
            } else {
                asserted
            };
            if !raised || !(idle || (enabled && irql < object_irql)) {
                continue;
            }
            self.edge_pending[level as usize] = false;
            self.kernel
                .deliver_interrupt(&mut self.memory, level)
                .map_err(kernel_error)?;
            *self.interrupts.entry(level).or_default() += 1;
            break;
        }
        Ok(false)
    }

    /// One step; when every thread waits, virtual time skips to the next
    /// event that can wake one instead (no instruction runs then). Idle only
    /// when nothing can.
    pub fn step_or_skip(&mut self) -> Result<(), StopReason> {
        self.step_or_skip_bounded(1).map(|_| ())
    }

    fn step_or_skip_bounded(&mut self, budget: u64) -> Result<u32, StopReason> {
        match self.step_bounded(budget) {
            Err(StopReason::Idle) => match self.skip_to_next_timer() {
                Ok(true) => Ok(1),
                Ok(false) => Err(StopReason::Idle),
                Err(error) => Err(error),
            },
            other => other,
        }
    }

    /// Run at most `max_steps` calls' worth of `step_or_skip`, stopping
    /// immediately at a refresh. Returns budget consumed, including idle skips.
    pub fn run_until_refresh(&mut self, max_steps: u64) -> Result<u64, StopReason> {
        let start = self.refreshes;
        let mut consumed = 0;
        while consumed < max_steps && self.refreshes == start {
            consumed += u64::from(self.step_or_skip_bounded(max_steps - consumed)?);
        }
        Ok(consumed)
    }

    pub fn run(&mut self, mut budget: u64) -> StopReason {
        while budget > 0 {
            match self.step_or_skip_bounded(budget) {
                Ok(count) => budget -= u64::from(count),
                Err(reason) => return reason,
            }
        }
        StopReason::BudgetExhausted
    }

    /// The clocks virtual time has reached: interrupt time from the
    /// time-stamp counter; system time counts from the 1601 epoch, as there
    /// is no real-time clock yet.
    pub fn virtual_clocks(&self) -> Clocks {
        let (instructions, units) = INSTRUCTIONS_PER_100NS;
        let interrupt = self.tsc * units / instructions;
        Clocks {
            interrupt_100ns: interrupt,
            system_100ns: interrupt,
        }
    }

    /// Publishes virtual time when it has moved past the kernel's clocks,
    /// and runs the USB frames it has reached.
    fn sync_time(&mut self) -> Result<(), StopReason> {
        let clocks = self.virtual_clocks();
        self.memory
            .advance_ohci(clocks.interrupt_100ns)
            .map_err(StopReason::Usb)?;
        let refreshes = crate::nv2a::refreshes(clocks.interrupt_100ns);
        if let Some(gpu) = self.memory.nv2a_mut() {
            gpu.set_time(clocks.interrupt_100ns);
            // Refreshes missed between syncs merge into one pending VBlank,
            // as the interrupt bit would.
            if refreshes > self.refreshes {
                gpu.vblank();
            }
        }
        self.refreshes = self.refreshes.max(refreshes);
        self.memory.ports_mut().set_time(clocks.interrupt_100ns);
        self.memory
            .advance_apu(clocks.interrupt_100ns)
            .map_err(StopReason::Apu)?;
        self.memory
            .advance_aci(clocks.interrupt_100ns)
            .map_err(StopReason::Audio)?;
        if clocks.interrupt_100ns > self.kernel.clocks().interrupt_100ns {
            self.advance_time(clocks).map_err(|error| match error {
                TimeError::Kernel(error) => StopReason::Kernel(error),
                TimeError::Exports(error) => {
                    StopReason::Kernel(KernelError::Invalid(match error {
                        ExportError::Memory(_) => "KeTickCount is not writable",
                        _ => "KeTickCount could not be published",
                    }))
                }
            })?;
        }
        Ok(())
    }

    /// Moves the time-stamp counter to the earliest event that can wake a
    /// thread: a timer deadline, or the next VBlank or AC'97 descriptor end
    /// when its interrupt reaches a connected routine; and publishes the
    /// time. False when there is none.
    fn skip_to_next_timer(&mut self) -> Result<bool, StopReason> {
        let vblank = (self.kernel.interrupt_object(3).is_some()
            && self
                .memory
                .nv2a()
                .is_some_and(|gpu| gpu.vblank_interrupt_enabled()))
        .then(|| crate::nv2a::refresh_time(self.refreshes + 1));
        // The AC'97 controller's next descriptor end, when its interrupt can
        // reach a connected routine.
        let audio = self
            .kernel
            .interrupt_object(6)
            .and_then(|_| self.memory.aci().and_then(|aci| aci.next_event()));
        let dsp = self.memory.apu().and_then(|apu| apu.next_event());
        let usb = self
            .kernel
            .interrupt_object(1)
            .and_then(|_| self.memory.ohci()?.next_event());
        let Some(deadline) = [self.kernel.next_timer_deadline(), vblank, audio, dsp, usb]
            .into_iter()
            .flatten()
            .min()
        else {
            return Ok(false);
        };
        let (instructions, units) = INSTRUCTIONS_PER_100NS;
        self.tsc = self.tsc.max((deadline * instructions).div_ceil(units));
        self.sync_time()?;
        Ok(true)
    }

    /// Supply virtual clocks explicitly. Interpreter steps do not advance
    /// these clocks. Timer expiry queues guest DPCs; it never calls host code.
    pub fn advance_time(&mut self, clocks: Clocks) -> Result<Advance, TimeError> {
        if let Some(address) = self.exports.address(crate::exports::KE_TICK_COUNT) {
            self.memory
                .check_write(address, 4)
                .map_err(|error| TimeError::Exports(ExportError::Memory(error)))?;
        }
        let advance = self
            .kernel
            .advance_time(&mut self.memory, clocks)
            .map_err(TimeError::Kernel)?;
        let elapsed_ms = (clocks.interrupt_100ns / 10_000) as u32;
        let tick = self
            .exports
            .profile
            .initial_tick_count
            .wrapping_add(elapsed_ms);
        self.exports
            .update_tick_ms(&mut self.memory, tick)
            .map_err(TimeError::Exports)?;
        Ok(advance)
    }

    #[inline]
    fn gpu_blocked(&self) -> bool {
        self.memory.nv2a().is_some_and(|gpu| {
            (self.waiting_for_flip && gpu.flip_stalled())
                || gpu.pgraph_trapped()
                || !gpu.pgraph_fifo_access()
        })
    }

    #[inline]
    fn gpu_poll_is_idle(&self) -> bool {
        if self.pending_gpu.is_empty() {
            self.memory.nv2a().is_none_or(|gpu| gpu.dma_quiet())
        } else {
            // A stalled method also blocks DMA. Only an MMIO write or
            // device event can change this between CPU instructions.
            self.gpu_blocked()
        }
    }

    #[inline]
    fn apply_gpu_methods(&mut self) -> Result<(), StopReason> {
        // The CPU can poll for millions of steps before changing a flip
        // counter or acknowledging a trap. Check the live registers so an
        // MMIO write can unblock the queue within the same step.
        if self.gpu_blocked() {
            return Ok(());
        }
        self.waiting_for_flip = false;
        self.execute_gpu_methods()
    }

    fn execute_gpu_methods(&mut self) -> Result<(), StopReason> {
        while let Some(command) = self.pending_gpu.front() {
            if self
                .memory
                .nv2a()
                .is_some_and(|gpu| gpu.pgraph_trapped() || !gpu.pgraph_fifo_access())
            {
                // A trapped method waits for the CPU to acknowledge it, and
                // PGRAPH takes nothing while the CPU holds its FIFO access.
                break;
            }
            let effect = self
                .pgraph
                .execute(command, &mut self.memory)
                .map_err(StopReason::Pgraph)?;
            if let Effect::Clear {
                color_pixels,
                zeta_pixels,
            } = effect
            {
                self.gpu_clears = self.gpu_clears.saturating_add(1);
                self.gpu_color_clear_pixels =
                    self.gpu_color_clear_pixels.saturating_add(color_pixels);
                self.gpu_zeta_clear_pixels = self.gpu_zeta_clear_pixels.saturating_add(zeta_pixels);
            }
            if effect == Effect::Stalled {
                // The method stays at the front until the engine may go on.
                self.waiting_for_flip = true;
                break;
            }
            if let Effect::Flipped { .. } = effect {
                self.gpu_flips = self.gpu_flips.saturating_add(1);
            }
            if let Effect::Draw {
                vertices, pixels, ..
            } = effect
            {
                self.gpu_draws = self.gpu_draws.saturating_add(1);
                self.gpu_draw_vertices = self.gpu_draw_vertices.saturating_add(vertices);
                self.gpu_draw_pixels = self.gpu_draw_pixels.saturating_add(pixels);
            }
            if let Some((log, limit)) = self.capture.as_mut()
                && log.len() < *limit
            {
                log.push(command.clone());
            }
            if let Effect::Trapped { parameter } = effect
                && let Some(gpu) = self.memory.nv2a_mut()
            {
                gpu.trap_method(
                    command.channel,
                    command.subchannel,
                    command.method,
                    parameter,
                );
                self.gpu_traps = self.gpu_traps.saturating_add(1);
            }
            *self.gpu_methods.entry(command.method).or_default() += 1;
            self.pending_gpu.pop_front();
        }
        Ok(())
    }

    fn pump_gpu(&mut self) -> Result<(), StopReason> {
        if !self.pending_gpu.is_empty() {
            self.apply_gpu_methods()?;
            if !self.pending_gpu.is_empty() {
                // A stalled engine fills the FIFO and stops the pusher.
                return Ok(());
            }
        }
        if self.memory.nv2a().is_none_or(|gpu| gpu.dma_quiet()) {
            return Ok(());
        }
        match self.memory.process_nv2a(1024) {
            Ok(progress) => self.pending_gpu.extend(progress.commands),
            Err(error) => {
                if let Some(gpu) = self.memory.nv2a_mut() {
                    self.pending_gpu.extend(gpu.take_pending_methods());
                }
                self.pfifo_fault = Some(error.clone());
                // Methods captured before the PFIFO fault precede it in the
                // stream. A PGRAPH error in those methods takes priority and
                // is retained at the queue front for the next diagnostic.
                self.apply_gpu_methods()?;
                return Err(StopReason::Gpu(error));
            }
        }
        self.apply_gpu_methods()
    }
}

const SNAPSHOT: &[u8; 8] = b"SOLXBOX1";

impl Machine {
    /// Capture all guest state including the writable E: drive. A terminal
    /// PFIFO diagnostic fault cannot be resumed.
    pub fn save_state(&self) -> Vec<u8> {
        if self.pfifo_fault.is_some() {
            return Vec::new();
        }
        savestate::snapshot::encode(SNAPSHOT, &(self.kernel.media_id(), self))
    }

    /// A failed restore leaves the currently running guest and DVD intact.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (media, mut next): (_, Self) = savestate::snapshot::decode(SNAPSHOT, data)?;
        if self.kernel.media_id() != media || next.executable != self.executable || next.exports != self.exports {
            return Err("Xbox snapshot belongs to another game".into());
        }
        if let Some(mode) = next.kernel.display {
            if mode.width == 0 || mode.width > 1920 || mode.height == 0 || mode.height > 1080
                || !matches!(mode.bytes_per_pixel, 2 | 4)
            {
                return Err("invalid Xbox display mode".into());
            }
        }
        // Both frontends redraw immediately on restore. Check every visible
        // row while a failed read can still leave the running machine intact.
        next.scanout(&mut Vec::new())?;
        next.kernel.reconnect(&mut self.kernel)?;
        next.pgraph.reconnect_renderer(&mut self.pgraph);
        next.jit = std::mem::take(&mut self.jit);
        next.jit.flush();
        *self = next;
        Ok(())
    }
}
