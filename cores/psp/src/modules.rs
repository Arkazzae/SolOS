//! Guest modules, reservations and exported symbols. A load is prepared and
//! validated in one temporary PSP memory image before live memory changes.
//! Peak scratch space is 34 MiB plus the decoded ELF and relocation buffers;
//! it is released after each load. No host I/O occurs here.

use crate::elf::{self, Executable, Export, LoadError, LoadedSegment};
use crate::kernel::{Allocator, Block};
use crate::{Memory, MemoryError};
use std::collections::BTreeMap;

pub const MAIN_MODULE_ID: u32 = 0x10;
const PROBE_BASE: u32 = 0x0880_4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModuleState {
    Loaded,
    Started,
    Stopped,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Module {
    pub id: u32,
    pub executable: Executable,
    pub allocations: Vec<Block>,
    pub state: ModuleState,
}

impl Module {
    pub fn start_entry(&self) -> Option<u32> {
        self.executable
            .exports
            .iter()
            .find(|symbol| {
                symbol.library.is_none() && !symbol.is_variable && symbol.nid == 0xd632_acdb
            })
            .map(|symbol| symbol.address)
            .or_else(|| self.executable.has_entry().then_some(self.executable.entry))
    }
    pub fn stop_entry(&self) -> Option<u32> {
        self.executable
            .exports
            .iter()
            .find(|symbol| {
                symbol.library.is_none() && !symbol.is_variable && symbol.nid == 0xcee8_593c
            })
            .map(|symbol| symbol.address)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleError {
    Load(LoadError),
    Memory(MemoryError),
    InvalidId(u32),
    DuplicateId(u32),
    DuplicateName(String),
    DuplicateExport { library: String, nid: u32 },
    UnknownModule(u32),
    MainModule,
    InvalidState { id: u32, state: ModuleState },
    NoMemory,
    AddressConflict { address: u32, size: u32 },
}

impl std::fmt::Display for ModuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::Memory(error) => error.fmt(f),
            Self::InvalidId(id) => write!(f, "invalid module ID {id:#x}"),
            Self::DuplicateId(id) => write!(f, "module ID {id:#x} is already loaded"),
            Self::DuplicateName(name) => write!(f, "module {name:?} is already loaded"),
            Self::DuplicateExport { library, nid } => {
                write!(f, "module export {library}:{nid:08x} is already loaded")
            }
            Self::UnknownModule(id) => write!(f, "unknown module ID {id:#x}"),
            Self::MainModule => write!(f, "cannot unload the main module"),
            Self::InvalidState { id, state } => write!(f, "module {id:#x} is {state:?}"),
            Self::NoMemory => write!(f, "no free user RAM for module"),
            Self::AddressConflict { address, size } => write!(
                f,
                "module range {address:08x}+{size:x} overlaps occupied RAM"
            ),
        }
    }
}
impl std::error::Error for ModuleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Memory(error) => Some(error),
            _ => None,
        }
    }
}
impl From<LoadError> for ModuleError {
    fn from(error: LoadError) -> Self {
        Self::Load(error)
    }
}
impl From<MemoryError> for ModuleError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

/// Placement for relocatable modules; fixed-address ELF ranges remain fixed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ModulePlacement {
    #[default]
    Low,
    High,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ModuleManager {
    modules: BTreeMap<u32, Module>,
}

impl ModuleManager {
    /// The allocator supplied to `load` must already exclude main executable
    /// segments and every other live allocation (stacks, heaps, shared areas).
    pub fn new(main: Executable) -> Self {
        // Boot's allocator excludes exact main PT_LOAD ranges, rather than
        // separately allocating them. A successful self-unload must return
        // those same bytes, without rounding into adjacent live reservations.
        let allocations = main
            .segments
            .iter()
            .filter_map(|segment| {
                let address = segment.address.max(crate::memory::USER_BASE);
                let end = segment
                    .address
                    .saturating_add(segment.size)
                    .min(crate::memory::USER_END);
                (address < end).then_some(Block {
                    address,
                    size: end.saturating_sub(address),
                })
            })
            .collect();
        Self {
            modules: BTreeMap::from([(
                MAIN_MODULE_ID,
                Module {
                    id: MAIN_MODULE_ID,
                    executable: main,
                    allocations,
                    state: ModuleState::Started,
                },
            )]),
        }
    }
    pub fn modules(&self) -> impl Iterator<Item = &Module> {
        self.modules.values()
    }
    pub fn get(&self, id: u32) -> Option<&Module> {
        self.modules.get(&id)
    }
    pub fn lookup(&self, address: u32) -> Option<&Module> {
        self.modules.values().find(|module| {
            module.executable.segments.iter().any(|segment| {
                address >= segment.address
                    && u64::from(address) < u64::from(segment.address) + u64::from(segment.size)
            })
        })
    }
    pub fn lookup_export(&self, library: &str, nid: u32) -> Option<&Export> {
        self.modules
            .values()
            .flat_map(|module| &module.executable.exports)
            .find(|symbol| symbol.library.as_deref() == Some(library) && symbol.nid == nid)
    }
    pub fn load(
        &mut self,
        memory: &mut Memory,
        allocator: &mut Allocator,
        id: u32,
        bytes: &[u8],
    ) -> Result<&Module, ModuleError> {
        self.load_with_placement(memory, allocator, id, bytes, ModulePlacement::Low)
    }

    /// Prepare/authenticate before reserving from the requested end of RAM.
    /// LOW is the default; HIGH still respects alignment and all reservations.
    pub fn load_with_placement(
        &mut self,
        memory: &mut Memory,
        allocator: &mut Allocator,
        id: u32,
        bytes: &[u8],
        placement: ModulePlacement,
    ) -> Result<&Module, ModuleError> {
        if id == 0 || id > i32::MAX as u32 {
            return Err(ModuleError::InvalidId(id));
        }
        if self.modules.contains_key(&id) {
            return Err(ModuleError::DuplicateId(id));
        }
        let prepared = elf::prepare(bytes)?;
        let mut scratch = Memory::new();
        let probe = elf::load_at(&mut scratch, prepared.bytes(), PROBE_BASE)?;
        let mut planned = allocator.clone();
        let (base, allocations) = if prepared.is_relocatable() {
            let start = probe
                .segments
                .iter()
                .map(|segment| segment.address)
                .min()
                .ok_or(ModuleError::NoMemory)?;
            let end = probe
                .segments
                .iter()
                .map(|segment| u64::from(segment.address) + u64::from(segment.size))
                .max()
                .ok_or(ModuleError::NoMemory)?;
            let relative_start = start.checked_sub(PROBE_BASE).ok_or(ModuleError::NoMemory)?;
            let alignment = prepared.alignment().max(256);
            let prefix = relative_start & (alignment - 1);
            let span = u32::try_from(end - u64::from(start) + u64::from(prefix))
                .map_err(|_| ModuleError::NoMemory)?;
            let block = planned
                .allocate(span, alignment, placement == ModulePlacement::High, None)
                .ok_or(ModuleError::NoMemory)?;
            let base = block
                .address
                .checked_sub(relative_start - prefix)
                .ok_or(ModuleError::NoMemory)?;
            (base, vec![block])
        } else {
            let mut allocations = Vec::new();
            for block in fixed_ranges(&probe.segments)? {
                let reserved = planned
                    .allocate(block.size, 1, false, Some(block.address))
                    .ok_or(ModuleError::AddressConflict {
                        address: block.address,
                        size: block.size,
                    })?;
                allocations.push(reserved);
            }
            (PROBE_BASE, allocations)
        };
        let executable = if !prepared.is_relocatable() || base == PROBE_BASE {
            probe
        } else {
            elf::load_at(&mut scratch, prepared.bytes(), base)?
        };
        self.validate_new(&executable)?;
        // Validate every source and destination before the first live write.
        for segment in &executable.segments {
            memory.check_range(segment.address, segment.size as usize)?;
            scratch.check_range(segment.address, segment.size as usize)?;
        }
        for segment in &executable.segments {
            memory.load(
                segment.address,
                scratch.read(segment.address, segment.size as usize)?,
            )?;
        }
        *allocator = planned;
        self.modules.insert(
            id,
            Module {
                id,
                executable,
                allocations,
                state: ModuleState::Loaded,
            },
        );
        Ok(self.modules.get(&id).unwrap())
    }
    fn validate_new(&self, executable: &Executable) -> Result<(), ModuleError> {
        for module in self.modules.values() {
            if let Some(name) = executable
                .module_name
                .as_deref()
                .filter(|name| !name.is_empty())
                && module.executable.module_name.as_deref() == Some(name)
            {
                return Err(ModuleError::DuplicateName(name.to_owned()));
            }
            for segment in &executable.segments {
                if module.executable.segments.iter().any(|occupied| {
                    u64::from(segment.address)
                        < u64::from(occupied.address) + u64::from(occupied.size)
                        && u64::from(occupied.address)
                            < u64::from(segment.address) + u64::from(segment.size)
                }) {
                    return Err(ModuleError::AddressConflict {
                        address: segment.address,
                        size: segment.size,
                    });
                }
            }
        }
        for symbol in &executable.exports {
            if let Some(library) = symbol.library.as_deref()
                && self.lookup_export(library, symbol.nid).is_some()
            {
                return Err(ModuleError::DuplicateExport {
                    library: library.to_owned(),
                    nid: symbol.nid,
                });
            }
        }
        Ok(())
    }
    pub fn mark_started(&mut self, id: u32) -> Result<(), ModuleError> {
        let module = self
            .modules
            .get_mut(&id)
            .ok_or(ModuleError::UnknownModule(id))?;
        if module.state == ModuleState::Started {
            return Err(ModuleError::InvalidState {
                id,
                state: module.state,
            });
        }
        module.state = ModuleState::Started;
        Ok(())
    }
    pub fn mark_stopped(&mut self, id: u32) -> Result<(), ModuleError> {
        let module = self
            .modules
            .get_mut(&id)
            .ok_or(ModuleError::UnknownModule(id))?;
        if module.state != ModuleState::Started {
            return Err(ModuleError::InvalidState {
                id,
                state: module.state,
            });
        }
        module.state = ModuleState::Stopped;
        Ok(())
    }
    pub fn unload(&mut self, id: u32, allocator: &mut Allocator) -> Result<Module, ModuleError> {
        if id == MAIN_MODULE_ID {
            return Err(ModuleError::MainModule);
        }
        self.remove_stopped(id, allocator)
    }
    /// Only ModuleMgr's validated self-stop path may remove the bootstrap main.
    pub(crate) fn unload_self(
        &mut self,
        id: u32,
        allocator: &mut Allocator,
    ) -> Result<Module, ModuleError> {
        self.remove_stopped(id, allocator)
    }
    fn remove_stopped(
        &mut self,
        id: u32,
        allocator: &mut Allocator,
    ) -> Result<Module, ModuleError> {
        let module = self
            .modules
            .get(&id)
            .ok_or(ModuleError::UnknownModule(id))?;
        if module.state == ModuleState::Started {
            return Err(ModuleError::InvalidState {
                id,
                state: module.state,
            });
        }
        let module = self.modules.remove(&id).unwrap();
        for &block in &module.allocations {
            allocator.release(block);
        }
        Ok(module)
    }
}

fn fixed_ranges(segments: &[LoadedSegment]) -> Result<Vec<Block>, ModuleError> {
    let mut segments = segments.to_vec();
    segments.sort_by_key(|segment| segment.address);
    let mut result = Vec::<Block>::new();
    for segment in segments {
        let size = segment.size.checked_add(255).ok_or(ModuleError::NoMemory)? & !255;
        if let Some(previous) = result.last_mut()
            && u64::from(segment.address) <= u64::from(previous.address) + u64::from(previous.size)
        {
            let end = (u64::from(segment.address) + u64::from(segment.size))
                .max(u64::from(previous.address) + u64::from(previous.size));
            let size = u32::try_from(end - u64::from(previous.address))
                .map_err(|_| ModuleError::NoMemory)?;
            previous.size = size.checked_add(255).ok_or(ModuleError::NoMemory)? & !255;
            continue;
        }
        result.push(Block {
            address: segment.address,
            size,
        });
    }
    Ok(result)
}
