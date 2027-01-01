//! The part of ISO 9660 a Dreamcast disc needs: the primary volume descriptor, directories, and reading a file.
//! A GD-ROM's volume starts at the first sector of its high-density area, with IP.BIN as the system area; its
//! directory records give extents as absolute LBAs of the image (the root of Crazy Taxi is at 45020, four
//! sectors after the volume descriptor at 45016), not as FADs.

use crate::disc::{Disc, SECTOR};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The first sector, as an LBA.
    pub lba: u32,
    pub size: u32,
    pub directory: bool,
}

#[derive(Clone, Debug)]
pub struct Volume {
    pub label: String,
    root: Entry,
}

fn u32_le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl Volume {
    /// Reads the volume descriptor 16 sectors into the volume that starts at `start`.
    pub fn open(disc: &mut (impl Disc + ?Sized), start: u32) -> Option<Volume> {
        let mut sector = [0u8; SECTOR];
        for lba in start + 16..start + 32 {
            if !disc.read_data(lba, &mut sector) {
                return None;
            }
            if &sector[1..6] != b"CD001" {
                return None;
            }
            match sector[0] {
                1 => {
                    let label = String::from_utf8_lossy(&sector[40..72]).trim_end_matches([' ', '\0']).to_string();
                    let root = &sector[156..190];
                    return Some(Volume {
                        label,
                        root: Entry {
                            lba: u32_le(&root[2..6]),
                            size: u32_le(&root[10..14]),
                            directory: true,
                        },
                    });
                }
                255 => return None,
                _ => {}
            }
        }
        None
    }

    pub fn root(&self) -> Entry {
        self.root
    }

    /// The entries of a directory: name (without the `;1` version) and extent.
    pub fn list(&self, disc: &mut (impl Disc + ?Sized), dir: Entry) -> Vec<(String, Entry)> {
        let mut out = Vec::new();
        let mut sector = [0u8; SECTOR];
        for n in 0..dir.size.div_ceil(SECTOR as u32) {
            if !disc.read_data(dir.lba + n, &mut sector) {
                break;
            }
            let mut at = 0;
            while at < SECTOR {
                let len = sector[at] as usize;
                if len == 0 {
                    break; // records do not cross a sector; the rest of it is padding
                }
                if at + len > SECTOR || len < 34 {
                    return out;
                }
                let record = &sector[at..at + len];
                let name_len = record[32] as usize;
                if 33 + name_len <= len && name_len > 0 && !(name_len == 1 && record[33] <= 1) {
                    let name = String::from_utf8_lossy(&record[33..33 + name_len]);
                    let name = name.split(';').next().unwrap_or("").to_string();
                    out.push((
                        name,
                        Entry { lba: u32_le(&record[2..6]), size: u32_le(&record[10..14]), directory: record[25] & 2 != 0 },
                    ));
                }
                at += len;
            }
        }
        out
    }

    /// A file or directory by path from the root, names compared without regard to case.
    pub fn find(&self, disc: &mut (impl Disc + ?Sized), path: &str) -> Option<Entry> {
        let mut at = self.root;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !at.directory {
                return None;
            }
            at = self.list(disc, at).into_iter().find(|(name, _)| name.eq_ignore_ascii_case(part))?.1;
        }
        Some(at)
    }

    /// A file's bytes.
    pub fn read(&self, disc: &mut (impl Disc + ?Sized), file: Entry) -> Option<Vec<u8>> {
        let mut data = Vec::with_capacity(file.size as usize);
        let mut sector = [0u8; SECTOR];
        for n in 0..file.size.div_ceil(SECTOR as u32) {
            if !disc.read_data(file.lba + n, &mut sector) {
                return None;
            }
            data.extend_from_slice(&sector);
        }
        data.truncate(file.size as usize);
        Some(data)
    }
}
