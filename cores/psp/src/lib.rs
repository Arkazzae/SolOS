//! PSP-1000 core: Allegrex, executable/module loading and a user kernel.
//! No filesystem or other host I/O lives in the core.
//!
//! The user kernel implements a growing set of PSP services; GE, audio and
//! firmware boot are still being developed. Unsupported operations stop
//! explicitly. Instruction counts are a work
//! budget, not emulated CPU cycles.

pub mod atrac;
pub mod audio;
pub mod console_crypto;
pub mod cpu;
mod crypto_primitives;
pub mod devices;
pub mod elf;
pub mod fpu;
pub mod font;
pub mod atrac3;
pub mod atrac3plus;
pub mod codecs;
pub mod gamedata;
pub mod ge;
pub mod h264;
pub mod host;
pub mod io;
mod jit;
pub mod kernel;
mod kirk_keys;
pub mod memory;
pub mod modules;
pub mod mp3;
pub mod mp3dec;
pub mod mpeg;
pub mod msgdialog;
pub mod osk;
pub mod pgd;
pub mod sas;
mod snapshot;
pub mod savedata;
pub mod vfpu;

pub use cpu::{Cpu, CpuError, StepOutcome};
pub use elf::{Executable, Export, Import, LoadError, LoadedSegment};
pub use memory::{Memory, MemoryError};

use std::collections::{BTreeMap, BTreeSet};

/// The pad's buttons as `Psp::set_input` takes them (PSPSDK pspctrl.h).
pub mod buttons {
    pub const SELECT: u32 = 0x0001;
    pub const START: u32 = 0x0008;
    pub const UP: u32 = 0x0010;
    pub const RIGHT: u32 = 0x0020;
    pub const DOWN: u32 = 0x0040;
    pub const LEFT: u32 = 0x0080;
    pub const L: u32 = 0x0100;
    pub const R: u32 = 0x0200;
    pub const TRIANGLE: u32 = 0x1000;
    pub const CIRCLE: u32 = 0x2000;
    pub const CROSS: u32 = 0x4000;
    pub const SQUARE: u32 = 0x8000;
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Psp {
    program_id: u32,
    cpu: Cpu,
    memory: Memory,
    #[serde(skip)]
    jit: jit::Jit,
    instructions: u64,
    imports: Vec<Import>,
    import_stubs: BTreeMap<u32, usize>,
    resolved_imports: BTreeSet<usize>,
    dynamic_targets: BTreeMap<u32, (u32, u32)>,
    /// One bit for each word of RAM whose address `step` must look up before running it: import stubs,
    /// dynamic targets and the kernel's return addresses. Every other address in RAM runs straight away.
    #[serde(skip)]
    special: Vec<u64>,
    /// Per 4 KiB RAM page, whether any word in it is `special`: a byte table that stays in the L1 cache
    /// where the megabyte of `special` bits does not.
    #[serde(skip)]
    special_pages: Vec<u8>,
    kernel: Option<kernel::Kernel>,
    /// Whether `run` stops while a dialog waits for the host (`set_pause_for_dialogs`).
    pause_for_dialogs: bool,
}

const SPECIAL_WORDS: usize = memory::RAM_SIZE / 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HostRequestKind {
    Savedata,
    Message,
    /// The on-screen keyboard: answer with `respond_keyboard`.
    Keyboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    BudgetExhausted,
    Syscall { code: u32 },
    Break { code: u32 },
    Exited { status: u32 },
    Waiting,
    HostRequest { kind: HostRequestKind, token: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunResult {
    /// Instructions completed by this call, including SYSCALL/BREAK events.
    pub instructions: u64,
    pub reason: StopReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Psp {
    /// Creates a machine with zeroed registers and memory, ready for injected
    /// machine code. The host supplies any stack and arguments it needs.
    pub fn new(entry: u32) -> Self {
        Self {
            program_id: entry,
            cpu: Cpu::new(entry),
            memory: Memory::new(),
            jit: Default::default(),
            instructions: 0,
            imports: Vec::new(),
            import_stubs: BTreeMap::new(),
            resolved_imports: BTreeSet::new(),
            dynamic_targets: BTreeMap::new(),
            special: Vec::new(),
            special_pages: Vec::new(),
            kernel: None,
            pause_for_dialogs: true,
        }
        .with_special()
    }

    fn with_special(mut self) -> Self {
        self.mark_special();
        self
    }

    /// Rebuilds `special` from the stub and target maps; call after changing either.
    fn mark_special(&mut self) {
        self.special.clear();
        self.special.resize(SPECIAL_WORDS / 64, 0);
        self.special_pages.clear();
        self.special_pages.resize(SPECIAL_WORDS / 1024, 0);
        let returns = [
            kernel::THREAD_RETURN,
            kernel::CALLBACK_RETURN,
            kernel::MODULE_FUNCTION_RETURN,
            kernel::INTERRUPT_RETURN,
            kernel::MPEG_CALLBACK_RETURN,
        ];
        let addresses = self.import_stubs.keys().chain(self.dynamic_targets.keys()).chain(&returns);
        for &address in addresses {
            let word = address.wrapping_sub(memory::RAM_BASE) as usize / 4;
            if word < SPECIAL_WORDS {
                self.special[word / 64] |= 1 << (word % 64);
                self.special_pages[word / 1024] = 1;
            }
        }
        // Blocks are looked up by pc alone: none may start at an address that has just become special.
        self.jit.flush();
    }

    /// Whether the instruction at `pc` may need the kernel or an import check before it runs.
    #[inline(always)]
    fn special(&self, pc: u32) -> bool {
        let offset = pc.wrapping_sub(memory::RAM_BASE);
        let word = offset as usize / 4;
        offset & 3 != 0
            || word >= SPECIAL_WORDS
            || (self.special_pages[word / 1024] != 0 && self.special[word / 64] & (1 << (word % 64)) != 0)
    }

    /// Loads a static executable. This prepares code and BSS, not the PSP
    /// runtime: GP, stack, arguments and threads are not initialized. Known
    /// import stubs stop explicitly until their kernel services are implemented.
    pub fn with_elf(bytes: &[u8]) -> Result<Self, LoadError> {
        Self::load_executable(bytes, false)
    }

    /// Starts the module in the emulated user kernel, with its GP, allocated
    /// stack, thread return trampoline and implemented HLE imports linked.
    pub fn boot_elf(bytes: &[u8]) -> Result<Self, LoadError> {
        Self::load_executable(bytes, true)
    }

    fn load_executable(bytes: &[u8], hle: bool) -> Result<Self, LoadError> {
        let mut memory = Memory::new();
        let executable = elf::load(&mut memory, bytes)?;
        if !executable.has_entry() {
            return Err(LoadError::Unsupported(
                "a library without an entry point cannot be the main program",
            ));
        }
        let mut cpu = Cpu::new(executable.entry);
        let kernel = if hle {
            if executable.imports.len() > 0xeffff {
                return Err(LoadError::Unsupported("too many imported functions"));
            }
            for (index, import) in executable.imports.iter().enumerate() {
                if kernel::Kernel::supports(import) {
                    memory.write_u32(import.stub, 0x03e0_0008)?;
                    memory.write_u32(
                        import.stub + 4,
                        ((kernel::IMPORT_SYSCALL_BASE + index as u32) << 6) | 0x0c,
                    )?;
                }
            }
            let mut user_kernel = kernel::Kernel::boot(
                &mut cpu,
                &mut memory,
                &executable.segments,
                executable.gp.unwrap_or(0),
            )
            .map_err(LoadError::Invalid)?;
            user_kernel.modules = Some(modules::ModuleManager::new(executable.clone()));
            Some(user_kernel)
        } else {
            None
        };
        let import_stubs = executable
            .imports
            .iter()
            .enumerate()
            .flat_map(|(index, import)| [(import.stub, index), (import.stub + 4, index)])
            .collect();
        let mut machine = Self {
            program_id: savestate::snapshot::checksum(bytes),
            cpu,
            memory,
            jit: Default::default(),
            instructions: 0,
            imports: executable.imports,
            import_stubs,
            resolved_imports: BTreeSet::new(),
            dynamic_targets: BTreeMap::new(),
            special: Vec::new(),
            special_pages: Vec::new(),
            kernel,
            pause_for_dialogs: true,
        }
        .with_special();
        if hle {
            machine.refresh_imports()?;
        }
        Ok(machine)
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

    pub fn instructions(&self) -> u64 {
        self.instructions
    }

    pub fn imports(&self) -> &[Import] {
        &self.imports
    }

    fn refresh_imports(&mut self) -> Result<(), LoadError> {
        let Some(kernel) = &mut self.kernel else {
            return Ok(());
        };
        if let Some(modules) = &kernel.modules {
            self.imports = modules
                .modules()
                .flat_map(|module| module.executable.imports.iter().cloned())
                .collect();
        }
        if self.imports.len() > 0xeffff {
            return Err(LoadError::Unsupported("too many imports"));
        }
        self.import_stubs.clear();
        self.resolved_imports.clear();
        self.dynamic_targets.clear();
        for (index, import) in self.imports.iter().enumerate() {
            self.import_stubs
                .extend([(import.stub, index), (import.stub + 4, index)]);
            if kernel::Kernel::supports(import) {
                self.memory.write_u32(import.stub, 0x03e0_0008)?;
                self.memory.write_u32(
                    import.stub + 4,
                    ((kernel::IMPORT_SYSCALL_BASE + index as u32) << 6) | 0x0c,
                )?;
                self.resolved_imports.insert(index);
            } else if let Some(export) = kernel
                .modules
                .as_ref()
                .and_then(|modules| modules.lookup_export(&import.library, import.nid))
                .filter(|export| !export.is_variable)
            {
                let gp = kernel
                    .modules
                    .as_ref()
                    .and_then(|modules| modules.lookup(export.address))
                    .and_then(|module| module.executable.gp)
                    .unwrap_or(0);
                self.dynamic_targets
                    .insert(import.stub, (export.address, gp));
                self.memory.write_u32(import.stub, 0x03e0_0008)?;
                self.memory.write_u32(import.stub + 4, 0)?;
                self.resolved_imports.insert(index);
            } else {
                self.memory.write_u32(import.stub, 0x03e0_0008)?;
                self.memory.write_u32(import.stub + 4, 0)?;
            }
        }
        kernel.module_imports_dirty = false;
        self.mark_special();
        Ok(())
    }

    pub fn kernel(&self) -> Option<&kernel::Kernel> {
        self.kernel.as_ref()
    }

    /// Attaches a GPU renderer to the GE, or takes it away (docs/psp.md, the GPU path).
    /// Like `Ge::set_renderer`: attach between frames, when the machine is not drawing.
    /// The GE lives in the user kernel: without one the renderer is left unused.
    pub fn set_ge_renderer(&mut self, renderer: Option<Box<dyn ge::Renderer>>) {
        if let Some(kernel) = &mut self.kernel {
            kernel.ge.set_renderer(renderer);
        }
    }

    pub fn attach_console_crypto(
        &mut self,
        host: Box<dyn console_crypto::Host>,
    ) -> Result<(), console_crypto::Error> {
        let kernel = self
            .kernel
            .as_mut()
            .ok_or(console_crypto::Error::Unavailable)?;
        kernel.console_crypto.attach(host);
        Ok(())
    }

    pub fn attach_filesystem(
        &mut self,
        filesystem: Box<dyn io::FileSystem>,
    ) -> Result<(), &'static str> {
        let kernel = self
            .kernel
            .as_mut()
            .ok_or("filesystem needs the user kernel")?;
        kernel.io.attach(filesystem);
        kernel.devices.set_disc_present(true);
        kernel.devices.set_disc_active(true);
        Ok(())
    }

    /// Configures virtual physical inputs, independently of networking/audio backends.
    /// This does not connect a network, initialize a driver or attach a codec.
    pub fn set_peripheral_state(
        &mut self,
        state: devices::PeripheralState,
    ) -> Result<(), &'static str> {
        let kernel = self
            .kernel
            .as_mut()
            .ok_or("peripherals need the user kernel")?;
        kernel.devices.set_peripheral_state(state);
        Ok(())
    }

    pub fn peripheral_state(&self) -> Option<devices::PeripheralState> {
        self.kernel
            .as_ref()
            .map(|kernel| kernel.devices.peripheral_state())
    }

    pub fn set_input(&mut self, buttons: u32, lx: u8, ly: u8) {
        if let Some(kernel) = &mut self.kernel {
            kernel
                .devices
                .set_input_at(kernel.clock_us, buttons, lx, ly);
        }
    }

    /// Queues controller input at a virtual microsecond timestamp, including
    /// transitions while the scheduler skips idle time. Returns false without
    /// HLE, for past timestamps, or when the 4096-event host queue is full.
    pub fn queue_input(&mut self, clock_us: u64, buttons: u32, lx: u8, ly: u8) -> bool {
        self.kernel.as_mut().is_some_and(|kernel| {
            clock_us >= kernel.clock_us && kernel.devices.queue_input(clock_us, buttons, lx, ly)
        })
    }

    /// Sets the Unix time at emulated boot and a fixed local UTC offset.
    /// Advancing the guest clock advances this RTC without reading host time.
    pub fn set_rtc(
        &mut self,
        epoch_seconds: u64,
        timezone_minutes: i32,
    ) -> Result<(), &'static str> {
        let kernel = self.kernel.as_mut().ok_or("RTC needs the user kernel")?;
        kernel.rtc_epoch_seconds = epoch_seconds;
        kernel.rtc_timezone_minutes = timezone_minutes;
        Ok(())
    }

    /// Sets microseconds already accumulated when this virtual console booted.
    /// The guest reads this base plus elapsed virtual time, independently of
    /// calendar/timezone settings. Fresh consoles default to zero. Updating the
    /// base does not reset elapsed guest time; the host owns any persistence or
    /// powered-off interval policy. The unsigned result wraps at 64 bits.
    pub fn set_rtc_accumulative_base(&mut self, base_us: u64) -> Result<(), &'static str> {
        self.kernel
            .as_mut()
            .ok_or("RTC needs the user kernel")?
            .rtc_accumulative_base_us = base_us;
        Ok(())
    }

    /// Sets this virtual console's synthetic locally administered unicast MAC.
    /// This configures an identity only; it does not enable a network link.
    pub fn set_network_mac(&mut self, mac: [u8; 6]) -> Result<(), &'static str> {
        self.kernel
            .as_mut()
            .ok_or("network identity needs the user kernel")?
            .set_network_mac(mac)
    }

    /// Supplies a stable synthetic identity for this virtual PSP and its saves.
    pub fn set_open_psid(&mut self, id: [u8; 16]) -> Result<(), &'static str> {
        self.kernel
            .as_mut()
            .ok_or("OpenPSID needs the user kernel")?
            .open_psid = id;
        Ok(())
    }

    /// Supplies the standalone ATRAC service's host codec factory; core does no I/O.
    pub fn attach_atrac_decoder(
        &mut self,
        factory: Box<dyn mpeg::decoder::DecoderFactory>,
    ) -> Result<(), kernel::KernelError> {
        self.kernel
            .as_mut()
            .ok_or(kernel::KernelError::State(
                "ATRAC decoder needs the user kernel",
            ))?
            .atrac
            .attach_decoder(factory)?;
        Ok(())
    }

    /// Supplies sceMp3's host codec factory, for the handles a game initializes from now on.
    pub fn attach_mp3_decoder(
        &mut self,
        factory: Box<dyn mpeg::decoder::DecoderFactory>,
    ) -> Result<(), kernel::KernelError> {
        self.kernel
            .as_mut()
            .ok_or(kernel::KernelError::State("MP3 decoder needs the user kernel"))?
            .mp3
            .attach_decoder(factory);
        Ok(())
    }

    /// Attaches an explicit host codec factory. The MPEG core performs no I/O.
    pub fn attach_mpeg_decoder(
        &mut self,
        factory: Box<dyn mpeg::decoder::DecoderFactory>,
    ) -> Result<(), kernel::KernelError> {
        self.kernel
            .as_mut()
            .ok_or(kernel::KernelError::State(
                "MPEG decoder needs the user kernel",
            ))?
            .mpeg
            .attach_decoder(factory);
        Ok(())
    }

    pub fn respond_savedata(
        &mut self,
        token: u64,
        choice: savedata::SavedataChoice,
    ) -> Result<(), savedata::SavedataError> {
        self.kernel
            .as_mut()
            .ok_or(savedata::SavedataError::InvalidChoice)?
            .savedata
            .respond(token, choice)
    }

    pub fn controller_input(&self) -> Option<(u32, u8, u8)> {
        self.kernel
            .as_ref()
            .map(|kernel| kernel.devices.input_state())
    }

    pub fn drain_controller_changes(&mut self) -> Vec<(u64, u32, u8, u8)> {
        self.kernel
            .as_mut()
            .map(|kernel| kernel.devices.drain_input_changes(kernel.clock_us))
            .unwrap_or_default()
    }

    /// Drains up to `max_frames` stereo signed PCM frames at 48 kHz.
    pub fn drain_audio(&mut self, max_frames: usize) -> Vec<[i16; 2]> {
        if let Some(kernel) = &mut self.kernel {
            kernel.audio.advance(kernel.clock_us);
            kernel.audio.drain_pcm(max_frames)
        } else {
            Vec::new()
        }
    }

    /// Enable asynchronous GPU scanout. The host must request one LCD picture per tick.
    pub fn set_scene_renderer(&mut self, renderer: Box<dyn ge::SceneRenderer>) {
        if let Some(kernel) = &mut self.kernel {
            kernel.ge.set_scene_renderer(renderer);
        }
    }

    /// Release any queued GPU work and report whether a renderer was attached.
    pub fn detach_scene_renderer(&mut self) -> bool {
        self.kernel.as_mut().is_some_and(|kernel| kernel.ge.detach_scene_renderer())
    }

    pub fn frame(&mut self) -> Result<Option<Frame>, ge::GeError> {
        let Some(kernel) = &mut self.kernel else {
            return Ok(None);
        };
        let frame = kernel.devices.framebuffer(kernel.clock_us);
        if frame.address == 0 {
            return Ok(None);
        }
        if let Some(rgba) = kernel.ge.scene_frame(&frame)? {
            return Ok(Some(Frame {width: frame.width, height: frame.height, rgba}));
        }
        let mut rgba = ge::framebuffer_rgba(
            &self.memory,
            frame.address,
            frame.stride as usize,
            frame.width as usize,
            frame.height as usize,
            frame.format,
        )?;
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        Ok(Some(Frame {
            width: frame.width,
            height: frame.height,
            rgba,
        }))
    }

    /// Scan the LCD into 480 × 272 host RGB565 pixels. With no kernel or no active
    /// framebuffer, return false and leave the previous picture untouched.
    pub fn frame_rgb565(&mut self, out: &mut [u16]) -> Result<bool, ge::GeError> {
        let Some(kernel) = &mut self.kernel else {
            return Ok(false);
        };
        let frame = kernel.devices.framebuffer(kernel.clock_us);
        if frame.address == 0 {
            return Ok(false);
        }
        if let Some(rgba) = kernel.ge.scene_frame(&frame)? {
            if out.len() != rgba.len() / 4 {
                return Err(ge::GeError::Invalid("invalid RGB565 output length"));
            }
            for (dst, pixel) in out.iter_mut().zip(rgba.chunks_exact(4)) {
                *dst = (u16::from(pixel[0]) >> 3) << 11 | (u16::from(pixel[1]) >> 2) << 5 | u16::from(pixel[2]) >> 3;
            }
            return Ok(true);
        }
        ge::framebuffer_rgb565(
            &self.memory,
            frame.address,
            frame.stride as usize,
            frame.width as usize,
            frame.height as usize,
            frame.format,
            out,
        )?;
        Ok(true)
    }

    pub fn step(&mut self) -> Result<StepOutcome, CpuError> {
        if self.special(self.cpu.pc)
            && let Some(outcome) = self.special_step()?
        {
            return Ok(outcome);
        }
        self.plain_step()
    }

    /// The kernel's return addresses, dynamic targets and unresolved import stubs: Some when the address was
    /// handled without running the instruction there.
    fn special_step(&mut self) -> Result<Option<StepOutcome>, CpuError> {
        if self.cpu.pc == kernel::MPEG_CALLBACK_RETURN
            && let Some(kernel) = &mut self.kernel
        {
            kernel
                .handle_mpeg_callback_return(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            kernel
                .poll_scheduler(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            return Ok(Some(StepOutcome::Executed));
        }
        if self.cpu.pc == kernel::INTERRUPT_RETURN
            && let Some(kernel) = &mut self.kernel
        {
            kernel
                .handle_interrupt_return(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            return Ok(Some(StepOutcome::Executed));
        }
        if self.cpu.pc == kernel::MODULE_FUNCTION_RETURN
            && let Some(kernel) = &mut self.kernel
        {
            kernel
                .return_module_function(&mut self.cpu)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            return Ok(Some(StepOutcome::Executed));
        }
        if let Some(&(entry, gp)) = self.dynamic_targets.get(&self.cpu.pc)
            && let Some(kernel) = &mut self.kernel
        {
            kernel.enter_module_function(&mut self.cpu, entry, gp);
            return Ok(Some(StepOutcome::Executed));
        }
        if self.cpu.pc == kernel::CALLBACK_RETURN
            && let Some(kernel) = &mut self.kernel
        {
            kernel
                .handle_callback_return(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            kernel
                .poll_scheduler(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            return Ok(Some(StepOutcome::Executed));
        }
        if self.cpu.pc == kernel::THREAD_RETURN
            && let Some(kernel) = &mut self.kernel
        {
            kernel
                .handle_return(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            if kernel.module_imports_dirty {
                self.refresh_imports().map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            }
            return Ok(Some(StepOutcome::Executed));
        }
        if let Some(&index) = self.import_stubs.get(&self.cpu.pc) {
            let import = &self.imports[index];
            if !self.resolved_imports.contains(&index) {
                return Err(CpuError::UnresolvedImport {
                    pc: self.cpu.pc,
                    library: import.library.clone(),
                    nid: import.nid,
                });
            }
        }
        Ok(None)
    }

    fn plain_step(&mut self) -> Result<StepOutcome, CpuError> {
        self.plain_run(1).map(|(_, outcome)| outcome)
    }

    /// How many instructions may run back to back with nothing for the kernel between them: up to the next
    /// 256th instruction (when the GE and the scheduler run), the instruction that reaches the clock's next
    /// microsecond (`Kernel::quiet_cycles`), and `left`. At least one.
    fn quiet_room(&self, left: u64) -> u64 {
        let Some(kernel) = &self.kernel else {
            return left;
        };
        left.min(256 - (self.instructions & 255)).min(kernel.quiet_cycles())
    }

    /// Runs up to `most` instructions (at least one) as `plain_step` would one at a time, stopping after a
    /// SYSCALL or BREAK and before an address `special` marks; returns how many ran and the last one's
    /// outcome. Within `quiet_room` nothing the kernel does between instructions has any effect until the
    /// last one (the clock and the GE move on only there), so the clock is advanced once for all of them.
    fn plain_run(&mut self, most: u64) -> Result<(u64, StepOutcome), CpuError> {
        crate::jit::ensure_execute_mode();
        self.cpu.begin_batch(&self.memory);
        let mut count = 0;
        // A compiled block runs a batch at once; FLAG means it stopped
        // before an instruction only the interpreter takes (a fault, a
        // SYSCALL, an unsupported delay slot), which runs alone below and
        // then lets batching resume, exactly as the loop always has.
        let mut forced = false;
        let stepped = loop {
            if !forced
                && count < most
                && let Some((ran, flagged)) = self.run_block(most - count)
            {
                count += ran;
                if flagged {
                    forced = true;
                    continue;
                }
                if count == most || self.special(self.cpu.pc) {
                    break Ok(StepOutcome::Executed);
                }
                continue;
            }
            forced = false;
            match self.cpu.step_instruction(&mut self.memory) {
                Ok(outcome) => {
                    count += 1;
                    if outcome != StepOutcome::Executed || count == most || self.special(self.cpu.pc) {
                        break Ok(outcome);
                    }
                }
                Err(error) => break Err(error),
            }
        };
        self.cpu.end_batch(&self.memory, stepped.is_err());
        self.instructions = self.instructions.wrapping_add(count);
        if count != 0
            && let Some(kernel) = &mut self.kernel
        {
            kernel.advance_cycles(count as u32);
        }
        let outcome = stepped?;
        if let StepOutcome::Syscall { code } = outcome
            && let Some(kernel) = &mut self.kernel
            && let Some(index) = code.checked_sub(kernel::IMPORT_SYSCALL_BASE)
            && let Some(import) = self
                .imports
                .get(index as usize)
                .filter(|import| kernel::Kernel::supports(import))
        {
            kernel
                .invoke(import, &mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            if kernel.module_imports_dirty {
                self.refresh_imports().map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            }
            return Ok((count, StepOutcome::Executed));
        }
        if matches!(outcome, StepOutcome::Executed)
            && self.instructions & 255 == 0
            && let Some(kernel) = &mut self.kernel
        {
            kernel
                .pump_ge(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
            kernel
                .poll_scheduler(&mut self.cpu, &mut self.memory)
                .map_err(|error| CpuError::Kernel {
                    pc: self.cpu.pc,
                    message: error.to_string(),
                })?;
        }
        Ok((count, outcome))
    }

    /// What the on-screen keyboard asks for, while it waits for an answer.
    pub fn pending_keyboard(&self) -> Option<&osk::KeyboardRequest> {
        self.kernel.as_ref()?.osk.awaiting_response()
    }
    /// Answers the on-screen keyboard: the text typed, or None to cancel.
    pub fn respond_keyboard(&mut self, token: u64, text: Option<String>) -> Result<(), osk::KeyboardError> {
        self.kernel.as_mut().ok_or(osk::KeyboardError::InvalidAnswer)?.osk.respond(token, text)
    }
    pub fn pending_message(&self) -> Option<&msgdialog::MessageRequest> {
        self.kernel.as_ref()?.msgdialog.pending_request()
    }
    pub fn respond_message(
        &mut self,
        token: u64,
        choice: msgdialog::MessageChoice,
    ) -> Result<(), msgdialog::MessageError> {
        self.kernel
            .as_mut()
            .ok_or(msgdialog::MessageError::InvalidChoice)?
            .msgdialog
            .respond(token, choice)
    }
    fn host_request(&self) -> Option<(HostRequestKind, u64)> {
        let kernel = self.kernel.as_ref()?;
        if let Some(r) = kernel.savedata.awaiting_response() {
            return Some((HostRequestKind::Savedata, r.token));
        }
        if let Some(r) = kernel.osk.awaiting_response() {
            return Some((HostRequestKind::Keyboard, r.token));
        }
        kernel
            .msgdialog
            .awaiting_response()
            .map(|r| (HostRequestKind::Message, r.token))
    }

    /// Whether `run` stops while a message, save or keyboard dialog waits for the host's answer
    /// (`StopReason::HostRequest`; the default, for a host that answers at once, as `run-psp` does), or runs
    /// on with the dialog showing, as the PSP does, for a host that answers between frames (the game host,
    /// through `host::dialogs`). Nothing in the dialogs times out: one waits until it is answered.
    pub fn set_pause_for_dialogs(&mut self, pause: bool) {
        self.pause_for_dialogs = pause;
    }

    fn dialog_stop(&self) -> Option<(HostRequestKind, u64)> {
        if self.pause_for_dialogs { self.host_request() } else { None }
    }

    /// Runs until the PSP's clock reaches `until_us`, as a host does for each frame it shows; returns
    /// early on what `run` returns early on. A machine with no kernel runs `budget` instructions.
    pub fn run_until(&mut self, until_us: u64, budget: u64) -> Result<RunResult, CpuError> {
        self.run_inner(budget, Some(until_us))
    }

    /// Runs at most `budget` instructions, returning early for a host-visible
    /// trap. An event advances the CPU; a subsequent call resumes after it.
    /// CPU errors stop on the faulting instruction and do not count it.
    pub fn run(&mut self, budget: u64) -> Result<RunResult, CpuError> {
        self.run_inner(budget, None)
    }

    fn run_inner(&mut self, budget: u64, until_us: Option<u64>) -> Result<RunResult, CpuError> {
        let initial = self.instructions;
        if let Some((kind, token)) = self.dialog_stop() {
            return Ok(RunResult {
                instructions: 0,
                reason: StopReason::HostRequest { kind, token },
            });
        }
        // Steps: an instruction, or an address the kernel handles (`special_step`).
        let mut steps = 0;
        while steps < budget {
            if let Some(kernel) = &self.kernel {
                // A single HLE wait can advance time by an entire frame.
                // Recheck before the next batch, even in a short vblank loop.
                if until_us.is_some_and(|end| kernel.clock_us >= end) {
                    break;
                }
                if let Some(status) = kernel.exit_status {
                    return Ok(RunResult {
                        instructions: self.instructions.wrapping_sub(initial),
                        reason: StopReason::Exited { status },
                    });
                }
                if !kernel.running() {
                    return Ok(RunResult {
                        instructions: self.instructions.wrapping_sub(initial),
                        reason: StopReason::Waiting,
                    });
                }
            }
            // Only the kernel changes whether the game exited, waits or asks the host something, so these
            // checks hold for a whole `plain_run`.
            let outcome = if self.special(self.cpu.pc) {
                steps += 1;
                self.step()?
            } else {
                let (count, outcome) = self.plain_run(self.quiet_room(budget - steps))?;
                steps += count;
                outcome
            };
            if let Some((kind, token)) = self.dialog_stop() {
                return Ok(RunResult {
                    instructions: self.instructions.wrapping_sub(initial),
                    reason: StopReason::HostRequest { kind, token },
                });
            }
            let reason = match outcome {
                StepOutcome::Executed => continue,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcd_scanout_ignores_framebuffer_alpha_but_preserves_rgb() {
        let mut machine = Psp::new(0x0880_4000);
        let mut kernel =
            kernel::Kernel::boot(&mut machine.cpu, &mut machine.memory, &[], 0).unwrap();
        machine.memory.write_u32(0x0400_0000, 0x0033_2211).unwrap();
        machine.cpu.r[4..8].copy_from_slice(&[0x0400_0000, 512, 3, 0]);
        kernel
            .invoke(
                &Import {
                    library: "sceDisplay".into(),
                    nid: 0x289d_82fe,
                    stub: 0x0880_4000,
                },
                &mut machine.cpu,
                &mut machine.memory,
            )
            .unwrap();
        machine.kernel = Some(kernel);
        let frame = machine.frame().unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (480, 272));
        assert_eq!(&frame.rgba[..4], &[0x11, 0x22, 0x33, 255]);
        assert_eq!(machine.memory.read_u32(0x0400_0000).unwrap(), 0x0033_2211);
    }

    #[test]
    fn unimplemented_import_does_not_silently_execute_its_return_stub() {
        let stub = 0x0880_5000;
        let mut machine = Psp::new(stub);
        machine.memory.write_u32(stub, 0x03e0_0008).unwrap();
        machine.memory.write_u32(stub + 4, 0).unwrap();
        machine.cpu.r[31] = 0x0880_4000;
        machine.imports.push(Import {
            library: "ThreadManForUser".into(),
            nid: 0x446d_8de6,
            stub,
        });
        machine.import_stubs.extend([(stub, 0), (stub + 4, 0)]);
        machine.mark_special();
        for pc in [stub, stub + 4] {
            machine.cpu.jump(pc);
            assert_eq!(
                machine.run(10),
                Err(CpuError::UnresolvedImport {
                    pc,
                    library: "ThreadManForUser".into(),
                    nid: 0x446d_8de6,
                })
            );
            assert_eq!(machine.instructions(), 0);
            assert_eq!(machine.cpu.pc, pc);
        }
    }
}
