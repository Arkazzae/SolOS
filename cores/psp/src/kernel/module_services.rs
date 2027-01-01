//! ModuleMgrForUser services over real guest modules and entry threads.
//! ABI: PSPSDK src/user/pspmodulemgr.h and ModuleMgrForUser.S.
//! Guest error values: PPSSPP Core/HLE/ErrorCodes.h.

use super::{
    BAD_ADDRESS, BAD_ARGUMENT, Kernel, KernelError, ModuleStartWait, NO_MEMORY, THREAD_RETURN,
    Thread, ThreadState, initialize_thread_area, read_string,
};
use crate::modules::{MAIN_MODULE_ID, ModuleError, ModulePlacement, ModuleState};
use crate::{Cpu, Import, Memory};

const UNKNOWN_MODULE: u32 = 0x8002_012e;
const MEM_IN_USE: u32 = 0x8002_0131;
const PARTITION_MISMATCH: u32 = 0x8002_0132;
/// Sony's library modules whose libraries the kernel serves (sceMpeg, sceAtrac3plus, sceSasCore and the
/// codecs under them, sceLibFont), by their module names.
const HLE_MODULES: &[&str] = &[
    "sceFont_Library",
    "sceMpeg_library",
    "sceATRAC3plus_Library",
    "sceSAScore",
    "sceAudiocodec_Driver",
    "sceVideocodec_Driver",
    "sceMpegbase_Driver",
];
const ALREADY_STARTED: u32 = 0x8002_0133;
const ALREADY_STOPPED: u32 = 0x8002_0135;
const NOT_STOPPED: u32 = 0x8002_0137;
const NOT_REMOVABLE: u32 = 0x8002_0138;
const EXCLUSIVE_LOAD: u32 = 0x8002_0139;
const LIBRARY_FOUND: u32 = 0x8002_013b;
const MODULE_BUSY: u32 = 0x8002_0143;
const UNSUPPORTED_PRX: u32 = 0x8002_0148;
const ILLEGAL_SIZE: u32 = 0x8002_01bc;
const ILLEGAL_PRIORITY: u32 = 0x8002_0193;
const ILLEGAL_STACK: u32 = 0x8002_0194;
const CANNOT_STOP: u32 = 0x8002_0136;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleCall {
    pub value: u32,
    pub reschedule: bool,
    pub finish: Option<u32>,
}
impl ModuleCall {
    fn value(value: u32) -> Self {
        Self {
            value,
            reschedule: false,
            finish: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Parameters {
    stack: u32,
    priority: u32,
    attributes: u32,
}

impl Kernel {
    pub fn module_supports(import: &Import) -> bool {
        import.library == "ModuleMgrForUser"
            && matches!(
                import.nid,
                0x977d_e386
                    | 0xb7f4_6618
                    | 0x50f0_c1ec
                    | 0xd1ff_982a
                    | 0x2e09_11aa
                    | 0x748c_bed9
                    | 0xd8b7_3127
                    | 0x6443_95e2
                    | 0xf0a2_6395
                    | 0xd2fb_c957
                    | 0x8f2d_f740
            )
    }

    pub fn module_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<ModuleCall, KernelError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        let value = match import.nid {
            0x8f2d_f740 => return self.stop_unload_self(cpu, memory, a),
            0x977d_e386 => self.load_guest_module(memory, a[0], a[1], a[2]),
            0xb7f4_6618 => self.load_guest_module_fd(memory, a[0], a[2]),
            0x50f0_c1ec | 0xd1ff_982a => {
                return self.call_module_entry(memory, a, import.nid == 0x50f0_c1ec);
            }
            0x2e09_11aa => {
                if self.module_pending(a[0]) {
                    MODULE_BUSY
                } else if let Some(manager) = self.modules.as_mut() {
                    match manager.unload(a[0], &mut self.allocator) {
                        Ok(_) => {
                            self.module_imports_dirty = true;
                            a[0]
                        }
                        Err(error) => self.module_failure(error),
                    }
                } else {
                    UNKNOWN_MODULE
                }
            }
            0x748c_bed9 => self.query_guest_module(memory, a[0], a[1])?,
            0xd8b7_3127 => self
                .module_for_address(a[0])
                .map_or(UNKNOWN_MODULE, |id| id),
            0xf0a2_6395 => self.module_for_address(cpu.pc).unwrap_or(MAIN_MODULE_ID),
            0xd2fb_c957 => {
                if !word_pointer(memory, a[1]) {
                    BAD_ADDRESS
                } else if let Some(module) = self
                    .modules
                    .as_ref()
                    .and_then(|manager| manager.lookup(a[0]))
                {
                    memory.write_u32(a[1], module.executable.gp.unwrap_or(0))?;
                    0
                } else {
                    UNKNOWN_MODULE
                }
            }
            0x6443_95e2 => {
                let ids: Vec<u32> = if let Some(manager) = self.modules.as_ref() {
                    manager.modules().map(|module| module.id).collect()
                } else if self.segments.is_empty() {
                    Vec::new()
                } else {
                    vec![MAIN_MODULE_ID]
                };
                let count = ids.len().min((a[1] / 4) as usize);
                if !word_pointer(memory, a[2])
                    || (count != 0
                        && (a[0] & 3 != 0 || memory.check_range(a[0], count * 4).is_err()))
                {
                    BAD_ADDRESS
                } else {
                    for (index, id) in ids.iter().take(count).enumerate() {
                        memory.write_u32(a[0] + index as u32 * 4, *id)?;
                    }
                    memory.write_u32(a[2], ids.len() as u32)?;
                    0
                }
            }
            _ => BAD_ARGUMENT,
        };
        Ok(ModuleCall::value(value))
    }

    fn module_for_address(&self, address: u32) -> Option<u32> {
        if let Some(manager) = self.modules.as_ref() {
            return manager.lookup(address).map(|module| module.id);
        }
        self.segments
            .iter()
            .any(|segment| {
                address >= segment.address
                    && u64::from(address) < u64::from(segment.address) + u64::from(segment.size)
            })
            .then_some(MAIN_MODULE_ID)
    }

    /// Firmware resolves the module from the syscall return address, performs
    /// STOP then UNLOAD, and only on success exits/deletes the calling thread.
    /// https://github.com/uofw/uofw/blob/master/src/kd/modulemgr/start-stopModule.c
    fn stop_unload_self(
        &mut self,
        cpu: &Cpu,
        memory: &mut Memory,
        a: [u32; 6],
    ) -> Result<ModuleCall, KernelError> {
        if self.interrupt_active() {
            return Ok(ModuleCall::value(0x8002_0064));
        }
        if !self.can_block_wait(self.current) {
            return Ok(ModuleCall::value(0x8002_01a7));
        }
        if (a[2] != 0 && memory.check_range(a[2], a[1] as usize).is_err())
            || (a[3] != 0 && !word_pointer(memory, a[3]))
        {
            return Ok(ModuleCall::value(BAD_ADDRESS));
        }
        let Some(id) = self.module_for_address(cpu.pc) else {
            return Ok(ModuleCall::value(CANNOT_STOP));
        };
        let Some(module) = self
            .modules
            .as_ref()
            .and_then(|manager| manager.get(id))
            .cloned()
        else {
            return Ok(ModuleCall::value(CANNOT_STOP));
        };
        if module.executable.image_info.attributes & 1 != 0 {
            return Ok(ModuleCall::value(CANNOT_STOP));
        }
        if self.module_pending(id) {
            return Ok(ModuleCall::value(MODULE_BUSY));
        }
        if let Err(error) = module_parameters(memory, &module.executable, false, a[4]) {
            return Ok(ModuleCall::value(error));
        }
        if module.state != ModuleState::Started {
            return Ok(ModuleCall::value(if module.state == ModuleState::Loaded {
                0x8002_0134
            } else {
                ALREADY_STOPPED
            }));
        }
        if self.self_unload_busy(id, self.current) {
            return Ok(ModuleCall::value(MEM_IN_USE));
        }
        if module
            .stop_entry()
            .is_some_and(|entry| entry != 0 && entry != u32::MAX)
        {
            let result = self.call_module_entry(
                memory,
                [id, if a[2] == 0 { 0 } else { a[1] }, a[2], a[3], a[4], 0],
                false,
            )?;
            if result.reschedule {
                let wait = self
                    .threads
                    .values_mut()
                    .filter_map(|thread| thread.module_start.as_mut())
                    .find(|wait| wait.parent == self.current && wait.module == id && !wait.starting)
                    .unwrap();
                wait.self_unload = Some(a[0]);
            }
            return Ok(result);
        }
        self.modules.as_mut().unwrap().mark_stopped(id).unwrap();
        if a[3] != 0 {
            memory.write_u32(a[3], 0)?;
        }
        let result = self.finish_self_unload(id, memory)?;
        if result != 0 {
            return Ok(ModuleCall::value(result));
        }
        Ok(ModuleCall {
            value: 0,
            reschedule: true,
            finish: Some(a[0]),
        })
    }

    // Do not release code which another live thread is executing or will
    // return into through a kernel-owned saved execution frame.
    fn self_unload_busy(&self, id: u32, caller: u32) -> bool {
        let contains = |address| self.module_for_address(address) == Some(id);
        self.threads.values().any(|thread| {
            thread.id != caller
                && thread.id != self.current
                && !matches!(thread.state, ThreadState::Dormant | ThreadState::Exited)
                && (contains(thread.entry) || contains(thread.cpu.pc) || contains(thread.cpu.r[31]))
        }) || self.callback_frames.iter().any(|frame| {
            frame.thread != caller
                && frame.thread != self.current
                && (contains(frame.context.pc) || contains(frame.context.r[31]))
        }) || self.function_frames.iter().any(|(&thread, frames)| {
            thread != caller
                && thread != self.current
                && frames.iter().any(|frame| contains(frame.ra))
        })
    }

    fn finish_self_unload(&mut self, id: u32, memory: &mut Memory) -> Result<u32, KernelError> {
        let Some(module) = self.modules.as_ref().and_then(|manager| manager.get(id)) else {
            return Ok(UNKNOWN_MODULE);
        };
        let segments = module.executable.segments.clone();
        if segments.iter().any(|segment| {
            memory
                .check_range(segment.address, segment.size as usize)
                .is_err()
        }) {
            return Ok(BAD_ADDRESS);
        }
        match self
            .modules
            .as_mut()
            .unwrap()
            .unload_self(id, &mut self.allocator)
        {
            Ok(_) => {
                // Real unload invalidates old instructions, including patched
                // HLE syscalls whose import indices no longer exist.
                // https://github.com/hrydgard/pspautotests/blob/master/tests/modules/unloadfill/unloadfill.expected
                let mut trap = [0; 256];
                for word in trap.chunks_exact_mut(4) {
                    word.copy_from_slice(&0x0000_004du32.to_le_bytes());
                }
                for segment in segments {
                    if segment.flags & 1 == 0 {
                        memory.fill(segment.address, segment.size as usize, 0xff)?;
                    } else {
                        let mut offset = 0;
                        while offset < segment.size {
                            let length = (segment.size - offset).min(trap.len() as u32) as usize;
                            memory.load(segment.address + offset, &trap[..length])?;
                            offset += length as u32;
                        }
                    }
                }
                if id == MAIN_MODULE_ID {
                    self.segments.clear();
                }
                self.module_imports_dirty = true;
                Ok(0)
            }
            Err(error) => Ok(self.module_failure(error)),
        }
    }

    fn module_pending(&self, id: u32) -> bool {
        self.threads.values().any(|thread| {
            thread
                .module_start
                .as_ref()
                .is_some_and(|wait| wait.module == id)
        })
    }

    fn module_failure(&mut self, error: ModuleError) -> u32 {
        let value = match &error {
            ModuleError::UnknownModule(_) | ModuleError::InvalidId(_) => UNKNOWN_MODULE,
            ModuleError::DuplicateName(_) | ModuleError::DuplicateId(_) => EXCLUSIVE_LOAD,
            ModuleError::DuplicateExport { .. } => LIBRARY_FOUND,
            ModuleError::MainModule => NOT_REMOVABLE,
            ModuleError::InvalidState {
                state: ModuleState::Started,
                ..
            } => NOT_STOPPED,
            ModuleError::InvalidState { .. } => BAD_ARGUMENT,
            ModuleError::NoMemory => NO_MEMORY,
            ModuleError::AddressConflict { .. } => MEM_IN_USE,
            ModuleError::Load(_) => UNSUPPORTED_PRX,
            ModuleError::Memory(_) => BAD_ADDRESS,
        };
        self.last_module_error = Some(error.to_string());
        value
    }

    fn load_guest_module(
        &mut self,
        memory: &mut Memory,
        path: u32,
        _flags: u32,
        option: u32,
    ) -> u32 {
        let placement = match load_options(memory, option) {
            Ok(placement) => placement,
            Err(error) => {
                self.last_module_error = Some(format!(
                    "module load options at {option:#010x}: PSP error {error:08x}"
                ));
                return error;
            }
        };
        if self.modules.is_none() {
            return UNKNOWN_MODULE;
        }
        let path = match read_string(memory, path, 1024) {
            Ok(path) if !path.is_empty() && path.len() < 1024 => path,
            _ => return BAD_ADDRESS,
        };
        let bytes = match self.io.read_file(&path, 64 * 1024 * 1024) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.last_module_error =
                    Some(format!("load {path:?}: filesystem error {error:08x}"));
                return error;
            }
        };
        // Tekken 6 probes its savedata metadata with sceKernelLoadModule.
        // Match PPSSPP's path-based load result for an SFO. Reporting an
        // unsupported PRX here makes the game reload the character menu forever.
        // https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelModule.cpp
        if bytes.starts_with(b"\0PSF") {
            self.last_module_error = Some(format!("load {path:?}: SFO metadata is not a module"));
            return u32::MAX;
        }
        self.install_guest_module(memory, &bytes, placement)
    }

    fn load_guest_module_fd(&mut self, memory: &mut Memory, fd: u32, option: u32) -> u32 {
        // flags are unused, as for LoadModule. The supplied descriptor belongs
        // to the caller: use its current position and never reopen or close it.
        // https://github.com/pspdev/pspsdk/blob/master/src/user/ModuleMgrForUser.S
        // https://github.com/uofw/uofw/blob/master/src/kd/modulemgr/loadModule.c
        let placement = match load_options(memory, option) {
            Ok(placement) => placement,
            Err(error) => {
                self.last_module_error = Some(format!(
                    "module load options at {option:#010x}: PSP error {error:08x}"
                ));
                return error;
            }
        };
        if self.modules.is_none() {
            return UNKNOWN_MODULE;
        }
        let bytes = match self.io.read_module_fd(fd, 64 * 1024 * 1024) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.last_module_error =
                    Some(format!("load fd {fd}: filesystem error {error:08x}"));
                return error;
            }
        };
        self.install_guest_module(memory, &bytes, placement)
    }

    fn install_guest_module(
        &mut self,
        memory: &mut Memory,
        bytes: &[u8],
        placement: ModulePlacement,
    ) -> u32 {
        let id = self.uid();
        match self.modules.as_mut().unwrap().load_with_placement(
            memory,
            &mut self.allocator,
            id,
            bytes,
            placement,
        ) {
            Ok(_) => {
                self.module_imports_dirty = true;
                self.last_module_error = None;
                id
            }
            Err(error) => self.module_failure(error),
        }
    }

    fn call_module_entry(
        &mut self,
        memory: &mut Memory,
        a: [u32; 6],
        starting: bool,
    ) -> Result<ModuleCall, KernelError> {
        let id = a[0];
        if self.module_pending(id) {
            return Ok(ModuleCall::value(MODULE_BUSY));
        }
        let Some(module) = self
            .modules
            .as_ref()
            .and_then(|manager| manager.get(id))
            .cloned()
        else {
            return Ok(ModuleCall::value(UNKNOWN_MODULE));
        };
        if starting && module.state == ModuleState::Started {
            return Ok(ModuleCall::value(ALREADY_STARTED));
        }
        if !starting && module.state != ModuleState::Started {
            return Ok(ModuleCall::value(ALREADY_STOPPED));
        }
        if a[3] != 0 && !word_pointer(memory, a[3]) {
            return Ok(ModuleCall::value(BAD_ADDRESS));
        }
        // A Sony library a game ships on its disc, whose libraries the kernel serves itself, is loaded but
        // not run: its imports would need the firmware's drivers, and the game's calls go to the kernel's
        // own services anyway (HLE comes first when imports are bound), as PPSSPP does with these modules.
        let replaced = module.executable.module_name.as_deref().is_some_and(|name| HLE_MODULES.contains(&name));
        let entry = if replaced {
            None
        } else if starting {
            module.start_entry()
        } else {
            module.stop_entry()
        };
        let parameters = match module_parameters(memory, &module.executable, starting, a[4]) {
            Ok(parameters) => parameters,
            Err(error) => return Ok(ModuleCall::value(error)),
        };
        let Some(entry) = entry.filter(|&entry| entry != 0 && entry != u32::MAX) else {
            let manager = self.modules.as_mut().unwrap();
            let change = if starting {
                manager.mark_started(id)
            } else {
                manager.mark_stopped(id)
            };
            if let Err(error) = change {
                let value = self.module_failure(error);
                return Ok(ModuleCall::value(value));
            }
            if a[3] != 0 {
                memory.write_u32(a[3], 0)?;
            }
            return Ok(ModuleCall::value(if starting { id } else { 0 }));
        };
        if !self.can_block_wait(self.current) {
            return Ok(ModuleCall::value(0x8002_01a7));
        }
        if entry & 3 != 0 || memory.check_range(entry, 4).is_err() {
            return Ok(ModuleCall::value(BAD_ADDRESS));
        }
        if a[1] > parameters.stack.saturating_sub(512) {
            return Ok(ModuleCall::value(NO_MEMORY));
        }
        let arguments = if a[1] == 0 {
            Vec::new()
        } else {
            match memory.read_copy(a[2], a[1] as usize) {
                Ok(bytes) => bytes,
                Err(_) => return Ok(ModuleCall::value(BAD_ADDRESS)),
            }
        };
        let Some(parent) = self.threads.get(&self.current) else {
            return Ok(ModuleCall::value(BAD_ARGUMENT));
        };
        if parent.state != ThreadState::Running {
            return Ok(ModuleCall::value(MODULE_BUSY));
        }
        let mut planned = self.allocator.clone();
        let Some(stack) = planned.allocate(parameters.stack, 256, true, None) else {
            return Ok(ModuleCall::value(NO_MEMORY));
        };
        memory.check_range(stack.address, stack.size as usize)?;
        let thread_id = self.uid();
        let mut context = Cpu::new(entry);
        context.r[28] = module.executable.gp.unwrap_or(0);
        context.r[31] = THREAD_RETURN;
        initialize_thread_area(memory, &mut context, stack, thread_id)?;
        let argument = (stack.address + stack.size - 512 - a[1]) & !15;
        memory.load(argument, &arguments)?;
        context.r[4] = a[1];
        context.r[5] = if arguments.is_empty() { 0 } else { argument };
        context.r[29] = argument;
        let name = module
            .executable
            .module_name
            .unwrap_or_else(|| format!("module_{id:x}"));
        self.threads.insert(
            thread_id,
            Thread {
                id: thread_id,
                name,
                priority: parameters.priority,
                initial_priority: parameters.priority,
                initial_gp: context.r[28],
                wakeup_count: 0,
                run_time_us: 0,
                intr_preempt_count: 0,
                thread_preempt_count: 0,
                release_count: 0,
                attributes: parameters.attributes | 0x8000_00ff,
                entry,
                state: ThreadState::Ready,
                stack,
                exit_status: 0x8002_01a4,
                cpu: context,
                callback_wait: None,
                callbacks_enabled: false,
                wait_result: None,
                suspended: false,
                module_start: Some(ModuleStartWait {
                    module: id,
                    parent: self.current,
                    status_pointer: a[3],
                    starting,
                    self_unload: None,
                }),
            },
        );
        self.threads.get_mut(&self.current).unwrap().state = ThreadState::WaitingModule(id);
        self.allocator = planned;
        Ok(ModuleCall {
            value: if starting { id } else { 0 },
            reschedule: true,
            finish: None,
        })
    }

    /// Called before the normal thread cleanup/scheduler path. The root kernel
    /// deletes the entry helper and releases its stack after this notification.
    pub fn module_thread_finished(
        &mut self,
        memory: &mut Memory,
        id: u32,
        status: u32,
    ) -> Result<(), KernelError> {
        let Some(wait) = self
            .threads
            .get_mut(&id)
            .and_then(|thread| thread.module_start.take())
        else {
            return Ok(());
        };
        if wait.status_pointer != 0 {
            memory.write_u32(wait.status_pointer, status)?;
        }
        if let Some(exit) = wait.self_unload {
            let result = if status != 0 {
                if status == 1 {
                    CANNOT_STOP
                } else if (status as i32) < 0 {
                    status
                } else {
                    NOT_STOPPED
                }
            } else if self.self_unload_busy(wait.module, wait.parent) {
                MEM_IN_USE
            } else {
                self.modules
                    .as_mut()
                    .unwrap()
                    .mark_stopped(wait.module)
                    .unwrap();
                self.finish_self_unload(wait.module, memory)?
            };
            if result == 0 && self.threads.contains_key(&wait.parent) {
                self.finish_thread(wait.parent, exit, true, memory)?;
            } else {
                self.complete_wait(wait.parent, result);
            }
            return Ok(());
        }
        let mut result = if wait.starting { wait.module } else { 0 };
        if (status as i32) < 0 {
            result = status;
        } else if let Some(manager) = self.modules.as_mut() {
            let change = if wait.starting && status == 1 {
                // A non-resident module completed its work and requests no
                // persistent module or exports after its entry returns.
                manager.unload(wait.module, &mut self.allocator).map(|_| {
                    result = 0;
                    self.module_imports_dirty = true;
                })
            } else if wait.starting {
                manager.mark_started(wait.module)
            } else {
                manager.mark_stopped(wait.module)
            };
            if let Err(error) = change {
                result = self.module_failure(error);
            }
        } else {
            result = UNKNOWN_MODULE;
        }
        if self.threads.get(&wait.parent).is_some_and(|parent| {
            *parent.effective_wait_state() == ThreadState::WaitingModule(wait.module)
        }) {
            self.complete_wait(wait.parent, result);
        }
        Ok(())
    }

    fn query_guest_module(
        &self,
        memory: &mut Memory,
        id: u32,
        address: u32,
    ) -> Result<u32, KernelError> {
        let Some(module) = self.modules.as_ref().and_then(|manager| manager.get(id)) else {
            return Ok(UNKNOWN_MODULE);
        };
        if !word_pointer(memory, address) {
            return Ok(BAD_ADDRESS);
        }
        let size = memory.read_u32(address)?;
        if size != 64 && size != 96 {
            return Ok(ILLEGAL_SIZE);
        }
        if memory.check_range(address, size as usize).is_err() {
            return Ok(BAD_ADDRESS);
        }
        let executable = &module.executable;
        let info = executable.image_info;
        let mut bytes = [0u8; 96];
        bytes[..4].copy_from_slice(&size.to_le_bytes());
        bytes[4] = executable.segments.len().min(4) as u8;
        for (index, segment) in executable.segments.iter().take(4).enumerate() {
            put(&mut bytes, 8 + index * 4, segment.address);
            put(&mut bytes, 24 + index * 4, segment.size);
        }
        put(&mut bytes, 40, executable.entry);
        put(&mut bytes, 44, executable.gp.unwrap_or(0));
        put(&mut bytes, 48, info.text_address);
        put(&mut bytes, 52, info.text_size);
        put(&mut bytes, 56, info.data_size);
        put(&mut bytes, 60, info.bss_size);
        bytes[64..66].copy_from_slice(&info.attributes.to_le_bytes());
        bytes[66..68].copy_from_slice(&info.version);
        if let Some(name) = executable.module_name.as_ref() {
            let length = name.len().min(27);
            bytes[68..68 + length].copy_from_slice(&name.as_bytes()[..length]);
        }
        memory.load(address, &bytes[..size as usize])?;
        Ok(0)
    }
}

fn word_pointer(memory: &Memory, address: u32) -> bool {
    address != 0 && address & 3 == 0 && memory.check_range(address, 4).is_ok()
}
fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn load_options(memory: &Memory, address: u32) -> Result<ModulePlacement, u32> {
    if address == 0 {
        return Ok(ModulePlacement::Low);
    }
    if !word_pointer(memory, address) || memory.check_range(address, 20).is_err() {
        return Err(BAD_ADDRESS);
    }
    let value = |offset| memory.read_u32(address + offset).map_err(|_| BAD_ADDRESS);
    if value(0)? != 20 {
        return Err(ILLEGAL_SIZE);
    }
    if !matches!(value(4)?, 0 | 2) || !matches!(value(8)?, 0 | 2) {
        return Err(PARTITION_MISMATCH);
    }
    // Both the syscall's flag argument and LMOption.flags are unused by the
    // firmware load path. Retail games leave flags/reserved bytes uninitialized
    // (Patapon uses ffffffff or a heap address here). Only text/data partitions,
    // position and access are copied into the loader parameters:
    // https://github.com/uofw/uofw/blob/master/src/kd/modulemgr/loadModule.c
    // sceKernelLoadModule and _loadModuleByBufferID.
    let placement = match memory.read_u8(address + 16).map_err(|_| BAD_ADDRESS)? {
        0 => ModulePlacement::Low,
        1 => ModulePlacement::High,
        _ => return Err(0x8002_0141),
    };
    if memory.read_u8(address + 17).map_err(|_| BAD_ADDRESS)? > 1 {
        return Err(0x8002_0142);
    }
    Ok(placement)
}

fn module_parameters(
    memory: &Memory,
    module: &crate::elf::Executable,
    starting: bool,
    option: u32,
) -> Result<Parameters, u32> {
    let mut parameters = Parameters {
        stack: 0x40000,
        priority: 0x20,
        attributes: 0x8000_0000,
    };
    let nid = if starting { 0x0f7c_276c } else { 0xcf0c_c697 };
    if let Some(symbol) = module
        .exports
        .iter()
        .find(|symbol| symbol.library.is_none() && symbol.is_variable && symbol.nid == nid)
    {
        let address = symbol.address;
        let size = memory.read_u32(address).map_err(|_| BAD_ADDRESS)?;
        if size != 0 {
            if size != 3 || memory.check_range(address, 16).is_err() {
                return Err(ILLEGAL_SIZE);
            }
            let priority = memory.read_u32(address + 4).map_err(|_| BAD_ADDRESS)?;
            let stack = memory.read_u32(address + 8).map_err(|_| BAD_ADDRESS)?;
            if priority != 0 {
                parameters.priority = priority;
            }
            if stack != 0 {
                parameters.stack = stack;
            }
            parameters.attributes |=
                memory.read_u32(address + 12).map_err(|_| BAD_ADDRESS)? & 0x0fff_ffff;
        }
    }
    if option != 0 {
        if !word_pointer(memory, option) || memory.check_range(option, 20).is_err() {
            return Err(BAD_ADDRESS);
        }
        let value = |offset| memory.read_u32(option + offset).map_err(|_| BAD_ADDRESS);
        if value(0)? != 20 {
            return Err(ILLEGAL_SIZE);
        }
        if !matches!(value(4)?, 0 | 2) {
            return Err(PARTITION_MISMATCH);
        }
        let stack = value(8)?;
        let priority = value(12)?;
        let attributes = value(16)?;
        if attributes & !0x00f0_6000 != 0 {
            return Err(BAD_ARGUMENT);
        }
        if stack != 0 {
            parameters.stack = stack;
        }
        if priority != 0 {
            parameters.priority = priority;
        }
        parameters.attributes |= attributes;
    }
    if !(8..=0x77).contains(&parameters.priority) {
        return Err(ILLEGAL_PRIORITY);
    }
    if parameters.stack < 0x200 {
        return Err(ILLEGAL_STACK);
    }
    Ok(parameters)
}
