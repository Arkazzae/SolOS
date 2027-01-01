//! Bounded Xbox user virtual-memory reservations and committed shared RAM.
//!
//! A reservation owns address space, not physical backing. Only committed
//! pages consume Memory's global 64 MiB payload budget. nxdk xboxkrnl.h and
//! xboxkrnl.exe.def define the Xbox ABI/flags; Xbox partial MEM_RELEASE and
//! 64 KiB reserve alignment are also documented in Cxbx's VMManager.cpp.
//! Guard/COW/cache modifiers, MEM_RESET/NOZERO and large pages are explicit
//! unsupported cases. Existing loader mappings are occupied, but their image
//! metadata cannot yet be queried through this allocator.

use crate::memory::{Memory, MemoryError, UserProtection};
use std::collections::{BTreeMap, BTreeSet};

pub const PAGE_SIZE: u32 = 4096;
pub const GRANULARITY: u32 = 65536;
pub const USER_START: u32 = 0x0001_0000;
pub const USER_END: u32 = 0x7fff_0000;
pub const MEM_COMMIT: u32 = 0x1000;
pub const MEM_RESERVE: u32 = 0x2000;
pub const MEM_DECOMMIT: u32 = 0x4000;
pub const MEM_RELEASE: u32 = 0x8000;
pub const MEM_FREE: u32 = 0x10000;
pub const MEM_PRIVATE: u32 = 0x20000;
pub const MEM_TOP_DOWN: u32 = 0x100000;
const MAX_ALLOCATIONS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    InvalidParameter(&'static str),
    UnsupportedAllocation { flags: u32 },
    UnsupportedProtection { protection: u32 },
    ConflictingAddresses,
    AddressSpaceExhausted,
    NotReserved,
    NotCommitted,
    NotManaged,
    LimitExceeded,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "virtual memory {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: u32,
    pub size: u32,
}
impl Region {
    fn end(self) -> u32 {
        self.base + self.size
    }
    fn contains(self, other: Self) -> bool {
        self.base <= other.base && other.end() <= self.end()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProtectionChange {
    pub region: Region,
    pub previous: u32,
}

/// Xbox MEMORY_BASIC_INFORMATION: seven little-endian DWORDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryInfo {
    pub base_address: u32,
    pub allocation_base: u32,
    pub allocation_protect: u32,
    pub region_size: u32,
    pub state: u32,
    pub protect: u32,
    pub kind: u32,
}
impl MemoryInfo {
    pub fn to_le_bytes(self) -> [u8; 28] {
        let mut bytes = [0; 28];
        for (at, value) in [
            self.base_address,
            self.allocation_base,
            self.allocation_protect,
            self.region_size,
            self.state,
            self.protect,
            self.kind,
        ]
        .into_iter()
        .enumerate()
        {
            bytes[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Allocation {
    size: u32,
    protection: UserProtection,
    /// Page addresses owned by this allocator, independent of readability.
    committed: BTreeSet<u32>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Vmm {
    allocations: BTreeMap<u32, Allocation>,
}

impl Vmm {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allocate(
        &mut self,
        memory: &mut Memory,
        base: u32,
        zero_bits: u32,
        size: u32,
        allocation_type: u32,
        protect: u32,
    ) -> Result<Region, Error> {
        if zero_bits > 21 {
            return Err(Error::InvalidParameter("ZeroBits exceeds 21"));
        }
        if allocation_type & !(MEM_COMMIT | MEM_RESERVE | MEM_TOP_DOWN) != 0 {
            return Err(Error::UnsupportedAllocation {
                flags: allocation_type,
            });
        }
        if allocation_type & (MEM_COMMIT | MEM_RESERVE) == 0 {
            return Err(Error::InvalidParameter("reserve or commit is required"));
        }
        let protection = protection(protect)?;
        let reserve = base == 0 || allocation_type & MEM_RESERVE != 0;
        if reserve {
            if self.allocations.len() == MAX_ALLOCATIONS {
                return Err(Error::LimitExceeded);
            }
            let region = if base == 0 {
                let size = aligned(0, size, PAGE_SIZE)?.size;
                let limit = if zero_bits == 0 {
                    USER_END
                } else {
                    ((1_u64 << (32 - zero_bits)).min(u64::from(USER_END))) as u32
                };
                self.find_space(memory, size, limit, allocation_type & MEM_TOP_DOWN != 0)?
            } else {
                aligned(base, size, GRANULARITY)?
            };
            if self.overlap(region).is_some() || occupied(memory, region) {
                return Err(Error::ConflictingAddresses);
            }
            let mut committed = BTreeSet::new();
            if allocation_type & MEM_COMMIT != 0 {
                memory.commit_user_pages(region.base, region.size, protection)?;
                committed.extend(pages(region));
            }
            self.allocations.insert(
                region.base,
                Allocation {
                    size: region.size,
                    protection,
                    committed,
                },
            );
            Ok(region)
        } else {
            let region = aligned(base, size, PAGE_SIZE)?;
            let key = self.containing(region)?;
            check_owned(memory, &self.allocations[&key], region)?;
            memory.commit_user_pages(region.base, region.size, protection)?;
            self.allocations
                .get_mut(&key)
                .unwrap()
                .committed
                .extend(pages(region));
            Ok(region)
        }
    }

    pub fn free(
        &mut self,
        memory: &mut Memory,
        base: u32,
        size: u32,
        free_type: u32,
    ) -> Result<Region, Error> {
        if !matches!(free_type, MEM_DECOMMIT | MEM_RELEASE) {
            return Err(Error::InvalidParameter(
                "exactly decommit or release is required",
            ));
        }
        let region = if size == 0 {
            let allocation = self.allocations.get(&base).ok_or(Error::NotReserved)?;
            Region {
                base,
                size: allocation.size,
            }
        } else {
            aligned(base, size, PAGE_SIZE)?
        };
        let key = self.containing(region)?;
        let allocation = &self.allocations[&key];
        check_owned(memory, allocation, region)?;
        let end = key + allocation.size;
        let split = region.base > key && region.end() < end;
        if free_type == MEM_RELEASE && split && self.allocations.len() == MAX_ALLOCATIONS {
            return Err(Error::LimitExceeded);
        }
        memory.decommit_user_pages(region.base, region.size)?;
        if free_type == MEM_DECOMMIT {
            self.allocations
                .get_mut(&key)
                .unwrap()
                .committed
                .retain(|&page| page < region.base || page >= region.end());
        } else {
            let mut allocation = self.allocations.remove(&key).unwrap();
            let right = allocation.committed.split_off(&region.end());
            allocation.committed.retain(|&page| page < region.base);
            if region.base > key {
                self.allocations.insert(
                    key,
                    Allocation {
                        size: region.base - key,
                        protection: allocation.protection,
                        committed: allocation.committed,
                    },
                );
            }
            if region.end() < end {
                self.allocations.insert(
                    region.end(),
                    Allocation {
                        size: end - region.end(),
                        protection: allocation.protection,
                        committed: right,
                    },
                );
            }
        }
        Ok(region)
    }

    pub fn protect(
        &mut self,
        memory: &mut Memory,
        base: u32,
        size: u32,
        protect: u32,
    ) -> Result<ProtectionChange, Error> {
        let protection = protection(protect)?;
        let region = aligned(base, size, PAGE_SIZE)?;
        let key = self.containing(region)?;
        let allocation = &self.allocations[&key];
        check_owned(memory, allocation, region)?;
        if pages(region).any(|page| !allocation.committed.contains(&page)) {
            return Err(Error::NotCommitted);
        }
        let previous = memory.protect_user_pages(region.base, region.size, protection)? as u32;
        Ok(ProtectionChange { region, previous })
    }

    pub fn query(&self, memory: &Memory, address: u32) -> Result<MemoryInfo, Error> {
        if !(USER_START..USER_END).contains(&address) {
            return Err(Error::InvalidParameter(
                "query lies outside allocatable user VA",
            ));
        }
        let base = address & !(PAGE_SIZE - 1);
        if memory.is_image_reserved(base) {
            return Err(Error::NotManaged);
        }
        if let Some((&key, allocation)) = self.allocations.range(..=base).next_back()
            && base < key + allocation.size
        {
            let committed = allocation.committed.contains(&base);
            let protect = if committed {
                memory.user_protection(base).ok_or(Error::NotCommitted)? as u32
            } else {
                0
            };
            let end = key + allocation.size;
            let mut until = base + PAGE_SIZE;
            if committed {
                while until < end
                    && allocation.committed.contains(&until)
                    && memory.user_protection(until).map(|p| p as u32) == Some(protect)
                {
                    until += PAGE_SIZE;
                }
            } else {
                until = allocation
                    .committed
                    .range(base..)
                    .next()
                    .copied()
                    .unwrap_or(end);
                if memory
                    .next_user_mapping(base)
                    .is_some_and(|mapped| mapped < until)
                {
                    return Err(Error::NotManaged);
                }
            }
            return Ok(MemoryInfo {
                base_address: base,
                allocation_base: key,
                allocation_protect: allocation.protection as u32,
                region_size: until - base,
                state: if committed { MEM_COMMIT } else { MEM_RESERVE },
                protect,
                kind: MEM_PRIVATE,
            });
        }
        if memory.user_protection(base).is_some() {
            return Err(Error::NotManaged);
        }
        let next_allocation = self
            .allocations
            .range(base..)
            .next()
            .map(|(&a, _)| a)
            .unwrap_or(USER_END);
        let end = memory
            .next_user_occupied_range(base)
            .map(|range| range.0)
            .unwrap_or(USER_END)
            .min(next_allocation);
        Ok(MemoryInfo {
            base_address: base,
            allocation_base: 0,
            allocation_protect: 0,
            region_size: end - base,
            state: MEM_FREE,
            protect: 0,
            kind: 0,
        })
    }

    fn containing(&self, region: Region) -> Result<u32, Error> {
        self.allocations
            .range(..=region.base)
            .next_back()
            .filter(|(base, allocation)| {
                Region {
                    base: **base,
                    size: allocation.size,
                }
                .contains(region)
            })
            .map(|(&base, _)| base)
            .ok_or(Error::NotReserved)
    }

    fn overlap(&self, region: Region) -> Option<Region> {
        self.allocations
            .range(..region.end())
            .next_back()
            .filter(|(base, allocation)| **base + allocation.size > region.base)
            .map(|(&base, allocation)| Region {
                base,
                size: allocation.size,
            })
    }

    fn find_space(
        &self,
        memory: &Memory,
        size: u32,
        limit: u32,
        top_down: bool,
    ) -> Result<Region, Error> {
        if size > limit.saturating_sub(USER_START) {
            return Err(Error::AddressSpaceExhausted);
        }
        let mut base = if top_down {
            (limit - size) & !(GRANULARITY - 1)
        } else {
            USER_START
        };
        loop {
            if base < USER_START || u64::from(base) + u64::from(size) > u64::from(limit) {
                return Err(Error::AddressSpaceExhausted);
            }
            let region = Region { base, size };
            let allocation = self.overlap(region);
            let mapped = memory
                .next_user_occupied_range(base)
                .filter(|&(start, _)| start < region.end());
            if allocation.is_none() && mapped.is_none() {
                return Ok(region);
            }
            if top_down {
                let conflict = allocation
                    .map(|r| r.base)
                    .into_iter()
                    .chain(mapped.map(|range| range.0))
                    .min()
                    .unwrap();
                let Some(next) = conflict.checked_sub(size) else {
                    return Err(Error::AddressSpaceExhausted);
                };
                base = next & !(GRANULARITY - 1);
            } else {
                let conflict_end = allocation
                    .map(Region::end)
                    .into_iter()
                    .chain(mapped.map(|range| range.1))
                    .max()
                    .unwrap();
                base = (conflict_end + GRANULARITY - 1) & !(GRANULARITY - 1);
            }
        }
    }
}

fn occupied(memory: &Memory, region: Region) -> bool {
    memory
        .next_user_occupied_range(region.base)
        .is_some_and(|(at, _)| at < region.end())
}

fn check_owned(memory: &Memory, allocation: &Allocation, region: Region) -> Result<(), Error> {
    if let Some((base, size, _)) = memory.image_reservation()
        && region.base < base + size
        && base < region.end()
    {
        return Err(Error::ConflictingAddresses);
    }
    let mut next = memory.next_user_mapping(region.base);
    while let Some(address) = next.filter(|&at| at < region.end()) {
        if !allocation.committed.contains(&address) {
            return Err(Error::ConflictingAddresses);
        }
        next = memory.next_user_mapping(address + PAGE_SIZE);
    }
    Ok(())
}

fn pages(region: Region) -> impl Iterator<Item = u32> {
    (region.base..region.end()).step_by(PAGE_SIZE as usize)
}

fn aligned(base: u32, size: u32, alignment: u32) -> Result<Region, Error> {
    if size == 0 {
        return Err(Error::InvalidParameter("zero region size"));
    }
    let start = base & !(alignment - 1);
    let end =
        (u64::from(base) + u64::from(size) + u64::from(PAGE_SIZE - 1)) & !u64::from(PAGE_SIZE - 1);
    if (base != 0 && start < USER_START) || end > u64::from(USER_END) {
        return Err(Error::InvalidParameter(
            "range lies outside allocatable user VA",
        ));
    }
    Ok(Region {
        base: start,
        size: (end - u64::from(start)) as u32,
    })
}

fn protection(value: u32) -> Result<UserProtection, Error> {
    Ok(match value {
        0x01 => UserProtection::NoAccess,
        0x02 => UserProtection::ReadOnly,
        0x04 => UserProtection::ReadWrite,
        0x10 => UserProtection::Execute,
        0x20 => UserProtection::ExecuteRead,
        0x40 => UserProtection::ExecuteReadWrite,
        _ => return Err(Error::UnsupportedProtection { protection: value }),
    })
}
