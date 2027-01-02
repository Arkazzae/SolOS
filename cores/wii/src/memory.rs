//! Coherent physical, cached and uncached aliases of MEM1 and MEM2.
//! An untouched 4 KiB page shares its initial DOL bytes or the zero page.

use crate::devices::Devices;
use savestate::{BadState, State, take};
use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

pub type Host<T> = std::cell::Cell<T>;

// The interpreter mirrors these registers here. Only the standard, fixed
// BAT mappings are translated, irrespective of changes to their registers.
#[derive(Default)]
pub struct Mmu {
    pub sdr1: u32,
    pub segments: [u32; 16],
    pub dbats: [u32; 8],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    Unmapped { address: u32, size: usize },
    Unaligned { address: u32, alignment: usize },
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmapped { address, size } => {
                write!(f, "unmapped Wii access at {address:#010x} ({size} bytes)")
            }
            Self::Unaligned { address, alignment } => {
                write!(f, "unaligned address {address:#010x} (alignment {alignment})")
            }
        }
    }
}

impl std::error::Error for MemoryError {}

pub const MEM1: usize = 24 << 20;
pub const MEM2: usize = 64 << 20;
const CACHE: usize = 16 << 10;
const PAGE: usize = 4096;
const COUNT: usize = (MEM1 + MEM2 + CACHE) / PAGE;
static ZERO: [u8; PAGE] = [0; PAGE];

pub struct Pages(Vec<Option<Box<[u8; PAGE]>>>);

impl Default for Pages {
    fn default() -> Self {
        Self(vec![None; COUNT])
    }
}

#[derive(Default)]
pub struct Ram {
    initial: Pages,
    pub changes: Pages,
}

#[derive(Default)]
pub struct Memory {
    pub ram: Ram,
    pub devices: Devices,
    pub mmu: Mmu,
}

// Consecutive indices internally, but an access cannot span banks.
#[inline]
fn range(address: u32, size: usize) -> Option<Range<usize>> {
    let (base, len) = match address >> 28 {
        0 | 8 | 12 => (0, MEM1),
        1 | 9 | 13 => (MEM1, MEM2),
        14 => (MEM1 + MEM2, CACHE),
        _ => return None,
    };
    let offset = (address & 0x0fff_ffff) as usize;
    (offset < len && size <= len - offset).then(|| base + offset..base + offset + size)
}

pub fn main_range(address: u32, size: usize) -> Option<Range<usize>> {
    range(address, size).filter(|r| r.start < MEM1 + MEM2)
}

impl Ram {
    pub fn freeze(&mut self) {
        std::mem::swap(&mut self.initial, &mut self.changes);
    }

    #[inline]
    fn page(&self, i: usize) -> &[u8; PAGE] {
        self.changes.0[i]
            .as_deref()
            .or(self.initial.0[i].as_deref())
            .unwrap_or(&ZERO)
    }

    #[inline]
    fn page_mut(&mut self, i: usize) -> &mut [u8; PAGE] {
        self.changes.0[i]
            .get_or_insert_with(|| self.initial.0[i].clone().unwrap_or_else(|| Box::new([0; PAGE])))
    }

    pub fn read(&self, mut offset: usize, mut dst: &mut [u8]) {
        while !dst.is_empty() {
            let at = offset % PAGE;
            let n = dst.len().min(PAGE - at);
            dst[..n].copy_from_slice(&self.page(offset / PAGE)[at..at + n]);
            offset += n;
            dst = &mut dst[n..];
        }
    }

    pub fn write(&mut self, mut offset: usize, mut src: &[u8]) {
        while !src.is_empty() {
            let at = offset % PAGE;
            let n = src.len().min(PAGE - at);
            self.page_mut(offset / PAGE)[at..at + n].copy_from_slice(&src[..n]);
            offset += n;
            src = &src[n..];
        }
    }

    pub fn save_changes(&self, out: &mut Vec<u8>) {
        // Compact runs of whole words that differ from the loaded DOL.
        // Fall back to the whole page for dense or fragmented changes.
        for (i, page) in self.changes.0.iter().enumerate() {
            let Some(page) = page.as_deref() else { continue };
            let original = self.initial.0[i].as_deref().unwrap_or(&ZERO);
            if page == original {
                continue;
            }
            (i as u16).save(out);
            let start = out.len();
            let mut cursor = 0;
            while cursor < PAGE {
                if page[cursor..cursor + 4] == original[cursor..cursor + 4] {
                    cursor += 4;
                    continue;
                }
                let first = cursor;
                cursor += 4;
                while cursor < PAGE && page[cursor..cursor + 4] != original[cursor..cursor + 4] {
                    cursor += 4;
                }
                (first as u16).save(out);
                ((cursor - first) as u16).save(out);
                out.extend_from_slice(&page[first..cursor]);
            }
            if out.len() - start >= PAGE {
                out.truncate(start);
                (PAGE as u16).save(out);
                out.extend_from_slice(page);
            } else {
                u16::MAX.save(out);
            }
        }
        u16::MAX.save(out);
    }

    pub fn load_changes(&self, input: &mut &[u8]) -> Result<Pages, BadState> {
        fn word(input: &mut &[u8]) -> Result<usize, BadState> {
            Ok(u16::from_le_bytes(take(input, 2)?.try_into().unwrap()) as usize)
        }
        let mut pages = Pages::default();
        let mut next = 0;
        loop {
            let i = word(input)?;
            if i == u16::MAX as usize {
                return Ok(pages);
            }
            if !(next..COUNT).contains(&i) {
                return Err(BadState);
            }
            next = i + 1;
            let mut at = word(input)?;
            let mut page = self.initial.0[i].clone().unwrap_or_else(|| Box::new([0; PAGE]));
            if at == PAGE {
                page.copy_from_slice(take(input, PAGE)?);
            } else {
                let mut end = 0;
                while at != u16::MAX as usize {
                    let len = word(input)?;
                    if at < end || len == 0 || (at | len) & 3 != 0 || at + len > PAGE {
                        return Err(BadState);
                    }
                    end = at + len;
                    page[at..end].copy_from_slice(take(input, len)?);
                    at = word(input)?;
                }
                if end == 0 {
                    return Err(BadState);
                }
            }
            pages.0[i] = Some(page);
        }
    }
}

macro_rules! scalar {
    ($read:ident, $write:ident, $t:ty) => {
        #[inline]
        pub fn $read(&self, address: u32) -> Result<$t, MemoryError> {
            const N: usize = size_of::<$t>();
            if let Some(r) = range(address, N) {
                let at = r.start % PAGE;
                if at + N <= PAGE {
                    return Ok(<$t>::from_be_bytes(
                        self.ram.page(r.start / PAGE)[at..at + N]
                            .try_into()
                            .unwrap(),
                    ));
                }
                let mut bytes = [0; N];
                self.ram.read(r.start, &mut bytes);
                return Ok(<$t>::from_be_bytes(bytes));
            }
            self.devices.read(address, N).map(|v| v as $t)
        }

        #[inline]
        pub fn $write(&mut self, address: u32, value: $t) -> Result<(), MemoryError> {
            const N: usize = size_of::<$t>();
            if let Some(r) = range(address, N) {
                self.ram.write(r.start, &value.to_be_bytes());
                return Ok(());
            }
            self.devices.write(address, N, value as u32)
        }
    };
}

impl Memory {
    scalar!(read_u8, write_u8, u8);
    scalar!(read_u16, write_u16, u16);
    scalar!(read_u32, write_u32, u32);
    scalar!(read_u64, write_u64, u64);

    pub fn read_into(&self, address: u32, dst: &mut [u8]) -> Result<(), MemoryError> {
        let size = dst.len();
        let r = range(address, size).ok_or(MemoryError::Unmapped { address, size })?;
        self.ram.read(r.start, dst);
        Ok(())
    }

    pub fn read_bytes(&self, address: u32, size: usize) -> Result<Cow<'_, [u8]>, MemoryError> {
        let r = range(address, size).ok_or(MemoryError::Unmapped { address, size })?;
        let at = r.start % PAGE;
        if at + size <= PAGE {
            return Ok(Cow::Borrowed(&self.ram.page(r.start / PAGE)[at..at + size]));
        }
        let mut bytes = vec![0; size];
        self.ram.read(r.start, &mut bytes);
        Ok(Cow::Owned(bytes))
    }

    pub fn write_bytes(&mut self, address: u32, data: &[u8]) -> Result<(), MemoryError> {
        let size = data.len();
        let r = range(address, size).ok_or(MemoryError::Unmapped { address, size })?;
        self.ram.write(r.start, data);
        Ok(())
    }

    pub fn fill(&mut self, address: u32, size: usize, byte: u8) -> Result<(), MemoryError> {
        // The shared PowerPC core issues dcbz in one 32-byte cache line.
        let data = [byte; 32];
        self.write_bytes(
            address,
            data.get(..size).ok_or(MemoryError::Unmapped { address, size })?,
        )
    }
}
