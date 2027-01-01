//! PSP executable and module loading, authenticated envelopes, relocations
//! and import/export metadata. Firmware services are supplied by the kernel.
//!
//! Layout references:
//! <https://refspecs.linuxfoundation.org/elf/gabi4+/ch5.pheader.html>
//! <https://github.com/pspdev/pspsdk/blob/master/tools/unpack-pbp.c>
//! <https://github.com/hrydgard/ppsspp/blob/master/Core/ELF/ElfReader.cpp>
//! <https://github.com/pspdev/pspsdk/blob/master/src/user/pspmoduleinfo.h>
//! <https://github.com/pspdev/pspsdk/blob/master/src/base/pspimport.s>

use crate::memory::{Memory, MemoryError};
use std::collections::{BTreeMap, BTreeSet};

#[path = "crypto.rs"]
mod crypto;
#[path = "prx.rs"]
mod prx;

const USER_START: u32 = 0x0880_0000;
const USER_END: u32 = 0x0a00_0000;
const ELF_HEADER: usize = 52;
const PROGRAM_HEADER: usize = 32;
const SECTION_HEADER: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Executable {
    /// u32::MAX denotes an exported library without an initialization entry.
    pub entry: u32,
    pub loaded_segments: usize,
    pub gp: Option<u32>,
    pub module_name: Option<String>,
    pub exports: Vec<Export>,
    pub image_info: ModuleImageInfo,
    /// Occupied guest memory, including each segment's zero-filled BSS.
    pub segments: Vec<LoadedSegment>,
    /// Firmware imports that the host must resolve before executing a stub.
    pub imports: Vec<Import>,
}

impl Executable {
    pub fn has_entry(&self) -> bool {
        self.entry != u32::MAX
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModuleImageInfo {
    pub attributes: u16,
    pub version: [u8; 2],
    pub text_address: u32,
    /// Initialized bytes in executable PT_LOAD segments.
    pub text_size: u32,
    /// Initialized bytes in the other PT_LOAD segments.
    pub data_size: u32,
    pub bss_size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LoadedSegment {
    pub address: u32,
    pub size: u32,
    pub flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Import {
    pub library: String,
    pub nid: u32,
    pub stub: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Export {
    /// None identifies the module's syslib exports, including module_start.
    pub library: Option<String>,
    pub nid: u32,
    pub address: u32,
    pub is_variable: bool,
}

/// A decoded ELF image that can be probed and relocated more than once
/// without repeating KIRK authentication/decryption or gzip decompression.
#[derive(Clone, Debug)]
pub struct PreparedExecutable {
    bytes: Vec<u8>,
    relocatable: bool,
    alignment: u32,
}

impl PreparedExecutable {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn is_relocatable(&self) -> bool {
        self.relocatable
    }
    pub fn alignment(&self) -> u32 {
        self.alignment
    }
}

/// Decode a PBP/PSP envelope once. Segment and module validation is completed
/// by `load_at`, allowing a host to validate in scratch memory before reserving
/// a location in the live machine.
pub fn prepare(bytes: &[u8]) -> Result<PreparedExecutable, LoadError> {
    let bytes = executable_bytes(bytes)?;
    let bytes = if bytes.starts_with(b"~PSP") {
        crypto::decode(bytes)?
    } else {
        bytes.to_vec()
    };
    if bytes.len() < ELF_HEADER || &bytes[..7] != b"\x7fELF\x01\x01\x01" || half(&bytes, 18) != 8 {
        return Err(LoadError::Invalid("invalid prepared ELF32/MIPS image"));
    }
    let relocatable = match half(&bytes, 16) {
        2 => false,
        0xffa0 => true,
        _ => return Err(LoadError::Unsupported("prepared ELF executable type")),
    };
    let offset = word(&bytes, 28) as usize;
    let count = half(&bytes, 44) as usize;
    if half(&bytes, 42) != 32 || count == 0 || count == 0xffff || offset < ELF_HEADER {
        return Err(LoadError::Invalid("invalid prepared ELF program headers"));
    }
    range(&bytes, offset, count * 32)?;
    let mut alignment = 4;
    for index in 0..count {
        let header = offset + index * 32;
        if word(&bytes, header) == 1 {
            let value = word(&bytes, header + 28);
            if value > 1 && !value.is_power_of_two() {
                return Err(LoadError::Invalid("invalid prepared ELF segment alignment"));
            }
            alignment = alignment.max(value);
        }
    }
    Ok(PreparedExecutable {
        bytes,
        relocatable,
        alignment,
    })
}

#[derive(Default)]
struct ModuleMetadata {
    gp: Option<u32>,
    module_name: Option<String>,
    exports: Vec<Export>,
    imports: Vec<Import>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    Invalid(&'static str),
    Unsupported(&'static str),
    Memory(MemoryError),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid PSP executable: {reason}"),
            Self::Unsupported(reason) => write!(f, "unsupported PSP executable: {reason}"),
            Self::Memory(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory(error) => Some(error),
            _ => None,
        }
    }
}

impl From<MemoryError> for LoadError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

#[derive(Clone, Copy)]
struct Segment {
    address: u32,
    offset: usize,
    file_size: usize,
    memory_size: usize,
    flags: u32,
}

/// Load ELF32/MIPS or PRX, optionally inside an authenticated PSP/PBP envelope.
///
/// Every segment and header is validated before memory is changed. Only the
/// PSP-1000's canonical user RAM is accepted. Hosts use `has_entry()` to
/// distinguish an executable from a library with no initialization routine.
pub fn load(memory: &mut Memory, bytes: &[u8]) -> Result<Executable, LoadError> {
    load_at(memory, bytes, USER_START + 0x4000)
}

/// Load a relocatable PRX at `base`; fixed-address ET_EXEC files keep their
/// linked addresses. The host reserves the returned occupied segment ranges.
pub fn load_at(memory: &mut Memory, bytes: &[u8], base: u32) -> Result<Executable, LoadError> {
    let bytes = executable_bytes(bytes)?;
    if bytes.starts_with(b"~PSP") {
        let decoded = crypto::decode(bytes)?;
        return load_at(memory, &decoded, base);
    }
    if bytes.len() >= ELF_HEADER && bytes.starts_with(b"\x7fELF") && half(bytes, 16) == 0xffa0 {
        let relocated = prx::relocate(bytes, base)?;
        return load_static(memory, &relocated, true);
    }
    load_static(memory, bytes, false)
}

fn load_static(
    memory: &mut Memory,
    bytes: &[u8],
    prx_library: bool,
) -> Result<Executable, LoadError> {
    if bytes.starts_with(b"~PSP") || bytes.starts_with(b"~SCE") {
        return Err(LoadError::Unsupported("encrypted or compressed module"));
    }
    if bytes.len() < ELF_HEADER || &bytes[..4] != b"\x7fELF" {
        return Err(LoadError::Invalid("missing or truncated ELF header"));
    }
    if bytes[4] != 1 || bytes[5] != 1 {
        return Err(LoadError::Unsupported(
            "expected ELF32 little-endian encoding",
        ));
    }
    if bytes[6] != 1 || word(bytes, 20) != 1 {
        return Err(LoadError::Invalid("unsupported ELF version"));
    }
    if half(bytes, 16) != 2 {
        return Err(LoadError::Unsupported(
            "only fixed-address ET_EXEC is supported; PRX needs relocation",
        ));
    }
    if half(bytes, 18) != 8 {
        return Err(LoadError::Unsupported("ELF machine is not MIPS"));
    }
    if half(bytes, 40) as usize != ELF_HEADER {
        return Err(LoadError::Invalid("incorrect ELF header size"));
    }
    let declared_entry = word(bytes, 24);
    let library_candidate = prx_library && matches!(declared_entry, 0 | u32::MAX);
    if !library_candidate && declared_entry & 3 != 0 {
        return Err(LoadError::Invalid("entry point is not instruction-aligned"));
    }
    let program_offset = word(bytes, 28) as usize;
    let program_count = half(bytes, 44) as usize;
    if program_count == 0 || program_count == 0xffff {
        return Err(LoadError::Unsupported(
            "missing or extended program header count",
        ));
    }
    if half(bytes, 42) as usize != PROGRAM_HEADER || program_offset < ELF_HEADER {
        return Err(LoadError::Invalid("incorrect program header layout"));
    }
    range(bytes, program_offset, program_count * PROGRAM_HEADER)?;
    check_sections(bytes)?;

    let mut segments = Vec::<Segment>::new();
    for index in 0..program_count {
        let base = program_offset + index * PROGRAM_HEADER;
        let kind = word(bytes, base);
        if kind == 0 {
            continue; // PT_NULL's remaining fields have no meaning.
        }
        // Metadata has no execution semantics. Everything else must be
        // implemented explicitly instead of silently skipping a dependency.
        if !matches!(kind, 1 | 4 | 6 | 0x7000_0000 | 0x6474_e551) {
            return Err(LoadError::Unsupported(
                "dynamic linking, TLS or unknown program segment",
            ));
        }
        let offset = word(bytes, base + 4) as usize;
        let file_size = word(bytes, base + 16) as usize;
        range(bytes, offset, file_size)?;
        if kind != 1 {
            continue;
        }
        let address = word(bytes, base + 8);
        let memory_size = word(bytes, base + 20) as usize;
        let flags = word(bytes, base + 24);
        let align = word(bytes, base + 28);
        if file_size > memory_size {
            return Err(LoadError::Invalid("segment file size exceeds memory size"));
        }
        // PSP executables are copied from p_offset to p_vaddr, not mapped as
        // host file pages. Real fixed-address BOOT.BIN files (e.g. Patapon)
        // use offset 0x54, address 0x08804000 and alignment 0x10. These are
        // deliberately incongruent; PPSSPP's ElfReader::LoadInto also copies
        // PT_LOAD without requiring the generic ELF paging congruence rule.
        if align > 1 && !align.is_power_of_two() {
            return Err(LoadError::Invalid("invalid segment alignment"));
        }
        if flags & !7 != 0 {
            return Err(LoadError::Unsupported(
                "processor-specific segment permissions",
            ));
        }
        let end = u64::from(address) + memory_size as u64;
        if address < USER_START || end > u64::from(USER_END) {
            return Err(LoadError::Invalid("segment is outside PSP user RAM"));
        }
        if memory_size == 0 {
            continue;
        }
        memory.check_range(address, memory_size)?;
        if segments.iter().any(|previous| {
            u64::from(address) < u64::from(previous.address) + previous.memory_size as u64
                && u64::from(previous.address) < end
        }) {
            return Err(LoadError::Invalid("loadable segments overlap"));
        }
        segments.push(Segment {
            address,
            offset,
            file_size,
            memory_size,
            flags,
        });
    }
    let metadata = module_metadata(bytes, &segments)?;
    let entry = if library_candidate {
        if let Some(start) = metadata.exports.iter().find(|symbol| {
            symbol.library.is_none() && !symbol.is_variable && symbol.nid == 0xd632_acdb
        }) {
            start.address
        } else if metadata.module_name.is_some() && !metadata.exports.is_empty() {
            u32::MAX
        } else {
            return Err(LoadError::Invalid(
                "PRX without an entry requires module metadata and exported symbols",
            ));
        }
    } else {
        declared_entry
    };
    if entry != u32::MAX
        && !segments.iter().any(|segment| {
            segment.flags & 1 != 0
                && entry >= segment.address
                && u64::from(entry) + 4 <= u64::from(segment.address) + segment.file_size as u64
        })
    {
        return Err(LoadError::Invalid(
            "entry point is not in file-backed executable code",
        ));
    }

    let mut image_info = ModuleImageInfo {
        text_address: segments
            .iter()
            .filter(|segment| segment.flags & 1 != 0)
            .map(|segment| segment.address)
            .min()
            .unwrap_or_else(|| segments.first().map_or(0, |segment| segment.address)),
        ..ModuleImageInfo::default()
    };
    if let Some(info) = module_info(bytes, &segments)? {
        image_info.attributes = half(info, 0);
        image_info.version = [info[2], info[3]];
    }
    for segment in &segments {
        if segment.flags & 1 != 0 {
            image_info.text_size += segment.file_size as u32;
        } else {
            image_info.data_size += segment.file_size as u32;
        }
        image_info.bss_size += (segment.memory_size - segment.file_size) as u32;
    }
    // Range and import checks above make these writes infallible for this
    // Memory model. A malformed import must not leave a partly loaded ELF.
    for segment in &segments {
        memory.load(
            segment.address,
            &bytes[segment.offset..segment.offset + segment.file_size],
        )?;
        let zero_size = segment.memory_size - segment.file_size;
        if zero_size != 0 {
            memory.fill(segment.address + segment.file_size as u32, zero_size, 0)?;
        }
    }
    Ok(Executable {
        entry,
        loaded_segments: segments.len(),
        gp: metadata.gp,
        module_name: metadata.module_name,
        exports: metadata.exports,
        image_info,
        segments: segments
            .iter()
            .map(|segment| LoadedSegment {
                address: segment.address,
                size: segment.memory_size as u32,
                flags: segment.flags,
            })
            .collect(),
        imports: metadata.imports,
    })
}

fn module_info<'a>(bytes: &'a [u8], segments: &[Segment]) -> Result<Option<&'a [u8]>, LoadError> {
    let section_offset = word(bytes, 32) as usize;
    let section_count = half(bytes, 48) as usize;
    let strings = half(bytes, 50) as usize;
    if strings == 0 {
        return program_module_info(bytes, segments);
    }
    // check_sections has already validated the complete section table.
    let string_header = section_offset + strings * SECTION_HEADER;
    if word(bytes, string_header + 4) != 3 {
        return Err(LoadError::Invalid("section names are not a string table"));
    }
    let string_offset = word(bytes, string_header + 16) as usize;
    let string_size = word(bytes, string_header + 20) as usize;
    let names = &bytes[string_offset..string_offset + string_size];
    let mut module = None;
    for index in 0..section_count {
        let base = section_offset + index * SECTION_HEADER;
        let name_offset = word(bytes, base) as usize;
        let name = c_string(names.get(name_offset..).ok_or(LoadError::Invalid(
            "section name is outside its string table",
        ))?)?;
        if name == b".rodata.sceModuleInfo" {
            if module.is_some() {
                return Err(LoadError::Invalid("duplicate PSP module metadata"));
            }
            if word(bytes, base + 4) != 1 || word(bytes, base + 20) < 52 {
                return Err(LoadError::Invalid("truncated PSP module metadata"));
            }
            let address = word(bytes, base + 12);
            let data = virtual_bytes(bytes, segments, address, 52)?;
            let offset = word(bytes, base + 16) as usize;
            if data.as_ptr() != bytes[offset..].as_ptr() {
                return Err(LoadError::Invalid(
                    "module section disagrees with its load segment",
                ));
            }
            module = Some(data);
        }
    }
    match module {
        Some(module) => Ok(Some(module)),
        None => program_module_info(bytes, segments),
    }
}

fn program_module_info<'a>(
    bytes: &'a [u8],
    segments: &[Segment],
) -> Result<Option<&'a [u8]>, LoadError> {
    // PSP's first program header keeps a file offset to sceModuleInfo in
    // p_paddr, even when the linker stripped all ELF section names.
    let header = word(bytes, 28) as usize;
    let offset = (word(bytes, header + 12) & 0x7fff_ffff) as usize;
    if offset == 0 {
        return Ok(None);
    }
    for segment in segments {
        if offset >= segment.offset && offset - segment.offset < segment.file_size {
            let within = offset - segment.offset;
            if within + 52 > segment.file_size {
                return Err(LoadError::Invalid(
                    "truncated program-header module metadata",
                ));
            }
            return Ok(Some(&bytes[offset..offset + 52]));
        }
    }
    // Generic fixed-address ELFs may instead use p_paddr as a physical
    // address. It supplies no PSP metadata unless it points into the file.
    Ok(None)
}

fn module_metadata(bytes: &[u8], segments: &[Segment]) -> Result<ModuleMetadata, LoadError> {
    let Some(module) = module_info(bytes, segments)? else {
        return Ok(ModuleMetadata::default());
    };
    let name = c_string(&module[4..32])?;
    let mut metadata = ModuleMetadata {
        gp: Some(word(module, 32)),
        module_name: Some(
            std::str::from_utf8(name)
                .map_err(|_| LoadError::Invalid("invalid PSP module name encoding"))?
                .to_owned(),
        ),
        exports: module_exports(bytes, segments, module)?,
        imports: Vec::new(),
    };
    let start = word(module, 44);
    let end = word(module, 48);
    if start == end {
        return Ok(metadata);
    }
    let size = end
        .checked_sub(start)
        .ok_or(LoadError::Invalid("reversed import range"))?;
    if start & 3 != 0 || size % 4 != 0 {
        return Err(LoadError::Invalid(
            "misaligned or truncated import descriptor table",
        ));
    }
    let descriptors = virtual_bytes(bytes, segments, start, size as usize)?;
    let mut result = Vec::new();
    let mut stubs = BTreeSet::new();
    let mut functions = BTreeSet::new();
    // Legacy PSP descriptors are five words. Longer layouts and variable
    // imports need their own interpretation, rather than skipping fields.
    for descriptor in descriptors.chunks(20) {
        if descriptor.len() < 20 {
            return Err(LoadError::Invalid("truncated import descriptor"));
        }
        if descriptor[8] != 5 || descriptor[9] != 0 {
            return Err(LoadError::Unsupported(
                "extended or variable import descriptor",
            ));
        }
        let name_address = word(descriptor, 0);
        let name_tail = virtual_tail(bytes, segments, name_address)?;
        let name = c_string(&name_tail[..name_tail.len().min(256)])?;
        if name.is_empty() || !name.is_ascii() {
            return Err(LoadError::Invalid("invalid import library name"));
        }
        let library = std::str::from_utf8(name).unwrap().to_owned();
        let count = half(descriptor, 10) as usize;
        let nid_address = word(descriptor, 12);
        let stub_address = word(descriptor, 16);
        if count == 0 {
            continue;
        }
        if (nid_address | stub_address) & 3 != 0 {
            return Err(LoadError::Invalid("unaligned import NID or stub table"));
        }
        let nids = virtual_bytes(bytes, segments, nid_address, count * 4)?;
        virtual_bytes(bytes, segments, stub_address, count * 8)?;
        if !segments.iter().any(|segment| {
            segment.flags & 1 != 0
                && stub_address >= segment.address
                && u64::from(stub_address) + (count * 8) as u64
                    <= u64::from(segment.address) + segment.file_size as u64
        }) {
            return Err(LoadError::Invalid(
                "import stub table is not executable code",
            ));
        }
        for index in 0..count {
            let nid = word(nids, index * 4);
            let stub = stub_address + index as u32 * 8;
            if !stubs.insert(stub)
                || !stubs.insert(stub + 4)
                || !functions.insert((library.clone(), nid))
            {
                return Err(LoadError::Invalid(
                    "duplicate import stub or library/NID pair",
                ));
            }
            result.push(Import {
                library: library.clone(),
                nid,
                stub,
            });
        }
    }
    metadata.imports = result;
    Ok(metadata)
}

fn module_exports(
    bytes: &[u8],
    segments: &[Segment],
    module: &[u8],
) -> Result<Vec<Export>, LoadError> {
    let start = word(module, 36);
    let end = word(module, 40);
    if start == end {
        return Ok(Vec::new());
    }
    let length = end
        .checked_sub(start)
        .ok_or(LoadError::Invalid("reversed PSP export range"))? as usize;
    if start & 3 != 0 || !length.is_multiple_of(4) {
        return Err(LoadError::Invalid("misaligned PSP export descriptor table"));
    }
    let table = virtual_bytes(bytes, segments, start, length)?;
    let mut known = BTreeMap::new();
    let mut exports = Vec::new();
    let mut offset = 0;
    while offset < table.len() {
        if table.len() - offset < 16 {
            return Err(LoadError::Invalid("truncated PSP export descriptor"));
        }
        let size = table[offset + 8] as usize * 4;
        if !matches!(size, 16 | 20) {
            return Err(LoadError::Unsupported("extended PSP export descriptor"));
        }
        let descriptor = table
            .get(offset..offset + size)
            .ok_or(LoadError::Invalid("truncated PSP export descriptor"))?;
        offset += size;
        // The five-word SDK descriptor extends the variable count to u16;
        // its final two bytes are linkage metadata, not extra address tables.
        // Linear NID lookup does not use those hints. Bound the complete record
        // before reading its optional count (PPSSPP PspLibEntEntry/vcountNew).
        let library = match word(descriptor, 0) {
            0 => None,
            address => {
                let tail = virtual_tail(bytes, segments, address)?;
                let name = c_string(&tail[..tail.len().min(256)])?;
                if name.is_empty() || !name.is_ascii() {
                    return Err(LoadError::Invalid("invalid PSP export library name"));
                }
                Some(std::str::from_utf8(name).unwrap().to_owned())
            }
        };
        let functions = half(descriptor, 10) as usize;
        let variables = if size == 20 {
            (descriptor[9] as usize).max(half(descriptor, 16) as usize)
        } else {
            descriptor[9] as usize
        };
        let count = functions + variables;
        if count == 0 {
            continue;
        }
        let address = word(descriptor, 12);
        if address & 3 != 0 {
            return Err(LoadError::Invalid("unaligned PSP export symbol table"));
        }
        let symbols = virtual_bytes(bytes, segments, address, count * 8)?;
        for index in 0..count {
            let nid = word(symbols, index * 4);
            let address = word(symbols, (count + index) * 4);
            let is_variable = index >= functions;
            let valid = segments.iter().any(|segment| {
                address >= segment.address
                    && if is_variable {
                        u64::from(address) < u64::from(segment.address) + segment.memory_size as u64
                    } else {
                        address & 3 == 0
                            && segment.flags & 1 != 0
                            && u64::from(address) + 4
                                <= u64::from(segment.address) + segment.file_size as u64
                    }
            });
            if !valid {
                return Err(LoadError::Invalid(
                    "PSP export target is outside its loaded segment",
                ));
            }
            if let Some(previous) = known.insert((library.clone(), nid), (address, is_variable)) {
                if previous != (address, is_variable) {
                    return Err(LoadError::Invalid("conflicting PSP export symbol"));
                }
                continue; // FFT contains a second identical syslib descriptor.
            }
            exports.push(Export {
                library: library.clone(),
                nid,
                address,
                is_variable,
            });
        }
    }
    Ok(exports)
}

fn c_string(bytes: &[u8]) -> Result<&[u8], LoadError> {
    let length = bytes
        .iter()
        .position(|&byte| byte == 0)
        .ok_or(LoadError::Invalid(
            "unterminated or overlong metadata string",
        ))?;
    Ok(&bytes[..length])
}

fn virtual_tail<'a>(
    bytes: &'a [u8],
    segments: &[Segment],
    address: u32,
) -> Result<&'a [u8], LoadError> {
    for segment in segments {
        if address >= segment.address {
            let offset = (address - segment.address) as usize;
            if offset < segment.file_size {
                return Ok(&bytes[segment.offset + offset..segment.offset + segment.file_size]);
            }
        }
    }
    Err(LoadError::Invalid(
        "import metadata is outside file-backed load segments",
    ))
}

fn virtual_bytes<'a>(
    bytes: &'a [u8],
    segments: &[Segment],
    address: u32,
    length: usize,
) -> Result<&'a [u8], LoadError> {
    virtual_tail(bytes, segments, address)?
        .get(..length)
        .ok_or(LoadError::Invalid(
            "import metadata crosses its file-backed load segment",
        ))
}

fn executable_bytes(bytes: &[u8]) -> Result<&[u8], LoadError> {
    let bytes = pbp_bytes(bytes)?;
    if !bytes.starts_with(b"~SCE") {
        return Ok(bytes);
    }
    // Official libraries (e.g. Patapon's LIBCCC.PRX) can put a variable-sized
    // SDK information header before the authenticated ~PSP envelope. Its second
    // word gives the complete header size; it is not encrypted executable data.
    // https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelModule.cpp
    // __KernelLoadELFFromPtr's SCE_MAGIC handling.
    if bytes.len() < 8 {
        return Err(LoadError::Invalid("truncated ~SCE header"));
    }
    let size = word(bytes, 4) as usize;
    if size < 8 || size >= bytes.len() {
        return Err(LoadError::Invalid("invalid ~SCE header size"));
    }
    Ok(&bytes[size..])
}

fn pbp_bytes(bytes: &[u8]) -> Result<&[u8], LoadError> {
    if !bytes.starts_with(b"\0PBP") {
        return Ok(bytes);
    }
    if bytes.len() < 40 {
        return Err(LoadError::Invalid("truncated PBP header"));
    }
    if word(bytes, 4) != 0x0001_0000 {
        return Err(LoadError::Unsupported("PBP version"));
    }
    let mut previous = 40;
    for index in 0..8 {
        let offset = word(bytes, 8 + index * 4) as usize;
        if offset < previous || offset > bytes.len() {
            return Err(LoadError::Invalid(
                "PBP section offsets are not ordered and in bounds",
            ));
        }
        previous = offset;
    }
    let start = word(bytes, 32) as usize; // DATA.PSP, the seventh section.
    let end = word(bytes, 36) as usize; // DATA.PSAR starts after it.
    if start == end {
        return Err(LoadError::Invalid("PBP has no DATA.PSP executable"));
    }
    Ok(&bytes[start..end])
}

fn check_sections(bytes: &[u8]) -> Result<(), LoadError> {
    let offset = word(bytes, 32) as usize;
    let count = half(bytes, 48) as usize;
    let strings = half(bytes, 50) as usize;
    if offset == 0 && count == 0 && strings == 0 {
        return Ok(()); // Stripped ELFs need no section table to run.
    }
    if count == 0 || strings == 0xffff {
        return Err(LoadError::Unsupported("extended section header numbering"));
    }
    if offset < ELF_HEADER || half(bytes, 46) as usize != SECTION_HEADER || strings >= count {
        return Err(LoadError::Invalid("incorrect section header layout"));
    }
    range(bytes, offset, count * SECTION_HEADER)?;
    for index in 0..count {
        let base = offset + index * SECTION_HEADER;
        let kind = word(bytes, base + 4);
        // Fixed-address retail BOOT.BINs can retain empty .rel.* section
        // headers after the linker has applied their relocations. They do
        // not request relocation; nonempty relocation tables still do.
        let size = word(bytes, base + 20) as usize;
        if kind == 6 || (size != 0 && matches!(kind, 4 | 9 | 0x7000_00a0 | 0x7000_00a1)) {
            return Err(LoadError::Unsupported("relocation or dynamic section"));
        }
        if word(bytes, base + 8) & 0x400 != 0 {
            return Err(LoadError::Unsupported("thread-local storage section"));
        }
        if kind != 0 && kind != 8 {
            range(bytes, word(bytes, base + 16) as usize, size)?;
        }
    }
    Ok(())
}

fn range(bytes: &[u8], offset: usize, size: usize) -> Result<(), LoadError> {
    if offset.checked_add(size).is_none_or(|end| end > bytes.len()) {
        return Err(LoadError::Invalid("file range is truncated or overflows"));
    }
    Ok(())
}

// Callers have checked the entire header/table before reading any fields.
fn half(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
