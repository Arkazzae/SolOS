//! Transactional, base-relative PS2 IOP IRX image loading. No guest memory,
//! import linking, module IDs or entry execution are supplied by this module.
//! Independently implemented from the format/relocation descriptions in:
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadcore/src/loadcore.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/kernel/include/irx.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/tools/ps2-irxgen/src/ps2-irxgen.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/tools/srxfixup/src/srxgen.c>
use std::{collections::HashSet, fmt};

pub const IOP_RAM_SIZE: u32 = 0x20_0000;
pub const ET_IOPRELEXEC: u16 = 0xff80;
pub const ET_IOPRELEXEC2: u16 = 0xff81;
const IOPMOD: u32 = 0x7000_0080;
const IMPORT_MAGIC: u32 = 0x41e0_0000;
const EXPORT_MAGIC: u32 = 0x41c0_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IrxError {
    Invalid(&'static str),
    Unsupported(&'static str),
    Relocation {
        kind: u8,
        offset: u32,
        reason: &'static str,
    },
}
impl fmt::Display for IrxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Invalid(reason) => write!(f, "invalid IOP IRX: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported IOP IRX: {reason}"),
            Self::Relocation {
                kind,
                offset,
                reason,
            } => {
                write!(f, "IOP IRX relocation {kind} at {offset:08x}: {reason}")
            }
        }
    }
}
impl std::error::Error for IrxError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub address: u32,
    pub file_size: u32,
    pub memory_size: u32,
    pub flags: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModuleInfo {
    pub address: Option<u32>,
    pub name: Option<String>,
    pub version: Option<u16>,
    pub text_size: u32,
    pub data_size: u32,
    pub bss_size: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportStub {
    pub address: u32,
    pub ordinal: u16,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportLibrary {
    pub address: u32,
    pub name: [u8; 8],
    pub version: u16,
    pub flags: u16,
    /// All imports need explicit resolution by the module linker. A `jr ra`
    /// stub in these image bytes is not an implemented successful service.
    pub stubs: Vec<ImportStub>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExportLibrary {
    pub address: u32,
    pub name: [u8; 8],
    pub version: u16,
    pub flags: u16,
    pub functions: Vec<u32>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Image {
    pub base: u32,
    /// Fully relocated PT_LOAD bytes followed by zero-initialized BSS.
    pub bytes: Vec<u8>,
    pub entry: u32,
    pub gp: u32,
    pub flags: u32,
    pub segments: Vec<Segment>,
    pub module: ModuleInfo,
    pub imports: Vec<ImportLibrary>,
    pub exports: Vec<ExportLibrary>,
}

#[derive(Clone, Copy)]
struct Section {
    kind: u32,
    offset: usize,
    size: usize,
    entsize: u32,
}
struct Plan {
    offset: usize,
    file_size: u32,
    memory_size: u32,
    segment_flags: u32,
    flags: u32,
    info: [u32; 6],
    sections: Vec<Section>,
}
fn range(bytes: &[u8], at: usize, len: usize) -> Result<&[u8], IrxError> {
    let end = at
        .checked_add(len)
        .ok_or(IrxError::Invalid("file range overflow"))?;
    bytes
        .get(at..end)
        .ok_or(IrxError::Invalid("truncated file range"))
}
fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn plan(bytes: &[u8]) -> Result<Plan, IrxError> {
    range(bytes, 0, 52)?;
    if &bytes[..4] != b"\x7fELF" {
        return Err(IrxError::Invalid("missing ELF signature"));
    }
    if bytes[4..7] != [1, 1, 1] || half(bytes, 18) != 8 {
        return Err(IrxError::Unsupported(
            "requires ELF32 little-endian MIPS version1",
        ));
    }
    if !matches!(half(bytes, 16), ET_IOPRELEXEC | ET_IOPRELEXEC2) {
        return Err(IrxError::Unsupported(
            "requires ET_SCE_IOPRELEXEC or IOPRELEXEC2",
        ));
    }
    if word(bytes, 20) != 1 || half(bytes, 40) != 52 {
        return Err(IrxError::Invalid("incorrect ELF header version or size"));
    }
    let phoff = word(bytes, 28) as usize;
    if phoff < 52 || half(bytes, 42) != 32 || half(bytes, 44) != 2 {
        return Err(IrxError::Invalid(
            "IRX requires IOPMOD and PT_LOAD program headers",
        ));
    }
    let ph = range(bytes, phoff, 64)?;
    if word(ph, 0) != IOPMOD || word(ph, 32) != 1 {
        return Err(IrxError::Invalid("incorrect IOPMOD/PT_LOAD header order"));
    }
    let info_size = word(ph, 16) as usize;
    if info_size < 24 {
        return Err(IrxError::Invalid("truncated IOPMOD metadata"));
    }
    let metadata = range(bytes, word(ph, 4) as usize, info_size)?;
    let info = std::array::from_fn(|i| word(metadata, i * 4));
    let offset = word(ph, 36) as usize;
    let file_size = word(ph, 48);
    let memory_size = word(ph, 52);
    let alignment = word(ph, 60);
    if word(ph, 40) != 0 {
        return Err(IrxError::Unsupported("IRX PT_LOAD is not based at zero"));
    }
    if memory_size == 0 || file_size > memory_size || memory_size > IOP_RAM_SIZE {
        return Err(IrxError::Invalid("invalid IRX file/memory size"));
    }
    if alignment > 1 && !alignment.is_power_of_two() {
        return Err(IrxError::Invalid("PT_LOAD alignment is not a power of two"));
    }
    range(bytes, offset, file_size as usize)?;
    let declared = info[3]
        .checked_add(info[4])
        .and_then(|s| s.checked_add(info[5]));
    if declared.is_none_or(|s| s > memory_size) || info[3] > file_size {
        return Err(IrxError::Invalid("IOPMOD section sizes exceed PT_LOAD"));
    }
    if info[1] & 3 != 0 || info[1].checked_add(4).is_none_or(|e| e > info[3]) {
        return Err(IrxError::Invalid("entry is outside file-backed text"));
    }
    if word(ph, 56) & 1 == 0 {
        return Err(IrxError::Invalid("IRX text is not executable"));
    }
    if info[0] != u32::MAX
        && (info[0] & 3 != 0 || info[0].checked_add(8).is_none_or(|e| e > file_size))
    {
        return Err(IrxError::Invalid("module ID is outside file-backed memory"));
    }
    let count = usize::from(half(bytes, 48));
    let mut sections = Vec::with_capacity(count);
    if count != 0 {
        if half(bytes, 46) != 40 || word(bytes, 32) < 52 {
            return Err(IrxError::Invalid("incorrect section header layout"));
        }
        let sh = range(bytes, word(bytes, 32) as usize, count * 40)?;
        for section in sh.chunks_exact(40) {
            let kind = word(section, 4);
            let flags = word(section, 8);
            let address = word(section, 12);
            let offset = word(section, 16) as usize;
            let size = word(section, 20) as usize;
            // Some retail IRX retain empty .rela.* headers after their real
            // relocations were emitted as SHT_REL. Empty RELA consumes no
            // file bytes (its unused offset can even lie beyond EOF).
            if kind == 4 && size != 0 || matches!(kind, 6 | 11) || flags & 0x400 != 0 {
                return Err(IrxError::Unsupported(
                    "RELA, dynamic linking or TLS sections",
                ));
            }
            if kind != 8 && size != 0 {
                range(bytes, offset, size)?;
            }
            if flags & 2 != 0 && u64::from(address) + size as u64 > u64::from(memory_size) {
                return Err(IrxError::Invalid("allocated section exceeds PT_LOAD"));
            }
            let entsize = word(section, 36);
            if kind == 9 && (entsize != 8 || !size.is_multiple_of(8)) {
                return Err(IrxError::Invalid("invalid REL entry size"));
            }
            sections.push(Section {
                kind,
                offset,
                size,
                entsize,
            });
        }
    }
    Ok(Plan {
        offset,
        file_size,
        memory_size,
        segment_flags: word(ph, 56),
        flags: word(bytes, 36),
        info,
        sections,
    })
}

/// Size of the owned load image, excluding the loader's separate 48-byte
/// ModuleInfo prefix. Checks the file layout without allocating an image copy;
/// relocation/import content is checked by `load` after a base is selected.
pub fn image_size(bytes: &[u8]) -> Result<u32, IrxError> {
    Ok(plan(bytes)?.memory_size)
}

fn relocation_at(image: &[u8], offset: u32, kind: u8) -> Result<usize, IrxError> {
    if offset & 3 != 0 || u64::from(offset) + 4 > image.len() as u64 {
        return Err(IrxError::Relocation {
            kind,
            offset,
            reason: "target is unaligned or outside image",
        });
    }
    Ok(offset as usize)
}

fn relocate(image: &mut [u8], base: u32, rels: &[u8]) -> Result<(), IrxError> {
    let mut i = 0;
    while i < rels.len() / 8 {
        let offset = word(rels, i * 8);
        let kind = word(rels, i * 8 + 4) as u8;
        if kind == 0 {
            i += 1;
            continue;
        }
        let at = relocation_at(image, offset, kind)?;
        let original = word(image, at);
        let value = match kind {
            1 => {
                (original & 0xffff_0000)
                    | (base.wrapping_add(original as i16 as i32 as u32) & 0xffff)
            }
            2 => original.wrapping_add(base),
            4 => {
                let target = (offset & 0xf000_0000) | ((original & 0x03ff_ffff) << 2);
                (original & 0xfc00_0000) | ((target.wrapping_add(base) >> 2) & 0x03ff_ffff)
            }
            5 => {
                // IRX pairs a HI16 with its following LO16 relocation. It is
                // base-relative: the ELF symbol index is deliberately unused.
                if i + 1 == rels.len() / 8 || word(rels, i * 8 + 12) as u8 != 6 {
                    return Err(IrxError::Relocation {
                        kind,
                        offset,
                        reason: "HI16 has no following LO16",
                    });
                }
                let lo = relocation_at(image, word(rels, i * 8 + 8), 6)?;
                let addend = (original << 16).wrapping_add(word(image, lo) as i16 as i32 as u32);
                let full = base.wrapping_add(addend);
                (original & 0xffff_0000) | ((full.wrapping_add(0x8000) >> 16) & 0xffff)
            }
            6 => (original & 0xffff_0000) | (original.wrapping_add(base) & 0xffff),
            250 => {
                if i + 1 == rels.len() / 8 || word(rels, i * 8 + 12) as u8 != 251 {
                    return Err(IrxError::Relocation {
                        kind,
                        offset,
                        reason: "MHI16 has no ADDEND record",
                    });
                }
                let addend = word(rels, i * 8 + 8);
                let high = base.wrapping_add(addend).wrapping_add(0x8000) >> 16;
                let mut current = offset;
                let mut seen = HashSet::new();
                loop {
                    if !seen.insert(current) {
                        return Err(IrxError::Relocation {
                            kind,
                            offset: current,
                            reason: "MHI16 chain cycle",
                        });
                    }
                    let target = relocation_at(image, current, kind)?;
                    let instruction = word(image, target);
                    // srxfixup stores (next_byte_offset-current_byte_offset)/4
                    // in each HI16 immediate; the displacement is signed.
                    let delta = i64::from(instruction as i16) * 4;
                    put(image, target, (instruction & 0xffff_0000) | (high & 0xffff));
                    if delta == 0 {
                        break;
                    }
                    current = u32::try_from(i64::from(current) + delta).map_err(|_| {
                        IrxError::Relocation {
                            kind,
                            offset: current,
                            reason: "MHI16 chain offset overflow",
                        }
                    })?;
                }
                i += 2;
                continue;
            }
            _ => {
                return Err(IrxError::Relocation {
                    kind,
                    offset,
                    reason: "unsupported relocation type",
                });
            }
        };
        put(image, at, value);
        i += 1;
    }
    Ok(())
}

fn libraries(
    image: &[u8],
    base: u32,
    text_size: u32,
) -> Result<(Vec<ImportLibrary>, Vec<ExportLibrary>), IrxError> {
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let text = &image[..text_size as usize];
    let mut at = 0;
    while at + 4 <= text.len() {
        let magic = word(text, at);
        if magic != IMPORT_MAGIC && magic != EXPORT_MAGIC {
            at += 4;
            continue;
        }
        range(text, at, 20)?;
        let name = text[at + 12..at + 20].try_into().unwrap();
        let version = half(text, at + 8);
        let flags = half(text, at + 10);
        let address = base + at as u32;
        let mut cursor = at + 20;
        if magic == IMPORT_MAGIC {
            let mut stubs = Vec::new();
            loop {
                range(text, cursor, 8)?;
                let jump = word(text, cursor);
                let ordinal = word(text, cursor + 4);
                if jump == 0 && ordinal == 0 {
                    break;
                }
                if (jump != 0x03e0_0008 && jump >> 26 != 2) || ordinal >> 26 != 9 {
                    return Err(IrxError::Invalid(
                        "malformed import stub or missing terminator",
                    ));
                }
                stubs.push(ImportStub {
                    address: base + cursor as u32,
                    ordinal: ordinal as u16,
                });
                cursor += 8;
            }
            if stubs.is_empty() {
                return Err(IrxError::Invalid("empty import table"));
            }
            imports.push(ImportLibrary {
                address,
                name,
                version,
                flags,
                stubs,
            });
            at = cursor + 8;
        } else {
            let mut functions = Vec::new();
            loop {
                range(text, cursor, 4)?;
                let function = word(text, cursor);
                if function == 0 {
                    break;
                }
                if function & 3 != 0 || function < base || function - base >= text_size {
                    return Err(IrxError::Invalid("export function is outside module text"));
                }
                functions.push(function);
                cursor += 4;
            }
            exports.push(ExportLibrary {
                address,
                name,
                version,
                flags,
                functions,
            });
            at = cursor + 4;
        }
    }
    Ok((imports, exports))
}

/// Build a complete relocated module at the supplied physical IOP text base.
/// The input is immutable and the only output is an owned image. Any failure,
/// including a late relocation/import error, publishes no partial image.
pub fn load(bytes: &[u8], base: u32) -> Result<Image, IrxError> {
    let plan = plan(bytes)?;
    // The IOP loader copies at AllocSysMemory()+0x30. p_align describes the
    // linked segment; it does not require its chosen runtime base to match it.
    if base & 15 != 0 {
        return Err(IrxError::Invalid("unaligned IOP image base"));
    }
    if u64::from(base) + u64::from(plan.memory_size) > u64::from(IOP_RAM_SIZE) {
        return Err(IrxError::Invalid("image exceeds physical IOP RAM"));
    }
    let entry = base
        .checked_add(plan.info[1])
        .ok_or(IrxError::Invalid("entry overflow"))?;
    let gp = base
        .checked_add(plan.info[2])
        .ok_or(IrxError::Invalid("global pointer overflow"))?;
    let mut image = vec![0; plan.memory_size as usize];
    image[..plan.file_size as usize].copy_from_slice(range(
        bytes,
        plan.offset,
        plan.file_size as usize,
    )?);
    for section in &plan.sections {
        if section.kind == 9 {
            debug_assert_eq!(section.entsize, 8);
            relocate(
                &mut image,
                base,
                range(bytes, section.offset, section.size)?,
            )?;
        }
    }
    let module_id = if plan.info[0] == u32::MAX {
        None
    } else {
        Some(base + plan.info[0])
    };
    let (name, version) = if let Some(id) = module_id {
        let at = (id - base) as usize;
        let pointer = word(&image, at);
        let name_offset = pointer
            .checked_sub(base)
            .ok_or(IrxError::Invalid("module name points outside image"))?
            as usize;
        if name_offset >= plan.file_size as usize {
            return Err(IrxError::Invalid("module name is not file-backed"));
        }
        let tail = &image[name_offset..plan.file_size as usize];
        let end = tail
            .iter()
            .position(|&b| b == 0)
            .ok_or(IrxError::Invalid("unterminated module name"))?;
        let name = std::str::from_utf8(&tail[..end])
            .map_err(|_| IrxError::Unsupported("non-UTF8 module name"))?;
        (Some(name.to_owned()), Some(half(&image, at + 4)))
    } else {
        (None, None)
    };
    let (imports, exports) = libraries(&image, base, plan.info[3])?;
    Ok(Image {
        base,
        bytes: image,
        entry,
        gp,
        flags: plan.flags,
        segments: vec![Segment {
            address: base,
            file_size: plan.file_size,
            memory_size: plan.memory_size,
            flags: plan.segment_flags,
        }],
        module: ModuleInfo {
            address: module_id,
            name,
            version,
            text_size: plan.info[3],
            data_size: plan.info[4],
            bss_size: plan.info[5],
        },
        imports,
        exports,
    })
}
