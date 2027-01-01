//! Reference-counted runtime XBE sections, backed by the original source bytes.
//!
//! nxdk xboxdef.h defines the DWORD section reference and WORD endpoint
//! references; Cxbx EmuKrnlXe.cpp documents the 0↔1 load/unload transitions.
//! First load zeros exactly VirtualSize and copies FileSize; final unload
//! never clears shared bytes. Header pages remain pinned by Memory.
//!
//! This is structural/runtime loading, not RSA/SHA-1 authentication. Image
//! pages retain the existing diagnostic read/write access model; head/tail
//! read-only flags and hardware PTE permissions are not implemented here.

use crate::memory::{Memory, MemoryError};
use crate::xbe::{self, Executable, LoadError, SECTION_PRELOAD, Section};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const PAGE: u32 = 4096;
const SECTION_BYTES: u32 = 56;
const REFERENCE_OFFSET: u32 = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    Source(LoadError),
    InvalidHeader { address: u32 },
    InvalidImage(&'static str),
    UnsupportedTopology(&'static str),
    CorruptState(&'static str),
    CountOverflow,
    Unloaded,
    NotInitialized,
    AlreadyInitialized,
}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
impl From<LoadError> for Error {
    fn from(value: LoadError) -> Self {
        Self::Source(value)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "XBE sections {self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionEffect {
    pub references: u32,
    /// Newly allocated physical RAM pages, not a rendering/completion event.
    pub loaded_pages: u32,
    /// Physical payload pages actually reclaimed (other aliases may pin RAM).
    pub freed_pages: u32,
}

struct Descriptor {
    address: u32,
    original: [u8; SECTION_BYTES as usize],
    section: Section,
    head: u32,
    tail: u32,
    pages: Vec<u32>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Sections {
    #[serde(skip)]
    source: Arc<[u8]>,
    image: (u32, u32, u32),
    #[serde(skip)]
    descriptors: Vec<Descriptor>,
    references: Vec<u32>,
    counters: BTreeMap<u32, u16>,
    initialized: bool,
}

impl Sections {
    /// Revalidates the supplied source against the immutable parsed image.
    /// Runtime counter storage must lie in header space without aliasing the
    /// fixed image header, section descriptors or their counted name bytes.
    pub fn new(executable: &Executable, source: Arc<[u8]>) -> Result<Self, Error> {
        if xbe::parse(&source)? != *executable {
            return Err(Error::InvalidImage("source disagrees with executable"));
        }
        let table = word(&source, 0x120)?;
        let table_end = table
            .checked_add(SECTION_BYTES * executable.sections.len() as u32)
            .ok_or(Error::InvalidImage("section table overflows"))?;
        let header_end = executable.base + executable.header_size;
        let fixed_end = executable.base + word(&source, 0x110)?;
        let mut protected = vec![(executable.base, fixed_end), (table, table_end)];
        let certificate = word(&source, 0x118)?;
        if certificate != 0 {
            let size = word(&source, (certificate - executable.base) as usize)?;
            protected.push((certificate, certificate + size));
        }
        let tls = word(&source, 0x12c)?;
        if tls >= executable.base && tls < header_end {
            protected.push((tls, tls + 24));
        }
        let mut descriptors = Vec::with_capacity(executable.sections.len());
        for (index, section) in executable.sections.iter().enumerate() {
            let address = table + index as u32 * SECTION_BYTES;
            let offset = (address - executable.base) as usize;
            let original: [u8; SECTION_BYTES as usize] = source
                .get(offset..offset + SECTION_BYTES as usize)
                .ok_or(Error::InvalidImage("truncated descriptor"))?
                .try_into()
                .unwrap();
            if word(&original, 24)? != 0 {
                return Err(Error::InvalidImage("nonzero initial section reference"));
            }
            let name = word(&original, 20)?;
            if name >= executable.base && name < header_end {
                protected.push((name, name + section.name.len() as u32 + 1));
            }
            descriptors.push(Descriptor {
                address,
                original,
                section: section.clone(),
                head: word(&original, 28)?,
                tail: word(&original, 32)?,
                pages: section_pages(section).collect(),
            });
        }
        let mut counters = BTreeMap::new();
        let mut counter_pages = BTreeMap::new();
        let mut endpoints: BTreeMap<u32, (BTreeSet<usize>, BTreeSet<u32>)> = BTreeMap::new();
        for (index, descriptor) in descriptors.iter().enumerate() {
            for (pointer, page) in [
                (descriptor.head, descriptor.pages[0]),
                (descriptor.tail, *descriptor.pages.last().unwrap()),
            ] {
                if pointer & 1 != 0
                    || pointer < executable.base
                    || u64::from(pointer) + 2 > u64::from(header_end)
                    || protected
                        .iter()
                        .any(|&(start, end)| pointer < end && pointer + 2 > start)
                {
                    return Err(Error::InvalidImage(
                        "invalid or aliased endpoint counter storage",
                    ));
                }
                let at = (pointer - executable.base) as usize;
                if source[at..at + 2] != [0, 0] {
                    return Err(Error::InvalidImage("nonzero initial endpoint reference"));
                }
                if counter_pages
                    .insert(pointer, page)
                    .is_some_and(|previous| previous != page)
                {
                    return Err(Error::UnsupportedTopology(
                        "one endpoint counter describes distinct pages",
                    ));
                }
                counters.insert(pointer, 0);
                let entry = endpoints.entry(page).or_default();
                entry.0.insert(index);
                entry.1.insert(pointer);
            }
        }
        if endpoints
            .values()
            .any(|(owners, pointers)| owners.len() > 1 && pointers.len() != 1)
        {
            return Err(Error::UnsupportedTopology(
                "shared page uses inconsistent endpoint counters",
            ));
        }
        Ok(Self {
            source,
            image: (
                executable.base,
                executable.image_size,
                executable.header_size,
            ),
            references: vec![0; descriptors.len()],
            descriptors,
            counters,
            initialized: false,
        })
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// A single transaction: all PRELOAD metadata, old page permissions and
    /// the complete missing-page budget are validated before any mutation.
    pub fn preload(&mut self, memory: &mut Memory) -> Result<(), Error> {
        if self.initialized {
            return Err(Error::AlreadyInitialized);
        }
        let indices: Vec<_> = self
            .descriptors
            .iter()
            .enumerate()
            .filter(|(_, descriptor)| descriptor.section.flags & SECTION_PRELOAD != 0)
            .map(|(index, _)| index)
            .collect();
        self.load_indices(memory, &indices)?;
        self.initialized = true;
        Ok(())
    }

    pub fn load(&mut self, memory: &mut Memory, header: u32) -> Result<SectionEffect, Error> {
        if !self.initialized {
            return Err(Error::NotInitialized);
        }
        let index = self.index(header)?;
        let loaded_pages = self.load_indices(memory, &[index])?;
        Ok(SectionEffect {
            references: self.references[index],
            loaded_pages,
            freed_pages: 0,
        })
    }

    pub fn unload(&mut self, memory: &mut Memory, header: u32) -> Result<SectionEffect, Error> {
        if !self.initialized {
            return Err(Error::NotInitialized);
        }
        let index = self.index(header)?;
        if self.references[index] == 0 {
            if memory.read32(header + REFERENCE_OFFSET)? != 0 {
                return Err(Error::CorruptState(
                    "section reference disagrees with manager",
                ));
            }
            return Err(Error::Unloaded);
        }
        self.validate_state(memory)?;
        let mut references = self.references.clone();
        let mut counters = self.counters.clone();
        references[index] -= 1;
        let mut remove = Vec::new();
        if references[index] == 0 {
            let descriptor = &self.descriptors[index];
            for pointer in [descriptor.head, descriptor.tail] {
                let value = counters.get_mut(&pointer).unwrap();
                *value = value
                    .checked_sub(1)
                    .ok_or(Error::CorruptState("endpoint reference underflow"))?;
            }
            let retained = self.live_pages(&references);
            remove.extend(
                descriptor
                    .pages
                    .iter()
                    .copied()
                    .filter(|page| !retained.contains(page) && !memory.is_image_header_page(*page)),
            );
        }
        self.check_metadata_writes(memory, &references, &counters)?;
        let before = memory.mapped_bytes();
        memory.decommit_image_pages(&remove)?;
        self.publish(memory, references, counters)?;
        Ok(SectionEffect {
            references: self.references[index],
            loaded_pages: 0,
            freed_pages: ((before - memory.mapped_bytes()) / PAGE as usize) as u32,
        })
    }

    fn index(&self, header: u32) -> Result<usize, Error> {
        self.descriptors
            .iter()
            .position(|descriptor| descriptor.address == header)
            .ok_or(Error::InvalidHeader { address: header })
    }

    fn validate_state(&self, memory: &Memory) -> Result<(), Error> {
        if memory.image_reservation() != Some(self.image) {
            return Err(Error::CorruptState(
                "missing or mismatched image reservation",
            ));
        }
        for (index, descriptor) in self.descriptors.iter().enumerate() {
            let mut actual = [0; SECTION_BYTES as usize];
            memory.read_bytes(descriptor.address, &mut actual)?;
            if word(&actual, 24)? != self.references[index] {
                return Err(Error::CorruptState(
                    "section reference disagrees with manager",
                ));
            }
            actual[24..28].copy_from_slice(&descriptor.original[24..28]);
            if actual != descriptor.original {
                return Err(Error::CorruptState(
                    "guest changed an immutable section descriptor",
                ));
            }
        }
        for (&pointer, &expected) in &self.counters {
            if memory.read16(pointer)? != expected {
                return Err(Error::CorruptState(
                    "endpoint reference disagrees with manager",
                ));
            }
        }
        if self
            .live_pages(&self.references)
            .iter()
            .any(|&page| !memory.is_ram_mapped(page))
        {
            return Err(Error::CorruptState("live section page has no backing"));
        }
        Ok(())
    }

    fn live_pages(&self, references: &[u32]) -> BTreeSet<u32> {
        self.descriptors
            .iter()
            .zip(references)
            .filter(|(_, count)| **count != 0)
            .flat_map(|(descriptor, _)| descriptor.pages.iter().copied())
            .collect()
    }

    fn load_indices(&mut self, memory: &mut Memory, indices: &[usize]) -> Result<u32, Error> {
        self.validate_state(memory)?;
        let mut references = self.references.clone();
        let mut counters = self.counters.clone();
        let live = self.live_pages(&self.references);
        let mut pages = BTreeSet::new();
        for &index in indices {
            if references[index] == i32::MAX as u32 {
                return Err(Error::CountOverflow);
            }
            if references[index] == 0 {
                let descriptor = &self.descriptors[index];
                for pointer in [descriptor.head, descriptor.tail] {
                    let value = counters.get_mut(&pointer).unwrap();
                    *value = value.checked_add(1).ok_or(Error::CountOverflow)?;
                }
                for &page in &descriptor.pages {
                    pages.insert(page);
                    if memory.is_ram_mapped(page) {
                        if !live.contains(&page) && !memory.is_image_header_page(page) {
                            return Err(Error::CorruptState("unexpected image-page backing"));
                        }
                        let start = page.max(descriptor.section.virtual_address);
                        let end = (page + PAGE).min(
                            descriptor.section.virtual_address + descriptor.section.virtual_size,
                        );
                        memory.check_write(start, (end - start) as usize)?;
                    }
                }
            }
            references[index] += 1;
        }
        self.check_metadata_writes(memory, &references, &counters)?;
        let loaded = pages
            .iter()
            .filter(|&&page| !memory.is_ram_mapped(page))
            .count() as u32;
        memory.map_image_pages(&pages.into_iter().collect::<Vec<_>>())?;
        for &index in indices {
            if self.references[index] == 0 {
                let descriptor = &self.descriptors[index];
                let section = &descriptor.section;
                memory.fill_bytes(section.virtual_address, section.virtual_size as usize, 0)?;
                if section.raw_size != 0 {
                    let start = section.raw_offset as usize;
                    memory.write_bytes(
                        section.virtual_address,
                        &self.source[start..start + section.raw_size as usize],
                    )?;
                }
            }
        }
        self.publish(memory, references, counters)?;
        Ok(loaded)
    }

    fn check_metadata_writes(
        &self,
        memory: &Memory,
        references: &[u32],
        counters: &BTreeMap<u32, u16>,
    ) -> Result<(), Error> {
        for (index, (&old, &new)) in self.references.iter().zip(references).enumerate() {
            if old != new {
                memory.check_write(self.descriptors[index].address + REFERENCE_OFFSET, 4)?;
            }
        }
        for (&pointer, &value) in counters {
            if self.counters[&pointer] != value {
                memory.check_write(pointer, 2)?;
            }
        }
        Ok(())
    }

    fn publish(
        &mut self,
        memory: &mut Memory,
        references: Vec<u32>,
        counters: BTreeMap<u32, u16>,
    ) -> Result<(), Error> {
        for (index, (&old, &new)) in self.references.iter().zip(&references).enumerate() {
            if old != new {
                memory.write32(self.descriptors[index].address + REFERENCE_OFFSET, new)?;
            }
        }
        for (&pointer, &value) in &counters {
            if self.counters[&pointer] != value {
                memory.write16(pointer, value)?;
            }
        }
        self.references = references;
        self.counters = counters;
        Ok(())
    }
}

fn word(bytes: &[u8], offset: usize) -> Result<u32, Error> {
    let bytes = bytes
        .get(
            offset
                ..offset
                    .checked_add(4)
                    .ok_or(Error::InvalidImage("source address overflow"))?,
        )
        .ok_or(Error::InvalidImage("truncated source metadata"))?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn section_pages(section: &Section) -> impl Iterator<Item = u32> {
    let end = section.virtual_address + section.virtual_size;
    (section.virtual_address & !(PAGE - 1)..=((end - 1) & !(PAGE - 1))).step_by(PAGE as usize)
}

impl Sections {
    pub(crate) fn source_id(&self) -> u32 {
        savestate::snapshot::checksum(&self.source)
    }

    /// The immutable section table and program bytes come from the title
    /// already on the host. Retain the game's dynamic reference counts.
    pub(crate) fn reconnect(&mut self, boot: &mut Self) -> Result<(), String> {
        if self.image != boot.image || !self.initialized
            || self.references.len() != boot.descriptors.len()
            || !self.counters.keys().eq(boot.counters.keys())
        {
            return Err("invalid Xbox section table".into());
        }
        self.source = boot.source.clone();
        self.descriptors = std::mem::take(&mut boot.descriptors);
        Ok(())
    }
}
