//! The 128 KB flash chip a console's settings live in, made fresh: the factory partition with the region, and
//! the system configuration block a game asks the BIOS for (language, audio, the date). The BIOS's flash
//! calls (info, read, write, delete) work on it.

use crate::machine::FLASH_SIZE;

/// The five partitions: offset and size. 0 is the factory settings, 1 reserved, 2 and 4 block allocated
/// (the system settings, and game saves), 3 the game settings.
pub const PARTITIONS: [(u32, u32); 5] = [(0x1A000, 0x2000), (0x18000, 0x2000), (0x1C000, 0x4000), (0x10000, 0x8000), (0x00000, 0x10000)];

/// The ID of a console that is nobody's: the boot ROM copies it to 0x8C000068.
pub const SYSTEM_ID: [u8; 8] = [0x53, 0x4F, 0x4C, 0x30, 0x30, 0x30, 0x30, 0x31];

/// The languages the system configuration block holds.
pub const ENGLISH: u8 = 1;

/// CRC-16/CCITT as the flash blocks are checked: from 0xFFFF, inverted at the end.
fn crc(block: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &byte in block {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc ^ 0xFFFF
}

/// A flash for a console of `region` ('0' Japan, '1' USA, '2' Europe) with the given language and clock
/// (seconds since 1950).
pub fn generate(region: u8, language: u8, clock: u32) -> Vec<u8> {
    let mut flash = vec![0xFF; FLASH_SIZE];
    // Partition 0: the region as five digits ("00000" Japan, "00110" USA, "00220" Europe), the console's
    // 8-byte ID at +0x56, then the factory area's zeros.
    let (at, size) = PARTITIONS[0];
    flash[at as usize..(at + size) as usize].fill(0);
    flash[at as usize..at as usize + 5].copy_from_slice(&[b'0', b'0', region, region, b'0']);
    flash[at as usize + 0x56..at as usize + 0x5E].copy_from_slice(&SYSTEM_ID);
    // Partition 1 is all zeros.
    let (at, size) = PARTITIONS[1];
    flash[at as usize..(at + size) as usize].fill(0);
    // Partition 2, block 5: the system configuration, in the first block after the magic.
    let (at, size) = PARTITIONS[2];
    let at = at as usize;
    flash[at..at + 16].copy_from_slice(b"KATANA_FLASH____");
    flash[at + 16..at + 18].copy_from_slice(&2u16.to_le_bytes());
    let mut block = [0xFFu8; 64];
    block[0..2].copy_from_slice(&5u16.to_le_bytes());
    block[2..6].copy_from_slice(&clock.to_le_bytes());
    block[6] = 0; // unknown
    block[7] = language;
    block[8] = 0; // stereo
    block[9] = 1; // no auto-start
    block[10..14].fill(0);
    let sum = crc(&block[..62]);
    block[62..64].copy_from_slice(&sum.to_le_bytes());
    flash[at + 64 * 2..at + 64 * 3].copy_from_slice(&block);
    // The bitmap at the end of the partition: a cleared bit is a used block. User blocks 0 and 1 (physical 1
    // and 2) are, and the lookup starts from the block before the first unused one.
    let blocks = (size as usize / 64 + 511) & !511;
    let map = at + size as usize - blocks / 8;
    flash[map] = 0x3F;
    flash
}
