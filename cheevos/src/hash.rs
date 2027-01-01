//! A game's hash as RetroAchievements knows its dump (rcheevos's src/hash, rc_hash_rom.c): the MD5 of
//! the cartridge as the console sees it, so a set is found whatever the file's name or the dumper's
//! header. Sol's consoles with one:
//!
//! - NES: the file without its iNES (or a disk's fwNES FDS) header of 16 bytes;
//! - SNES: the file without a copier's header of 512 bytes, which a size of 8 KB × n + 512 tells;
//! - Game Boy, Game Boy Color, Game Boy Advance: the whole file;
//! - Nintendo DS: the card header, both programs and the icon block.
//! - N64: the cartridge in its own byte order (.z64) whatever the file's (.v64 swaps each 16-bit half,
//!   .n64 each 32-bit word), told by the first byte; a 64DD disk (.ndd) as it is.
//!
//! - PlayStation: the disc's boot program and its name (a CHD, a .cue or an .m3u), in `disc`.
//!
//! At most 64 MB of a file are hashed, as rcheevos does.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::md5::Md5;

/// The bytes of a file hashed at most.
const MOST: u64 = 64 << 20;

/// What a console's dumps are hashed by, for the consoles Sol has (by Sol's names for them).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rule {
    /// Without a 16-byte header starting NES\x1a or FDS\x1a.
    Nes,
    /// Without a 512-byte copier's header.
    Snes,
    Whole,
    N64,
}

fn rule(sys: &str) -> Option<Rule> {
    match sys {
        "nes" => Some(Rule::Nes),
        "snes" => Some(Rule::Snes),
        "gb" | "gbc" | "gba" => Some(Rule::Whole),
        "n64" => Some(Rule::N64),
        _ => None,
    }
}

/// Whether RetroAchievements' hash of a console's games is known here.
pub fn hashes(sys: &str) -> bool {
    rule(sys).is_some() || matches!(sys, "ps1" | "nds")
}

/// A game file's hash, None for a console with none or for a file that is not one of its
/// cartridges (an N64 file of no known byte order).
pub fn file(sys: &str, path: &Path) -> io::Result<Option<String>> {
    // The PlayStation's is of its program on the disc, found through the disc's file system.
    if sys == "ps1" {
        return Ok(crate::disc::file(path));
    }
    if sys == "nds" {
        return nds(&mut File::open(path)?);
    }
    let Some(rule) = rule(sys) else { return Ok(None) };
    // A cartridge in an archive: what is hashed is the game, not the archive.
    if path.file_name().is_some_and(|name| archive::is_archive(&name.to_string_lossy())) {
        return archive::read_game(path, sys).map(|rom| bytes(sys, &rom)).map_err(io::Error::other);
    }
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut head = [0u8; 16];
    let got = fill(&mut file, &mut head)?;
    let skip = skipped(rule, &head[..got], size);
    let Some(order) = order(rule, &head[..got]) else { return Ok(None) };
    let mut md5 = Md5::new();
    let mut left = size.min(MOST).saturating_sub(skip as u64);
    let feed = |bytes: &mut [u8], md5: &mut Md5| {
        swap(order, bytes);
        md5.update(bytes);
    };
    if skip < got {
        let mut first = head[skip..got].to_vec();
        let take = (first.len() as u64).min(left) as usize;
        left -= take as u64;
        feed(&mut first[..take], &mut md5);
    } else if skip > got {
        io::copy(&mut (&mut file).take((skip - got) as u64), &mut io::sink())?;
    }
    let mut buf = vec![0u8; 1 << 16];
    while left > 0 {
        let want = (buf.len() as u64).min(left) as usize;
        let n = fill(&mut file, &mut buf[..want])?;
        if n == 0 {
            break;
        }
        left -= n as u64;
        feed(&mut buf[..n], &mut md5);
    }
    Ok(Some(md5.hex()))
}

/// The Nintendo DS card identity used by rc_hash_nintendo_ds. Read the
/// two executable ranges in CPU order even when their offsets are reversed.
/// A truncated program is invalid. Short icon blocks are padded with zeroes.
fn nds(reader: &mut (impl Read + Seek)) -> io::Result<Option<String>> {
    let mut header = [0; 512];
    if fill(reader, &mut header)? != header.len() {
        return Ok(None);
    }
    let mut base = 0u64;
    if header[..4] == [0x2e, 0, 0, 0xea] && header[0xb0..0xb4] == [0x44, 0x46, 0x96, 0] {
        base = 512;
        if fill(reader, &mut header)? != header.len() {
            return Ok(None);
        }
    }
    let field = |at| u64::from(u32::from_le_bytes(header[at..at + 4].try_into().unwrap()));
    if field(0x2c) + field(0x3c) > 16 << 20 {
        return Ok(None);
    }
    let mut md5 = Md5::new();
    md5.update(&header[..0x160]);
    let mut block = [0; 8192];
    for at in [0x20, 0x30] {
        reader.seek(SeekFrom::Start(base + field(at)))?;
        let mut left = field(at + 12);
        while left > 0 {
            let n = left.min(block.len() as u64) as usize;
            if fill(reader, &mut block[..n])? != n {
                return Ok(None);
            }
            md5.update(&block[..n]);
            left -= n as u64;
        }
    }
    reader.seek(SeekFrom::Start(base + field(0x68)))?;
    let mut icon = [0; 0xa00];
    fill(reader, &mut icon)?;
    md5.update(&icon);
    Ok(Some(md5.hex()))
}

/// A whole dump's hash from its bytes, as file() hashes it.
pub fn bytes(sys: &str, data: &[u8]) -> Option<String> {
    if sys == "nds" {
        return nds(&mut io::Cursor::new(data)).ok().flatten();
    }
    let rule = rule(sys)?;
    let order = order(rule, data)?;
    let data = &data[..data.len().min(MOST as usize)];
    let mut data = data[skipped(rule, data, data.len() as u64)..].to_vec();
    swap(order, &mut data);
    let mut md5 = Md5::new();
    md5.update(&data);
    Some(md5.hex())
}

/// The bytes of a header left out at the start: head is the file's first 16 (fewer for a smaller
/// file), size its length.
fn skipped(rule: Rule, head: &[u8], size: u64) -> usize {
    match rule {
        Rule::Nes if size > 16 && (head.starts_with(b"NES\x1a") || head.starts_with(b"FDS\x1a")) => 16,
        Rule::Snes if size % 0x2000 == 512 => 512,
        _ => 0,
    }
}

/// How an N64 file's bytes are ordered, by its first; None for a file of none known.
#[derive(Clone, Copy, PartialEq)]
enum Order {
    AsIs,
    /// .v64: each 16-bit half's bytes swapped.
    Swap16,
    /// .n64: each 32-bit word's bytes reversed.
    Swap32,
}

fn order(rule: Rule, head: &[u8]) -> Option<Order> {
    if rule != Rule::N64 {
        return Some(Order::AsIs);
    }
    match head.first()? {
        0x80 | 0xe8 | 0x22 => Some(Order::AsIs),
        0x37 => Some(Order::Swap16),
        0x40 => Some(Order::Swap32),
        _ => None,
    }
}

/// Bytes in the cartridge's own order. Pieces start on a multiple of 4 bytes of the file, as file()
/// reads them (16, then 64 KB at a time).
fn swap(order: Order, bytes: &mut [u8]) {
    match order {
        Order::AsIs => {}
        Order::Swap16 => bytes.chunks_exact_mut(2).for_each(|p| p.swap(0, 1)),
        Order::Swap32 => bytes.chunks_exact_mut(4).for_each(|w| w.reverse()),
    }
}

/// Reads until buf is full or the file ends.
fn fill(file: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match file.read(&mut buf[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A cartridge in an archive is hashed as the cartridge, header left out as in its file.
    #[test]
    fn a_game_in_an_archive_is_hashed_as_its_file() {
        let dir = std::env::temp_dir().join(format!("cheevos-archive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut rom = b"NES\x1a\x01\x01\0\0\0\0\0\0\0\0\0\0".to_vec();
        rom.extend((0..40_000u32).map(|i| (i * 13) as u8));
        std::fs::write(dir.join("Game.nes"), &rom).unwrap();
        std::fs::write(dir.join("Game.zip"), archive::zip(&[("Game.nes", &rom)], true)).unwrap();
        let plain = file("nes", &dir.join("Game.nes")).unwrap().unwrap();
        assert_eq!(file("nes", &dir.join("Game.zip")).unwrap().unwrap(), plain);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// rcheevos's test/hash/hash_data.c fill_image: the same pseudo-random bytes for a size.
    pub(crate) fn fill_image(size: usize) -> Vec<u8> {
        let mut image = Vec::with_capacity(size);
        let mut seed = (size ^ (size >> 8) ^ (size.wrapping_sub(1).wrapping_mul(25387))) as i32;
        let mut left = size;
        while left > 0 {
            let s = seed as u32;
            let (mut count, value) = match s & 0xff {
                0 => {
                    let count = ((s >> 8) & 0x3f) & !(left as u32 & 0x0f);
                    (if count == 0 { 1 } else { count }, 0u8)
                }
                1 => (((s >> 8) & 0x07) + 1, (s >> 16) as u8),
                2 => (((s >> 8) & 0x03) + 1, (s >> 16) as u8 ^ 0xff),
                3 => (((s >> 8) & 0x03) + 1, (s >> 16) as u8 ^ 0xa5),
                4 => (((s >> 8) & 0x03) + 1, (s >> 16) as u8 ^ 0xc3),
                5 => (((s >> 8) & 0x03) + 1, (s >> 16) as u8 ^ 0x96),
                6 | 7 => (((s >> 8) & 0x03) + 1, (s >> 16) as u8 ^ 0x78),
                _ => (1, ((s >> 8) ^ (s >> 16)) as u8),
            };
            loop {
                image.push(value);
                left -= 1;
                count -= 1;
                if left == 0 || count == 0 {
                    break;
                }
            }
            seed = (seed.wrapping_mul(0x41C64E6D).wrapping_add(12345)) & 0x7FFFFFFF;
        }
        image
    }

    /// rcheevos's test_rc_hash_rom.c generate_nes_file.
    fn nes_file(kb: usize, header: bool) -> Vec<u8> {
        let mut image = if header { vec![b'N', b'E', b'S', 0x1a, (kb / 16) as u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] } else { vec![] };
        image.extend(fill_image(kb * 1024));
        image
    }

    fn through_file(sys: &str, name: &str, data: &[u8]) -> Option<String> {
        let dir = std::env::temp_dir().join(format!("cheevos-hash-{}-{name}", std::process::id()));
        std::fs::write(&dir, data).unwrap();
        let hash = file(sys, &dir).unwrap();
        std::fs::remove_file(&dir).unwrap();
        hash
    }

    /// Each of rcheevos's vectors, from bytes and from a file.
    fn check(sys: &str, data: &[u8], want: &str) {
        assert_eq!(bytes(sys, data).as_deref(), Some(want), "{sys} from bytes");
        assert_eq!(through_file(sys, sys, data).as_deref(), Some(want), "{sys} from a file");
    }

    #[test]
    fn nes() {
        check("nes", &nes_file(32, false), "6a2305a2b6675a97ff792709be1ca857");
        check("nes", &nes_file(32, true), "6a2305a2b6675a97ff792709be1ca857");
        check("nes", &nes_file(256, false), "545d527301b8ae148153988d6c4fcb84");
    }

    #[test]
    fn snes_with_and_without_a_copiers_header() {
        check("snes", &fill_image(524288), "68f0f13b598e0b66461bc578375c3888");
        check("snes", &fill_image(524288 + 512), "258c93ebaca1c3f488ab48218e5e8d38");
    }

    #[test]
    fn game_boys_whole() {
        check("gb", &fill_image(131072), "a0f425b23200568132ba76b2405e3933");
        check("gbc", &fill_image(2097152), "cf86acf519625a25a17b1246975e90ae");
        check("gba", &fill_image(4194304), "a247ec8a8c42e18fcb80702dfadac14b");
    }

    /// The first 64 bytes of an N64 cartridge in each byte order (test_rc_hash_rom.c's).
    const Z64: [u8; 64] = [
        0x80, 0x37, 0x12, 0x40, 0x00, 0x00, 0x00, 0x0F, 0x80, 0x24, 0x60, 0x00, 0x00, 0x00, 0x14, 0x44, 0x63, 0x5A, 0x2B,
        0xFF, 0x8B, 0x02, 0x23, 0x26, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x53, 0x55, 0x50, 0x45, 0x52, 0x20,
        0x4D, 0x41, 0x52, 0x49, 0x4F, 0x20, 0x36, 0x34, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x4E, 0x53, 0x4D, 0x45, 0x00,
    ];

    #[test]
    fn n64_in_any_byte_order() {
        let v64: Vec<u8> = Z64.chunks(2).flat_map(|p| [p[1], p[0]]).collect();
        let n64: Vec<u8> = Z64.chunks(4).flat_map(|w| [w[3], w[2], w[1], w[0]]).collect();
        assert_eq!(&v64[..4], &[0x37, 0x80, 0x40, 0x12]);
        assert_eq!(&n64[..4], &[0x40, 0x12, 0x37, 0x80]);
        for data in [&Z64[..], &v64, &n64] {
            check("n64", data, "06096d7ce21cb6bcde38391534c4eb91");
        }
        // A bigger cartridge, so file() swaps its pieces past the first 16 bytes and across 64 KB.
        let big: Vec<u8> = Z64.iter().copied().chain(fill_image(200_000)).collect();
        let want = bytes("n64", &big).unwrap();
        let v64: Vec<u8> = big.chunks(2).flat_map(|p| [p[1], p[0]]).collect();
        let n64: Vec<u8> = big.chunks(4).flat_map(|w| w.iter().rev().copied().collect::<Vec<_>>()).collect();
        assert_eq!(through_file("n64", "v64", &v64), Some(want.clone()));
        assert_eq!(through_file("n64", "n64", &n64), Some(want));
        assert_eq!(bytes("n64", &[0x12; 64]), None);
    }

    #[test]
    fn ds_hash_uses_both_programs_and_pads_the_icon_block() {
        let mut card = vec![0; 0x501];
        for (at, word) in [(0x20, 0x400u32), (0x2c, 4), (0x30, 0x200), (0x3c, 4), (0x68, 0x500)] {
            card[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        card[0x200..0x204].copy_from_slice(b"arm7");
        card[0x400..0x404].copy_from_slice(b"arm9");
        card[0x500] = 9;
        let mut identity = card[..0x160].to_vec();
        identity.extend_from_slice(b"arm9arm7");
        identity.push(9);
        identity.extend([0; 0x9ff]);
        let want = crate::md5::hex(&identity);
        check("nds", &card, &want);
        let mut wrapped = vec![0; 512];
        wrapped[..4].copy_from_slice(&[0x2e, 0, 0, 0xea]);
        wrapped[0xb0..0xb4].copy_from_slice(&[0x44, 0x46, 0x96, 0]);
        wrapped.extend_from_slice(&card);
        check("nds", &wrapped, &want);
        assert!(bytes("nds", &card[..0x402]).is_none());
        card[0x2c..0x30].fill(0xff);
        assert!(bytes("nds", &card).is_none());
    }

    #[test]
    fn consoles_without_a_hash() {
        assert!(!hashes("pico8"));
        assert_eq!(bytes("ps1", &[0; 16]), None);
    }
}
