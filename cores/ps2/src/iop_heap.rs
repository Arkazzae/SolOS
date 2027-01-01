//! Native BIOS system-memory ownership, shared by RPC, stacks and IRX images.
//!
//! The actual service forwards functions1/2 to ALLOC_FIRST/FreeSysMemory:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/fs/fileio/src/fileio.c#L549>
//! Allocation/search/query behavior follows the independent functional contract
//! of <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sysmem/src/sysmem.c>
//! and its public sysmem.h: 256-byte units, FIRST/LAST/ADDRESS, exact-base free,
//! coalescing, and FREE bit 31 in block queries. Addresses are compared as given;
//! KSEG and RAM-mirror aliases are not silently canonicalized by the allocator.
//!
//! SharedSysmem is our own BIOS map: [0,heap_start) is one reserved USED block,
//! [heap_start,2MiB) is the allocator's initial free space. Host-side metadata
//! does not consume guest RAM. This is not guest SYSMEM or its linked metadata
//! tables; QueryMemSize reports our configured physical RAM size, not ROM state.
//! Allocating/freeing changes ownership metadata, never guest RAM contents.
use core::fmt;
use std::cell::RefCell;
use std::rc::Rc;

pub const ALIGNMENT: u32 = 256;
pub const IOP_RAM_SIZE: u32 = 2 * 1024 * 1024;
pub const DEFAULT_HEAP_START: u32 = 0x0004_0000;
pub const FREE: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocationMode {
    First,
    Last,
    Address(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeapError {
    InvalidRange { start: u32, end: u32 },
    UnalignedRange { start: u32, end: u32 },
}

impl fmt::Display for HeapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InvalidRange { start, end } => {
                write!(f, "invalid IOP heap range {start:08x}..{end:08x}")
            }
            Self::UnalignedRange { start, end } => {
                write!(
                    f,
                    "IOP heap range {start:08x}..{end:08x} is not 256-byte aligned"
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Block {
    pub address: u32,
    /// Reserved bytes, including the request's rounding to 256-byte units.
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapSnapshot {
    pub start: u32,
    /// Exclusive end of the owned range.
    pub end: u32,
    pub allocations: Vec<Block>,
    pub free: Vec<Block>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Region {
    block: Block,
    allocated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Heap {
    start: u32,
    end: u32,
    // Sorted, disjoint, contiguous partition of [start,end). Adjacent free
    // regions are immediately merged, including before the first allocation.
    regions: Vec<Region>,
}

impl Heap {
    /// The caller must reserve this range in actual IOP RAM and keep unrelated
    /// HLE/guest allocations out of it. Address0 cannot be an allocation result
    /// because the RPC ABI uses null to represent allocation failure.
    pub fn new(start: u32, end: u32) -> Result<Self, HeapError> {
        if start == 0 || start >= end {
            return Err(HeapError::InvalidRange { start, end });
        }
        if (start | end) & (ALIGNMENT - 1) != 0 {
            return Err(HeapError::UnalignedRange { start, end });
        }
        Ok(Self {
            start,
            end,
            regions: vec![Region {
                block: Block {
                    address: start,
                    size: end - start,
                },
                allocated: false,
            }],
        })
    }

    /// ALLOC_FIRST: lowest suitable free address; zero, rounding overflow and
    /// exhaustion return None without changing allocation state.
    pub fn allocate(&mut self, size: u32) -> Option<u32> {
        self.allocate_block(AllocationMode::First, size)
            .map(|block| block.address)
    }

    /// Returns the actual owned extent. LAST allocates at the high end of the
    /// highest suitable free region, rather than at that region's low base.
    /// ADDRESS requires an aligned exact address and never masks aliases.
    pub fn allocate_block(&mut self, mode: AllocationMode, size: u32) -> Option<Block> {
        if size == 0 {
            return None;
        }
        let rounded = size.checked_add(ALIGNMENT - 1)? & !(ALIGNMENT - 1);
        let suitable = |r: &Region| !r.allocated && r.block.size >= rounded;
        let index = match mode {
            AllocationMode::First => self.regions.iter().position(suitable)?,
            AllocationMode::Last => self.regions.iter().rposition(suitable)?,
            AllocationMode::Address(address) => {
                if address & (ALIGNMENT - 1) != 0 {
                    return None;
                }
                let end = address.checked_add(rounded)?;
                self.regions.iter().position(|r| {
                    suitable(r)
                        && address >= r.block.address
                        && end <= r.block.address + r.block.size
                })?
            }
        };
        let old = self.regions[index].block;
        let address = match mode {
            AllocationMode::First => old.address,
            AllocationMode::Last => old.address + old.size - rounded,
            AllocationMode::Address(address) => address,
        };
        let block = Block {
            address,
            size: rounded,
        };
        let mut replacement = Vec::with_capacity(3);
        if address != old.address {
            replacement.push(Region {
                block: Block {
                    address: old.address,
                    size: address - old.address,
                },
                allocated: false,
            });
        }
        replacement.push(Region {
            block,
            allocated: true,
        });
        let end = address + rounded;
        if end != old.address + old.size {
            replacement.push(Region {
                block: Block {
                    address: end,
                    size: old.address + old.size - end,
                },
                allocated: false,
            });
        }
        self.regions.splice(index..=index, replacement);
        Some(block)
    }

    /// FreeSysMemory returns0 only for an exact live allocation base. Null,
    /// interior pointers, other ranges and repeated frees return-1 atomically.
    pub fn free(&mut self, address: u32) -> i32 {
        let Ok(index) = self
            .regions
            .binary_search_by_key(&address, |r| r.block.address)
        else {
            return -1;
        };
        if !self.regions[index].allocated {
            return -1;
        }
        self.regions[index].allocated = false;
        if index + 1 < self.regions.len() && !self.regions[index + 1].allocated {
            let next = self.regions.remove(index + 1);
            self.regions[index].block.size += next.block.size;
        }
        if index > 0 && !self.regions[index - 1].allocated {
            let freed = self.regions.remove(index);
            self.regions[index - 1].block.size += freed.block.size;
        }
        0
    }

    pub fn snapshot(&self) -> HeapSnapshot {
        HeapSnapshot {
            start: self.start,
            end: self.end,
            allocations: self
                .regions
                .iter()
                .filter(|r| r.allocated)
                .map(|r| r.block)
                .collect(),
            free: self
                .regions
                .iter()
                .filter(|r| !r.allocated)
                .map(|r| r.block)
                .collect(),
        }
    }

    fn region(&self, address: u32) -> Option<Region> {
        if address < self.start || address >= self.end {
            return None;
        }
        let index = self.regions.partition_point(|r| r.block.address <= address) - 1;
        Some(self.regions[index])
    }
}

/// Cloning this handle shares ownership, including allocations made by another
/// subsystem. No borrow guard or mutable allocator escapes the wrapper. This
/// is intentionally single-threaded, like the native IOP device scheduler.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SharedSysmem(Rc<RefCell<Heap>>, Rc<std::cell::Cell<bool>>);

impl Default for SharedSysmem {
    fn default() -> Self {
        Self::new(DEFAULT_HEAP_START).expect("valid native BIOS memory map")
    }
}

impl SharedSysmem {
    pub fn new(heap_start: u32) -> Result<Self, HeapError> {
        Heap::new(heap_start, IOP_RAM_SIZE).map(|heap| {
            Self(
                Rc::new(RefCell::new(heap)),
                Rc::new(std::cell::Cell::new(true)),
            )
        })
    }
    /// Retire this complete allocator generation, including host-held clones.
    /// A reboot installs a different owner; old handles cannot allocate or
    /// free blocks in the newly initialized IOP RAM.
    pub fn invalidate(&self) {
        self.1.set(false);
    }
    pub fn is_active(&self) -> bool {
        self.1.get()
    }

    /// The RPC-compatible ALLOC_FIRST result; zero remains allocation failure.
    pub fn allocate(&self, size: u32) -> Option<u32> {
        self.allocate_block(AllocationMode::First, size)
            .map(|block| block.address)
    }

    pub fn allocate_block(&self, mode: AllocationMode, size: u32) -> Option<Block> {
        if !self.is_active() {
            return None;
        }
        self.0.borrow_mut().allocate_block(mode, size)
    }

    /// Sysmem ordinal 4's mode ABI: FIRST=0, LAST=1, ADDRESS=2. Unknown modes
    /// fail atomically; the address argument is used only for ADDRESS.
    pub fn allocate_raw(&self, mode: u32, size: u32, address: u32) -> Option<Block> {
        let mode = match mode {
            0 => AllocationMode::First,
            1 => AllocationMode::Last,
            2 => AllocationMode::Address(address),
            _ => return None,
        };
        self.allocate_block(mode, size)
    }

    pub fn free(&self, address: u32) -> i32 {
        if !self.is_active() {
            return -1;
        }
        self.0.borrow_mut().free(address)
    }

    pub fn query_mem_size(&self) -> u32 {
        IOP_RAM_SIZE
    }

    pub fn query_total_free_mem_size(&self) -> u32 {
        if !self.is_active() {
            return 0;
        }
        self.0
            .borrow()
            .regions
            .iter()
            .filter(|r| !r.allocated)
            .map(|r| r.block.size)
            .sum()
    }

    pub fn query_max_free_mem_size(&self) -> u32 {
        if !self.is_active() {
            return 0;
        }
        self.0
            .borrow()
            .regions
            .iter()
            .filter(|r| !r.allocated)
            .map(|r| r.block.size)
            .max()
            .unwrap_or(0)
    }

    /// Interior byte addresses are valid. Return the containing block's base,
    /// OR FREE for a free block, or u32::MAX outside our physical memory map.
    pub fn query_block_top_address(&self, address: u32) -> u32 {
        self.query_region(address).map_or(u32::MAX, |r| {
            r.block.address | if r.allocated { 0 } else { FREE }
        })
    }

    /// Same block and FREE flag as QueryBlockTopAddress, but with its actual
    /// rounded byte size. Reserved firmware space is a non-freeable USED block.
    pub fn query_block_size(&self, address: u32) -> u32 {
        self.query_region(address).map_or(u32::MAX, |r| {
            r.block.size | if r.allocated { 0 } else { FREE }
        })
    }

    fn query_region(&self, address: u32) -> Option<Region> {
        if !self.is_active() {
            return None;
        }
        let heap = self.0.borrow();
        if address < heap.start {
            Some(Region {
                block: Block {
                    address: 0,
                    size: heap.start,
                },
                allocated: true,
            })
        } else {
            heap.region(address)
        }
    }

    /// Ownership diagnostics for [heap_start,2MiB); the reserved firmware block
    /// is reported by the query ABI rather than mixed into client allocations.
    pub fn snapshot(&self) -> HeapSnapshot {
        self.0.borrow().snapshot()
    }
}
