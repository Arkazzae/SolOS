//! A .zip's central directory and members, stored or deflated: what ROM sets are packed with.
//! The end-of-archive records say where the directory is; a member's sizes and CRC come from it,
//! so a file written to a stream, with its sizes after its data, reads the same.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::{MOST, Member};

const END: u32 = 0x0605_4b50;
const DIRECTORY: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;
const END_SIZE: usize = 22;
const DIRECTORY_SIZE: usize = 46;
const LOCAL_SIZE: usize = 30;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;

/// A member, with where and how its bytes are.
pub struct Entry {
    pub member: Member,
    method: u16,
    encrypted: bool,
    packed: u64,
    crc: u32,
    offset: u64,
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn at(file: &mut File, offset: u64, bytes: &mut [u8]) -> Result<(), String> {
    file.seek(SeekFrom::Start(offset)).and_then(|_| file.read_exact(bytes)).map_err(|e| e.to_string())
}

/// The members of a .zip, directories left out. A zip64 one is refused: it is over 4 GB, far
/// more than a cartridge.
pub fn entries(file: &mut File) -> Result<Vec<Entry>, String> {
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let tail_size = size.min((END_SIZE + usize::from(u16::MAX)) as u64) as usize;
    let mut tail = vec![0; tail_size];
    at(file, size - tail_size as u64, &mut tail)?;
    // The record is the last with its signature and a comment reaching exactly the file's end.
    let fits = |&i: &usize| u32_at(&tail, i) == END && i + END_SIZE + usize::from(u16_at(&tail, i + 20)) == tail.len();
    let end = (0..=tail.len().saturating_sub(END_SIZE)).rev().find(fits).ok_or("not a zip: no end of archive")?;
    let (count, length, start) = (u16_at(&tail, end + 10), u32_at(&tail, end + 12), u32_at(&tail, end + 16));
    if count == u16::MAX || length == u32::MAX || start == u32::MAX {
        return Err("a zip64 archive, too big for a cartridge".into());
    }
    if u64::from(start) + u64::from(length) > size {
        return Err("a damaged zip: its directory is past its end".into());
    }
    let mut directory = vec![0; length as usize];
    at(file, u64::from(start), &mut directory)?;

    let mut found = Vec::new();
    let mut i = 0;
    while i + DIRECTORY_SIZE <= directory.len() && u32_at(&directory, i) == DIRECTORY {
        let record = &directory[i..];
        let (names, extra, comment) = (usize::from(u16_at(record, 28)), usize::from(u16_at(record, 30)), usize::from(u16_at(record, 32)));
        let name = record.get(DIRECTORY_SIZE..DIRECTORY_SIZE + names).ok_or("a damaged zip: a name past its directory")?;
        let name = String::from_utf8_lossy(name).replace('\\', "/");
        if !name.ends_with('/') {
            found.push(Entry {
                member: Member { name, size: u64::from(u32_at(record, 24)), index: found.len() },
                method: u16_at(record, 10),
                encrypted: u16_at(record, 8) & 1 != 0,
                packed: u64::from(u32_at(record, 20)),
                crc: u32_at(record, 16),
                offset: u64::from(u32_at(record, 42)),
            });
        }
        i += DIRECTORY_SIZE + names + extra + comment;
    }
    Ok(found)
}

/// A member's bytes, checked against its CRC.
pub fn read(file: &mut File, entry: &Entry) -> Result<Vec<u8>, String> {
    if entry.encrypted {
        return Err("it is encrypted".into());
    }
    if entry.member.size > MOST || entry.packed > MOST {
        return Err("too big for a cartridge".into());
    }
    let mut local = [0; LOCAL_SIZE];
    at(file, entry.offset, &mut local)?;
    if u32_at(&local, 0) != LOCAL {
        return Err("a damaged zip: no local header where its directory says".into());
    }
    let data = entry.offset + LOCAL_SIZE as u64 + u64::from(u16_at(&local, 26)) + u64::from(u16_at(&local, 28));
    let mut packed = vec![0; entry.packed as usize];
    at(file, data, &mut packed)?;
    let bytes = match entry.method {
        STORED => packed,
        DEFLATED => miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, MOST as usize)
            .map_err(|e| format!("a damaged zip: {:?}", e.status))?,
        method => return Err(format!("packed in a way not read here (zip method {method})")),
    };
    if bytes.len() as u64 != entry.member.size || crc32fast::hash(&bytes) != entry.crc {
        return Err("a damaged zip: its CRC does not match".into());
    }
    Ok(bytes)
}
