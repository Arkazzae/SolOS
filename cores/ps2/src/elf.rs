//! Fixed-address ELF32 little-endian MIPS executables, loaded transactionally.
//! Raw diagnostics initialize BSS before copying file-backed segments, so retail
//! overlays cannot have their payload erased by a later BSS-only segment.
//! File copies use stable file-offset order, as in PS2SDK's SifLoadElf service:
//! https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadfile/src/eeelfloader.c
//! No BIOS/kernel services, relocation or dynamic linking are supplied here.
//! https://refspecs.linuxfoundation.org/elf/gabi4+/ch5.pheader.html

use crate::memory::{Memory, ram_offset};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Executable {
    pub entry: u32,
    pub flags: u32,
    pub gp: Option<u32>,
    pub segments: Vec<LoadedSegment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LoadedSegment {
    pub address: u32,
    pub file_size: u32,
    pub memory_size: u32,
    pub flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    Invalid(&'static str),
    Unsupported(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid EE ELF: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported EE ELF: {reason}"),
        }
    }
}

impl std::error::Error for LoadError {}

struct Segment {
    info: LoadedSegment,
    offset: usize,
    ram_offset: usize,
}

fn range(bytes: &[u8], offset: usize, len: usize) -> Result<&[u8], LoadError> {
    let end = offset
        .checked_add(len)
        .ok_or(LoadError::Invalid("file range overflows"))?;
    bytes
        .get(offset..end)
        .ok_or(LoadError::Invalid("truncated file range"))
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

pub fn load(bytes: &[u8], memory: &mut Memory) -> Result<Executable, LoadError> {
    range(bytes, 0, 52)?;
    if &bytes[..4] != b"\x7fELF" {
        return Err(LoadError::Invalid("missing ELF signature"));
    }
    if bytes[4..7] != [1, 1, 1] {
        return Err(LoadError::Unsupported(
            "requires ELF32 little-endian version 1",
        ));
    }
    if half(bytes, 16) != 2 || half(bytes, 18) != 8 {
        return Err(LoadError::Unsupported("requires ET_EXEC and EM_MIPS"));
    }
    if word(bytes, 20) != 1 || half(bytes, 40) != 52 {
        return Err(LoadError::Invalid("incorrect ELF header version or size"));
    }
    let entry = word(bytes, 24);
    if entry & 3 != 0 {
        return Err(LoadError::Invalid("unaligned entry point"));
    }
    let phoff = word(bytes, 28) as usize;
    let count = usize::from(half(bytes, 44));
    if phoff < 52 || count == 0 || half(bytes, 42) != 32 {
        return Err(LoadError::Invalid("incorrect program header layout"));
    }
    range(bytes, phoff, count * 32)?;
    // ET_EXEC loading uses program headers. Debug relocation sections, stale
    // stripped section offsets and extended string indexes occur in retail
    // discs; no section table is consumed or interpreted for this operation.
    let mut segments: Vec<Segment> = Vec::new();
    let mut gp = None;
    for index in 0..count {
        let base = phoff + index * 32;
        let kind = word(bytes, base);
        if matches!(kind, 2 | 3 | 7) {
            return Err(LoadError::Unsupported(
                "dynamic linking, interpreter or TLS",
            ));
        }
        if kind == 0x7000_0000 {
            let offset = word(bytes, base + 4) as usize;
            if word(bytes, base + 16) != 24 || gp.is_some() {
                return Err(LoadError::Invalid("incorrect or duplicate MIPS REGINFO"));
            }
            let info = range(bytes, offset, 24)?;
            gp = Some(word(info, 20));
        }
        if kind != 1 {
            continue;
        }
        let offset = word(bytes, base + 4) as usize;
        let address = word(bytes, base + 8);
        let file_size = word(bytes, base + 16);
        let memory_size = word(bytes, base + 20);
        let flags = word(bytes, base + 24);
        let alignment = word(bytes, base + 28);
        if file_size > memory_size {
            return Err(LoadError::Invalid("segment file size exceeds memory size"));
        }
        if alignment > 1 && !alignment.is_power_of_two() {
            return Err(LoadError::Invalid(
                "segment alignment is not a power of two",
            ));
        }
        // Retail PS2 executables can violate ELF's offset/address congruence
        // (e.g. Ratchet & Clank: offset 0x1000, vaddr 0x100080, align 0x1000).
        // Copies target p_vaddr without imposing host mmap constraints.
        if file_size != 0 {
            range(bytes, offset, file_size as usize)?;
        }
        if memory_size == 0 {
            continue;
        }
        let physical = ram_offset(address, memory_size as usize).ok_or(LoadError::Unsupported(
            "load segment is outside EE main RAM",
        ))?;
        segments.push(Segment {
            info: LoadedSegment {
                address,
                file_size,
                memory_size,
                flags,
            },
            offset,
            ram_offset: physical,
        });
    }
    let entry_offset =
        ram_offset(entry, 4).ok_or(LoadError::Invalid("entry point is outside RAM"))?;
    // Stable ordering preserves PH order for segments with the same offset.
    // Keep public metadata in PH order; only the copy plan is sorted.
    let mut copies: Vec<&Segment> = segments.iter().filter(|s| s.info.file_size != 0).collect();
    copies.sort_by_key(|segment| segment.offset);
    if !(entry_offset..entry_offset + 4).all(|address| {
        copies
            .iter()
            .rev()
            .find(|segment| {
                address >= segment.ram_offset
                    && address < segment.ram_offset + segment.info.file_size as usize
            })
            .is_some_and(|segment| segment.info.flags & 1 != 0)
    }) {
        return Err(LoadError::Invalid(
            "entry point is outside file-backed executable segments",
        ));
    }
    // All consumed metadata and ranges have been checked. These operations cannot
    // fail, and no second 32 MiB machine or entire disc image is allocated.
    for segment in &segments {
        let info = segment.info;
        let bss = info.memory_size - info.file_size;
        if bss != 0 {
            memory
                .fill(info.address + info.file_size, bss as usize, 0)
                .unwrap();
        }
    }
    // SifLoadElf itself copies file data without clearing BSS. A fresh Ps2 has
    // zeroed RAM; for an existing diagnostic Memory, clear only the BSS ranges
    // first. Any file-backed overlay wins over all such zero-fill ranges.
    for segment in copies {
        memory
            .load(
                segment.info.address,
                &bytes[segment.offset..segment.offset + segment.info.file_size as usize],
            )
            .unwrap();
    }
    Ok(Executable {
        entry,
        flags: word(bytes, 36),
        gp,
        segments: segments.into_iter().map(|segment| segment.info).collect(),
    })
}
