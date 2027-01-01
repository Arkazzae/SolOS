//! Experimental PS2 core with direct ELF/kernel HLE and system CPU execution.
//! Device coverage and compatibility are still incomplete; retail gameplay is
//! not verified. The interpreter is the reference for future recompilers.
//! The core receives sector data from a host-provided reader.

pub mod cache;
pub mod cdvd_hle;
pub mod cop0;
pub mod cpu;
pub mod disc_fs;
pub mod elf;
pub mod fpu;
pub mod gs;
pub mod hardware;
pub mod host;
pub mod iop;
pub mod iop_bios;
pub mod iop_bus;
pub mod iop_cache;
pub mod iop_cdvdman;
pub mod iop_cmd;
pub mod iop_dma;
pub mod iop_dmacman;
pub mod iop_fileio;
pub mod iop_heap;
pub mod iop_hle;
pub mod iop_interrupts;
pub mod iop_ioman;
pub mod iop_kernel;
pub mod iop_library_lifecycle;
pub mod iop_linker;
pub mod iop_reboot;
pub mod iop_rpc;
pub mod iop_secrman;
pub mod iop_sifman;
pub mod iop_sio2;
pub mod iop_ssbus;
pub mod iop_stdio;
pub mod iop_sysclib;
pub mod iop_timers;
pub mod iop_timrman;
pub mod iop_vblank;
pub mod ipu;
pub mod irx;
pub mod kernel;
pub mod loadfile_hle;
pub mod mc;
pub mod memory;
pub mod mmi;
pub mod ohci;
pub mod sif;
pub mod sif_rpc;
mod spin;
pub mod spu2;
pub mod video_timing;
pub mod vif;
pub mod vu;

pub use cpu::{Cpu, CpuError, StepOutcome};
pub use elf::{Executable, LoadError};
use kernel::{Kernel, KernelError};
pub use memory::{Memory, MemoryError};

#[derive(Debug)]
pub enum BootError {
    Executable(LoadError),
    Kernel(KernelError),
    Iop(iop_hle::HleError),
}

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Executable(e) => e.fmt(f),
            Self::Kernel(e) => e.fmt(f),
            Self::Iop(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for BootError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    BudgetExhausted,
    Syscall { code: u32 },
    Break { code: u32 },
    Exited { status: i32 },
    Waiting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub instructions: u64,
    pub reason: StopReason,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Ps2 {
    // Identify the boot image independently of writable guest RAM.
    boot_id: u32,
    cpu: Cpu,
    memory: Box<Memory>,
    executable: Option<Executable>,
    instructions: u64,
    hardware: bool,
    kernel: Option<Kernel>,
    waiting: bool,
    iop: iop::Iop,
    iop_active: bool,
    iop_hle: Option<Box<iop_hle::IopHle>>,
    #[serde(skip)]
    cdvd: Option<cdvd_hle::Drive>,
    clocks: u64,
    video: video_timing::VideoTiming,
    #[serde(skip)]
    frame_sink: Option<Box<dyn FnMut(gs::Frame) + 'static>>,
    frame_field: u64,
}

// Increment when changing the positional machine or RPC layout.
const SNAPSHOT: &[u8; 8] = b"SOL-PS2\x01";

impl Ps2 {
    /// Capture the executing machine, including both cards and in-flight RPC
    /// and DMA. A caller-supplied diagnostic RPC backend cannot be serialized
    /// and yields an empty snapshot.
    pub fn save_state(&self) -> Vec<u8> {
        let volume = self.iop_hle.as_deref().and_then(iop_hle::IopHle::volume_id);
        savestate::snapshot::encode(SNAPSHOT, &(volume, self))
    }

    /// The host owns the read-only medium and output callback. Reconnect them
    /// only after decoding the replacement and validating its boot identity.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (volume, mut next): (Option<u32>, Self) = savestate::snapshot::decode(SNAPSHOT, data)?;
        if next.boot_id != self.boot_id || next.executable != self.executable
            || next.hardware != self.hardware
            || volume != self.iop_hle.as_deref().and_then(iop_hle::IopHle::volume_id)
        {
            return Err("PS2 snapshot belongs to another game".into());
        }
        next.memory.restore_buffers(&self.memory)?;
        match (&mut next.iop_hle, &self.iop_hle) {
            (Some(restored), Some(current)) => {
                restored.reconnect(current)?;
                next.cdvd = restored.cdvd_drive().cloned();
            }
            (None, None) => {}
            _ => return Err("PS2 snapshot has a different boot mode".into()),
        }
        next.frame_sink = self.frame_sink.take();
        *self = next;
        Ok(())
    }

    /// Raw diagnostic machine, with no BIOS state or guest stack fabricated.
    pub fn new(entry: u32) -> Self {
        Self {
            boot_id: entry,
            cpu: Cpu::new(entry),
            memory: Box::default(),
            executable: None,
            instructions: 0,
            hardware: false,
            kernel: None,
            waiting: false,
            iop: iop::Iop::default(),
            iop_active: false,
            iop_hle: None,
            cdvd: None,
            clocks: 0,
            video: video_timing::VideoTiming::default(),
            frame_sink: None,
            frame_field: 0,
        }
    }

    pub fn with_elf(bytes: &[u8]) -> Result<Self, LoadError> {
        let mut machine = Self::new(0);
        let executable = elf::load(bytes, &mut machine.memory)?;
        machine.boot_id = savestate::snapshot::checksum(bytes);
        machine.cpu.jump(executable.entry);
        // REGINFO is metadata for the diagnostic host; raw entry keeps all
        // registers zero, as on the other raw executable runners.
        machine.executable = Some(executable);
        Ok(machine)
    }

    /// Reset-vector boot with host-supplied firmware. Devices are still being
    /// implemented; this is the system CPU path, not a BIOS HLE shortcut.
    pub fn with_bios(bytes: &[u8]) -> Result<Self, MemoryError> {
        let mut machine = Self::new(0xbfc0_0000);
        machine.memory.load_bios(bytes)?;
        machine.boot_id = savestate::snapshot::checksum(bytes);
        machine.cpu.set_system_mode(true);
        machine.hardware = true;
        machine.iop_active = true;
        Ok(machine)
    }

    pub fn boot_elf(bytes: &[u8], args: &[u8]) -> Result<Self, BootError> {
        Self::boot_elf_with_drive_profile(bytes, args, cdvd_hle::DriveProfile::default())
    }

    pub fn boot_elf_with_drive_profile(
        bytes: &[u8],
        args: &[u8],
        profile: cdvd_hle::DriveProfile,
    ) -> Result<Self, BootError> {
        let mut machine = Self::with_elf(bytes).map_err(BootError::Executable)?;
        let executable = machine.executable.as_ref().unwrap();
        let kernel = Kernel::boot(&mut machine.cpu, &mut machine.memory, executable, args)
            .map_err(BootError::Kernel)?;
        machine.kernel = Some(kernel);
        let service =
            iop_hle::IopHle::boot_console(&mut machine.memory, profile).map_err(BootError::Iop)?;
        machine.cdvd = service.cdvd_drive().cloned();
        machine.iop_hle = Some(Box::new(service));
        // Direct ELF boot inherits initialized firmware controllers. Subsequent
        // guest writes can disable them; individual syscalls never force DMAE.
        machine
            .memory
            .write_u32(0x1000_e000, 1)
            .map_err(|error| BootError::Iop(error.into()))?;
        // A directly booted executable inherits a running console display
        // oscillator. Guest CMOD writes override this explicit HLE profile.
        machine.video = video_timing::VideoTiming::new(video_timing::VideoMode::NTSC);
        // Direct ELF boot inherits an active GS readout circuit from OSDSYS,
        // configured for NTSC 640x448 (PSMCT32 frame buffer at base 0).
        machine
            .memory
            .write_u64(0x1200_0000, 1)
            .map_err(|error| BootError::Iop(error.into()))?;
        machine
            .memory
            .write_u64(0x1200_0070, 0x1400)
            .map_err(|error| BootError::Iop(error.into()))?;
        machine
            .memory
            .write_u64(0x1200_0080, 0x001b_f27f_0001_927c)
            .map_err(|error| BootError::Iop(error.into()))?;
        // Direct ELF boot inherits initialized firmware controllers and a
        // standard DualShock 2 plugged into port 0.
        machine.connect_pad(0);
        Ok(machine)
    }

    pub fn kernel(&self) -> Option<&Kernel> {
        self.kernel.as_ref()
    }
    pub fn frame(&self) -> Result<gs::Frame, gs::GsError> {
        self.memory.gs.display_frame()
    }
    pub fn iop(&self) -> &iop::Iop {
        &self.iop
    }
    pub fn iop_mut(&mut self) -> &mut iop::Iop {
        &mut self.iop
    }
    pub fn iop_hle(&self) -> Option<&iop_hle::IopHle> {
        self.iop_hle.as_deref()
    }
    pub fn load_iop_module(&mut self, bytes: &[u8]) -> Result<u32, iop_hle::HleError> {
        let service = self.iop_hle.as_mut().ok_or(iop_hle::HleError::Invalid {
            command: 0,
            reason: "native IOP BIOS is not active",
        })?;
        service.load_module(&mut self.memory, bytes)
    }
    pub fn start_iop_module(&mut self, id: u32, args: &[&[u8]]) -> Result<u32, iop_hle::HleError> {
        let service = self.iop_hle.as_mut().ok_or(iop_hle::HleError::Invalid {
            command: 0,
            reason: "native IOP BIOS is not active",
        })?;
        service.start_module(&mut self.memory, id, args)
    }
    pub fn cdvd_drive(&self) -> Option<&cdvd_hle::Drive> {
        self.cdvd.as_ref()
    }
    pub fn register_iop_service(
        &mut self,
        sid: u32,
        capacity: u32,
        backend: Box<dyn iop_hle::RpcService>,
    ) -> Result<u32, iop_hle::HleError> {
        let service = self.iop_hle.as_mut().ok_or(iop_hle::HleError::Invalid {
            command: 0,
            reason: "IOP HLE is not active",
        })?;
        service.register_service(&mut self.memory, sid, capacity, backend)
    }
    pub fn attach_disc(&mut self, disc: Box<dyn disc_fs::Disc>) -> Result<(), iop_hle::HleError> {
        let service = self.iop_hle.as_mut().ok_or(iop_hle::HleError::Invalid {
            command: 0,
            reason: "runtime disc services require IOP HLE",
        })?;
        service.attach_disc(disc)
    }
    pub fn start_iop(&mut self, entry: u32) {
        if let Some(service) = self.iop_hle.take() {
            service.shutdown(&mut self.memory);
        }
        self.cdvd = None;
        self.iop = iop::Iop::new(entry);
        self.iop_active = true;
    }

    pub fn cpu(&self) -> &Cpu {
        &self.cpu
    }
    pub fn cpu_mut(&mut self) -> &mut Cpu {
        &mut self.cpu
    }
    pub fn memory(&self) -> &Memory {
        &self.memory
    }
    pub fn memory_mut(&mut self) -> &mut Memory {
        &mut self.memory
    }
    pub fn drain_audio(&mut self) -> Vec<[i16; 2]> {
        self.memory.spu2.drain_audio()
    }
    pub fn executable(&self) -> Option<&Executable> {
        self.executable.as_ref()
    }
    pub fn instructions(&self) -> u64 {
        self.instructions
    }
    pub fn video_timing(&self) -> &video_timing::VideoTiming {
        &self.video
    }
    /// Selects the console's nominal startup profile before guest GS setup.
    /// Programmed analog CMOD2/3 registers take precedence over this fallback.
    pub fn set_default_video_mode(&mut self, mode: video_timing::VideoMode) {
        self.video.set_default_mode(mode);
    }

    /// Hands every picture the GS shows to the host: the closure receives the
    /// decoded frame at each field boundary the machine runs across, at most
    /// one delivery per boundary and none from before it was set. A GS in a
    /// format `frame` would reject delivers nothing for that field.
    pub fn set_frame_sink<F>(&mut self, sink: F)
    where
        F: FnMut(gs::Frame) + 'static,
    {
        self.frame_field = self.video.fields();
        self.frame_sink = Some(Box::new(sink));
    }

    /// Connects a DualShock 2 controller to the specified controller port (0 or 1).
    pub fn connect_pad(&mut self, port: u8) {
        self.memory.iop_hardware.sio2.connect_pad(port);
    }

    /// Disconnects the controller from the specified controller port.
    pub fn disconnect_pad(&mut self, port: u8) {
        self.memory.iop_hardware.sio2.disconnect_pad(port);
    }
    /// Plug a freshly formatted 8 MiB memory card into a port's slot 1, as if
    /// it had never been removed from a console that already held saves on it.
    pub fn connect_memcard(&mut self, port: u8) {
        self.memory.iop_hardware.sio2.connect_card(port);
    }
    /// Plug a card hosting a saved image into a port's slot 1; false refuses
    /// bytes that are not a whole card.
    pub fn connect_memcard_image(&mut self, port: u8, rows: Vec<u8>) -> bool {
        self.memory.iop_hardware.sio2.connect_card_image(port, rows)
    }
    pub fn disconnect_memcard(&mut self, port: u8) {
        self.memory.iop_hardware.sio2.disconnect_card(port);
    }

    /// Updates digital button states for the controller in `port`. Active-low (0 = pressed).
    pub fn set_pad_buttons(&mut self, port: u8, buttons: u16) {
        self.memory.iop_hardware.sio2.set_pad_buttons(port, buttons);
    }

    /// Presses the specified buttons (active-low bitmask) on the controller in `port`.
    pub fn press_pad_button(&mut self, port: u8, button_mask: u16) {
        self.memory
            .iop_hardware
            .sio2
            .press_button(port, button_mask);
    }

    /// Releases the specified buttons (active-low bitmask) on the controller in `port`.
    pub fn release_pad_button(&mut self, port: u8, button_mask: u16) {
        self.memory
            .iop_hardware
            .sio2
            .release_button(port, button_mask);
    }

    /// Updates analog stick positions for the controller in `port`. 0x80 is centered.
    pub fn set_pad_sticks(&mut self, port: u8, left: (u8, u8), right: (u8, u8)) {
        self.memory
            .iop_hardware
            .sio2
            .set_pad_sticks(port, left, right);
    }

    pub fn step(&mut self) -> Result<StepOutcome, CpuError> {
        self.issue(1).map(|(outcome, _)| outcome)
    }

    fn issue(&mut self, budget: u64) -> Result<(StepOutcome, u64), CpuError> {
        self.poll_kernel_interrupt()?;
        if self.waiting {
            self.cpu.cop0.tick();
            self.advance_devices(1)?;
            self.poll_kernel_interrupt()?;
            // A pending BIOS alarm or sleeping IOP thread keeps run() alive,
            // but need not force every intermediate EE tick through the bus.
            let extra =
                if budget > 1 && self.waiting && self.clocks & 7 != 0 && self.pending_iop_work() {
                    self.local_limit(budget - 1, false)
                } else {
                    0
                };
            if extra != 0 {
                self.cpu.cop0.advance(extra);
                self.advance_local(extra)?;
                self.poll_kernel_interrupt()?;
            }
            return Ok((StepOutcome::Stalled, 1 + extra));
        }
        let pc = self.cpu.pc;
        let outcome = if self.hardware {
            self.cpu.step_system(&mut self.memory)?
        } else {
            self.cpu.step(&mut self.memory)?
        };
        if outcome != StepOutcome::Stalled {
            self.instructions = self.instructions.wrapping_add(1);
        } else {
            self.cpu.cop0.tick();
        }
        self.advance_devices(1)?;
        if matches!(outcome, StepOutcome::Syscall { .. })
            && let Some(kernel) = &mut self.kernel
        {
            match kernel.invoke(&mut self.cpu, &mut self.memory) {
                Ok(()) => self.waiting = !kernel.has_runnable_thread(),
                Err(KernelError::NoRunnableThread) => self.waiting = true,
                Err(error) => {
                    return Err(CpuError::Kernel {
                        pc,
                        message: error.to_string(),
                    });
                }
            }
            return Ok((StepOutcome::Executed, 1));
        }
        // A synchronized tick applies pending device writes before the EE
        // can run locally. A short local run may end at any bus access.
        let extra = if budget > 1 && outcome == StepOutcome::Executed && self.clocks & 7 != 0 {
            self.issue_local(budget - 1)?
        } else {
            0
        };
        Ok((outcome, 1 + extra))
    }

    /// The last tick of a local run can deliver an IRQ or execute an IOP
    /// instruction. Every earlier IOP tick must be provably idle. This bound
    /// also applies to the polling loops inside Cpu::run_local.
    fn local_limit(&self, budget: u64, overlap_vu1: bool) -> u64 {
        if !self.kernel.as_ref().is_some_and(Kernel::sif_dma_idle)
            || self.cpu.cop0.interrupt_pending()
            || !self.memory.bus_idle(self.clocks, overlap_vu1)
        {
            return 0;
        }
        let Some(service) = &self.iop_hle else {
            return 0;
        };
        if !service.transport_idle(&self.memory) {
            return 0;
        }
        let first = 8 - (self.clocks & 7);
        let mut limit = budget;
        if limit > first {
            let idle = service.idle_ticks(&self.memory);
            limit = limit.min(first.saturating_add(idle.saturating_mul(8)));
        }
        if limit > first {
            if let Some(t) = self.memory.iop_hardware.timers.next_event_ee() {
                limit = limit.min(t);
            }
            if self.memory.usb_enabled()
                && let Some(t) = self.memory.ohci.next_frame_ticks()
            {
                limit = limit.min(first + (t - 1) * 8);
            }
        }
        limit = limit.min(self.memory.spu2.next_audio_event_ee());
        if let Some(t) = self.cpu.cop0.next_event_clocks() {
            limit = limit.min(t);
        }
        if let Some(t) = self.memory.hardware.next_timer_event_clocks() {
            limit = limit.min(t);
        }
        if let Some(t) = self.video.next_event_clocks() {
            limit = limit.min(t);
        }
        limit
    }

    fn issue_local(&mut self, budget: u64) -> Result<u64, CpuError> {
        let overlap = self.memory.vu_busy(1);
        let limit = self.local_limit(budget, overlap);
        if limit == 0 {
            return Ok(0);
        }
        let (elapsed, result) = if overlap {
            self.cpu.run_with_vu1(&mut self.memory, limit)
        } else {
            self.cpu.run_local(&mut self.memory, limit)
        };
        if elapsed != 0 {
            self.instructions = self.instructions.wrapping_add(elapsed);
            self.advance_local(elapsed)?;
        }
        result.map(|()| elapsed)
    }

    fn advance_local(&mut self, elapsed: u64) -> Result<(), CpuError> {
        // Charge all IOP opportunities strictly before the endpoint before
        // asserting any newly arrived device IRQ. The endpoint itself goes
        // through the normal pump, preserving EE -> devices -> IOP order.
        let idle = ((self.clocks & 7) + elapsed - 1) / 8;
        if idle != 0 {
            self.iop_hle
                .as_mut()
                .unwrap()
                .advance_idle_bios(idle)
                .map_err(|error| CpuError::IopHle {
                    message: error.to_string(),
                })?;
        }
        self.video.advance_local(&mut self.memory, elapsed)?;
        self.finish_slice(elapsed, idle)
    }

    fn refresh_irq_lines(&mut self) {
        self.cpu.cop0.r[13] = (self.cpu.cop0.r[13] & !0xc00) | self.memory.hardware.irq_lines();
    }

    fn advance_devices(&mut self, ticks: u64) -> Result<(), CpuError> {
        if ticks == 0 || !self.iop_active && self.iop_hle.is_none() {
            return self.advance_device_slice(ticks);
        }
        let mut left = ticks;
        while left != 0 {
            // Runnable native work and transport retain the normal one-EE-
            // tick pump order. An idle IOP still gets an opportunity at every
            // actual IOP clock, including the first new timer/video IRQ.
            // A single tick is one slice whatever the IOP does; the check
            // (every EE instruction) matters only for longer advances.
            let busy = || {
                self.iop_active
                    || self
                        .iop_hle
                        .as_ref()
                        .is_some_and(|service| service.work_pending(&self.memory))
            };
            let slice = if left == 1 || busy() {
                1
            } else if self.waiting && self.clocks & 7 != 0 {
                let local = self.local_limit(left, false);
                if local != 0 {
                    self.advance_local(local)?;
                    left -= local;
                    continue;
                }
                left.min(8 - (self.clocks & 7))
            } else if self.waiting {
                // Synchronize one tick after the previous IOP opportunity.
                1
            } else {
                left.min(8 - (self.clocks & 7))
            };
            self.advance_device_slice(slice)?;
            left -= slice;
        }
        Ok(())
    }
    fn advance_device_slice(&mut self, ticks: u64) -> Result<(), CpuError> {
        self.video.advance(&mut self.memory, ticks)?;
        self.finish_slice(ticks, 0)
    }

    fn finish_slice(&mut self, ticks: u64, idle: u64) -> Result<(), CpuError> {
        if self.frame_sink.is_some() {
            let fields = self.video.fields();
            if fields != self.frame_field {
                self.frame_field = fields;
                if let (Ok(frame), Some(sink)) =
                    (self.memory.gs.display_frame(), self.frame_sink.as_mut())
                {
                    sink(frame);
                }
            }
        }
        let iop_ticks = self.pump_iop(ticks)? - idle;
        if let Some(error) = self.memory.device_error.take() {
            return Err(CpuError::Memory(error));
        }
        if let Some(service) = &mut self.iop_hle {
            service
                .pump(&mut self.memory, 16)
                .map_err(|error| CpuError::IopHle {
                    message: error.to_string(),
                })?;
            service
                .advance_bios(&mut self.memory, iop_ticks)
                .map_err(|error| CpuError::IopHle {
                    message: error.to_string(),
                })?;
        }
        if let Some(kernel) = &mut self.kernel {
            kernel
                .advance_sif_dma(&mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
        }
        self.refresh_irq_lines();
        Ok(())
    }

    fn pump_iop(&mut self, ticks: u64) -> Result<u64, CpuError> {
        let steps = ticks / 8 + ((self.clocks & 7) + (ticks & 7)) / 8;
        self.clocks = self.clocks.wrapping_add(ticks);
        if !self.iop_active {
            return Ok(steps);
        }
        for _ in 0..steps {
            let step = self.iop.step(&mut *self.memory);
            if let Some(feature) = step.unsupported {
                return Err(CpuError::Iop {
                    pc: step.pc,
                    message: format!("unsupported IOP feature {feature:?}"),
                });
            }
        }
        Ok(steps)
    }

    fn poll_kernel_interrupt(&mut self) -> Result<(), CpuError> {
        self.refresh_irq_lines();
        if let Some(kernel) = &mut self.kernel {
            // Only a syscall can block a thread. Between syscalls, a
            // dispatched interrupt is the only way to leave the wait.
            let entered = kernel
                .poll_interrupt(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            if entered {
                self.waiting = false;
            }
        }
        Ok(())
    }

    pub fn advance_clocks(&mut self, ticks: u64) -> Result<(), CpuError> {
        self.advance_devices(ticks)?;
        self.cpu.cop0.advance(ticks);
        self.poll_kernel_interrupt()
    }

    /// Executes at most `budget` issue/stall steps, reporting retired EE
    /// instructions separately. Raw mode exposes traps; HLE invokes the kernel.
    /// While the EE waits with the IOP idle, each EE clock is one step, and
    /// the clocks up to the next IOP clock pass at once: the devices see the
    /// same slices, and an interrupt reaches the EE at most seven clocks later.
    pub fn run(&mut self, budget: u64) -> Result<RunResult, CpuError> {
        let initial = self.instructions;
        let mut steps = 0;
        while steps < budget {
            if self.waiting {
                self.poll_kernel_interrupt()?;
            }
            if let Some(status) = self.kernel.as_ref().and_then(Kernel::exit_status) {
                return Ok(RunResult {
                    instructions: self.instructions.wrapping_sub(initial),
                    reason: StopReason::Exited { status },
                });
            }
            if self.waiting && !self.pending_iop_work() {
                if !self.ee_interrupt_ahead() {
                    return Ok(RunResult {
                        instructions: self.instructions.wrapping_sub(initial),
                        reason: StopReason::Waiting,
                    });
                }
                let slice = self.next_idle_event().min(budget - steps);
                self.advance_clocks(slice)?;
                steps += slice;
                continue;
            }
            let (outcome, spent) = self.issue(budget - steps)?;
            steps += spent;
            let reason = match outcome {
                StepOutcome::Stalled => continue,
                StepOutcome::Executed => {
                    if let Some(status) = self.kernel.as_ref().and_then(Kernel::exit_status) {
                        StopReason::Exited { status }
                    } else if self.waiting && !self.pending_iop_work() && !self.ee_interrupt_ahead()
                    {
                        StopReason::Waiting
                    } else {
                        continue;
                    }
                }
                StepOutcome::Syscall { code } => StopReason::Syscall { code },
                StepOutcome::Break { code } => StopReason::Break { code },
            };
            return Ok(RunResult {
                instructions: self.instructions.wrapping_sub(initial),
                reason,
            });
        }
        Ok(RunResult {
            instructions: self.instructions.wrapping_sub(initial),
            reason: StopReason::BudgetExhausted,
        })
    }

    /// Whether an unmasked EE interrupt will come with time alone: VBLANK
    /// start or end (the video clock never stops), or a timer counting with an
    /// interrupt enabled. Then a waiting EE idles until it, as on a console,
    /// rather than the run stopping as `Waiting`.
    fn ee_interrupt_ahead(&self) -> bool {
        let hardware = &self.memory.hardware;
        let mask = hardware.intc_mask;
        mask & 0b1100 != 0
            || (0..4).any(|i| mask & 1 << (9 + i) != 0 && hardware.timers[i].interrupt_enabled())
    }
    fn pending_iop_work(&self) -> bool {
        self.iop_hle
            .as_ref()
            .is_some_and(|service| service.work_pending(&self.memory))
    }

    fn next_idle_event(&self) -> u64 {
        let mut event = None;
        if let Some(clocks) = self.video.next_event_clocks() {
            event = Some(event.map_or(clocks, |e: u64| e.min(clocks)));
        }
        if let Some(clocks) = self.memory.hardware.next_timer_event_clocks() {
            event = Some(event.map_or(clocks, |e: u64| e.min(clocks)));
        }
        if let Some(clocks) = self.memory.iop_hardware.timers.next_event_ee() {
            event = Some(event.map_or(clocks, |e: u64| e.min(clocks)));
        }
        if let Some(clocks) = self.memory.spu2.next_dma_event_ee() {
            event = Some(event.map_or(clocks, |e: u64| e.min(clocks)));
        }
        if let Some(clocks) = self.cpu.cop0.next_event_clocks() {
            event = Some(event.map_or(clocks, |e: u64| e.min(clocks)));
        }
        if let Some(service) = &self.iop_hle
            && let Some(clocks) = service.next_event_ee()
        {
            event = Some(event.map_or(clocks, |e: u64| e.min(clocks)));
        }
        event.unwrap_or(8).max(1)
    }
}
