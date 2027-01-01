//! The emulated hard disk's raw sectors: Partition0 (the whole disk) and the
//! partition devices opened without a file name.
//!
//! Layout of a retail 8 GB disk (xboxdevwiki.net/Hard_Drive): a 512 KiB
//! config area, the three 750 MB game cache partitions X/Y/Z (Partition3..5),
//! the system partition C: (Partition2) and the data partition E:
//! (Partition1). Sectors never written read as zeros: a fresh disk with no
//! refurb record and an empty cache database, which the title's XAPI
//! initializes itself. Bytes live in sparse 4 KiB pages under a budget.
//!
//! File-level access to a FATX volume goes through `vfs::GuestFs`; a raw
//! write of a FATX superblock to a cache partition reports a format so the
//! kernel can give that partition an empty volume. Raw bytes written later
//! are kept, but files created through the volume are not mirrored into a
//! FAT here: the raw view is for the title's own disk-management code.

use std::collections::BTreeMap;

pub const SECTOR: u64 = 512;
const PAGE: u64 = 4096;
/// Raw bytes kept for the whole disk: config sectors, superblocks, FATs.
pub const MAX_RAW_BYTES: usize = 16 << 20;
pub const MAX_TRANSFER: u32 = 1 << 20;

/// (partition, first sector, sectors), from the retail 8 GB layout.
const PARTITIONS: [(u8, u64, u64); 6] = [
    (0, 0, 0x00ee_ec00),
    (1, 0x0055_f400, 0x0098_f800),
    (2, 0x0046_5400, 0x000f_a000),
    (3, 0x0000_0400, 0x0017_7000),
    (4, 0x0017_7400, 0x0017_7000),
    (5, 0x002e_e400, 0x0017_7000),
];
pub const DISK_SECTORS: u64 = 0x00ee_ec00;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Offset or length is not a whole number of sectors.
    Misaligned,
    /// The transfer runs past the end of the partition.
    EndOfPartition,
    /// The raw-byte budget is spent.
    LimitExceeded,
    NoSuchPartition(u8),
}

impl Error {
    pub fn status(self) -> u32 {
        match self {
            Self::Misaligned | Self::NoSuchPartition(_) => 0xc000_000d,
            Self::EndOfPartition => 0xc000_0011,
            Self::LimitExceeded => 0xc000_009a,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Misaligned => write!(f, "raw disk transfer is not sector aligned"),
            Self::EndOfPartition => write!(f, "raw disk transfer runs past its partition"),
            Self::LimitExceeded => write!(f, "raw disk bytes exceed the 16 MiB budget"),
            Self::NoSuchPartition(n) => write!(f, "no hard disk partition {n}"),
        }
    }
}

impl std::error::Error for Error {}

/// A FATX superblock seen in a raw write at the start of a partition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub partition: u8,
    pub volume_id: u32,
    pub sectors_per_cluster: u32,
    /// Clusters the partition holds after its 4 KiB superblock and the FAT.
    pub clusters: u64,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Disk {
    #[serde(with = "crate::snapshot::pages")]
    pages: BTreeMap<u64, Box<[u8; PAGE as usize]>>,
}

pub fn partition(number: u8) -> Result<(u64, u64), Error> {
    PARTITIONS
        .iter()
        .find(|(n, _, _)| *n == number)
        .map(|&(_, first, sectors)| (first * SECTOR, sectors * SECTOR))
        .ok_or(Error::NoSuchPartition(number))
}

/// `\Device\Harddisk0\PartitionN` exactly (case-insensitive, no trailing
/// separator or file name): the raw partition device.
pub fn raw_device(path: &[u8]) -> Option<u8> {
    const PREFIX: &[u8] = b"\\Device\\Harddisk0\\Partition";
    if path.len() <= PREFIX.len() || !path[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    let digits = &path[PREFIX.len()..];
    if digits.is_empty() || digits.len() > 2 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = std::str::from_utf8(digits).ok()?.parse::<u8>().ok()?;
    partition(number).ok().map(|_| number)
}

/// DISK_GEOMETRY of the whole drive, as every partition device reports it:
/// one sector per track and cylinder, so Cylinders is the sector count.
pub fn geometry() -> [u8; 24] {
    let mut out = [0; 24];
    out[..8].copy_from_slice(&DISK_SECTORS.to_le_bytes());
    out[8..12].copy_from_slice(&12u32.to_le_bytes()); // FixedMedia
    out[12..16].copy_from_slice(&1u32.to_le_bytes());
    out[16..20].copy_from_slice(&1u32.to_le_bytes());
    out[20..24].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    out
}

/// PARTITION_INFORMATION for one partition device.
pub fn partition_information(number: u8) -> Result<[u8; 32], Error> {
    let (start, length) = partition(number)?;
    let mut out = [0; 32];
    out[..8].copy_from_slice(&start.to_le_bytes());
    out[8..16].copy_from_slice(&length.to_le_bytes());
    out[20..24].copy_from_slice(&u32::from(number).to_le_bytes());
    out[26] = 1; // RecognizedPartition
    Ok(out)
}

impl Disk {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resident_bytes(&self) -> usize {
        self.pages.len() * PAGE as usize
    }

    fn range(number: u8, offset: u64, length: usize) -> Result<u64, Error> {
        let (start, size) = partition(number)?;
        if !offset.is_multiple_of(SECTOR) || !(length as u64).is_multiple_of(SECTOR) {
            return Err(Error::Misaligned);
        }
        if offset
            .checked_add(length as u64)
            .is_none_or(|end| end > size)
        {
            return Err(Error::EndOfPartition);
        }
        Ok(start + offset)
    }

    pub fn read(&self, number: u8, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let mut at = Self::range(number, offset, out.len())?;
        let mut done = 0;
        while done < out.len() {
            let within = (at % PAGE) as usize;
            let take = (PAGE as usize - within).min(out.len() - done);
            match self.pages.get(&(at / PAGE)) {
                Some(page) => out[done..done + take].copy_from_slice(&page[within..within + take]),
                None => out[done..done + take].fill(0),
            }
            done += take;
            at += take as u64;
        }
        Ok(())
    }

    /// Writes whole sectors; the budget is checked before any byte changes.
    /// Returns the format a FATX superblock at a cache partition's start
    /// describes.
    pub fn write(&mut self, number: u8, offset: u64, data: &[u8]) -> Result<Option<Format>, Error> {
        let start = Self::range(number, offset, data.len())?;
        let end = start + data.len() as u64;
        let new_pages = (start / PAGE..end.div_ceil(PAGE))
            .filter(|page| !self.pages.contains_key(page))
            .count();
        if self.pages.len() + new_pages > MAX_RAW_BYTES / PAGE as usize {
            return Err(Error::LimitExceeded);
        }
        let mut at = start;
        let mut done = 0;
        while done < data.len() {
            let within = (at % PAGE) as usize;
            let take = (PAGE as usize - within).min(data.len() - done);
            let page = self
                .pages
                .entry(at / PAGE)
                .or_insert_with(|| Box::new([0; PAGE as usize]));
            page[within..within + take].copy_from_slice(&data[done..done + take]);
            done += take;
            at += take as u64;
        }
        if !(3..=5).contains(&number) || offset != 0 || data.len() < 16 || &data[..4] != b"FATX" {
            return Ok(None);
        }
        let volume_id = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let sectors_per_cluster = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Ok(None);
        }
        let (_, size) = partition(number)?;
        let cluster = u64::from(sectors_per_cluster) * SECTOR;
        // FATX: a 16-bit FAT below 0xfff0 clusters, else 32-bit; each FAT is
        // rounded up to 4 KiB and follows the 4 KiB superblock.
        let raw_clusters = (size - PAGE) / cluster;
        let entry = if raw_clusters < 0xfff0 { 2 } else { 4 };
        let fat = (raw_clusters * entry).div_ceil(PAGE) * PAGE;
        Ok(Some(Format {
            partition: number,
            volume_id,
            sectors_per_cluster,
            clusters: (size - PAGE - fat) / cluster,
        }))
    }
}
