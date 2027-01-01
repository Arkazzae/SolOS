//! Pure, transactional IRX import linking. No RAM writes or module execution.
//! ABI facts, independently implemented from PS2SDK loadcore:
//! https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadcore/src/loadcore.c
//! https://github.com/ps2dev/ps2sdk/blob/master/iop/kernel/include/irx.h
//!
//! Automatic linking compares all eight name bytes and requires equal major
//! versions. Import minor versions are NOT minimum export versions; loadcore
//! uses minor versions when replacing registered providers. Its missing-ordinal
//! `jr ra` fallback is deliberately rejected here: unresolved code is never
//! returned as a successfully linked image. Native targets must be explicit,
//! implemented dispatcher entries supplied by the caller, not success stubs.
use crate::irx::{ExportLibrary, IOP_RAM_SIZE, Image};
use std::{collections::BTreeMap, fmt};

const IMPORT: u32 = 0x41e0_0000;
const EXPORT: u32 = 0x41c0_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkError {
    Invalid(&'static str),
    UnlinkedProvider {
        base: u32,
    },
    ImportMode {
        address: u32,
        flags: u16,
    },
    MissingLibrary {
        name: [u8; 8],
        version: u16,
    },
    ProviderMismatch {
        name: [u8; 8],
        version: u16,
    },
    AmbiguousLibrary {
        name: [u8; 8],
        version: u16,
    },
    MissingOrdinal {
        name: [u8; 8],
        version: u16,
        ordinal: u16,
    },
    UnreachableTarget {
        stub: u32,
        target: u32,
    },
}
/// A library name as its eight bytes spell it, without the padding NULs.
fn library_name(name: &[u8; 8]) -> String {
    let end = name.iter().position(|&b| b == 0).unwrap_or(8);
    name[..end].escape_ascii().to_string()
}
impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid IRX link input: {reason}"),
            Self::UnlinkedProvider { base } => {
                write!(f, "IRX provider {base:08x} has unverified imports")
            }
            Self::ImportMode { address, flags } => write!(
                f,
                "IRX import {address:08x} has unsupported link mode {flags:04x}"
            ),
            Self::MissingLibrary { name, version } => {
                let name = library_name(name);
                write!(f, "unresolved IOP library {name} v{version:04x}")
            }
            Self::ProviderMismatch { name, version } => write!(
                f,
                "IOP resolver returned an incompatible provider for {} v{version:04x}",
                library_name(name)
            ),
            Self::AmbiguousLibrary { name, version } => {
                let name = library_name(name);
                write!(f, "multiple IOP providers for {name} v{version:04x}")
            }
            Self::MissingOrdinal {
                name,
                version,
                ordinal,
            } => write!(
                f,
                "unresolved IOP library {} v{version:04x} ordinal {ordinal}",
                library_name(name)
            ),
            Self::UnreachableTarget { stub, target } => {
                write!(f, "IOP J at {stub:08x} cannot reach {target:08x}")
            }
        }
    }
}
impl std::error::Error for LinkError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TargetKind {
    Guest {
        module_base: u32,
        library_address: u32,
    },
    /// Caller-owned identity of a real native implementation. The linker
    /// creates no trampoline and does not implement this token's semantics.
    Native { token: u32 },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    pub address: u32,
    pub kind: TargetKind,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeExport {
    pub ordinal: u16,
    pub address: u32,
    pub token: u32,
}

/// Immutable, verified provider description. Construct guest providers from
/// an import-free image or a successfully linked image. Native providers are
/// explicit whitelists: omitted ordinals cannot silently resolve to a no-op.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Library {
    name: [u8; 8],
    version: u16,
    flags: u16,
    targets: BTreeMap<u16, Target>,
}
impl Library {
    pub fn from_image(image: &Image, export_index: usize) -> Result<Self, LinkError> {
        validate_image(image)?;
        if !image.imports.is_empty() {
            return Err(LinkError::UnlinkedProvider { base: image.base });
        }
        Self::from_verified(image, export_index)
    }
    pub fn from_linked_image(image: &LinkedImage, export_index: usize) -> Result<Self, LinkError> {
        Self::from_verified(&image.image, export_index)
    }
    fn from_verified(image: &Image, export_index: usize) -> Result<Self, LinkError> {
        let library = image
            .exports
            .get(export_index)
            .ok_or(LinkError::Invalid("export index outside image metadata"))?;
        if library.functions.len() > usize::from(u16::MAX) + 1 {
            return Err(LinkError::Invalid("export ordinal exceeds16 bits"));
        }
        let kind = TargetKind::Guest {
            module_base: image.base,
            library_address: library.address,
        };
        let targets = library
            .functions
            .iter()
            .enumerate()
            .map(|(ordinal, &address)| (ordinal as u16, Target { address, kind }))
            .collect();
        Ok(Self {
            name: library.name,
            version: library.version,
            flags: library.flags,
            targets,
        })
    }
    pub fn native(
        name: [u8; 8],
        version: u16,
        exports: &[NativeExport],
    ) -> Result<Self, LinkError> {
        let mut targets = BTreeMap::new();
        for export in exports {
            if export.address == 0 || export.address & 3 != 0 {
                return Err(LinkError::Invalid(
                    "native export target is null or unaligned",
                ));
            }
            let target = Target {
                address: export.address,
                kind: TargetKind::Native {
                    token: export.token,
                },
            };
            if targets.insert(export.ordinal, target).is_some() {
                return Err(LinkError::Invalid("duplicate native export ordinal"));
            }
        }
        Ok(Self {
            name,
            version,
            flags: 0,
            targets,
        })
    }
    pub fn name(&self) -> [u8; 8] {
        self.name
    }
    pub fn version(&self) -> u16 {
        self.version
    }
    pub fn flags(&self) -> u16 {
        self.flags
    }
    /// View installed by a real automatic RegisterLibraryEntries operation.
    /// That operation clears the non-auto bit in the actual guest table too;
    /// this pure descriptor method itself never writes RAM or registers code.
    pub fn automatic_registration(mut self) -> Self {
        self.flags &= !1;
        self
    }
    pub fn target(&self, ordinal: u16) -> Option<Target> {
        self.targets.get(&ordinal).copied()
    }
}

pub trait LibraryProvider {
    /// Return the active automatic provider for the exact eight-byte name and
    /// major version. The linker independently checks the returned identity.
    fn library<'a>(&'a self, name: &[u8; 8], major: u8) -> Result<Option<&'a Library>, LinkError>;
}
impl LibraryProvider for [Library] {
    fn library<'a>(&'a self, name: &[u8; 8], major: u8) -> Result<Option<&'a Library>, LinkError> {
        let eligible = |library: &&Library| {
            library.name == *name
                && library.version >> 8 == u16::from(major)
                && library.flags & 1 == 0
        };
        let Some(version) = self
            .iter()
            .filter(eligible)
            .map(|library| library.version)
            .max()
        else {
            return Ok(None);
        };
        let mut candidates = self
            .iter()
            .filter(eligible)
            .filter(|library| library.version == version);
        let library = candidates.next();
        if candidates.next().is_some() {
            return Err(LinkError::AmbiguousLibrary {
                name: *name,
                version,
            });
        }
        Ok(library)
    }
}
impl LibraryProvider for Vec<Library> {
    fn library<'a>(&'a self, name: &[u8; 8], major: u8) -> Result<Option<&'a Library>, LinkError> {
        self.as_slice().library(name, major)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Resolution {
    pub library: [u8; 8],
    pub requested_version: u16,
    pub export_version: u16,
    pub ordinal: u16,
    pub stub_address: u32,
    pub target: Target,
}

/// Only `link` can create this proof of complete import resolution. Mutation
/// and publication are separate caller operations after `into_parts`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkedImage {
    image: Image,
    resolutions: Vec<Resolution>,
}
impl LinkedImage {
    pub fn image(&self) -> &Image {
        &self.image
    }
    pub fn resolutions(&self) -> &[Resolution] {
        &self.resolutions
    }
    pub fn into_parts(self) -> (Image, Vec<Resolution>) {
        (self.image, self.resolutions)
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn half(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}
fn text_range(image: &Image, address: u32, length: usize) -> Result<usize, LinkError> {
    let offset = address
        .checked_sub(image.base)
        .ok_or(LinkError::Invalid("table/function precedes image"))? as usize;
    if address & 3 != 0
        || length > image.bytes.len().saturating_sub(offset)
        || offset > image.bytes.len()
        || offset
            .checked_add(length)
            .is_none_or(|end| end > image.module.text_size as usize)
    {
        return Err(LinkError::Invalid(
            "table/function is outside aligned image text",
        ));
    }
    let file_backed = image.segments.iter().any(|segment| {
        let start = u64::from(segment.address);
        segment.flags & 1 != 0
            && u64::from(address) >= start
            && u64::from(address) + length as u64 <= start + u64::from(segment.file_size)
    });
    if !file_backed {
        return Err(LinkError::Invalid(
            "table/function is not file-backed executable text",
        ));
    }
    Ok(offset)
}
fn header(
    image: &Image,
    address: u32,
    length: usize,
    magic: u32,
    name: &[u8; 8],
    version: u16,
    flags: u16,
) -> Result<usize, LinkError> {
    let at = text_range(image, address, length)?;
    if word(&image.bytes, at) != magic
        || half(&image.bytes, at + 8) != version
        || half(&image.bytes, at + 10) != flags
        || image.bytes[at + 12..at + 20] != *name
    {
        return Err(LinkError::Invalid(
            "library metadata disagrees with image header",
        ));
    }
    Ok(at)
}
fn export_range(image: &Image, library: &ExportLibrary) -> Result<(usize, usize), LinkError> {
    let length = library
        .functions
        .len()
        .checked_add(1)
        .and_then(|n| n.checked_mul(4))
        .and_then(|n| n.checked_add(20))
        .ok_or(LinkError::Invalid("export width overflow"))?;
    let at = header(
        image,
        library.address,
        length,
        EXPORT,
        &library.name,
        library.version,
        library.flags,
    )?;
    for (ordinal, &address) in library.functions.iter().enumerate() {
        if address == 0 || word(&image.bytes, at + 20 + ordinal * 4) != address {
            return Err(LinkError::Invalid(
                "export target metadata disagrees with image",
            ));
        }
        text_range(image, address, 4)?;
    }
    if word(&image.bytes, at + length - 4) != 0 {
        return Err(LinkError::Invalid("missing export terminator"));
    }
    Ok((at, at + length))
}
fn validate_image(image: &Image) -> Result<(), LinkError> {
    if image.base & 15 != 0
        || image.bytes.is_empty()
        || u64::from(image.base) + image.bytes.len() as u64 > u64::from(IOP_RAM_SIZE)
        || image.module.text_size as usize > image.bytes.len()
    {
        return Err(LinkError::Invalid(
            "image is outside physical IOP RAM/text bounds",
        ));
    }
    text_range(image, image.entry, 4)?;
    let mut ranges = Vec::with_capacity(image.imports.len() + image.exports.len());
    for library in &image.imports {
        if library.stubs.is_empty() {
            return Err(LinkError::Invalid("empty import library"));
        }
        let length = library
            .stubs
            .len()
            .checked_add(1)
            .and_then(|n| n.checked_mul(8))
            .and_then(|n| n.checked_add(20))
            .ok_or(LinkError::Invalid("import width overflow"))?;
        let at = header(
            image,
            library.address,
            length,
            IMPORT,
            &library.name,
            library.version,
            library.flags,
        )?;
        for (index, stub) in library.stubs.iter().enumerate() {
            let offset = at + 20 + index * 8;
            if u64::from(stub.address) != u64::from(image.base) + offset as u64
                || !(word(&image.bytes, offset) == 0x03e0_0008
                    || word(&image.bytes, offset) >> 26 == 2)
                || word(&image.bytes, offset + 4) >> 26 != 9
                || word(&image.bytes, offset + 4) as u16 != stub.ordinal
            {
                return Err(LinkError::Invalid(
                    "import stub metadata/encoding disagrees with image",
                ));
            }
        }
        if word(&image.bytes, at + length - 8) != 0 || word(&image.bytes, at + length - 4) != 0 {
            return Err(LinkError::Invalid("missing import terminator"));
        }
        ranges.push((at, at + length));
    }
    for library in &image.exports {
        ranges.push(export_range(image, library)?);
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(LinkError::Invalid("overlapping/duplicate library tables"));
    }
    // Public Image metadata is editable by callers. Do not trust an omitted
    // import table, which could otherwise publish unresolved `jr ra` stubs.
    let mut cursor = 0;
    let mut table = 0;
    while cursor + 4 <= image.module.text_size as usize {
        if table < ranges.len() && cursor == ranges[table].0 {
            cursor = ranges[table].1;
            table += 1;
            continue;
        }
        if matches!(word(&image.bytes, cursor), IMPORT | EXPORT) {
            return Err(LinkError::Invalid("unrecorded library table in image text"));
        }
        cursor += 4;
    }
    Ok(())
}

/// Resolve every import before allocating/publishing a modified image. Only
/// J words and the corresponding linked-mode bits change; delay words, RA,
/// data/BSS, relocation metadata and the caller's original image are preserved.
pub fn link<P: LibraryProvider + ?Sized>(
    image: &Image,
    provider: &P,
) -> Result<LinkedImage, LinkError> {
    validate_image(image)?;
    let mut resolutions = Vec::new();
    for imports in &image.imports {
        if imports.flags & 7 != 0 {
            return Err(LinkError::ImportMode {
                address: imports.address,
                flags: imports.flags,
            });
        }
        let library = provider
            .library(&imports.name, (imports.version >> 8) as u8)?
            .ok_or(LinkError::MissingLibrary {
                name: imports.name,
                version: imports.version,
            })?;
        if library.name != imports.name
            || library.version >> 8 != imports.version >> 8
            || library.flags & 1 != 0
        {
            return Err(LinkError::ProviderMismatch {
                name: imports.name,
                version: imports.version,
            });
        }
        for stub in &imports.stubs {
            let target = library
                .target(stub.ordinal)
                .ok_or(LinkError::MissingOrdinal {
                    name: imports.name,
                    version: imports.version,
                    ordinal: stub.ordinal,
                })?;
            if target.address & 3 != 0
                || target.address & 0xf000_0000 != stub.address.wrapping_add(4) & 0xf000_0000
            {
                return Err(LinkError::UnreachableTarget {
                    stub: stub.address,
                    target: target.address,
                });
            }
            resolutions.push(Resolution {
                library: imports.name,
                requested_version: imports.version,
                export_version: library.version,
                ordinal: stub.ordinal,
                stub_address: stub.address,
                target,
            });
        }
    }
    let mut linked = image.clone();
    for resolution in &resolutions {
        let at = (resolution.stub_address - linked.base) as usize;
        let jump = 0x0800_0000 | ((resolution.target.address >> 2) & 0x03ff_ffff);
        linked.bytes[at..at + 4].copy_from_slice(&jump.to_le_bytes());
    }
    for library in &mut linked.imports {
        library.flags = (library.flags & !6) | 2;
        let at = (library.address - linked.base) as usize + 10;
        linked.bytes[at..at + 2].copy_from_slice(&library.flags.to_le_bytes());
    }
    Ok(LinkedImage {
        image: linked,
        resolutions,
    })
}
