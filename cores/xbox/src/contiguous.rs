//! Physically contiguous memory: MmAllocateContiguousMemory(Ex), its free,
//! size, protection and physical-address queries.
//!
//! The Xbox kernel hands out contiguous memory in the cached physical window
//! (0x80000000 + physical address), searching from the top of RAM down.
//! Textures, vertex and push buffers live there, so the GPU's DMA view and
//! the CPU view are the same bytes. The top 128 KiB of retail RAM stay
//! reserved, as on the Xbox: the NV2A instance memory, 64 KiB that end
//! 64 KiB below the top (which MmClaimGpuInstanceMemory hands to Direct3D),
//! and the kernel's page database above it (Cxbx-Reloaded, VMManager.cpp /
//! EmuKrnlMm.cpp).

use crate::memory::{Memory, MemoryError};
use std::collections::BTreeMap;

pub const PHYSICAL_WINDOW: u32 = 0x8000_0000;
const PAGE: u32 = 4096;
/// Retail RAM in pages, less the reserved top 128 KiB.
const TOP_PAGE: u32 = (64 << 20) / PAGE - 32;
/// The NV2A instance memory: 0x03fe0000..0x03ff0000 physical.
pub const INSTANCE_END: u32 = (64 << 20) - 0x1_0000;
pub const INSTANCE_SIZE: u32 = 0x1_0000;

pub const PAGE_READONLY: u32 = 0x02;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_NOCACHE: u32 = 0x200;
pub const PAGE_WRITECOMBINE: u32 = 0x400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not the base of a live contiguous allocation.
    NotAllocated(u32),
    /// The protection is outside what this model implements.
    UnsupportedProtection(u32),
    Memory(MemoryError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAllocated(address) => {
                write!(f, "{address:#010x} is not a contiguous allocation")
            }
            Self::UnsupportedProtection(protect) => {
                write!(f, "contiguous protection {protect:#x} is not implemented")
            }
            Self::Memory(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Allocation {
    pub pages: u32,
    pub protect: u32,
    pub persist: bool,
}

/// Live allocations keyed by first physical page.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Contiguous {
    allocations: BTreeMap<u32, Allocation>,
    /// Pages whose protection differs from their allocation's, by physical page.
    overrides: BTreeMap<u32, u32>,
}

/// READWRITE with at most one cache attribute. Read-only contiguous pages
/// would need PTE protection in the physical window, which is not modeled.
fn check_protect(protect: u32) -> Result<(), Error> {
    let cache = protect & (PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE) != PAGE_READWRITE
        || cache == PAGE_NOCACHE | PAGE_WRITECOMBINE
    {
        return Err(Error::UnsupportedProtection(protect));
    }
    Ok(())
}

impl Contiguous {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.allocations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.allocations.is_empty()
    }

    pub fn allocated_bytes(&self) -> u64 {
        self.allocations
            .values()
            .map(|a| u64::from(a.pages) * u64::from(PAGE))
            .sum()
    }

    /// MmAllocateContiguousMemoryEx. `Ok(None)` is the kernel's NULL: no
    /// free run of pages fits the size, range and alignment.
    pub fn allocate(
        &mut self,
        memory: &mut Memory,
        size: u32,
        lowest: u32,
        highest: u32,
        alignment: u32,
        protect: u32,
    ) -> Result<Option<u32>, Error> {
        check_protect(protect)?;
        if size == 0 {
            return Ok(None);
        }
        let pages = size.div_ceil(PAGE);
        let align = alignment.max(PAGE).div_ceil(PAGE);
        let low = lowest.div_ceil(PAGE);
        // HighestAcceptableAddress is inclusive; MAXULONG_PTR means any page.
        let high = (u64::from(highest) + 1)
            .div_ceil(u64::from(PAGE))
            .min(u64::from(TOP_PAGE)) as u32;
        let Some(first) = memory.find_free_physical_run(pages, align, low, high, true) else {
            return Ok(None);
        };
        match memory.map_zeroed(PHYSICAL_WINDOW + first * PAGE, pages * PAGE) {
            Ok(()) => {}
            Err(MemoryError::LimitExceeded) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        self.allocations.insert(
            first,
            Allocation {
                pages,
                protect,
                persist: false,
            },
        );
        Ok(Some(PHYSICAL_WINDOW + first * PAGE))
    }

    fn base(&self, address: u32) -> Result<u32, Error> {
        let page = Memory::physical_alias(address) / PAGE;
        if address & (PAGE - 1) != 0
            || !(PHYSICAL_WINDOW..PHYSICAL_WINDOW + (64 << 20)).contains(&address)
            || !self.allocations.contains_key(&page)
        {
            return Err(Error::NotAllocated(address));
        }
        Ok(page)
    }

    /// The allocation that contains `address`, by first physical page.
    fn containing(&self, address: u32) -> Option<(u32, Allocation)> {
        if !(PHYSICAL_WINDOW..PHYSICAL_WINDOW + (64 << 20)).contains(&address) {
            return None;
        }
        let page = Memory::physical_alias(address) / PAGE;
        let (&first, &allocation) = self.allocations.range(..=page).next_back()?;
        (page < first + allocation.pages).then_some((first, allocation))
    }

    /// MmFreeContiguousMemory: only an allocation's base address frees it.
    pub fn free(&mut self, memory: &mut Memory, address: u32) -> Result<(), Error> {
        let first = self.base(address)?;
        let pages = self.allocations[&first].pages;
        memory.release_physical_pages(first, pages)?;
        self.allocations.remove(&first);
        self.overrides.retain(|&page, _| page < first || page >= first + pages);
        Ok(())
    }

    /// MmQueryAllocationSize for contiguous memory, in bytes.
    pub fn size(&self, address: u32) -> Option<u32> {
        self.containing(address)
            .map(|(_, allocation)| allocation.pages * PAGE)
    }

    pub fn protect(&self, address: u32) -> Option<u32> {
        let page = Memory::physical_alias(address) / PAGE;
        self.containing(address).map(|(_, allocation)| {
            self.overrides
                .get(&page)
                .copied()
                .unwrap_or(allocation.protect)
        })
    }

    /// MmSetAddressProtect over pages of one allocation. The protection is
    /// recorded, per page, for queries; caching attributes have no timing model here.
    pub fn set_protect(&mut self, address: u32, size: u32, protect: u32) -> Result<(), Error> {
        check_protect(protect)?;
        let (first, allocation) = self
            .containing(address)
            .ok_or(Error::NotAllocated(address))?;
        let end = u64::from(Memory::physical_alias(address)) + u64::from(size);
        if end > u64::from((first + allocation.pages) * PAGE) {
            return Err(Error::NotAllocated(address));
        }
        let start_page = Memory::physical_alias(address) / PAGE;
        let end_page = end.div_ceil(u64::from(PAGE)) as u32;
        if start_page == first && end_page == first + allocation.pages {
            // All of it: the allocation's own protection, and no page differs.
            if let Some(entry) = self.allocations.get_mut(&first) {
                entry.protect = protect;
            }
            self.overrides.retain(|&page, _| page < first || page >= end_page);
            return Ok(());
        }
        for page in start_page..end_page {
            if protect == allocation.protect {
                self.overrides.remove(&page);
            } else {
                self.overrides.insert(page, protect);
            }
        }
        Ok(())
    }

    /// MmPersistContiguousMemory: kept across a quick reboot. Recorded only;
    /// reboots are not modeled yet.
    pub fn persist(&mut self, address: u32, size: u32, persist: bool) -> Result<(), Error> {
        let (first, allocation) = self
            .containing(address)
            .ok_or(Error::NotAllocated(address))?;
        let end = u64::from(Memory::physical_alias(address)) + u64::from(size);
        if end > u64::from((first + allocation.pages) * PAGE) {
            return Err(Error::NotAllocated(address));
        }
        if let Some(entry) = self.allocations.get_mut(&first) {
            entry.persist = persist;
        }
        Ok(())
    }

    pub fn allocation(&self, address: u32) -> Option<Allocation> {
        self.containing(address).map(|(_, allocation)| allocation)
    }
}
