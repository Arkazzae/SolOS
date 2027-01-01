//! Functional EE data cache: actual 8 KiB data, physical tags and writeback.
//! No snooping, bus-cycle timing, UCAB or instruction-cache implementation.
//! Primary: EE Core User's Manual pp78/86/130-137; instruction manual298-306:
//! https://docs.alexrp.com/mips/ee.pdf
//! https://docs.alexrp.com/mips/ee_insns.pdf
use crate::memory::{Memory, MemoryError, RAM_SIZE};
use std::fmt;

pub const LINE_BYTES: usize = 64;
pub const SETS: usize = 64;
const DIRTY: u32 = 0x40;
const VALID: u32 = 0x20;
const LRF: u32 = 0x10;
const LOCK: u32 = 8;
const TAG_MASK: u32 = 0xffff_f078;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    WriteBackAllocate,
    /// Config.K0=0. TLB C=0 is reserved and must be rejected by the caller.
    WriteThroughNoAllocate,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheError {
    Memory(MemoryError),
    UnsupportedOperation(u8),
    UnsupportedPolicy(u8),
    UnsupportedBacking { address: u32 },
    BothWaysLocked { index: usize },
    MultipleHits { index: usize },
    InvalidAccess { address: u32, width: usize },
}
impl fmt::Display for CacheError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EE data cache: {self:?}")
    }
}
impl std::error::Error for CacheError {}
impl From<MemoryError> for CacheError {
    fn from(e: MemoryError) -> Self {
        Self::Memory(e)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effect {
    pub taglo: Option<u32>,
    /// Status.CH is updated only by hit invalidate / hit writeback-invalidate.
    pub hit: Option<bool>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Line {
    tag: u32,
    #[serde(with = "serde_big_array::BigArray")]
    data: [u8; LINE_BYTES],
}
impl Line {
    const EMPTY: Self = Self {
        tag: 0,
        data: [0; LINE_BYTES],
    };
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DataCache {
    #[serde(with = "sets")]
    sets: Box<[[Line; 2]; SETS]>,
}
mod sets {
    use super::{Line, SETS};
    use serde_big_array::BigArray;

    pub fn serialize<S: serde::Serializer>(sets: &[[Line; 2]; SETS], s: S) -> Result<S::Ok, S::Error> {
        BigArray::serialize(sets, s)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Box<[[Line; 2]; SETS]>, D::Error> {
        BigArray::deserialize(d).map(Box::new)
    }
}

impl Default for DataCache {
    fn default() -> Self {
        Self::new()
    }
}
impl DataCache {
    /// Hardware resets status flags; reset PFN/data are undefined. Zero is our
    /// deterministic native-boot choice, rather than a constant tag-load result.
    pub fn new() -> Self {
        Self {
            sets: Box::new([[Line::EMPTY; 2]; SETS]),
        }
    }
    /// The byte a line of the cache holds for `physical`, if one is there; nothing changes. A read
    /// that must not allocate (a DMA's inline copy) takes dirty data from here and otherwise from
    /// RAM.
    pub fn peek(&self, virtual_address: u32, physical: u32) -> Option<u8> {
        let index = Self::index(virtual_address);
        match self.hit(index, physical) {
            Ok(Some(way)) => Some(self.sets[index][way].data[physical as usize & (LINE_BYTES - 1)]),
            _ => None,
        }
    }
    fn index(address: u32) -> usize {
        (address as usize >> 6) & (SETS - 1)
    }
    fn way(address: u32) -> usize {
        address as usize & 1
    }
    fn line_address(index: usize, tag: u32) -> u32 {
        (tag & 0xffff_f000) | ((index as u32) << 6)
    }
    fn backing(address: u32, width: usize) -> Result<(), CacheError> {
        if (address as usize)
            .checked_add(width)
            .is_none_or(|end| end > RAM_SIZE)
        {
            Err(CacheError::UnsupportedBacking { address })
        } else {
            Ok(())
        }
    }
    fn access(address: u32, width: usize) -> Result<(), CacheError> {
        if !matches!(width, 1 | 2 | 4 | 8 | 16) || address as usize & (width - 1) != 0 {
            Err(CacheError::InvalidAccess { address, width })
        } else {
            Ok(())
        }
    }
    /// Simulate one line access for HLE preflight on a cloned bank. No RAM
    /// writes or reads occur; replacement metadata follows the actual access.
    pub(crate) fn check_line(
        &mut self,
        virtual_address: u32,
        physical: u32,
        write: bool,
        policy: Policy,
    ) -> Result<(), CacheError> {
        Self::backing(physical & !63, LINE_BYTES)?;
        let index = Self::index(virtual_address);
        let hit = self.hit(index, physical)?;
        if hit.is_none() && write && policy == Policy::WriteThroughNoAllocate {
            return Ok(());
        }
        let way = if let Some(way) = hit {
            way
        } else {
            let mut way = ((self.sets[index][0].tag ^ self.sets[index][1].tag) >> 4 & 1) as usize;
            if self.sets[index][way].tag & LOCK != 0 {
                way ^= 1;
                if self.sets[index][way].tag & LOCK != 0 {
                    return Err(CacheError::BothWaysLocked { index });
                }
            }
            let old = self.sets[index][way].tag;
            if old & (VALID | DIRTY) == VALID | DIRTY {
                Self::backing(Self::line_address(index, old), LINE_BYTES)?;
            }
            self.sets[index][way].tag = (physical & 0xffff_f000) | VALID | ((old & LRF) ^ LRF);
            way
        };
        if write && policy == Policy::WriteBackAllocate && self.sets[index][way].tag & LOCK == 0 {
            self.sets[index][way].tag |= DIRTY;
        }
        Ok(())
    }
    /// Native FlushCache uses indexed operations on all ways, even with DCE=0.
    /// Preflight every writeback before changing either cache state or RAM.
    pub fn flush(&mut self, memory: &mut Memory, writeback: bool) -> Result<(), CacheError> {
        if writeback {
            for (index, ways) in self.sets.iter().enumerate() {
                for line in ways {
                    if line.tag & (VALID | DIRTY) == VALID | DIRTY {
                        Self::backing(Self::line_address(index, line.tag), LINE_BYTES)?;
                    }
                }
            }
        }
        for index in 0..SETS {
            for way in 0..2 {
                if writeback {
                    self.writeback(memory, index, way)?;
                }
                self.sets[index][way].tag &= !(VALID | DIRTY | LOCK);
            }
        }
        Ok(())
    }
    fn hit(&self, index: usize, physical: u32) -> Result<Option<usize>, CacheError> {
        let matches =
            |line: &Line| line.tag & VALID != 0 && line.tag & 0xffff_f000 == physical & 0xffff_f000;
        match (matches(&self.sets[index][0]), matches(&self.sets[index][1])) {
            (true, true) => Err(CacheError::MultipleHits { index }),
            (true, false) => Ok(Some(0)),
            (false, true) => Ok(Some(1)),
            _ => Ok(None),
        }
    }
    fn writeback(
        &mut self,
        memory: &mut Memory,
        index: usize,
        way: usize,
    ) -> Result<(), CacheError> {
        let line = &mut self.sets[index][way];
        if line.tag & (DIRTY | VALID) == DIRTY | VALID {
            let address = Self::line_address(index, line.tag);
            Self::backing(address, LINE_BYTES)?;
            memory.load(address, &line.data)?;
            line.tag &= !DIRTY;
        }
        Ok(())
    }
    fn refill(
        &mut self,
        memory: &mut Memory,
        virtual_address: u32,
        physical: u32,
    ) -> Result<(usize, usize), CacheError> {
        let index = Self::index(virtual_address);
        if let Some(way) = self.hit(index, physical)? {
            return Ok((index, way));
        }
        let mut way = ((self.sets[index][0].tag ^ self.sets[index][1].tag) >> 4 & 1) as usize;
        if self.sets[index][way].tag & LOCK != 0 {
            way ^= 1;
            if self.sets[index][way].tag & LOCK != 0 {
                return Err(CacheError::BothWaysLocked { index });
            }
        }
        let base = physical & !63;
        Self::backing(base, LINE_BYTES)?;
        // Validate/read the whole incoming RAM line before any eviction. With
        // RAM-only backing, a validated writeback cannot fail partway through.
        let incoming: [u8; LINE_BYTES] = memory.read(base, LINE_BYTES)?.try_into().unwrap();
        self.writeback(memory, index, way)?;
        let old_lrf = self.sets[index][way].tag & LRF;
        self.sets[index][way] = Line {
            tag: (physical & 0xffff_f000) | VALID | (old_lrf ^ LRF),
            data: incoming,
        };
        Ok((index, way))
    }
    pub fn read(
        &mut self,
        virtual_address: u32,
        physical: u32,
        width: usize,
        _policy: Policy,
        memory: &mut Memory,
    ) -> Result<u128, CacheError> {
        Self::access(virtual_address, width)?;
        Self::access(physical, width)?;
        if virtual_address & 63 != physical & 63 {
            return Err(CacheError::InvalidAccess {
                address: physical,
                width,
            });
        }
        Self::backing(physical, width)?;
        let (index, way) = self.refill(memory, virtual_address, physical)?;
        let at = virtual_address as usize & 63;
        let mut bytes = [0; 16];
        bytes[..width].copy_from_slice(&self.sets[index][way].data[at..at + width]);
        Ok(u128::from_le_bytes(bytes))
    }
    pub fn write(
        &mut self,
        virtual_address: u32,
        physical: u32,
        width: usize,
        value: u128,
        policy: Policy,
        memory: &mut Memory,
    ) -> Result<(), CacheError> {
        self.write_masked(
            virtual_address,
            physical,
            width,
            value,
            u128::MAX,
            policy,
            memory,
        )
    }
    /// Partial stores merge in the selected cache line, without turning a
    /// write-through/no-allocate miss into an artificial allocating load.
    #[allow(clippy::too_many_arguments)]
    pub fn write_masked(
        &mut self,
        virtual_address: u32,
        physical: u32,
        width: usize,
        value: u128,
        mask: u128,
        policy: Policy,
        memory: &mut Memory,
    ) -> Result<(), CacheError> {
        Self::access(virtual_address, width)?;
        Self::access(physical, width)?;
        if virtual_address & 63 != physical & 63 {
            return Err(CacheError::InvalidAccess {
                address: physical,
                width,
            });
        }
        Self::backing(physical, width)?;
        let index = Self::index(virtual_address);
        let hit = self.hit(index, physical)?;
        if policy == Policy::WriteThroughNoAllocate && hit.is_none() {
            let old = memory.read(physical, width)?;
            let value = value.to_le_bytes();
            let mask = mask.to_le_bytes();
            let merged: Vec<_> = (0..width)
                .map(|i| old[i] & !mask[i] | value[i] & mask[i])
                .collect();
            memory.load(physical, &merged)?;
            return Ok(());
        }
        let (index, way) = self.refill(memory, virtual_address, physical)?;
        let line = &mut self.sets[index][way];
        let at = virtual_address as usize & 63;
        let value = value.to_le_bytes();
        let mask = mask.to_le_bytes();
        for i in 0..width {
            line.data[at + i] = line.data[at + i] & !mask[i] | value[i] & mask[i];
        }
        if line.tag & LOCK == 0 {
            if policy == Policy::WriteThroughNoAllocate {
                memory.load(physical, &line.data[at..at + width])?;
            } else {
                line.tag |= DIRTY;
            }
        }
        Ok(())
    }
    /// CU0, instruction-specific translation and permissions belong to CPU.
    /// Index operations select by virtual address; hit operations need PA.
    pub fn execute(
        &mut self,
        operation: u8,
        virtual_address: u32,
        physical: Option<u32>,
        taglo: u32,
        memory: &mut Memory,
    ) -> Result<Effect, CacheError> {
        let index = Self::index(virtual_address);
        let mut effect = Effect::default();
        let way = match operation {
            0x10..=0x14 | 0x16 => Some(Self::way(virtual_address)),
            0x18 | 0x1a | 0x1c => self.hit(
                index,
                physical.ok_or(CacheError::InvalidAccess {
                    address: virtual_address,
                    width: 0,
                })?,
            )?,
            _ => return Err(CacheError::UnsupportedOperation(operation)),
        };
        if matches!(operation, 0x18 | 0x1a) {
            effect.hit = Some(way.is_some());
        }
        let Some(way) = way else {
            return Ok(effect);
        };
        match operation {
            0x10 => effect.taglo = Some(self.sets[index][way].tag & TAG_MASK),
            0x11 => {
                let at = virtual_address as usize & 0x3c;
                effect.taglo = Some(u32::from_le_bytes(
                    self.sets[index][way].data[at..at + 4].try_into().unwrap(),
                ));
            }
            0x12 => {
                let mut tag = taglo & TAG_MASK;
                // Invalid lines cannot be dirty (EE Core Table6-3).
                if tag & VALID == 0 {
                    tag &= !DIRTY;
                }
                self.sets[index][way].tag = tag;
            }
            0x13 => {
                let at = virtual_address as usize & 0x3c;
                self.sets[index][way].data[at..at + 4].copy_from_slice(&taglo.to_le_bytes());
            }
            0x14 | 0x18 | 0x1c => {
                self.writeback(memory, index, way)?;
                if operation != 0x1c {
                    self.sets[index][way].tag &= !(VALID | DIRTY | LOCK);
                }
            }
            0x16 | 0x1a => self.sets[index][way].tag &= !(VALID | DIRTY | LOCK),
            _ => unreachable!(),
        }
        Ok(effect)
    }
}
