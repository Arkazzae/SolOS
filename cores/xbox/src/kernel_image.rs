//! Resident metadata for this emulator's own kernel HLE, in PE32 form.
//!
//! This is not a Microsoft kernel image or a reproduction of its code. XAPI
//! inspects the resident kernel's section table when restricting its code
//! selector. Our HLE has no discarded initialization code, hence no `INIT`
//! section. The sole `.hle` section contains diagnostic INT3 traps; imported
//! services continue to use the emulator's explicit ordinal dispatcher.
//!
//! The PE layout follows <https://learn.microsoft.com/en-us/windows/win32/debug/pe-format>.
//! The need for a
//! descriptor at this address is independently demonstrated by Cxbx-Reloaded's
//! `CxbxrKrnlSetupDummyHeader`, without reusing its dummy section or contents.
//! See <https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/585c49a50af1255ab155099e06f24505f9c5a800/src/core/kernel/init/KrnlPatches.hpp>.

use crate::memory::{Memory, MemoryError};

pub const BASE: u32 = 0x8001_0000;
pub const SIZE: u32 = 0x2000;
const PAGE: u32 = 0x1000;
const PE_OFFSET: usize = 0x40;
const FILE_HEADER: usize = PE_OFFSET + 4;
const OPTIONAL_HEADER: usize = FILE_HEADER + 20;
const OPTIONAL_SIZE: usize = 0xe0;
const SECTION_HEADER: usize = OPTIONAL_HEADER + OPTIONAL_SIZE;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelImageError {
    Memory(MemoryError),
    AddressConflict(u32),
}

impl From<MemoryError> for KernelImageError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl std::fmt::Display for KernelImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "resident HLE kernel metadata: {error}"),
            Self::AddressConflict(address) => {
                write!(
                    f,
                    "resident HLE kernel metadata conflicts at {address:#010x}"
                )
            }
        }
    }
}

impl std::error::Error for KernelImageError {}

fn word(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn dword(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// Install two resident pages in the cached physical RAM window. User title
/// VAs must already use `Memory::map_virtual_zeroed`, so the XBE at user VA
/// 0x10000 does not occupy the kernel's physical address 0x10000.
/// Existing mappings are rejected before any allocation or write occurs.
/// PE characteristics describe this image; they do not implement an MMU.
pub fn install(memory: &mut Memory) -> Result<(), KernelImageError> {
    for address in [BASE, BASE + PAGE] {
        match memory.read8(address) {
            Ok(_) => return Err(KernelImageError::AddressConflict(address)),
            Err(MemoryError::Unmapped { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }

    // DOS header (64 bytes) directly followed by NT/COFF headers. There is no
    // DOS program, export directory, retail timestamp, signature or key data.
    let mut header = [0; 0x200];
    word(&mut header, 0, 0x5a4d); // MZ.
    word(&mut header, 8, 4); // DOS header paragraphs.
    dword(&mut header, 0x3c, PE_OFFSET as u32);
    dword(&mut header, PE_OFFSET, 0x0000_4550); // PE\0\0.
    word(&mut header, FILE_HEADER, 0x014c); // IMAGE_FILE_MACHINE_I386.
    word(&mut header, FILE_HEADER + 2, 1); // One resident section.
    word(&mut header, FILE_HEADER + 16, OPTIONAL_SIZE as u16);
    word(&mut header, FILE_HEADER + 18, 0x0103); // 32-bit executable; no relocations.

    word(&mut header, OPTIONAL_HEADER, 0x010b); // PE32.
    dword(&mut header, OPTIONAL_HEADER + 4, PAGE); // SizeOfCode.
    dword(&mut header, OPTIONAL_HEADER + 16, PAGE); // Entry is a diagnostic trap.
    dword(&mut header, OPTIONAL_HEADER + 20, PAGE); // BaseOfCode.
    dword(&mut header, OPTIONAL_HEADER + 28, BASE);
    dword(&mut header, OPTIONAL_HEADER + 32, PAGE); // SectionAlignment.
    dword(&mut header, OPTIONAL_HEADER + 36, 0x200); // FileAlignment.
    word(&mut header, OPTIONAL_HEADER + 40, 1); // Own OS version, not a retail build.
    word(&mut header, OPTIONAL_HEADER + 48, 1); // Subsystem version.
    dword(&mut header, OPTIONAL_HEADER + 56, SIZE);
    dword(&mut header, OPTIONAL_HEADER + 60, 0x200); // SizeOfHeaders.
    word(&mut header, OPTIONAL_HEADER + 68, 1); // IMAGE_SUBSYSTEM_NATIVE.
    dword(&mut header, OPTIONAL_HEADER + 72, 0x10000); // Stack reserve.
    dword(&mut header, OPTIONAL_HEADER + 76, PAGE); // Stack commit.
    dword(&mut header, OPTIONAL_HEADER + 80, 0x10000); // Heap reserve.
    dword(&mut header, OPTIONAL_HEADER + 84, PAGE); // Heap commit.
    dword(&mut header, OPTIONAL_HEADER + 92, 16); // Empty standard data directories.

    header[SECTION_HEADER..SECTION_HEADER + 4].copy_from_slice(b".hle");
    dword(&mut header, SECTION_HEADER + 8, PAGE); // VirtualSize.
    dword(&mut header, SECTION_HEADER + 12, PAGE); // VirtualAddress/RVA.
    dword(&mut header, SECTION_HEADER + 16, PAGE); // SizeOfRawData.
    dword(&mut header, SECTION_HEADER + 20, PAGE); // PointerToRawData.
    dword(&mut header, SECTION_HEADER + 36, 0x6000_0020); // CODE | READ | EXECUTE.

    memory.map_zeroed(BASE, SIZE)?;
    memory.write_bytes(BASE, &header)?;
    memory.write_bytes(BASE + PAGE, &[0xcc; PAGE as usize])?;
    Ok(())
}
