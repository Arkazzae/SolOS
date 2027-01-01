//! Main RAM, locked cache and the implemented Flipper register windows.
//! Scalar reads and writes may be unaligned, as supported by Gekko. The CPU
//! separately checks instruction fetch and multiple-register transfers.

use crate::devices::{Devices, DiscRequest};
use savestate::State;
use std::fmt;
use std::ops::Range;

pub const RAM_SIZE: usize = 24 * 1024 * 1024;
pub const LOCKED_CACHE_SIZE: usize = 16 * 1024;
/// Dolphin's "fake VMEM": games that map memory at 0x7e000000 through page
/// tables (Neversoft's Tony Hawk games, Rogue Leader) get plain memory there
/// instead, as Dolphin gives them without MMU emulation.
pub const FAKE_VMEM: u32 = 0x7e00_0000;
pub const FAKE_VMEM_SIZE: usize = 32 * 1024 * 1024;
/// Zeros read from fake VMEM before anything was written there.
static UNWRITTEN: [u8; 4096] = [0; 4096];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    Unmapped { address: u32, size: usize },
    Unaligned { address: u32, alignment: usize },
    Device { address: u32, message: String },
    /// No page table entry for a translated address, or a store to a page it may only read: the
    /// CPU takes a DSI exception.
    PageFault { address: u32, store: bool, protection: bool },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageFault { address, store, protection } => {
                write!(f, "page fault at {address:#010x} ({}{})", if *store { "store" } else { "load" },
                    if *protection { ", protection" } else { "" })
            }
            Self::Unmapped { address, size } => {
                write!(f, "unmapped memory range at {address:#010x} ({size} bytes)")
            }
            Self::Device { address, message } => write!(f, "device at {address:#010x}: {message}"),
            Self::Unaligned { address, alignment } => {
                write!(
                    f,
                    "unaligned memory address {address:#010x} (alignment {alignment})"
                )
            }
        }
    }
}

impl std::error::Error for MemoryError {}

/// A value the host's loop keeps beside the machine (as whether something happened since it last
/// looked), not part of the machine: never saved or compared, and a clone starts at the default.
#[derive(Default)]
#[repr(transparent)]
pub struct Host<T: Copy + Default>(std::cell::Cell<T>);

impl<T: Copy + Default> Host<T> {
    pub(crate) fn get(&self) -> T {
        self.0.get()
    }
    pub(crate) fn set(&self, value: T) {
        self.0.set(value);
    }
    pub(crate) fn take(&self) -> T {
        self.0.replace(T::default())
    }
}
impl<T: Copy + Default> Clone for Host<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl<T: Copy + Default> PartialEq for Host<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl<T: Copy + Default> Eq for Host<T> {}
impl<T: Copy + Default> std::fmt::Debug for Host<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Host")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Memory {
    ram: Vec<u8>,
    locked_cache: Vec<u8>,
    /// Empty until a game first writes to 0x7e000000..0x7fffffff.
    fake_vmem: Vec<u8>,
    pub devices: Devices,
    /// The CPU's address translation registers, as the CPU last set them.
    pub mmu: Mmu,
    /// Page table entries a translated load used whose referenced bit is not set yet: loads only
    /// read memory, so the bits are set at the next tick.
    referenced: std::cell::RefCell<Vec<usize>>,
    /// Whether the CPU read or wrote a device register since `GameCube::run_slice` last looked.
    pub(crate) touched_devices: Host<bool>,
}

/// What the CPU's MMU translates data addresses with: SDR1 (the hashed page table's place and
/// size), the sixteen segment registers and the four data BATs (upper, lower). Addresses in the
/// fixed regions (RAM at 0, 0x80000000 and 0xc0000000, the hardware registers, the locked cache)
/// are not translated, as the BATs every game sets map them so; the others go through the data
/// BATs and then the page table once a game has set one up (SDR1 not 0), as American Wasteland's
/// virtual memory needs. Without a page table 0x7e000000 is Dolphin's fake VMEM.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mmu {
    pub sdr1: u32,
    pub segments: [u32; 16],
    pub dbats: [u32; 8],
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Memory {
    /// The GX thread reads RAM: it stops before RAM goes.
    fn drop(&mut self) {
        self.devices.gx.stop_thread();
    }
}

impl Memory {
    pub fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE],
            locked_cache: vec![0; LOCKED_CACHE_SIZE],
            fake_vmem: Vec::new(),
            devices: Devices::default(),
            mmu: Mmu::default(),
            referenced: Default::default(),
            touched_devices: Host::default(),
        }
    }

    /// Resolve one contiguous range without crossing the end of an alias.
    /// Even an empty range must start at a mapped byte.
    pub(crate) fn physical_range(address: u32, size: usize) -> Result<Range<usize>, MemoryError> {
        for base in [0, 0x8000_0000, 0xc000_0000] {
            if let Some(offset) = address.checked_sub(base) {
                let start = offset as usize;
                if start < RAM_SIZE {
                    if let Some(end) = start.checked_add(size).filter(|&end| end <= RAM_SIZE) {
                        return Ok(start..end);
                    }
                    break;
                }
            }
        }
        Err(MemoryError::Unmapped { address, size })
    }

    pub fn ram(&self) -> &[u8] {
        &self.ram
    }

    pub fn ram_mut(&mut self) -> &mut [u8] {
        &mut self.ram
    }

    /// The physical address a data address translates to through the data BATs or the page table
    /// (the 750CL's, as Dolphin's MMU walks it: primary then secondary hash, the PTE's VSID, H and
    /// API compared, its PP bits checked with the segment's Ks key), and where its page table
    /// entry's second word is, for its referenced and changed bits. None while there is no page
    /// table.
    fn translate(&self, address: u32, store: bool) -> Result<Option<(u32, Option<usize>)>, MemoryError> {
        let mmu = &self.mmu;
        if mmu.sdr1 == 0 {
            return Ok(None);
        }
        for bat in mmu.dbats.chunks_exact(2) {
            let (upper, lower) = (bat[0], bat[1]);
            if upper & 2 == 0 {
                continue;
            }
            let mask = !(((upper >> 2) & 0x7ff) << 17) & 0xfffe_0000;
            if address & mask == upper & mask {
                return Ok(Some(((lower & mask) | (address & !mask), None)));
            }
        }
        let fault = MemoryError::PageFault { address, store, protection: false };
        let segment = mmu.segments[(address >> 28) as usize];
        if segment & 0x8000_0000 != 0 {
            return Err(MemoryError::Unmapped { address, size: 4 });
        }
        let vsid = segment & 0x00ff_ffff;
        let page = (address >> 12) & 0xffff;
        let hash = (vsid & 0x7_ffff) ^ page;
        for (secondary, hash) in [(0, hash), (1, !hash)] {
            let group = (mmu.sdr1 & 0xfe00_0000)
                | ((((mmu.sdr1 >> 16) & 0x1ff) | ((hash >> 10) & mmu.sdr1 & 0x1ff)) << 16)
                | ((hash & 0x3ff) << 6);
            for entry in 0..8 {
                let at = (group & 0x01ff_ffff) as usize + entry * 8;
                let Some(words) = self.ram.get(at..at + 8) else {
                    return Err(fault);
                };
                let first = u32::from_be_bytes(words[..4].try_into().unwrap());
                if first & 0x8000_0000 == 0
                    || (first >> 7) & 0x00ff_ffff != vsid
                    || (first >> 6) & 1 != secondary
                    || first & 0x3f != page >> 10
                {
                    continue;
                }
                let second = u32::from_be_bytes(words[4..].try_into().unwrap());
                let key = segment & 0x4000_0000 != 0;
                let (readable, writable) = match (key, second & 3) {
                    (false, 3) => (true, false),
                    (false, _) => (true, true),
                    (true, 0) => (false, false),
                    (true, 2) => (true, true),
                    (true, _) => (true, false),
                };
                if !readable || (store && !writable) {
                    return Err(MemoryError::PageFault { address, store, protection: true });
                }
                if second & 0x100 == 0 && !store {
                    self.referenced.borrow_mut().push(at + 4);
                }
                return Ok(Some(((second & 0xffff_f000) | (address & 0xfff), Some(at + 4))));
            }
        }
        Err(fault)
    }

    /// Whether an access goes through the page table and crosses a 4 KiB page, so that each part
    /// is translated on its own, as the CPU does.
    fn crosses_page(&self, address: u32, size: usize) -> bool {
        self.mmu.sdr1 != 0
            && (address & 0xfff) as usize + size > 0x1000
            && Self::physical_range(address, size).is_err()
            && Self::locked_range(address, size).is_none()
            && Self::mmio_offset(address).is_none()
            && address >> 24 != 0xc8
    }

    /// Bytes from memory into `out`, a translated range split at its page.
    pub fn read_into(&self, address: u32, out: &mut [u8]) -> Result<(), MemoryError> {
        if self.crosses_page(address, out.len()) {
            let first = 0x1000 - (address & 0xfff) as usize;
            let (head, tail) = out.split_at_mut(first);
            head.copy_from_slice(self.read_bytes(address, head.len())?);
            return self.read_into(address.wrapping_add(first as u32), tail);
        }
        out.copy_from_slice(self.read_bytes(address, out.len())?);
        Ok(())
    }

    /// A translated store: the RAM it reaches, with its page table entry marked referenced and
    /// changed.
    fn translated_mut(&mut self, address: u32, size: usize) -> Result<Option<Range<usize>>, MemoryError> {
        let Some((physical, entry)) = self.translate(address, true)? else {
            return Ok(None);
        };
        if let Some(at) = entry {
            let second = u32::from_be_bytes(self.ram[at..at + 4].try_into().unwrap()) | 0x180;
            self.ram[at..at + 4].copy_from_slice(&second.to_be_bytes());
        }
        Self::physical_range(physical, size).map(Some)
    }

    pub fn read_bytes(&self, address: u32, size: usize) -> Result<&[u8], MemoryError> {
        if let Ok(range) = Self::physical_range(address, size) {
            return Ok(&self.ram[range]);
        }
        if let Some(range) = Self::locked_range(address, size) {
            return Ok(&self.locked_cache[range]);
        }
        if Self::mmio_offset(address).is_none() && address >> 24 != 0xc8 {
            if let Some((physical, _)) = self.translate(address, false)? {
                return Ok(&self.ram[Self::physical_range(physical, size)?]);
            }
        }
        if let Some(range) = Self::fake_vmem_range(address, size) {
            if self.fake_vmem.is_empty() {
                return UNWRITTEN.get(..size).ok_or(MemoryError::Unmapped { address, size });
            }
            return Ok(&self.fake_vmem[range]);
        }
        Err(MemoryError::Unmapped { address, size })
    }

    fn fake_vmem_range(address: u32, size: usize) -> Option<Range<usize>> {
        let start = address.checked_sub(FAKE_VMEM)? as usize;
        let end = start.checked_add(size).filter(|&end| end <= FAKE_VMEM_SIZE)?;
        Some(start..end)
    }

    fn fake_vmem_mut(&mut self, range: Range<usize>) -> &mut [u8] {
        if self.fake_vmem.is_empty() {
            self.fake_vmem = vec![0; FAKE_VMEM_SIZE];
        }
        &mut self.fake_vmem[range]
    }

    /// Validate the entire range before changing any byte.
    pub fn write_bytes(&mut self, address: u32, data: &[u8]) -> Result<(), MemoryError> {
        if let Ok(range) = Self::physical_range(address, data.len()) {
            self.ram[range].copy_from_slice(data);
            return Ok(());
        }
        if let Some(range) = Self::locked_range(address, data.len()) {
            self.locked_cache[range].copy_from_slice(data);
            return Ok(());
        }
        if Self::mmio_offset(address).is_none() && address >> 24 != 0xc8 {
            if self.crosses_page(address, data.len()) {
                let first = 0x1000 - (address & 0xfff) as usize;
                self.write_bytes(address, &data[..first])?;
                return self.write_bytes(address.wrapping_add(first as u32), &data[first..]);
            }
            if let Some(range) = self.translated_mut(address, data.len())? {
                self.ram[range].copy_from_slice(data);
                return Ok(());
            }
        }
        if let Some(range) = Self::fake_vmem_range(address, data.len()) {
            self.fake_vmem_mut(range).copy_from_slice(data);
            return Ok(());
        }
        if let Some(offset) = Self::mmio_offset(address)
            && (0x8000..0x9000).contains(&offset)
        {
            return self
                .devices
                .fifo_write(data, &mut self.ram)
                .map_err(|e| MemoryError::Device {
                    address,
                    message: e.to_string(),
                });
        }
        Err(MemoryError::Unmapped {
            address,
            size: data.len(),
        })
    }

    pub fn fill(&mut self, address: u32, size: usize, value: u8) -> Result<(), MemoryError> {
        if let Ok(range) = Self::physical_range(address, size) {
            self.ram[range].fill(value);
            return Ok(());
        }
        if let Some(range) = Self::locked_range(address, size) {
            self.locked_cache[range].fill(value);
            return Ok(());
        }
        if Self::mmio_offset(address).is_none() && address >> 24 != 0xc8 {
            if let Some(range) = self.translated_mut(address, size)? {
                self.ram[range].fill(value);
                return Ok(());
            }
        }
        if let Some(range) = Self::fake_vmem_range(address, size) {
            self.fake_vmem_mut(range).fill(value);
            return Ok(());
        }
        Err(MemoryError::Unmapped { address, size })
    }

    /// Main RAM's offset for an access wholly inside one of its three
    /// mappings: the common case, checked before the general path.
    #[inline(always)]
    fn ram_offset(address: u32, size: usize) -> Option<usize> {
        if matches!(address >> 28, 0x0 | 0x8 | 0xc) {
            let offset = (address & 0x0fff_ffff) as usize;
            if offset + size <= RAM_SIZE {
                return Some(offset);
            }
        }
        None
    }

    pub fn read_u8(&self, address: u32) -> Result<u8, MemoryError> {
        if let Some(at) = Self::ram_offset(address, 1) {
            return Ok(self.ram[at]);
        }
        Ok(self.read_value(address, 1)? as u8)
    }

    pub fn read_u16(&self, address: u32) -> Result<u16, MemoryError> {
        if let Some(at) = Self::ram_offset(address, 2) {
            return Ok(u16::from_be_bytes([self.ram[at], self.ram[at + 1]]));
        }
        Ok(self.read_value(address, 2)? as u16)
    }

    #[inline]
    pub fn read_u32(&self, address: u32) -> Result<u32, MemoryError> {
        if let Some(at) = Self::ram_offset(address, 4) {
            return Ok(u32::from_be_bytes(self.ram[at..at + 4].try_into().unwrap()));
        }
        Ok(self.read_value(address, 4)? as u32)
    }

    pub fn read_u64(&self, address: u32) -> Result<u64, MemoryError> {
        self.read_value(address, 8)
    }

    pub fn write_u8(&mut self, address: u32, value: u8) -> Result<(), MemoryError> {
        if let Some(at) = Self::ram_offset(address, 1) {
            self.ram[at] = value;
            return Ok(());
        }
        self.write_value(address, 1, value as u64)
    }

    pub fn write_u16(&mut self, address: u32, value: u16) -> Result<(), MemoryError> {
        if let Some(at) = Self::ram_offset(address, 2) {
            self.ram[at..at + 2].copy_from_slice(&value.to_be_bytes());
            return Ok(());
        }
        self.write_value(address, 2, value as u64)
    }

    pub fn write_u32(&mut self, address: u32, value: u32) -> Result<(), MemoryError> {
        if let Some(at) = Self::ram_offset(address, 4) {
            self.ram[at..at + 4].copy_from_slice(&value.to_be_bytes());
            return Ok(());
        }
        self.write_value(address, 4, value as u64)
    }

    pub fn write_u64(&mut self, address: u32, value: u64) -> Result<(), MemoryError> {
        self.write_value(address, 8, value)
    }

    fn locked_range(address: u32, size: usize) -> Option<Range<usize>> {
        let start = address.checked_sub(0xe000_0000)? as usize;
        if start >= LOCKED_CACHE_SIZE {
            return None;
        }
        let end = start
            .checked_add(size)
            .filter(|&end| end <= LOCKED_CACHE_SIZE)?;
        Some(start..end)
    }

    fn mmio_offset(address: u32) -> Option<u32> {
        match address {
            0x0c00_0000..=0x0c00_ffff => Some(address - 0x0c00_0000),
            0xcc00_0000..=0xcc00_ffff => Some(address - 0xcc00_0000),
            _ => None,
        }
    }

    /// The EFB as the CPU sees it, at physical 0x08000000.
    fn efb_offset(address: u32, size: usize) -> Option<u32> {
        matches!(address >> 24, 0x08 | 0x88 | 0xc8).then_some(address & 0x00ff_ffff).filter(|_| matches!(size, 1 | 2 | 4))
    }

    fn read_value(&self, address: u32, size: usize) -> Result<u64, MemoryError> {
        if self.crosses_page(address, size) {
            let mut bytes = [0u8; 8];
            self.read_into(address, &mut bytes[..size])?;
            return Ok(bytes[..size].iter().fold(0, |value, &byte| (value << 8) | byte as u64));
        }
        match self.read_bytes(address, size) {
            Ok(bytes) => return Ok(bytes.iter().fold(0, |value, &byte| (value << 8) | byte as u64)),
            Err(fault @ MemoryError::PageFault { .. }) => return Err(fault),
            Err(_) => {}
        }
        if let Some(offset) = Self::mmio_offset(address) {
            return self.devices.read(offset, size);
        }
        if let Some(offset) = Self::efb_offset(address, size) {
            let word = self.devices.gx.efb_peek(offset & !3).to_be_bytes();
            let at = (offset & 3) as usize;
            return Ok(word[at..(at + size).min(4)].iter().fold(0, |value, &byte| (value << 8) | byte as u64));
        }
        Err(MemoryError::Unmapped { address, size })
    }

    fn write_value(&mut self, address: u32, size: usize, value: u64) -> Result<(), MemoryError> {
        if let Some(offset) = Self::mmio_offset(address) {
            // The write-gather pipe's FIFO port changes nothing a host looks after between slices
            // (its bursts go to RAM, and the graphics processor reads them as the devices catch
            // up), so it ends none: vertex loops write it tens of thousands of times a frame.
            if !(0x8000..0x9000).contains(&offset) {
                self.touched_devices.set(true);
            }
            return self.devices.write(offset, size, value, &mut self.ram);
        }
        if Self::physical_range(address, size).is_err() && Self::locked_range(address, size).is_none() {
            if let Some(offset) = Self::efb_offset(address, size) {
                let mut word = self.devices.gx.efb_peek(offset & !3).to_be_bytes();
                let at = (offset & 3) as usize;
                let bytes = value.to_be_bytes();
                for i in 0..size.min(4 - at) {
                    word[at + i] = bytes[8 - size + i];
                }
                self.devices.gx.efb_poke(offset & !3, u32::from_be_bytes(word));
                return Ok(());
            }
        }
        self.write_bytes(address, &value.to_be_bytes()[8 - size..])
    }

    /// Whether the memory has nothing of its own to do at the next catch-up.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn quiet(&self) -> bool {
        self.referenced.borrow().is_empty()
    }

    pub fn tick(&mut self, cycles: u64) {
        // The referenced bit is 0x100 of the entry's big-endian second word.
        for at in self.referenced.get_mut().drain(..) {
            self.ram[at + 2] |= 1;
        }
        self.devices.tick(cycles);
        self.devices.gpu_tick(cycles, &mut self.ram);
        let _phase = crate::phase::enter(crate::phase::DSP);
        self.devices.dsp.tick(cycles, &mut self.ram);
    }

    /// Commit an outstanding DVD DMA only after the host has read the bytes.
    /// A host I/O error becomes a drive error interrupt with RAM unchanged.
    pub fn complete_disc_read(
        &mut self,
        request: &DiscRequest,
        data: Result<&[u8], ()>,
    ) -> Result<(), MemoryError> {
        if !self.devices.matches_disc_request(request) {
            return Err(MemoryError::Device {
                address: 0xcc00_601c,
                message: "stale or unrelated DVD completion".into(),
            });
        }
        let result = match data {
            Ok(bytes) if bytes.len() == request.length => {
                match Self::physical_range(request.address, request.length) {
                    Ok(range) => {
                        self.ram[range].copy_from_slice(bytes);
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            Ok(_) => Err(MemoryError::Device {
                address: 0xcc00_6018,
                message: "DVD completion byte count does not match request".into(),
            }),
            Err(()) => {
                self.devices.finish_disc_read(false);
                return Ok(());
            }
        };
        self.devices.finish_disc_read(result.is_ok());
        result
    }

    /// Extra implemented state following the main RAM block in snapshots.
    pub fn save_extra(&self, out: &mut Vec<u8>) {
        self.locked_cache.save(out);
        (!self.fake_vmem.is_empty()).save(out);
        out.extend_from_slice(&self.fake_vmem);
        self.devices.save(out);
    }

    /// The caller loads into a candidate machine before committing a snapshot.
    pub fn load_extra(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.locked_cache.load(input)?;
        let mut fake_vmem = false;
        fake_vmem.load(input)?;
        self.fake_vmem = if fake_vmem { savestate::take(input, FAKE_VMEM_SIZE)?.to_vec() } else { Vec::new() };
        self.devices.load(input)?;
        self.devices.after_load()
    }
}
