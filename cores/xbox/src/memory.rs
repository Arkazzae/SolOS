//! Sparse, checked guest RAM with an optional NV2A MMIO device.
//! User virtual pages and the cached physical kernel window have independent
//! mappings. This is a software page map, not a complete x86 MMU/timing model.

use crate::aci::{self, Aci};
use crate::apu::{self, Apu};
use crate::nv2a::{self, DmaProgress, DmaStatus, Nv2a};
use crate::ohci::{self, Ohci};
use crate::ports::{self, Ports};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

const PAGE_SIZE: usize = 4096;
const ADDRESS_SPACE: u64 = 1 << 32;
pub const MAX_MAPPED_BYTES: usize = 64 * 1024 * 1024;
const RETAIL_RAM_END: u32 = 64 * 1024 * 1024;
const USER_END: u64 = 0x8000_0000;
const VIRTUAL_POOL_FIRST_PAGE: u32 = (1024 * 1024) / PAGE_SIZE as u32;
const PHYSICAL_PAGES: u32 = RETAIL_RAM_END / PAGE_SIZE as u32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    AddressOverflow,
    Unmapped { address: u32 },
    LimitExceeded,
    Device { address: u32, reason: String },
    AddressConflict { address: u32 },
    InvalidMapping { address: u32, reason: &'static str },
    Protection { address: u32, write: bool },
}

impl std::fmt::Display for MemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AddressOverflow => write!(f, "guest address range overflows 32 bits"),
            Self::Unmapped { address } => write!(f, "unmapped guest address {address:#010x}"),
            Self::LimitExceeded => write!(f, "guest mappings exceed the diagnostic 64 MiB limit"),
            Self::Device { address, reason } => {
                write!(f, "device access at {address:#010x}: {reason}")
            }
            Self::AddressConflict { address } => {
                write!(f, "guest mapping conflicts at {address:#010x}")
            }
            Self::InvalidMapping { address, reason } => {
                write!(f, "invalid guest mapping at {address:#010x}: {reason}")
            }
            Self::Protection { address, write } => write!(
                f,
                "user page protection prevents {} at {address:#010x}",
                if *write { "write" } else { "read" }
            ),
        }
    }
}

impl std::error::Error for MemoryError {}

/// The original Xbox has no execute-disable page bit. Execute-only and
/// execute/read therefore have the same access rights as read-only; the
/// original API protection value is retained for virtual-memory queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum UserProtection {
    NoAccess = 0x01,
    ReadOnly = 0x02,
    ReadWrite = 0x04,
    Execute = 0x10,
    ExecuteRead = 0x20,
    ExecuteReadWrite = 0x40,
}

impl UserProtection {
    fn allows(self, write: bool) -> bool {
        match self {
            Self::NoAccess => false,
            Self::ReadWrite | Self::ExecuteReadWrite => true,
            _ => !write,
        }
    }
}

type Page = Box<[u8; PAGE_SIZE]>;

/// The pages that exist, by key: retail physical RAM (keys below `PHYSICAL_PAGES`) in a table
/// indexed by the key, the few synthetic high pages in a tree.
struct Pages {
    physical: Vec<Option<Page>>,
    high: BTreeMap<u32, Page>,
    count: usize,
}

impl Default for Pages {
    fn default() -> Self {
        Self {
            physical: vec![None; PHYSICAL_PAGES as usize],
            high: BTreeMap::new(),
            count: 0,
        }
    }
}

impl Pages {
    fn get(&self, key: &u32) -> Option<&Page> {
        match self.physical.get(*key as usize) {
            Some(slot) => slot.as_ref(),
            None => self.high.get(key),
        }
    }

    fn get_mut(&mut self, key: &u32) -> Option<&mut Page> {
        match self.physical.get_mut(*key as usize) {
            Some(slot) => slot.as_mut(),
            None => self.high.get_mut(key),
        }
    }

    fn contains_key(&self, key: &u32) -> bool {
        self.get(key).is_some()
    }

    fn len(&self) -> usize {
        self.count
    }

    fn insert(&mut self, key: u32, page: Page) -> Option<Page> {
        let old = match self.physical.get_mut(key as usize) {
            Some(slot) => slot.replace(page),
            None => self.high.insert(key, page),
        };
        self.count += usize::from(old.is_none());
        old
    }

    fn remove(&mut self, key: &u32) -> Option<Page> {
        let old = match self.physical.get_mut(*key as usize) {
            Some(slot) => slot.take(),
            None => self.high.remove(key),
        };
        self.count -= usize::from(old.is_some());
        old
    }

    fn get_or_insert_with(&mut self, key: u32, make: impl FnOnce() -> Page) {
        if !self.contains_key(&key) {
            self.insert(key, make());
        }
    }

    /// The retail physical pages that exist, in order.
    fn physical(&self) -> impl Iterator<Item = (u32, &Page)> {
        self.physical
            .iter()
            .enumerate()
            .filter_map(|(key, slot)| slot.as_ref().map(|page| (key as u32, page)))
    }
}

impl std::ops::Index<&u32> for Pages {
    type Output = Page;

    fn index(&self, key: &u32) -> &Page {
        self.get(key).expect("a page that exists")
    }
}

/// One cached translation of a user page.
#[derive(Clone, Copy)]
struct TlbEntry {
    tag: u32,
    generation: u32,
    key: u32,
    /// Bit 0: reads allowed, bit 1: writes allowed.
    access: u8,
}

/// A direct-mapped cache of user-address translations: the page key a user page maps to and
/// what its protection allows. Everything that changes a mapping or a protection calls `flush`.
struct Tlb {
    generation: Cell<u32>,
    entries: [Cell<TlbEntry>; Tlb::SIZE],
}

impl Tlb {
    const SIZE: usize = 256;

    fn flush(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    fn lookup(&self, page: u32) -> Option<TlbEntry> {
        let entry = self.entries[page as usize % Self::SIZE].get();
        (entry.tag == page && entry.generation == self.generation.get()).then_some(entry)
    }

    fn fill(&self, page: u32, key: u32, access: u8) {
        self.entries[page as usize % Self::SIZE].set(TlbEntry {
            tag: page,
            generation: self.generation.get(),
            key,
            access,
        });
    }
}

impl Default for Tlb {
    fn default() -> Self {
        let empty = TlbEntry { tag: u32::MAX, generation: 0, key: 0, access: 0 };
        Self {
            generation: Cell::new(1),
            entries: std::array::from_fn(|_| Cell::new(empty)),
        }
    }
}

/// Retail physical RAM as a bus master (OHCI DMA) sees it.
struct PhysicalRam<'a>(&'a mut Pages);

impl PhysicalRam<'_> {
    fn locate(
        &mut self,
        address: u32,
        size: u32,
    ) -> Result<(&mut [u8; PAGE_SIZE], usize), ohci::Error> {
        if !address.is_multiple_of(size) || address >= RETAIL_RAM_END {
            return Err(ohci::Error::Ram { address });
        }
        let page = self
            .0
            .get_mut(&(address / PAGE_SIZE as u32))
            .ok_or(ohci::Error::Ram { address })?;
        Ok((page, address as usize % PAGE_SIZE))
    }
}

impl apu::Ram for PhysicalRam<'_> {
    fn read32(&mut self, address: u32) -> Result<u32, apu::Error> {
        let (page, at) = self
            .locate(address, 4)
            .map_err(|_| apu::Error::Ram { address })?;
        Ok(u32::from_le_bytes(page[at..at + 4].try_into().unwrap()))
    }

    fn write32(&mut self, address: u32, value: u32) -> Result<(), apu::Error> {
        let (page, at) = self
            .locate(address, 4)
            .map_err(|_| apu::Error::Ram { address })?;
        page[at..at + 4].copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
}

impl aci::Ram for PhysicalRam<'_> {
    fn read32(&mut self, address: u32) -> Result<u32, aci::Error> {
        let (page, at) = self
            .locate(address, 4)
            .map_err(|_| aci::Error::Ram { address })?;
        Ok(u32::from_le_bytes(page[at..at + 4].try_into().unwrap()))
    }

    fn read16(&mut self, address: u32) -> Result<u16, aci::Error> {
        let (page, at) = self
            .locate(address, 2)
            .map_err(|_| aci::Error::Ram { address })?;
        Ok(u16::from_le_bytes(page[at..at + 2].try_into().unwrap()))
    }
}

impl ohci::Ram for PhysicalRam<'_> {
    fn read32(&mut self, address: u32) -> Result<u32, ohci::Error> {
        let (page, at) = self.locate(address, 4)?;
        Ok(u32::from_le_bytes(page[at..at + 4].try_into().unwrap()))
    }

    fn write16(&mut self, address: u32, value: u16) -> Result<(), ohci::Error> {
        let (page, at) = self.locate(address, 2)?;
        page[at..at + 2].copy_from_slice(&value.to_le_bytes());
        Ok(())
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Memory {
    /// Keys below PHYSICAL_PAGES are retail physical RAM. High keys belong
    /// only to explicitly mapped synthetic kernel structures such as KPCR.
    pages: Pages,
    virtual_pages: BTreeMap<u32, u32>,
    user_protections: BTreeMap<u32, UserProtection>,
    #[serde(skip)]
    tlb: Tlb,
    /// True while the guest's own instruction runs, so that its writes can be told from the
    /// machine's own (the tick count, the clocks) between its steps.
    guest: Cell<bool>,
    /// How many writes the guest's instructions have made.
    guest_writes: Cell<u64>,
    /// Explicit physical/synthetic allocations survive removal of a user
    /// alias. Pages allocated only for user VAs can be reclaimed on decommit.
    fixed_pages: BTreeSet<u32>,
    /// The complete image VA range stays occupied even when section pages
    /// are unloaded. Header pages are permanently pinned in the CPU map.
    image: Option<(u32, u32, u32)>,
    /// Boxed: `process_nv2a` takes the device out and puts it back at every step, which for the
    /// struct itself was a third of the run in memory copies.
    nv2a: Option<Box<Nv2a>>,
    ohci: Option<Ohci>,
    apu: Option<Apu>,
    aci: Option<Aci>,
    ports: Ports,
}

impl Memory {
    pub fn new() -> Self {
        Self::default()
    }

    /// The retail physical RAM pages that exist, as (page number, bytes), in order.
    pub fn physical_pages(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.pages.physical().map(|(page, bytes)| (page, &bytes[..]))
    }

    /// Allocated RAM/synthetic-page payload, charged once per backing page.
    /// The private virtual-page tree adds host metadata beyond this count.
    pub fn mapped_bytes(&self) -> usize {
        self.pages.len() * PAGE_SIZE
    }

    /// Reserves one image's virtual extent without allocating physical RAM.
    /// Must precede image mappings; repeating the same reservation is harmless.
    pub fn reserve_image(
        &mut self,
        base: u32,
        size: u32,
        header_size: u32,
    ) -> Result<(), MemoryError> {
        let end = Self::end(base, size as usize)?;
        if base == 0
            || base & 4095 != 0
            || header_size == 0
            || header_size > size
            || size as usize > MAX_MAPPED_BYTES
            || end > USER_END
        {
            return Err(MemoryError::InvalidMapping {
                address: base,
                reason: "invalid image reservation",
            });
        }
        if let Some(previous) = self.image {
            return if previous == (base, size, header_size) {
                Ok(())
            } else {
                Err(MemoryError::AddressConflict { address: base })
            };
        }
        let last = (end + 4095) / PAGE_SIZE as u64;
        if let Some((&page, _)) = self
            .virtual_pages
            .range(base / PAGE_SIZE as u32..last as u32)
            .next()
        {
            return Err(MemoryError::AddressConflict {
                address: page * PAGE_SIZE as u32,
            });
        }
        self.image = Some((base, size, header_size));
        Ok(())
    }

    pub fn image_reservation(&self) -> Option<(u32, u32, u32)> {
        self.image
    }

    pub fn is_image_reserved(&self, address: u32) -> bool {
        self.image.is_some_and(|(base, size, _)| {
            address >= base
                && u64::from(address) < (u64::from(base) + u64::from(size) + 4095) & !4095
        })
    }

    pub fn is_image_header_page(&self, address: u32) -> bool {
        self.image.is_some_and(|(base, _, headers)| {
            address >= base
                && u64::from(address) < (u64::from(base) + u64::from(headers) + 4095) & !4095
        })
    }

    /// Enables the GPU bus without resetting an already configured device.
    pub fn enable_nv2a(&mut self) {
        self.nv2a.get_or_insert_with(|| Box::new(Nv2a::new()));
    }

    /// The I/O port space the CPU's IN and OUT reach.
    pub fn port_read(&mut self, port: u16, size: u32) -> Result<u32, ports::Error> {
        self.ports.read(port, size)
    }

    pub fn port_write(&mut self, port: u16, size: u32, value: u32) -> Result<(), ports::Error> {
        self.ports.write(port, size, value)
    }

    pub fn ports(&self) -> &Ports {
        &self.ports
    }

    pub fn ports_mut(&mut self) -> &mut Ports {
        &mut self.ports
    }

    /// Enables USB0's OHCI registers without resetting a configured device.
    pub fn enable_ohci(&mut self) {
        self.ohci.get_or_insert_with(Ohci::new);
    }

    /// Update the original Xbox controller on front port 1. None unplugs it.
    pub fn set_pad(&mut self, pad: Option<ohci::Pad>) {
        self.ohci.get_or_insert_with(Ohci::new).set_pad(pad);
    }

    pub fn ohci(&self) -> Option<&Ohci> {
        self.ohci.as_ref()
    }

    /// Enables the MCPX audio processor's registers.
    pub fn enable_apu(&mut self) {
        self.apu.get_or_insert_with(Apu::new);
    }

    pub fn apu(&self) -> Option<&Apu> {
        self.apu.as_ref()
    }

    pub fn apu_mut(&mut self) -> Option<&mut Apu> {
        self.apu.as_mut()
    }

    pub fn advance_apu(&mut self, now_100ns: u64) -> Result<(), apu::Error> {
        let Some(mut device) = self.apu.take() else {
            return Ok(());
        };
        let result = device.advance(now_100ns, &mut PhysicalRam(&mut self.pages));
        self.apu = Some(device);
        result
    }

    /// Enables the MCPX AC'97 controller's registers.
    pub fn enable_aci(&mut self) {
        self.aci.get_or_insert_with(Aci::new);
    }

    pub fn aci(&self) -> Option<&Aci> {
        self.aci.as_ref()
    }

    pub fn aci_mut(&mut self) -> Option<&mut Aci> {
        self.aci.as_mut()
    }

    /// Runs the AC'97 DMA boxes up to virtual time; they read physical RAM.
    pub fn advance_aci(&mut self, now_100ns: u64) -> Result<(), aci::Error> {
        let Some(mut device) = self.aci.take() else {
            return Ok(());
        };
        let result = device.advance(now_100ns, &mut PhysicalRam(&mut self.pages));
        self.aci = Some(device);
        result
    }

    fn aci_read(&self, address: u32, size: u32) -> Result<u32, MemoryError> {
        let device = self.aci.as_ref().ok_or_else(|| MemoryError::Device {
            address,
            reason: "the AC'97 controller is not enabled".into(),
        })?;
        device
            .read(address, size)
            .map_err(|error| MemoryError::Device {
                address,
                reason: error.to_string(),
            })
    }

    fn aci_write(&mut self, address: u32, size: u32, value: u32) -> Result<(), MemoryError> {
        let Some(mut device) = self.aci.take() else {
            return Err(MemoryError::Device {
                address,
                reason: "the AC'97 controller is not enabled".into(),
            });
        };
        let result = device.write(address, size, value, &mut PhysicalRam(&mut self.pages));
        self.aci = Some(device);
        result.map_err(|error| MemoryError::Device {
            address,
            reason: error.to_string(),
        })
    }

    fn apu_read(&self, address: u32) -> Result<u32, MemoryError> {
        let device = self.apu.as_ref().ok_or_else(|| MemoryError::Device {
            address,
            reason: "the APU is not enabled".into(),
        })?;
        device.read32(address).map_err(|error| MemoryError::Device {
            address,
            reason: error.to_string(),
        })
    }

    /// A byte or word inside one APU register: the register read, shifted.
    fn apu_read_part(&self, address: u32, size: u32) -> Result<u32, MemoryError> {
        let shift = (address & 3) * 8;
        if (address & 3) + size > 4 {
            return Err(MemoryError::Device {
                address,
                reason: "APU access crosses a register".into(),
            });
        }
        let value = self.apu_read(address & !3)? >> shift;
        Ok(if size == 4 {
            value
        } else {
            value & ((1 << (size * 8)) - 1)
        })
    }

    fn reject_apu(address: u32, size: u32) -> Result<(), MemoryError> {
        if Apu::contains_address(address) || Apu::contains_address(address.wrapping_add(size - 1)) {
            return Err(MemoryError::Device {
                address,
                reason: "narrow APU writes are not implemented".into(),
            });
        }
        Ok(())
    }

    /// Runs the USB frames virtual time has reached; the controller's DMA
    /// sees only physical RAM.
    pub fn advance_ohci(&mut self, now_100ns: u64) -> Result<(), ohci::Error> {
        let Some(mut device) = self.ohci.take() else {
            return Ok(());
        };
        let result = device.advance(now_100ns, &mut PhysicalRam(&mut self.pages));
        self.ohci = Some(device);
        result
    }

    /// Marks the accesses that follow as the guest's (or not).
    pub fn set_guest_access(&self, guest: bool) {
        self.guest.set(guest);
    }

    /// Writes the guest's own instructions have made; a guest that has not written for a while
    /// and whose registers have not changed is waiting.
    pub fn guest_writes(&self) -> u64 {
        self.guest_writes.get()
    }

    fn note_write(&self) {
        if self.guest.get() {
            self.guest_writes.set(self.guest_writes.get() + 1);
        }
    }

    pub fn nv2a(&self) -> Option<&Nv2a> {
        self.nv2a.as_deref()
    }

    /// For virtual-time events and collecting captured methods after a fault.
    pub fn nv2a_mut(&mut self) -> Option<&mut Nv2a> {
        self.nv2a.as_deref_mut()
    }

    /// Fetches bounded DMA work after a CPU step. The temporarily detached
    /// device is restored on both success and error. Its callback can access
    /// only low retail physical RAM, never MMIO or another virtual alias.
    pub fn process_nv2a(&mut self, word_budget: usize) -> Result<DmaProgress, nv2a::Error> {
        if word_budget > nv2a::MAX_DMA_WORDS {
            return Err(nv2a::Error::InvalidBudget { words: word_budget });
        }
        let Some(mut device) = self.nv2a.take() else {
            return Ok(DmaProgress {
                words: 0,
                commands: Vec::new(),
                status: DmaStatus::Disabled,
            });
        };
        let result = device.process_dma(word_budget, |address| {
            if address & 3 != 0
                || address
                    .checked_add(4)
                    .is_none_or(|end| end > RETAIL_RAM_END)
            {
                return Err(nv2a::Error::Ram { address });
            }
            self.read_physical32(address)
                .map_err(|_| nv2a::Error::Ram { address })
        });
        self.nv2a = Some(device);
        result
    }

    /// The cached kernel window aliases the retail machine's physical RAM.
    /// MMIO and other virtual ranges are deliberately not folded into RAM.
    pub fn physical_alias(address: u32) -> u32 {
        if (0x8000_0000..0x8400_0000).contains(&address) {
            address - 0x8000_0000
        } else {
            address
        }
    }

    /// Resolves a mapped CPU RAM address to its real retail physical offset.
    /// Synthetic high structures and MMIO have no physical RAM translation.
    pub fn physical_address(&self, address: u32) -> Result<u32, MemoryError> {
        Self::reject_device_range(address, 1, "NV2A MMIO has no RAM physical address")?;
        let page = self.cpu_page(address)?;
        if page >= PHYSICAL_PAGES {
            return Err(MemoryError::InvalidMapping {
                address,
                reason: "synthetic kernel mapping has no retail physical RAM address",
            });
        }
        Ok(page * PAGE_SIZE as u32 + address % PAGE_SIZE as u32)
    }

    /// Borrow a contiguous range in a single mapped page of retail RAM.
    /// GPU samplers retry with individual checked reads on a miss to
    /// preserve the first failing address and avoid speculative faults.
    #[inline]
    pub(crate) fn physical_bytes<const N: usize>(&self, address: u32) -> Option<&[u8; N]> {
        let page = self.pages.physical.get(address as usize / PAGE_SIZE)?.as_deref()?;
        page[address as usize % PAGE_SIZE..].first_chunk()
    }

    /// Reads physical UMA RAM directly, without translating low user VAs.
    /// This is the GPU DMA view, not a CPU virtual-memory read.
    pub fn read_physical32(&self, address: u32) -> Result<u32, MemoryError> {
        if u64::from(address) + 4 > u64::from(RETAIL_RAM_END) {
            return Err(MemoryError::InvalidMapping {
                address,
                reason: "physical read lies outside retail RAM",
            });
        }
        let offset = address as usize % PAGE_SIZE;
        if offset <= PAGE_SIZE - 4 {
            let page = self
                .pages
                .get(&(address / PAGE_SIZE as u32))
                .ok_or(MemoryError::Unmapped { address })?;
            return Ok(u32::from_le_bytes(page[offset..offset + 4].try_into().unwrap()));
        }
        let mut bytes = [0; 4];
        for (index, byte) in bytes.iter_mut().enumerate() {
            let at = address + index as u32;
            let page = self
                .pages
                .get(&(at / PAGE_SIZE as u32))
                .ok_or(MemoryError::Unmapped { address: at })?;
            *byte = page[at as usize % PAGE_SIZE];
        }
        Ok(u32::from_le_bytes(bytes))
    }

    /// Writes within one page of retail physical RAM through the GPU's view.
    /// The rasteriser uses this for individual pixels and clear spans.
    pub fn write_physical(&mut self, address: u32, bytes: &[u8]) -> Result<(), MemoryError> {
        let offset = address as usize % PAGE_SIZE;
        if u64::from(address) + bytes.len() as u64 > u64::from(RETAIL_RAM_END)
            || offset + bytes.len() > PAGE_SIZE
        {
            return Err(MemoryError::InvalidMapping {
                address,
                reason: "physical write lies outside retail RAM or crosses a page",
            });
        }
        let page = self
            .pages
            .get_mut(&(address / PAGE_SIZE as u32))
            .ok_or(MemoryError::Unmapped { address })?;
        page[offset..offset + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    fn cpu_page(&self, address: u32) -> Result<u32, MemoryError> {
        let key = if (0x8000_0000..0x8400_0000).contains(&address) {
            Self::physical_alias(address) / PAGE_SIZE as u32
        } else if u64::from(address) < USER_END {
            let page = address / PAGE_SIZE as u32;
            if let Some(entry) = self.tlb.lookup(page) {
                return Ok(entry.key);
            }
            let key = *self
                .virtual_pages
                .get(&page)
                .ok_or(MemoryError::Unmapped { address })?;
            if !self.pages.contains_key(&key) {
                return Err(MemoryError::Unmapped { address });
            }
            let protection = self
                .user_protections
                .get(&page)
                .copied()
                .unwrap_or(UserProtection::ReadWrite);
            self.tlb.fill(
                page,
                key,
                u8::from(protection.allows(false)) | u8::from(protection.allows(true)) << 1,
            );
            return Ok(key);
        } else {
            address / PAGE_SIZE as u32
        };
        if !self.pages.contains_key(&key) {
            return Err(MemoryError::Unmapped { address });
        }
        Ok(key)
    }

    fn end(address: u32, size: usize) -> Result<u64, MemoryError> {
        let end = u64::from(address)
            .checked_add(u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?)
            .ok_or(MemoryError::AddressOverflow)?;
        if end > ADDRESS_SPACE {
            return Err(MemoryError::AddressOverflow);
        }
        Ok(end)
    }

    fn overlaps_nv2a(address: u32, size: usize) -> Result<bool, MemoryError> {
        let end = Self::end(address, size)?;
        Ok(size != 0
            && u64::from(address) < u64::from(nv2a::MMIO_BASE + nv2a::MMIO_SIZE)
            && end > u64::from(nv2a::MMIO_BASE))
    }

    fn reject_device_range(address: u32, size: usize, reason: &str) -> Result<(), MemoryError> {
        if Self::overlaps_nv2a(address, size)? {
            return Err(MemoryError::Device {
                address,
                reason: reason.into(),
            });
        }
        Ok(())
    }

    fn check_device_dword(address: u32) -> Result<(), MemoryError> {
        if address & 3 != 0
            || !Nv2a::contains_address(address)
            || u64::from(address) + 4 > u64::from(nv2a::MMIO_BASE + nv2a::MMIO_SIZE)
        {
            return Err(MemoryError::Device {
                address,
                reason: "NV2A currently supports only aligned DWORD accesses within its MMIO range"
                    .into(),
            });
        }
        Ok(())
    }

    /// Explicit identity mapping for low physical fixtures, direct cached
    /// physical backing for 0x80000000..0x83ffffff, or a synthetic high mapping.
    /// A cached physical mapping never implicitly maps the corresponding user
    /// VA. Existing data remains intact; collisions and budgets are checked
    /// for the entire request before changing mappings or allocating pages.
    pub fn map_zeroed(&mut self, address: u32, size: u32) -> Result<(), MemoryError> {
        let end = Self::end(address, size as usize)?;
        if size == 0 {
            return Ok(());
        }
        Self::reject_device_range(address, size as usize, "NV2A MMIO cannot be mapped as RAM")?;
        let identity = u64::from(address) < USER_END;
        let cached = (0x8000_0000..0x8400_0000).contains(&address);
        let first = address / PAGE_SIZE as u32;
        let last = ((end - 1) / PAGE_SIZE as u64) as u32;
        let requested = (u64::from(last) - u64::from(first) + 1) as usize;
        // A sparse range cannot fit if its pages alone exceed the cap.
        if requested > MAX_MAPPED_BYTES / PAGE_SIZE {
            return Err(MemoryError::LimitExceeded);
        }
        if (identity && end > u64::from(RETAIL_RAM_END)) || (cached && end > 0x8400_0000) {
            return Err(MemoryError::InvalidMapping {
                address,
                reason: "identity/cached mapping crosses its physical RAM window",
            });
        }
        let mut extra = 0;
        for page in first..=last {
            let key = if cached {
                Self::physical_alias(page * PAGE_SIZE as u32) / PAGE_SIZE as u32
            } else {
                page
            };
            if identity
                && self
                    .virtual_pages
                    .get(&page)
                    .is_some_and(|&existing| existing != key)
            {
                return Err(MemoryError::AddressConflict {
                    address: page * PAGE_SIZE as u32,
                });
            }
            extra += usize::from(!self.pages.contains_key(&key));
        }
        if self.pages.len() + extra > MAX_MAPPED_BYTES / PAGE_SIZE {
            return Err(MemoryError::LimitExceeded);
        }
        for page in first..=last {
            let key = if cached {
                Self::physical_alias(page * PAGE_SIZE as u32) / PAGE_SIZE as u32
            } else {
                page
            };
            self.pages
                .get_or_insert_with(key, || Box::new([0; PAGE_SIZE]));
            self.fixed_pages.insert(key);
            if identity {
                self.virtual_pages.insert(page, key);
                self.tlb.flush();
            }
        }
        Ok(())
    }

    /// Maps low user VAs to free physical pages, reserving the first physical
    /// MiB for bootstrap/kernel data. Existing virtual pages retain their
    /// backing and bytes. The full allocation plan is validated atomically.
    pub fn map_virtual_zeroed(&mut self, address: u32, size: u32) -> Result<(), MemoryError> {
        let end = Self::end(address, size as usize)?;
        if size == 0 {
            return Ok(());
        }
        Self::reject_device_range(
            address,
            size as usize,
            "NV2A MMIO cannot be mapped as user RAM",
        )?;
        if u64::from(address) >= USER_END || end > USER_END {
            return Err(MemoryError::InvalidMapping {
                address,
                reason: "user virtual mapping exceeds user address space",
            });
        }
        let first = address / PAGE_SIZE as u32;
        let last = ((end - 1) / PAGE_SIZE as u64) as u32;
        let requested = (u64::from(last) - u64::from(first) + 1) as usize;
        if requested > MAX_MAPPED_BYTES / PAGE_SIZE {
            return Err(MemoryError::LimitExceeded);
        }
        self.map_virtual_page_numbers(first..=last)
    }

    fn map_virtual_page_numbers(
        &mut self,
        pages: impl IntoIterator<Item = u32>,
    ) -> Result<(), MemoryError> {
        let missing: Vec<u32> = pages
            .into_iter()
            .filter(|page| !self.virtual_pages.contains_key(page))
            .collect();
        if self.pages.len() + missing.len() > MAX_MAPPED_BYTES / PAGE_SIZE {
            return Err(MemoryError::LimitExceeded);
        }
        let available: Vec<u32> = (VIRTUAL_POOL_FIRST_PAGE..PHYSICAL_PAGES)
            .filter(|page| !self.pages.contains_key(page))
            .take(missing.len())
            .collect();
        if available.len() != missing.len() {
            return Err(MemoryError::LimitExceeded);
        }
        for (virtual_page, physical_page) in missing.into_iter().zip(available) {
            self.pages.insert(physical_page, Box::new([0; PAGE_SIZE]));
            self.virtual_pages.insert(virtual_page, physical_page);
            self.tlb.flush();
        }
        Ok(())
    }

    /// A retail physical page with no backing: no user VA, kernel structure,
    /// image page or contiguous allocation uses it.
    pub fn is_physical_page_free(&self, page: u32) -> bool {
        page < PHYSICAL_PAGES && !self.pages.contains_key(&page)
    }

    /// The first page of a run of `count` free physical pages, aligned to
    /// `align` pages, inside pages `low..high`. Top-down takes the highest
    /// such run, as the Xbox kernel does for contiguous memory.
    pub fn find_free_physical_run(
        &self,
        count: u32,
        align: u32,
        low: u32,
        high: u32,
        top_down: bool,
    ) -> Option<u32> {
        let high = high.min(PHYSICAL_PAGES);
        if count == 0 || align == 0 || low >= high || high - low < count {
            return None;
        }
        let free = |first: u32| (first..first + count).all(|page| self.is_physical_page_free(page));
        if top_down {
            let mut first = (high - count) / align * align;
            loop {
                if first < low {
                    return None;
                }
                if free(first) {
                    return Some(first);
                }
                first = first.checked_sub(align)?;
            }
        }
        let mut first = low.div_ceil(align) * align;
        while first + count <= high {
            if free(first) {
                return Some(first);
            }
            first += align;
        }
        None
    }

    /// Frees explicitly allocated physical pages (contiguous memory). The
    /// whole range must be backed and no user VA may still map any page.
    pub fn release_physical_pages(&mut self, first: u32, count: u32) -> Result<(), MemoryError> {
        let end = first
            .checked_add(count)
            .filter(|&end| end <= PHYSICAL_PAGES)
            .ok_or(MemoryError::InvalidMapping {
                address: first.wrapping_mul(PAGE_SIZE as u32),
                reason: "physical release lies outside retail RAM",
            })?;
        let mapped: BTreeSet<u32> = self.virtual_pages.values().copied().collect();
        for page in first..end {
            if !self.pages.contains_key(&page) || mapped.contains(&page) {
                return Err(MemoryError::InvalidMapping {
                    address: page * PAGE_SIZE as u32,
                    reason: "physical page is unbacked or still mapped by a user address",
                });
            }
        }
        for page in first..end {
            self.pages.remove(&page);
            self.fixed_pages.remove(&page);
        }
        self.tlb.flush();
        Ok(())
    }

    /// Atomically maps a bounded set of page-aligned image VAs. Existing
    /// shared pages retain backing and bytes; only missing pages consume RAM.
    pub fn map_image_pages(&mut self, addresses: &[u32]) -> Result<(), MemoryError> {
        if addresses.len() > PHYSICAL_PAGES as usize {
            return Err(MemoryError::LimitExceeded);
        }
        let mut pages = BTreeSet::new();
        for &address in addresses {
            if address & 4095 != 0 || !self.is_image_reserved(address) {
                return Err(MemoryError::InvalidMapping {
                    address,
                    reason: "page lies outside reserved image",
                });
            }
            pages.insert(address / PAGE_SIZE as u32);
        }
        self.map_virtual_page_numbers(pages)
    }

    /// The next occupied user page, including pages protected NOACCESS.
    /// This inspects mappings rather than attempting a readable access.
    pub fn next_user_mapping(&self, address: u32) -> Option<u32> {
        self.virtual_pages
            .range(address / PAGE_SIZE as u32..)
            .next()
            .map(|(&page, _)| page * PAGE_SIZE as u32)
    }

    /// First occupied user interval at/after this address: RAM mappings and
    /// the permanent image reservation, independent of page readability.
    pub fn next_user_occupied_range(&self, address: u32) -> Option<(u32, u32)> {
        let mapped = self
            .next_user_mapping(address)
            .map(|page| (page, page + PAGE_SIZE as u32));
        let image = self.image.and_then(|(base, size, _)| {
            let end = ((u64::from(base) + u64::from(size) + 4095) & !4095) as u32;
            (address < end).then_some((base, end))
        });
        match (mapped, image) {
            (Some(a), Some(b)) => Some(if a.0 < b.0 { a } else { b }),
            (a, b) => a.or(b),
        }
    }

    pub fn user_protection(&self, address: u32) -> Option<UserProtection> {
        let page = address / PAGE_SIZE as u32;
        self.virtual_pages.contains_key(&page).then(|| {
            self.user_protections
                .get(&page)
                .copied()
                .unwrap_or(UserProtection::ReadWrite)
        })
    }

    /// RAM occupancy independent of access rights. In particular NOACCESS
    /// pages remain occupied, while device registers are never RAM mappings.
    pub fn is_ram_mapped(&self, address: u32) -> bool {
        !Nv2a::contains_address(address) && self.cpu_page(address).is_ok()
    }

    fn user_pages(address: u32, size: u32) -> Result<(u32, u32), MemoryError> {
        let end = Self::end(address, size as usize)?;
        if size == 0 || address & 4095 != 0 || size & 4095 != 0 || end > USER_END {
            return Err(MemoryError::InvalidMapping {
                address,
                reason: "user page operation requires a nonempty aligned user range",
            });
        }
        Ok((address / PAGE_SIZE as u32, (end / PAGE_SIZE as u64) as u32))
    }

    /// Atomically backs a committed range and changes its user protection.
    /// Existing committed data is never zeroed again. Cached physical views
    /// and GPU DMA still access that same backing independently of user rights.
    pub fn commit_user_pages(
        &mut self,
        address: u32,
        size: u32,
        protection: UserProtection,
    ) -> Result<(), MemoryError> {
        let (first, end) = Self::user_pages(address, size)?;
        self.map_virtual_zeroed(address, size)?;
        for page in first..end {
            self.user_protections.insert(page, protection);
        }
        self.tlb.flush();
        Ok(())
    }

    /// Requires the whole range to be committed before changing any page.
    pub fn protect_user_pages(
        &mut self,
        address: u32,
        size: u32,
        protection: UserProtection,
    ) -> Result<UserProtection, MemoryError> {
        let (first, end) = Self::user_pages(address, size)?;
        for page in first..end {
            self.cpu_page(page * PAGE_SIZE as u32)?;
        }
        let previous = self.user_protection(address).unwrap();
        for page in first..end {
            self.user_protections.insert(page, protection);
        }
        self.tlb.flush();
        Ok(previous)
    }

    /// Removes only user mappings. Explicit physical allocations and other
    /// user aliases retain their backing; unreferenced user backing is freed.
    /// Uncommitted pages in the range are valid decommit targets too.
    pub fn decommit_user_pages(&mut self, address: u32, size: u32) -> Result<(), MemoryError> {
        let (first, end) = Self::user_pages(address, size)?;
        if let Some((base, _, headers)) = self.image {
            let header_end = ((u64::from(base) + u64::from(headers) + 4095) & !4095) as u32;
            if address < header_end && u64::from(address) + u64::from(size) > u64::from(base) {
                return Err(MemoryError::InvalidMapping {
                    address,
                    reason: "image header pages are permanently pinned",
                });
            }
        }
        let mapped: Vec<_> = self
            .virtual_pages
            .range(first..end)
            .map(|(&page, _)| page)
            .collect();
        self.decommit_page_numbers(mapped);
        Ok(())
    }

    /// Removes a complete image-page plan in one operation. Permanent header
    /// pages and out-of-image addresses are rejected before any unmapping.
    pub fn decommit_image_pages(&mut self, addresses: &[u32]) -> Result<(), MemoryError> {
        if addresses.len() > PHYSICAL_PAGES as usize {
            return Err(MemoryError::LimitExceeded);
        }
        let mut pages = BTreeSet::new();
        for &address in addresses {
            if address & 4095 != 0
                || !self.is_image_reserved(address)
                || self.is_image_header_page(address)
            {
                return Err(MemoryError::InvalidMapping {
                    address,
                    reason: "cannot remove a pinned or non-image page",
                });
            }
            pages.insert(address / PAGE_SIZE as u32);
        }
        self.decommit_page_numbers(pages);
        Ok(())
    }

    fn decommit_page_numbers(&mut self, pages: impl IntoIterator<Item = u32>) {
        let mut released = BTreeSet::new();
        for page in pages {
            if let Some(physical) = self.virtual_pages.remove(&page) {
                released.insert(physical);
            }
            self.user_protections.remove(&page);
        }
        self.tlb.flush();
        let retained: BTreeSet<_> = self.virtual_pages.values().copied().collect();
        for physical in released {
            if !self.fixed_pages.contains(&physical) && !retained.contains(&physical) {
                self.pages.remove(&physical);
            }
        }
    }

    fn validate(&self, address: u32, size: usize, write: bool) -> Result<(), MemoryError> {
        let end = Self::end(address, size)?;
        if size == 0 {
            return Ok(());
        }
        let first = address / PAGE_SIZE as u32;
        let last = ((end - 1) / PAGE_SIZE as u64) as u32;
        for page in first..=last {
            let at = address.max(page * PAGE_SIZE as u32);
            self.cpu_page(at)?;
            self.check_protection(at, write)?;
        }
        Ok(())
    }

    fn check_protection(&self, address: u32, write: bool) -> Result<(), MemoryError> {
        // Only user pages have protections.
        if u64::from(address) >= USER_END {
            return Ok(());
        }
        let page = address / PAGE_SIZE as u32;
        let allowed = match self.tlb.lookup(page) {
            Some(entry) => entry.access & (1 << u8::from(write)) != 0,
            None => self
                .user_protections
                .get(&page)
                .is_none_or(|protection| protection.allows(write)),
        };
        if allowed {
            Ok(())
        } else {
            Err(MemoryError::Protection { address, write })
        }
    }

    /// A byte or word of an NV2A register: its registers have no read side
    /// effects, so the containing DWORD is read and the part extracted.
    fn read_nv2a_part(&self, address: u32, size: u32) -> Result<u32, MemoryError> {
        if (address & 3) + size > 4 {
            return Err(MemoryError::Device {
                address,
                reason: "NV2A access crosses a register boundary".into(),
            });
        }
        let dword = self.read32(address & !3)?;
        Ok((dword >> ((address & 3) * 8)) & (u32::MAX >> (32 - size * 8)))
    }

    /// One-page RAM access. On a TLB hit the translation already carries
    /// the access bits. Leave faults, uncached mappings, split accesses and
    /// MMIO to the full accessors so they retain their precise semantics.
    #[inline]
    fn fast_key<const N: usize>(&self, address: u32, write: bool) -> Option<(usize, usize)> {
        let offset = address as usize % PAGE_SIZE;
        if offset > PAGE_SIZE - N {
            return None;
        }
        let page = address / PAGE_SIZE as u32;
        let key = if u64::from(address) < USER_END {
            let entry = self.tlb.lookup(page)?;
            if entry.access & (1 << u8::from(write)) == 0 {
                return None;
            }
            entry.key
        } else if address < 0x8400_0000 {
            page - 0x8000_0000 / PAGE_SIZE as u32
        } else {
            return None;
        };
        Some((key as usize, offset))
    }

    #[inline]
    pub(crate) fn ram_read<const N: usize>(&self, address: u32) -> Option<[u8; N]> {
        let (key, offset) = self.fast_key::<N>(address, false)?;
        let page = self.pages.physical.get(key)?.as_ref()?;
        Some(page[offset..offset + N].try_into().unwrap())
    }

    #[inline]
    fn ram_write<const N: usize>(&mut self, address: u32, bytes: [u8; N]) -> bool {
        let Some((key, offset)) = self.fast_key::<N>(address, true) else {
            return false;
        };
        let Some(Some(page)) = self.pages.physical.get_mut(key) else {
            return false;
        };
        page[offset..offset + N].copy_from_slice(&bytes);
        true
    }

    pub fn read8(&self, address: u32) -> Result<u8, MemoryError> {
        if let Some(bytes) = self.ram_read(address) {
            return Ok(u8::from_le_bytes(bytes));
        }
        if Aci::contains_address(address) {
            return self.aci_read(address, 1).map(|value| value as u8);
        }
        if Apu::contains_address(address) {
            return self.apu_read_part(address, 1).map(|value| value as u8);
        }
        if Self::overlaps_nv2a(address, 1)? {
            if Nv2a::is_byte_port(address) {
                let device = self.nv2a.as_ref().ok_or_else(|| MemoryError::Device {
                    address,
                    reason: "NV2A is not enabled".into(),
                })?;
                return device.read8(address).map_err(|error| MemoryError::Device {
                    address,
                    reason: error.to_string(),
                });
            }
            return self.read_nv2a_part(address, 1).map(|value| value as u8);
        }
        let page = self.cpu_page(address)?;
        self.check_protection(address, false)?;
        Ok(self.pages[&page][address as usize % PAGE_SIZE])
    }

    pub fn read16(&self, address: u32) -> Result<u16, MemoryError> {
        if let Some(bytes) = self.ram_read(address) {
            return Ok(u16::from_le_bytes(bytes));
        }
        if Aci::contains_address(address) {
            return self.aci_read(address, 2).map(|value| value as u16);
        }
        if Apu::contains_address(address) {
            return self.apu_read_part(address, 2).map(|value| value as u16);
        }
        if Self::overlaps_nv2a(address, 2)? {
            return self.read_nv2a_part(address, 2).map(|value| value as u16);
        }
        let mut bytes = [0; 2];
        self.read_bytes(address, &mut bytes)?;
        Ok(u16::from_le_bytes(bytes))
    }

    pub fn read32(&self, address: u32) -> Result<u32, MemoryError> {
        if let Some(bytes) = self.ram_read(address) {
            return Ok(u32::from_le_bytes(bytes));
        }
        if Aci::contains_address(address) {
            return self.aci_read(address, 4);
        }
        if Apu::contains_address(address) {
            return self.apu_read_part(address, 4);
        }
        if Ohci::contains_address(address) {
            let device = self
                .ohci
                .as_ref()
                .filter(|_| address & 3 == 0)
                .ok_or_else(|| MemoryError::Device {
                    address,
                    reason: "OHCI takes aligned DWORD accesses once enabled".into(),
                })?;
            return device.read32(address).map_err(|error| MemoryError::Device {
                address,
                reason: error.to_string(),
            });
        }
        if Self::overlaps_nv2a(address, 4)? {
            Self::check_device_dword(address)?;
            let device = self.nv2a.as_ref().ok_or_else(|| MemoryError::Device {
                address,
                reason: "NV2A is not enabled".into(),
            })?;
            return device.read32(address).map_err(|error| MemoryError::Device {
                address,
                reason: error.to_string(),
            });
        }
        let mut bytes = [0; 4];
        self.read_bytes(address, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_bytes(&self, address: u32, out: &mut [u8]) -> Result<(), MemoryError> {
        Self::reject_device_range(address, out.len(), "bulk reads cannot access NV2A MMIO")?;
        self.validate(address, out.len(), false)?;
        let mut done = 0;
        while done < out.len() {
            let at = (u64::from(address) + done as u64) as u32;
            let offset = at as usize % PAGE_SIZE;
            let n = (PAGE_SIZE - offset).min(out.len() - done);
            let page = &self.pages[&self.cpu_page(at)?];
            out[done..done + n].copy_from_slice(&page[offset..offset + n]);
            done += n;
        }
        Ok(())
    }

    /// Validates a whole writable RAM buffer without changing it. Kernel
    /// bridges use this before operations that publish pointer outputs.
    pub fn check_write(&self, address: u32, size: usize) -> Result<(), MemoryError> {
        Self::reject_device_range(address, size, "bulk writes cannot access NV2A MMIO")?;
        self.validate(address, size, true)
    }

    /// Fills only the requested bytes, preflighting the entire range before
    /// mutation. Shared-page neighbors are untouched, with no size-based buffer.
    pub fn fill_bytes(&mut self, address: u32, size: usize, value: u8) -> Result<(), MemoryError> {
        self.check_write(address, size)?;
        let mut done = 0;
        while done < size {
            let at = (u64::from(address) + done as u64) as u32;
            let offset = at as usize % PAGE_SIZE;
            let count = (PAGE_SIZE - offset).min(size - done);
            let key = self.cpu_page(at)?;
            self.pages.get_mut(&key).unwrap()[offset..offset + count].fill(value);
            done += count;
        }
        Ok(())
    }

    pub fn write8(&mut self, address: u32, value: u8) -> Result<(), MemoryError> {
        self.note_write();
        if self.ram_write(address, value.to_le_bytes()) {
            return Ok(());
        }
        if Aci::contains_address(address) {
            return self.aci_write(address, 1, u32::from(value));
        }
        Self::reject_apu(address, 1)?;
        if Nv2a::is_byte_port(address) {
            let device = self.nv2a.as_mut().ok_or_else(|| MemoryError::Device {
                address,
                reason: "NV2A is not enabled".into(),
            })?;
            return device
                .write8(address, value)
                .map_err(|error| MemoryError::Device {
                    address,
                    reason: error.to_string(),
                });
        }
        Self::reject_device_range(address, 1, "8-bit NV2A writes go only to byte ports")?;
        let key = self.cpu_page(address)?;
        self.check_protection(address, true)?;
        self.pages.get_mut(&key).unwrap()[address as usize % PAGE_SIZE] = value;
        Ok(())
    }

    pub fn write16(&mut self, address: u32, value: u16) -> Result<(), MemoryError> {
        self.note_write();
        if self.ram_write(address, value.to_le_bytes()) {
            return Ok(());
        }
        if Aci::contains_address(address) {
            return self.aci_write(address, 2, u32::from(value));
        }
        Self::reject_apu(address, 2)?;
        Self::reject_device_range(
            address,
            2,
            "16-bit or boundary-crossing NV2A writes are not implemented",
        )?;
        self.write_bytes_inner(address, &value.to_le_bytes())
    }

    pub fn write32(&mut self, address: u32, value: u32) -> Result<(), MemoryError> {
        self.note_write();
        if self.ram_write(address, value.to_le_bytes()) {
            return Ok(());
        }
        if Aci::contains_address(address) {
            return self.aci_write(address, 4, value);
        }
        if Apu::contains_address(address) {
            let Some(mut device) = self.apu.take() else {
                return Err(MemoryError::Device {
                    address,
                    reason: "the APU is not enabled".into(),
                });
            };
            let result = device.write32(address, value, &mut PhysicalRam(&mut self.pages));
            self.apu = Some(device);
            return result.map_err(|error| MemoryError::Device {
                address,
                reason: error.to_string(),
            });
        }
        if Ohci::contains_address(address) {
            let device = self
                .ohci
                .as_mut()
                .filter(|_| address & 3 == 0)
                .ok_or_else(|| MemoryError::Device {
                    address,
                    reason: "OHCI takes aligned DWORD accesses once enabled".into(),
                })?;
            return device
                .write32(address, value)
                .map_err(|error| MemoryError::Device {
                    address,
                    reason: error.to_string(),
                });
        }
        if Self::overlaps_nv2a(address, 4)? {
            Self::check_device_dword(address)?;
            let device = self.nv2a.as_mut().ok_or_else(|| MemoryError::Device {
                address,
                reason: "NV2A is not enabled".into(),
            })?;
            return device
                .write32(address, value)
                .map_err(|error| MemoryError::Device {
                    address,
                    reason: error.to_string(),
                });
        }
        self.write_bytes_inner(address, &value.to_le_bytes())
    }

    /// Does not modify any bytes if part of the range is unmapped.
    pub fn write_bytes(&mut self, address: u32, bytes: &[u8]) -> Result<(), MemoryError> {
        self.note_write();
        self.write_bytes_inner(address, bytes)
    }

    // The caller already counted this store. A TLB miss after a restore
    // must not add another write to the spin detector's counter.
    fn write_bytes_inner(&mut self, address: u32, bytes: &[u8]) -> Result<(), MemoryError> {
        Self::reject_device_range(address, bytes.len(), "bulk writes cannot access NV2A MMIO")?;
        self.validate(address, bytes.len(), true)?;
        let mut done = 0;
        while done < bytes.len() {
            let at = (u64::from(address) + done as u64) as u32;
            let offset = at as usize % PAGE_SIZE;
            let n = (PAGE_SIZE - offset).min(bytes.len() - done);
            let key = self.cpu_page(at)?;
            let page = self.pages.get_mut(&key).unwrap();
            page[offset..offset + n].copy_from_slice(&bytes[done..done + n]);
            done += n;
        }
        Ok(())
    }
}

impl serde::Serialize for Pages {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let pages = self.physical().chain(self.high.iter().map(|(&key, page)| (key, page)));
        crate::snapshot::pages::write(self.len(), pages, s)
    }
}

impl<'de> serde::Deserialize<'de> for Pages {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let entries = crate::snapshot::pages::deserialize::<u32, _>(d)?;
        if entries.len() > MAX_MAPPED_BYTES / PAGE_SIZE {
            return Err(serde::de::Error::custom("Xbox snapshot exceeds RAM limit"));
        }
        let mut pages = Self::default();
        for (key, page) in entries {
            pages.insert(key, page);
        }
        Ok(pages)
    }
}
