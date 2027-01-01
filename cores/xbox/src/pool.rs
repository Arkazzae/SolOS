//! The kernel's pool: ExAllocatePoolWithTag, ExFreePool, ExQueryPoolBlockSize.
//!
//! Blocks come from chunks the kernel reserves in its arena. The host keeps
//! the free ranges and live blocks; guest memory holds only the blocks and,
//! before each small block, an 8-byte POOL_HEADER: the span in 8-byte units
//! in bits 16..24 (NT x86's BlockSize field) and the tag. Small blocks start 16-byte
//! aligned behind a 16-byte granule that holds the header; a request of a
//! page or more gets whole pages, page-aligned and without a header, as NT
//! does. Freed memory is not cleared. Freeing anything but a live block
//! stops the run (the BAD_POOL_CALLER bug check).

use std::collections::BTreeMap;

pub const GRANULE: u32 = 16;
pub const PAGE: u32 = 0x1000;
/// The smallest chunk the pool grows by.
pub const CHUNK: u32 = 0x10000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Block {
    /// Where the block's span starts (the header granule for small blocks).
    pub start: u32,
    /// The span's length: header and rounded size.
    pub span: u32,
    /// What ExQueryPoolBlockSize reports.
    pub usable: u32,
    pub tag: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// ExFreePool / ExQueryPoolBlockSize of an address that is no live block.
    NotABlock(u32),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotABlock(address) => write!(f, "{address:#010x} is not a pool block"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Pool {
    /// Reserved chunks: start -> end.
    chunks: BTreeMap<u32, u32>,
    /// Free ranges: start -> length, never across a chunk boundary.
    free: BTreeMap<u32, u32>,
    /// Live blocks by the address the title holds.
    blocks: BTreeMap<u32, Block>,
}

impl Pool {
    pub fn new() -> Self {
        Self::default()
    }

    /// The chunk size to reserve so a request of `size` bytes fits.
    pub fn chunk_for(size: u32) -> Option<u32> {
        let span = size.checked_add(PAGE + GRANULE)?;
        Some(span.next_multiple_of(PAGE).max(CHUNK))
    }

    /// Hands the pool a freshly reserved chunk.
    pub fn add_chunk(&mut self, start: u32, length: u32) {
        self.chunks.insert(start, start + length);
        self.free.insert(start, length);
    }

    /// The address and block of a new allocation, or None when no chunk has
    /// room (the caller reserves one and asks again).
    pub fn allocate(&mut self, size: u32, tag: u32) -> Option<(u32, Block)> {
        let size = size.max(1);
        let large = size >= PAGE - GRANULE;
        let (align, header, rounded) = if large {
            (PAGE, 0, size.checked_next_multiple_of(PAGE)?)
        } else {
            (GRANULE, GRANULE, size.next_multiple_of(GRANULE))
        };
        let (start, length, at) = self.free.iter().find_map(|(&start, &length)| {
            let at = (start + header).checked_next_multiple_of(align)? - header;
            let end = at.checked_add(header + rounded)?;
            (end <= start + length).then_some((start, length, at))
        })?;
        let span = header + rounded;
        self.free.remove(&start);
        if at > start {
            self.free.insert(start, at - start);
        }
        if at + span < start + length {
            self.free.insert(at + span, start + length - at - span);
        }
        let block = Block {
            start: at,
            span,
            usable: rounded,
            tag,
        };
        self.blocks.insert(at + header, block);
        Some((at + header, block))
    }

    /// Returns a block's span to the free ranges, merged with its free
    /// neighbours in the same chunk.
    pub fn free(&mut self, address: u32) -> Result<Block, Error> {
        let block = self
            .blocks
            .remove(&address)
            .ok_or(Error::NotABlock(address))?;
        let (&chunk_start, &chunk_end) = self
            .chunks
            .range(..=block.start)
            .next_back()
            .expect("a block lies in a chunk");
        let mut start = block.start;
        let mut end = block.start + block.span;
        if let Some((&before, &length)) = self.free.range(chunk_start..start).next_back()
            && before + length == start
        {
            self.free.remove(&before);
            start = before;
        }
        if end < chunk_end
            && let Some(length) = self.free.remove(&end)
        {
            end += length;
        }
        self.free.insert(start, end - start);
        Ok(block)
    }

    pub fn block(&self, address: u32) -> Result<Block, Error> {
        self.blocks
            .get(&address)
            .copied()
            .ok_or(Error::NotABlock(address))
    }

    pub fn live_blocks(&self) -> usize {
        self.blocks.len()
    }

    pub fn free_bytes(&self) -> u64 {
        self.free.values().map(|&length| u64::from(length)).sum()
    }
}
