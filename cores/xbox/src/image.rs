//! XBE and XDVDFS boot over a seekable host or browser reader.
//! The kernel retains the reader and requests files by offset as needed.
use std::io::{Read, Seek, SeekFrom};
use crate::exports::{BootProfile, HardwareProfile};
use crate::machine::Machine;
use crate::xiso::{DiscError, SectorReader, Volume};

const MAX_XBE_SIZE: usize = 64 * 1024 * 1024;
const PARTITIONS: [u64; 4] = [0, 0x0fd9_0000, 0x0208_0000, 0x1830_0000];

pub struct Disc<R> {
    source: R,
    size: u64,
}

impl<R: Read + Seek> Disc<R> {
    pub fn new(mut source: R) -> Result<Self, String> {
        let size = source.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        Ok(Self { source, size })
    }

    /// Find a standalone XBE or read one executable from a game partition.
    pub fn program(&mut self, file: &str, partition: Option<u64>) -> Result<(Vec<u8>, Option<u64>), String> {
        let mut magic = [0; 4];
        self.read_at(0, &mut magic).map_err(|e| e.to_string())?;
        if &magic == b"XBEH" {
            if self.size > MAX_XBE_SIZE as u64 {
                return Err("XBE exceeds 64 MiB input limit".into());
            }
            let mut bytes = vec![0; self.size as usize];
            self.read_at(0, &mut bytes).map_err(|e| e.to_string())?;
            return Ok((bytes, None));
        }

        // Try the known partition offsets without scanning a multi-gigabyte image.
        let offsets = if partition.is_some() { partition.as_slice() } else { &PARTITIONS };
        let mut last_error = String::new();
        for &offset in offsets {
            match Volume::open(self, offset) {
                Ok(volume) => {
                    let entry = volume.lookup(self, file).map_err(|e| e.to_string())?;
                    let bytes = volume.read_file(self, &entry, MAX_XBE_SIZE).map_err(|e| e.to_string())?;
                    return Ok((bytes, Some(offset)));
                }
                Err(error) => last_error = error.to_string(),
            }
        }
        Err(format!("no supported Xbox volume found: {last_error}"))
    }
}

impl<R: Read + Seek> SectorReader for Disc<R> {
    fn len(&self) -> u64 {
        self.size
    }

    fn read_at(&mut self, offset: u64, data: &mut [u8]) -> Result<(), DiscError> {
        if offset.checked_add(data.len() as u64).is_none_or(|end| end > self.size) {
            return Err(DiscError::OutOfBounds);
        }
        self.source.seek(SeekFrom::Start(offset)).map_err(|e| DiscError::Io(e.to_string()))?;
        self.source.read_exact(data).map_err(|e| DiscError::Io(e.to_string()))
    }
}

pub fn boot(bytes: &[u8], file: &str, disc: Option<(Box<dyn SectorReader>, u64)>) -> Result<Machine, String> {
    let boot = BootProfile::optical(file.as_bytes()).map_err(|e| e.to_string())?;
    let mut machine = Machine::load_xbe_with_boot(bytes, HardwareProfile::emulated_retail(), boot)
        .map_err(|e| e.to_string())?;
    if let Some((reader, partition)) = disc {
        machine.kernel.attach_disc(reader, partition).map_err(|e| e.to_string())?;
    }
    Ok(machine)
}

pub fn open(source: impl Read + Seek + 'static) -> Result<Machine, String> {
    let file = "default.xbe";
    let mut disc = Disc::new(source)?;
    let (bytes, partition) = disc.program(file, None)?;
    let media = partition.map(|offset| (Box::new(disc) as Box<dyn SectorReader>, offset));
    let mut machine = boot(&bytes, file, media)?;
    machine.set_render(true);
    Ok(machine)
}
