//! Read-only host disc access: `disc::gamecube` gives the disc's bytes from
//! an ISO/GCM or an RVZ; nothing decompressed is written anywhere. Here the
//! boot header, the main DOL and the FST are read and checked.

use std::fmt;
use std::io;
use std::path::Path;

pub const BOOT_HEADER_SIZE: usize = 0x2440;
const DOL_HEADER_SIZE: usize = 0x100;
const MAX_BOOT_DATA: usize = 24 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscInfo {
    pub id: String,
    pub title: String,
    pub disc_number: u8,
    pub revision: u8,
    /// The reconstructed disc size, not the compressed file size.
    pub size: u64,
    pub dol_offset: u64,
    pub fst_offset: u64,
    pub fst_size: u32,
    pub fst_max_size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootImage {
    pub dol: Vec<u8>,
    pub fst: Vec<u8>,
    /// boot.bin + bi2.bin, ending immediately before the apploader.
    pub header: Vec<u8>,
}

pub struct Disc {
    image: disc::gamecube::Disc,
    pub info: DiscInfo,
}

impl fmt::Debug for Disc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Disc")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn word(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn checked_range(offset: u64, length: usize, size: u64) -> io::Result<()> {
    if offset
        .checked_add(length as u64)
        .is_none_or(|end| end > size)
    {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("disc range {offset:#x}+{length:#x} exceeds size {size:#x}"),
        ));
    }
    Ok(())
}

impl Disc {
    /// The image is opened read-only. Container detection uses file contents,
    /// so ISO/GCM and RVZ all work.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let mut image = disc::gamecube::Disc::open(path)?;
        let size = image.size();
        checked_range(0, BOOT_HEADER_SIZE, size)?;
        let mut header = [0; 0x440];
        image.read_at(0, &mut header)?;
        let title_bytes = &header[0x20..0x80];
        let title_end = title_bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(title_bytes.len());
        let info = DiscInfo {
            id: String::from_utf8_lossy(&header[..6]).into_owned(),
            title: String::from_utf8_lossy(&title_bytes[..title_end]).into_owned(),
            disc_number: header[6],
            revision: header[7],
            size,
            dol_offset: word(&header, 0x420) as u64,
            fst_offset: word(&header, 0x424) as u64,
            fst_size: word(&header, 0x428),
            fst_max_size: word(&header, 0x42c),
        };
        if info.dol_offset < BOOT_HEADER_SIZE as u64 {
            return Err(invalid("main DOL overlaps the disc boot header"));
        }
        checked_range(info.dol_offset, DOL_HEADER_SIZE, size)?;
        if info.fst_size < 12 || info.fst_size as usize > MAX_BOOT_DATA {
            return Err(invalid("invalid FST byte size"));
        }
        if info.fst_max_size < info.fst_size || info.fst_max_size as usize > MAX_BOOT_DATA {
            return Err(invalid("invalid maximum FST byte size"));
        }
        if info.fst_offset < BOOT_HEADER_SIZE as u64 {
            return Err(invalid("FST overlaps the disc boot header"));
        }
        checked_range(info.fst_offset, info.fst_size as usize, size)?;
        Ok(Self { image, info })
    }

    pub fn info(&self) -> &DiscInfo {
        &self.info
    }

    /// Read exact reconstructed disc bytes. Offset and length are byte units.
    pub fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        checked_range(offset, buffer.len(), self.info.size)?;
        self.image.read_at(offset, buffer)
    }

    pub fn load_boot(&mut self) -> io::Result<BootImage> {
        if !(12..=MAX_BOOT_DATA).contains(&(self.info.fst_size as usize)) {
            return Err(invalid("invalid FST byte size"));
        }
        let mut header = vec![0; BOOT_HEADER_SIZE];
        self.read_at(0, &mut header)?;
        let mut dol_header = [0; DOL_HEADER_SIZE];
        self.read_at(self.info.dol_offset, &mut dol_header)?;
        let mut dol_size = DOL_HEADER_SIZE;
        for index in 0..18 {
            let size = word(&dol_header, 0x90 + index * 4);
            if size == 0 {
                continue;
            }
            let offset = word(&dol_header, index * 4);
            let end = offset
                .checked_add(size)
                .ok_or_else(|| invalid(format!("DOL section {index} file range overflows")))?;
            if offset < DOL_HEADER_SIZE as u32 || end as usize > MAX_BOOT_DATA + DOL_HEADER_SIZE {
                return Err(invalid(format!(
                    "DOL section {index} has an invalid file range"
                )));
            }
            dol_size = dol_size.max(end as usize);
        }
        checked_range(self.info.dol_offset, dol_size, self.info.size)?;
        let mut dol = vec![0; dol_size];
        self.read_at(self.info.dol_offset, &mut dol)?;
        let mut fst = vec![0; self.info.fst_size as usize];
        self.read_at(self.info.fst_offset, &mut fst)?;
        self.validate_fst(&fst)?;
        Ok(BootImage { dol, fst, header })
    }

    /// Checks the tree's links, names and file ranges before the table is
    /// handed to the guest. Entries are 12 bytes: the kind and the name's
    /// offset in the string table after the last entry, then a directory's
    /// parent and end index or a file's disc offset and length.
    fn validate_fst(&self, data: &[u8]) -> io::Result<()> {
        if data.len() < 12 || data[0] != 1 || word(data, 4) != 0 {
            return Err(invalid("invalid FST root directory"));
        }
        let count = word(data, 8) as usize;
        let names_at = count
            .checked_mul(12)
            .filter(|&end| count > 0 && end <= data.len())
            .ok_or_else(|| invalid("FST entries exceed the table"))?;
        let names = &data[names_at..];
        let mut directories = vec![(0usize, count)];
        for index in 1..count {
            let entry = &data[index * 12..index * 12 + 12];
            while directories.last().is_some_and(|&(_, end)| index >= end) {
                directories.pop();
            }
            let Some(&(parent, end)) = directories.last() else {
                return Err(invalid("FST node is outside the root directory"));
            };
            let name_at = (word(entry, 0) & 0x00ff_ffff) as usize;
            let name = names
                .get(name_at..)
                .and_then(|rest| rest.iter().position(|&byte| byte == 0).map(|n| &rest[..n]))
                .ok_or_else(|| invalid(format!("FST name of node {index} is outside the table")))?;
            if name.is_empty() || name.contains(&b'/') || name == b"." || name == b".." {
                return Err(invalid(format!("invalid FST node name at index {index}")));
            }
            match entry[0] {
                1 => {
                    let child_end = word(entry, 8) as usize;
                    if word(entry, 4) as usize != parent || child_end <= index || child_end > end {
                        return Err(invalid(format!("invalid FST directory at index {index}")));
                    }
                    directories.push((index, child_end));
                }
                0 => checked_range(u64::from(word(entry, 4)), word(entry, 8) as usize, self.info.size)?,
                _ => return Err(invalid(format!("invalid FST node kind at index {index}"))),
            }
        }
        Ok(())
    }
}
