//! Metal Combat's OBC1 redirects five bytes of its battery RAM to a sprite
//! in one of two OAM tables. The selectors themselves live in the same RAM,
//! so loading SRAM or a state also restores the mapping (fullsnes, OBC1).

use crate::cart::mirror;

fn window(addr: u32) -> bool {
    match (addr >> 16) & 0x7f {
        0..=0x3f => addr & 0xe000 == 0x6000,
        0x70..=0x71 => addr & 0x6000 == 0x6000,
        _ => false,
    }
}

fn index(addr: u32, ram: &[u8]) -> usize {
    let offset = addr as usize & 0x1fff;
    let base = if ram[0x1ff5] & 1 == 0 { 0x1c00 } else { 0x1800 };
    let sprite = usize::from(ram[0x1ff6] & 0x7f);
    match offset {
        0x1ff0..=0x1ff3 => base + sprite * 4 + (offset & 3),
        0x1ff4 => base + 0x200 + sprite / 4,
        _ => offset,
    }
}

pub fn read(addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
    if window(addr) {
        Some(ram[index(addr, ram)])
    } else if addr & 0x408000 == 0x8000 {
        let offset = ((addr as usize >> 16) & 63) * 0x8000 + (addr as usize & 0x7fff);
        Some(rom[mirror(offset, rom.len())])
    } else {
        None
    }
}

pub fn write(addr: u32, value: u8, ram: &mut [u8]) {
    if window(addr) {
        let i = index(addr, ram);
        // 7ff4 reads all four sprites' high bits, but writes only one pair.
        ram[i] = if addr & 0x1fff == 0x1ff4 {
            let shift = (ram[0x1ff6] & 3) * 2;
            ram[i] & !(3 << shift) | (value & 3) << shift
        } else {
            value
        };
    }
}
