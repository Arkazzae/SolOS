//! Host-side cooked-sector input for the runtime PS2 disc filesystem.
//!
//! A regular ISO file or the CHD adapter's cooked `Read + Seek` stream can be
//! moved into this wrapper. It reads only the requested 2048-byte sector and
//! never converts or buffers the complete image.

use crate::disc_fs::{Disc, DiscError, Sector};
use std::io::{Read, Seek, SeekFrom};

const SECTOR_BYTES: u64 = 2048;

#[derive(Debug)]
pub struct SectorInput<R> {
    input: R,
    sectors: u64,
}

impl<R: Read + Seek> SectorInput<R> {
    /// Determines image capacity without reading payload bytes. The source's
    /// original position is restored before validating its length.
    pub fn new(mut input: R) -> Result<Self, DiscError> {
        let original = input
            .stream_position()
            .map_err(|error| DiscError::Backend(format!("querying source position: {error}")))?;
        let bytes = input
            .seek(SeekFrom::End(0))
            .map_err(|error| DiscError::Backend(format!("querying source size: {error}")))?;
        input
            .seek(SeekFrom::Start(original))
            .map_err(|error| DiscError::Backend(format!("restoring source position: {error}")))?;
        if bytes == 0 || !bytes.is_multiple_of(SECTOR_BYTES) {
            return Err(DiscError::Invalid(
                "host image must contain complete nonempty 2048-byte sectors",
            ));
        }
        Ok(Self {
            input,
            sectors: bytes / SECTOR_BYTES,
        })
    }
}

impl<R: Read + Seek> Disc for SectorInput<R> {
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        if u64::from(lba) >= self.sectors {
            return Err(DiscError::Invalid("sector is outside the host image"));
        }
        let offset = u64::from(lba) * SECTOR_BYTES;
        self.input
            .seek(SeekFrom::Start(offset))
            .map_err(|error| DiscError::Backend(format!("seeking to sector {lba}: {error}")))?;
        // A short read or decompression failure must not expose a partially
        // replaced sector to the emulated disc service.
        let mut sector = [0; SECTOR_BYTES as usize];
        self.input
            .read_exact(&mut sector)
            .map_err(|error| DiscError::Backend(format!("reading sector {lba}: {error}")))?;
        *out = sector;
        Ok(())
    }

    fn sector_count(&self) -> Option<u64> {
        Some(self.sectors)
    }
}
