//! Read-only XDVDFS streaming over a reader supplied by the host.
//!
//! The adapter owns neither a host path nor a second copy of disc contents.
//! File reads fill only a bounded caller buffer. Directory parsing retains
//! XISO's separate table/entry/path limits. Handle positions, guest namespace
//! routing and NTSTATUS conversion belong to the guest filesystem bridge.

use crate::xiso::{DiscError, Entry, MAX_FILE_READ_BYTES, MAX_PATH_BYTES, SectorReader, Volume};

pub const MAX_READ_BYTES: usize = MAX_FILE_READ_BYTES;

pub struct Optical<R: SectorReader> {
    reader: R,
    volume: Volume,
    max_read_bytes: usize,
}

impl<R: SectorReader> Optical<R> {
    /// The host identifies the game partition explicitly, as with Volume.
    pub fn open(reader: R, partition_offset: u64) -> Result<Self, DiscError> {
        Self::with_read_limit(reader, partition_offset, MAX_READ_BYTES)
    }

    pub fn with_read_limit(
        mut reader: R,
        partition_offset: u64,
        max_read_bytes: usize,
    ) -> Result<Self, DiscError> {
        if max_read_bytes == 0 || max_read_bytes > MAX_READ_BYTES {
            return Err(DiscError::LimitExceeded);
        }
        let volume = Volume::open(&mut reader, partition_offset)?;
        Ok(Self {
            reader,
            volume,
            max_read_bytes,
        })
    }

    pub fn root(&self) -> Entry {
        self.volume.root()
    }

    pub fn volume(&self) -> &Volume {
        &self.volume
    }

    pub fn max_read_bytes(&self) -> usize {
        self.max_read_bytes
    }

    /// Partition-relative guest paths only. Empty or separator-only paths
    /// identify the mounted root; other validation is shared with XISO.
    pub fn lookup(&mut self, path: &str) -> Result<Entry, DiscError> {
        if path.len() > MAX_PATH_BYTES {
            return Err(DiscError::LimitExceeded);
        }
        if path.bytes().all(|byte| matches!(byte, b'/' | b'\\')) {
            return Ok(self.root());
        }
        self.volume.lookup(&mut self.reader, path)
    }

    pub fn read_dir(&mut self, directory: &Entry) -> Result<Vec<Entry>, DiscError> {
        self.volume.read_dir(&mut self.reader, directory)
    }

    /// `entry` is metadata from this mount's lookup/directory enumeration.
    /// EOF is represented by zero bytes, including offsets past the file end.
    /// Backend errors pass through exactly; a bridge can stage the bounded
    /// buffer before publishing any data to guest RAM.
    pub fn read_at(
        &mut self,
        entry: &Entry,
        file_offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, DiscError> {
        self.volume.read_file_range(
            &mut self.reader,
            entry,
            file_offset,
            buffer,
            self.max_read_bytes,
        )
    }

    pub fn into_reader(self) -> R {
        self.reader
    }
}
