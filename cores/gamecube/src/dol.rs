//! DOL executables: seven text and eleven data sections in a big-endian
//! 0x100-byte header. Layout reference:
//! <https://github.com/devkitPro/gamecube-tools/blob/master/elftool/elf2dol.c>.

use crate::memory::{Memory, MemoryError};
use std::fmt;
use std::ops::Range;

const HEADER_SIZE: usize = 0x100;
const SECTION_COUNT: usize = 18;
const TEXT_COUNT: usize = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DolError {
    HeaderTooShort {
        size: usize,
    },
    SectionInHeader {
        index: usize,
        offset: u32,
    },
    TruncatedSection {
        index: usize,
        offset: u32,
        size: u32,
    },
    MisalignedText {
        index: usize,
        address: u32,
        size: u32,
    },
    SectionAddress {
        index: usize,
        source: MemoryError,
    },
    OverlappingSections {
        first: usize,
        second: usize,
    },
    BssAddress {
        source: MemoryError,
    },
    InvalidEntryPoint {
        address: u32,
    },
}

impl fmt::Display for DolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderTooShort { size } => write!(f, "DOL header is truncated ({size} bytes)"),
            Self::SectionInHeader { index, offset } => {
                write!(
                    f,
                    "DOL section {index} starts inside the header at {offset:#x}"
                )
            }
            Self::TruncatedSection {
                index,
                offset,
                size,
            } => {
                write!(
                    f,
                    "DOL section {index} is outside the file ({offset:#x}, {size} bytes)"
                )
            }
            Self::MisalignedText {
                index,
                address,
                size,
            } => {
                write!(
                    f,
                    "DOL text section {index} is not word-aligned ({address:#010x}, {size} bytes)"
                )
            }
            Self::SectionAddress { index, source } => write!(f, "DOL section {index}: {source}"),
            Self::OverlappingSections { first, second } => {
                write!(f, "DOL sections {first} and {second} overlap in RAM")
            }
            Self::BssAddress { source } => write!(f, "DOL BSS: {source}"),
            Self::InvalidEntryPoint { address } => {
                write!(
                    f,
                    "DOL entry point {address:#010x} is outside loaded, aligned text"
                )
            }
        }
    }
}

impl std::error::Error for DolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SectionAddress { source, .. } | Self::BssAddress { source } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DolInfo {
    pub entry_point: u32,
    pub text_sections: usize,
    pub data_sections: usize,
    pub loaded_bytes: usize,
    pub bss_address: u32,
    pub bss_size: u32,
}

struct Section {
    index: usize,
    file: Range<usize>,
    physical: Range<usize>,
}

fn word(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

/// Load a RAM-only executable, leaving RAM unchanged if any validation fails.
/// BSS may enclose initialized sections: clear it first, then copy sections.
/// No IPL, BAT setup, stack, or libogc runtime environment is synthesized.
pub fn load(data: &[u8], memory: &mut Memory) -> Result<DolInfo, DolError> {
    if data.len() < HEADER_SIZE {
        return Err(DolError::HeaderTooShort { size: data.len() });
    }

    let mut sections: Vec<Section> = Vec::with_capacity(SECTION_COUNT);
    let mut text_sections = 0;
    let mut data_sections = 0;
    let mut loaded_bytes = 0;
    for index in 0..SECTION_COUNT {
        let size = word(data, 0x90 + index * 4);
        if size == 0 {
            continue;
        }
        let offset = word(data, index * 4);
        let address = word(data, 0x48 + index * 4);
        if offset < HEADER_SIZE as u32 {
            return Err(DolError::SectionInHeader { index, offset });
        }
        let end = offset
            .checked_add(size)
            .filter(|&end| end as u64 <= data.len() as u64)
            .ok_or(DolError::TruncatedSection {
                index,
                offset,
                size,
            })?;
        if index < TEXT_COUNT && (address & 3 != 0 || size & 3 != 0) {
            return Err(DolError::MisalignedText {
                index,
                address,
                size,
            });
        }
        let physical = Memory::physical_range(address, size as usize)
            .map_err(|source| DolError::SectionAddress { index, source })?;
        for other in &sections {
            if physical.start < other.physical.end && other.physical.start < physical.end {
                return Err(DolError::OverlappingSections {
                    first: other.index,
                    second: index,
                });
            }
        }
        sections.push(Section {
            index,
            file: offset as usize..end as usize,
            physical,
        });
        if index < TEXT_COUNT {
            text_sections += 1;
        } else {
            data_sections += 1;
        }
        loaded_bytes += size as usize;
    }

    let bss_address = word(data, 0xd8);
    let bss_size = word(data, 0xdc);
    let bss = if bss_size == 0 {
        None
    } else {
        Some(
            Memory::physical_range(bss_address, bss_size as usize)
                .map_err(|source| DolError::BssAddress { source })?,
        )
    };
    let entry_point = word(data, 0xe0);
    let valid_entry = entry_point & 3 == 0
        && Memory::physical_range(entry_point, 4).is_ok_and(|entry| {
            sections.iter().any(|section| {
                section.index < TEXT_COUNT
                    && section.physical.start <= entry.start
                    && entry.end <= section.physical.end
            })
        });
    if !valid_entry {
        return Err(DolError::InvalidEntryPoint {
            address: entry_point,
        });
    }

    // Validation above resolved every range; mutation cannot fail halfway.
    if let Some(bss) = bss {
        memory.ram_mut()[bss].fill(0);
    }
    for section in sections {
        memory.ram_mut()[section.physical].copy_from_slice(&data[section.file]);
    }
    Ok(DolInfo {
        entry_point,
        text_sections,
        data_sections,
        loaded_bytes,
        bss_address,
        bss_size,
    })
}
