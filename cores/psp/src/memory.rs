//! PSP-1000 memory, without caches, privilege checks or MMIO.
//!
//! The RAM and scratchpad cached/uncached and kernel aliases share storage.
//! VRAM's four views share physical storage. The second and fourth translate
//! depth addresses for 16-bit and 32-bit color surfaces, respectively. The
//! layout is based on hardware measurements, independently implemented here:
//! <https://www.ppsspp.org/docs/psp-hardware/gpu/image-formats/>.
//! Borrowed reads require physically contiguous bytes; `read_copy` and
//! `read_into` also support ranges crossing translation boundaries.

use std::fmt;

pub const RAM_BASE: u32 = 0x0800_0000;
pub const RAM_SIZE: usize = 32 * 1024 * 1024;
pub const USER_BASE: u32 = 0x0880_0000;
pub const USER_END: u32 = RAM_BASE + RAM_SIZE as u32;
pub const VRAM_BASE: u32 = 0x0400_0000;
pub const VRAM_SIZE: usize = 2 * 1024 * 1024;
pub const VRAM_END: u32 = VRAM_BASE + (VRAM_SIZE * 4) as u32;
pub const SCRATCHPAD_BASE: u32 = 0x0001_0000;
pub const SCRATCHPAD_SIZE: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryError {
    Unmapped { address: u32, len: usize },
    Unaligned { address: u32, alignment: u8 },
    NonContiguous { address: u32, len: usize },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmapped { address, len } => {
                write!(f, "unmapped PSP memory at {address:#010x} ({len} bytes)")
            }
            Self::Unaligned { address, alignment } => {
                write!(
                    f,
                    "PSP address {address:#010x} is not aligned to {alignment} bytes"
                )
            }
            Self::NonContiguous { address, len } => write!(
                f,
                "PSP memory at {address:#010x} ({len} bytes) requires a copying read"
            ),
        }
    }
}

impl std::error::Error for MemoryError {}

#[derive(Clone, Copy)]
enum Region {
    Ram,
    Vram,
    Scratchpad,
}

/// One counter per 4 KiB RAM page. A page compiled into a JIT block bumps its
/// version on every write, so the block entry's stale version forces a
/// recompile. Zero means "never executed as code" (nothing to invalidate).
pub const RAM_PAGES: usize = RAM_SIZE / 4096;

/// Where compiled code (the JIT) finds the write generation, which stores bump
/// so a later SC notices them.
pub const WRITE_GENERATION_OFFSET: usize = std::mem::offset_of!(Memory, write_generation);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Memory {
    #[serde(with = "savestate::snapshot::bytes")]
    ram: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    vram: Box<[u8]>,
    #[serde(with = "savestate::snapshot::bytes")]
    scratchpad: Box<[u8]>,
    write_generation: u64,
    edram_translation_width: u32,
    page_versions: Box<[u32]>,
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

impl Memory {
    pub fn new() -> Self {
        Self {
            ram: vec![0; RAM_SIZE].into_boxed_slice(),
            vram: vec![0; VRAM_SIZE].into_boxed_slice(),
            scratchpad: vec![0; SCRATCHPAD_SIZE].into_boxed_slice(),
            write_generation: 0,
            edram_translation_width: 1024,
            page_versions: vec![0; RAM_PAGES].into_boxed_slice(),
        }
    }

    /// The current code version of a 4 KiB RAM page (0 = never executed).
    #[inline]
    pub fn page_version(&self, page: usize) -> u32 {
        self.page_versions[page]
    }

    /// Records that `page` holds (or is about to hold) compiled source: bumps
    /// a never-executed page to version 1 and returns its version, so a later
    /// write's increment invalidates blocks compiled from it.
    #[inline]
    pub fn mark_code(&mut self, page: usize) -> u32 {
        if self.page_versions[page] == 0 {
            self.page_versions[page] = 1;
        }
        self.page_versions[page]
    }

    /// The per-page versions for compiled code to read (the JIT's fourth
    /// argument).
    #[inline]
    pub fn page_versions_ptr(&mut self) -> *mut u32 {
        self.page_versions.as_mut_ptr()
    }

    /// RAM's base for compiled code (the JIT's second argument): every address
    /// `direct` fast-covers reads and writes from this pointer at `address &
    /// 0x3fff_ffff - RAM_BASE`.
    #[inline]
    pub fn ram_ptr(&mut self) -> *mut u8 {
        self.ram.as_mut_ptr()
    }

    /// Bumps every RAM page covering `[offset, offset + len)`. Called on all
    /// RAM writes, so a compiled store and an interpreted one invalidate alike.
    #[inline]
    fn bump_pages(&mut self, offset: usize, len: usize) {
        if len == 0 {
            return;
        }
        let first = offset >> 12;
        let last = (offset + len - 1) >> 12;
        for page in first..=last {
            if self.page_versions[page] != 0 {
                self.page_versions[page] = self.page_versions[page].wrapping_add(1);
            }
        }
    }

    fn locate(address: u32, len: usize) -> Result<(Region, usize), MemoryError> {
        let physical = address & 0x3fff_ffff;
        let (region, base, size) = match physical {
            RAM_BASE..USER_END => (Region::Ram, RAM_BASE, RAM_SIZE),
            SCRATCHPAD_BASE..0x0001_4000 => (Region::Scratchpad, SCRATCHPAD_BASE, SCRATCHPAD_SIZE),
            VRAM_BASE..VRAM_END if address & 0x8000_0000 == 0 => {
                (Region::Vram, VRAM_BASE, VRAM_SIZE * 4)
            }
            _ => return Err(MemoryError::Unmapped { address, len }),
        };
        let offset = (physical - base) as usize;
        if len > size - offset {
            return Err(MemoryError::Unmapped { address, len });
        }
        Ok((region, offset))
    }

    /// Checks a whole guest range, without alignment requirements. Translated
    /// VRAM bytes need not be contiguous in their physical backing storage.
    /// Even an empty range must start at a mapped address.
    pub fn check_range(&self, address: u32, len: usize) -> Result<(), MemoryError> {
        Self::locate(address, len).map(|_| ())
    }

    pub fn edram_translation_width(&self) -> u32 {
        self.edram_translation_width
    }

    /// Sets the hardware address-translation width, returning the previous
    /// width. Unsupported values leave the mapping unchanged and return None.
    /// Zero selects the hardware's special disabled-translation layout.
    /// Firmware ABI: uOFW src/kd/ge/ge.c:sceGeEdramSetAddrTranslation.
    pub fn set_edram_translation_width(&mut self, width: u32) -> Option<u32> {
        if !matches!(width, 0 | 512 | 1024 | 2048 | 4096) {
            return None;
        }
        let previous = std::mem::replace(&mut self.edram_translation_width, width);
        if previous != width {
            // An LL reservation cannot survive remapping its guest address.
            self.write_generation = self.write_generation.wrapping_add(1);
        }
        Some(previous)
    }

    #[inline]
    fn physical_offset(&self, region: Region, offset: usize) -> usize {
        if !matches!(region, Region::Vram) {
            return offset;
        }
        let mirror = offset / VRAM_SIZE;
        let mut address = offset & (VRAM_SIZE - 1);
        if mirror & 1 == 0 {
            return address;
        }
        let width = self.edram_translation_width as usize;
        if width == 0 {
            if mirror == 3 {
                let different = ((address >> 9) ^ (address >> 10)) & 1;
                address ^= (different << 9) | (different << 10);
            }
            address ^ 0x600
        } else {
            if mirror == 3 {
                let field_mask = (width - 1) & !31;
                let wrapped = (address & (width >> 1)) >> (width.trailing_zeros() - 6);
                address = (address & !field_mask)
                    | (((address & field_mask) << 1) & field_mask)
                    | wrapped;
            }
            address ^ ((width << 3) | 0x40)
        }
    }

    // All layouts preserve the low five address bits. Keeping chunks within
    // those 32-byte groups also handles transitions between the four views.
    fn chunk_len(region: Region, offset: usize, remaining: usize) -> usize {
        if matches!(region, Region::Vram) {
            let boundary = if (offset / VRAM_SIZE) & 1 == 0 {
                VRAM_SIZE - (offset & (VRAM_SIZE - 1))
            } else {
                32 - (offset & 31)
            };
            remaining.min(boundary)
        } else {
            remaining
        }
    }

    fn bytes(&self, region: Region) -> &[u8] {
        match region {
            Region::Ram => &self.ram,
            Region::Vram => &self.vram,
            Region::Scratchpad => &self.scratchpad,
        }
    }

    fn bytes_mut(&mut self, region: Region) -> &mut [u8] {
        match region {
            Region::Ram => &mut self.ram,
            Region::Vram => &mut self.vram,
            Region::Scratchpad => &mut self.scratchpad,
        }
    }

    /// Borrows a range only when its bytes are physically contiguous. Use
    /// `read_into` or `read_copy` for arbitrary valid translated VRAM ranges.
    pub fn read(&self, address: u32, len: usize) -> Result<&[u8], MemoryError> {
        if len != 0
            && let Some((ram, offset)) = self.direct(address, len)
        {
            // One plain store holds the whole range: the borrow is the store's own slice.
            return Ok(&self.plain_bytes(ram)[offset..offset + len]);
        }
        let (region, offset) = Self::locate(address, len)?;
        let physical = self.physical_offset(region, offset);
        let mut consumed = Self::chunk_len(region, offset, len);
        while consumed < len {
            if self.physical_offset(region, offset + consumed) != physical + consumed {
                return Err(MemoryError::NonContiguous { address, len });
            }
            consumed += Self::chunk_len(region, offset + consumed, len - consumed);
        }
        Ok(&self.bytes(region)[physical..physical + len])
    }

    /// Copies a guest range, including translated VRAM, after validating it
    /// entirely. Invalid ranges leave the destination unchanged.
    pub fn read_into(&self, address: u32, destination: &mut [u8]) -> Result<(), MemoryError> {
        if !destination.is_empty()
            && let Some((ram, offset)) = self.direct(address, destination.len())
        {
            destination.copy_from_slice(&self.plain_bytes(ram)[offset..offset + destination.len()]);
            return Ok(());
        }
        let (region, offset) = Self::locate(address, destination.len())?;
        let mut consumed = 0;
        while consumed < destination.len() {
            let size = Self::chunk_len(region, offset + consumed, destination.len() - consumed);
            let physical = self.physical_offset(region, offset + consumed);
            destination[consumed..consumed + size]
                .copy_from_slice(&self.bytes(region)[physical..physical + size]);
            consumed += size;
        }
        Ok(())
    }

    pub fn read_copy(&self, address: u32, len: usize) -> Result<Vec<u8>, MemoryError> {
        self.check_range(address, len)?;
        let mut bytes = vec![0; len];
        self.read_into(address, &mut bytes)?;
        Ok(bytes)
    }

    /// Coarse LL/SC invalidation shared by CPU, HLE, GE and host writes.
    /// An unrelated write may cause a permitted spurious SC failure.
    pub fn write_generation(&self) -> u64 {
        self.write_generation
    }

    /// Copies host bytes without alignment restrictions. Validates the entire
    /// range first, so a failing load leaves memory unchanged.
    pub fn load(&mut self, address: u32, bytes: &[u8]) -> Result<(), MemoryError> {
        if !bytes.is_empty()
            && let Some((ram, offset)) = self.direct(address, bytes.len())
        {
            if ram {
                self.bump_pages(offset, bytes.len());
            }
            let store = if ram { &mut self.ram } else { &mut self.vram };
            store[offset..offset + bytes.len()].copy_from_slice(bytes);
            self.write_generation = self.write_generation.wrapping_add(1);
            return Ok(());
        }
        let (region, offset) = Self::locate(address, bytes.len())?;
        let mut consumed = 0;
        while consumed < bytes.len() {
            let size = Self::chunk_len(region, offset + consumed, bytes.len() - consumed);
            let physical = self.physical_offset(region, offset + consumed);
            self.bytes_mut(region)[physical..physical + size]
                .copy_from_slice(&bytes[consumed..consumed + size]);
            consumed += size;
        }
        if !bytes.is_empty() {
            if matches!(region, Region::Ram) {
                self.bump_pages(offset, bytes.len());
            }
            self.write_generation = self.write_generation.wrapping_add(1);
        }
        Ok(())
    }

    pub fn fill(&mut self, address: u32, len: usize, value: u8) -> Result<(), MemoryError> {
        let (region, offset) = Self::locate(address, len)?;
        let mut consumed = 0;
        while consumed < len {
            let size = Self::chunk_len(region, offset + consumed, len - consumed);
            let physical = self.physical_offset(region, offset + consumed);
            self.bytes_mut(region)[physical..physical + size].fill(value);
            consumed += size;
        }
        if len != 0 {
            if matches!(region, Region::Ram) {
                self.bump_pages(offset, len);
            }
            self.write_generation = self.write_generation.wrapping_add(1);
        }
        Ok(())
    }

    /// A writable row and a readable range as two borrows of one call: a sprite shades its
    /// framebuffer row in place while it samples a texel row, and the borrow checker asks for
    /// what two `direct` calls cannot hand out together. None unless both lie in plainly
    /// mapped stores, and unless they lie apart in one store or in different ones: the write
    /// lands while the read is still open, and a row that samples what it draws is the copy
    /// path's question, where the write waits for the whole row. The write is booked here,
    /// before the borrow, the way `direct_store` books it: a RAM row's pages bump, and the
    /// generation bumps.
    pub fn split_row(
        &mut self,
        write_address: u32,
        write_len: usize,
        read_address: u32,
        read_len: usize,
    ) -> Option<(&mut [u8], &[u8])> {
        let (write_ram, write_offset) = self.direct(write_address, write_len)?;
        let (read_ram, read_offset) = self.direct(read_address, read_len)?;
        if write_ram == read_ram
            && write_offset < read_offset + read_len
            && read_offset < write_offset + write_len
        {
            return None;
        }
        if write_len != 0 {
            if write_ram {
                self.bump_pages(write_offset, write_len);
            }
            self.write_generation = self.write_generation.wrapping_add(1);
        }
        Some(if write_ram != read_ram {
            if write_ram {
                (
                    &mut self.ram[write_offset..write_offset + write_len],
                    &self.vram[read_offset..read_offset + read_len],
                )
            } else {
                (
                    &mut self.vram[write_offset..write_offset + write_len],
                    &self.ram[read_offset..read_offset + read_len],
                )
            }
        } else {
            let bytes = if write_ram { &mut self.ram } else { &mut self.vram };
            if write_offset <= read_offset {
                let split = write_offset + write_len;
                let (write, read) = bytes.split_at_mut(split);
                (
                    &mut write[write_offset..split],
                    &read[read_offset - split..read_offset - split + read_len],
                )
            } else {
                let split = read_offset + read_len;
                let (read, write) = bytes.split_at_mut(split);
                (
                    &mut write[write_offset - split..write_offset - split + write_len],
                    &read[read_offset..split],
                )
            }
        })
    }

    /// The row a draw writes with nothing to read beside it: the write half of `split_row`
    /// alone, for a draw that fills its rows whole - a clear of every channel. None unless the
    /// row lies whole in a plainly mapped store. The write books itself before the borrow, the
    /// way every store path books it: a RAM row's pages bump, and the generation bumps.
    pub fn plain_row(&mut self, address: u32, len: usize) -> Option<&mut [u8]> {
        let (ram, offset) = self.direct(address, len)?;
        if len != 0 {
            if ram {
                self.bump_pages(offset, len);
            }
            self.write_generation = self.write_generation.wrapping_add(1);
        }
        Some(if ram {
            &mut self.ram[offset..offset + len]
        } else {
            &mut self.vram[offset..offset + len]
        })
    }

    fn aligned(address: u32, alignment: u8) -> Result<(), MemoryError> {
        if address & (u32::from(alignment) - 1) != 0 {
            return Err(MemoryError::Unaligned { address, alignment });
        }
        Ok(())
    }

    /// Where an access of `len` bytes, already checked for alignment, lies in a plainly mapped store: RAM or
    /// an untranslated VRAM view. Everything else (scratchpad, translated VRAM, errors) takes the full path.
    /// A length no store holds answers None: the bulk paths ask with whatever the guest asked for.
    #[inline(always)]
    fn direct(&self, address: u32, len: usize) -> Option<(bool, usize)> {
        let physical = address & 0x3fff_ffff;
        let ram = physical.wrapping_sub(RAM_BASE) as usize;
        if len <= RAM_SIZE && ram <= RAM_SIZE - len {
            return Some((true, ram));
        }
        let vram = physical.wrapping_sub(VRAM_BASE) as usize;
        if address & 0x8000_0000 == 0
            && len <= VRAM_SIZE
            && vram <= VRAM_SIZE * 4 - len
            && (vram / VRAM_SIZE) & 1 == 0
        {
            let offset = vram & (VRAM_SIZE - 1);
            if offset <= VRAM_SIZE - len {
                return Some((false, offset));
            }
        }
        None
    }

    /// Where the byte at `address` lies when it is plainly mapped (RAM, or VRAM through an untranslated view):
    /// whether in RAM, and its offset in `plain_bytes`. The following bytes of the store are the following
    /// guest addresses for as long as the store lasts (to the end of RAM, or of that VRAM view).
    #[inline]
    pub fn plain_start(&self, address: u32) -> Option<(bool, usize)> {
        self.direct(address, 1)
    }

    /// RAM (true) or VRAM's physical store, for offsets from `plain_start`.
    #[inline]
    pub fn plain_bytes(&self, ram: bool) -> &[u8] {
        if ram { &self.ram } else { &self.vram }
    }

    /// `direct` for an access of at most four bytes, also through the translated VRAM views: every layout
    /// keeps the low five address bits, so an access within a 32-byte group lies whole at one physical place
    /// (as `read` and `load` find it, one chunk).
    #[inline(always)]
    fn direct_small(&self, address: u32, len: usize) -> Option<(bool, usize)> {
        if let Some(found) = self.direct(address, len) {
            return Some(found);
        }
        let vram = (address & 0x3fff_ffff).wrapping_sub(VRAM_BASE) as usize;
        if address & 0x8000_0000 == 0 && vram < VRAM_SIZE * 4 && (vram & 31) + len <= 32 {
            return Some((false, self.physical_offset(Region::Vram, vram)));
        }
        None
    }

    #[inline(always)]
    fn direct_bytes<const N: usize>(&self, address: u32) -> Option<[u8; N]> {
        let (ram, offset) = self.direct_small(address, N)?;
        let store = if ram { &self.ram } else { &self.vram };
        Some(store[offset..offset + N].try_into().unwrap())
    }

    #[inline(always)]
    fn direct_store<const N: usize>(&mut self, address: u32, bytes: [u8; N]) -> bool {
        let Some((ram, offset)) = self.direct_small(address, N) else {
            return false;
        };
        if ram {
            self.bump_pages(offset, N);
        }
        let store = if ram { &mut self.ram } else { &mut self.vram };
        store[offset..offset + N].copy_from_slice(&bytes);
        self.write_generation = self.write_generation.wrapping_add(1);
        true
    }

    #[inline]
    pub fn read_u8(&self, address: u32) -> Result<u8, MemoryError> {
        if let Some(bytes) = self.direct_bytes::<1>(address) {
            return Ok(bytes[0]);
        }
        Ok(self.read(address, 1)?[0])
    }

    #[inline]
    pub fn read_u16(&self, address: u32) -> Result<u16, MemoryError> {
        Self::aligned(address, 2)?;
        if let Some(bytes) = self.direct_bytes(address) {
            return Ok(u16::from_le_bytes(bytes));
        }
        let bytes = self.read(address, 2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    #[inline]
    pub fn read_u32(&self, address: u32) -> Result<u32, MemoryError> {
        Self::aligned(address, 4)?;
        if let Some(bytes) = self.direct_bytes(address) {
            return Ok(u32::from_le_bytes(bytes));
        }
        let bytes = self.read(address, 4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    #[inline]
    pub fn write_u8(&mut self, address: u32, value: u8) -> Result<(), MemoryError> {
        if self.direct_store(address, [value]) {
            return Ok(());
        }
        self.load(address, &[value])
    }

    #[inline]
    pub fn write_u16(&mut self, address: u32, value: u16) -> Result<(), MemoryError> {
        Self::aligned(address, 2)?;
        if self.direct_store(address, value.to_le_bytes()) {
            return Ok(());
        }
        self.load(address, &value.to_le_bytes())
    }

    #[inline]
    pub fn write_u32(&mut self, address: u32, value: u32) -> Result<(), MemoryError> {
        Self::aligned(address, 4)?;
        if self.direct_store(address, value.to_le_bytes()) {
            return Ok(());
        }
        self.load(address, &value.to_le_bytes())
    }
}

impl Memory {
    pub(crate) fn valid_size(&self) -> bool {
        self.ram.len() == RAM_SIZE && self.vram.len() == VRAM_SIZE
            && self.scratchpad.len() == SCRATCHPAD_SIZE && self.page_versions.len() == RAM_PAGES
            && matches!(self.edram_translation_width, 0 | 512 | 1024 | 2048 | 4096)
    }
}
