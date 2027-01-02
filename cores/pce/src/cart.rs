//! HuCards: ROM mapped into banks $00-$7F, how a card smaller than 1 MiB answers on all of them, and the two
//! boards with something more on them (Street Fighter II's bank switch and Populous's RAM).

use crate::Error;
use savestate::state;
use std::sync::Arc;

/// A bank is 8 KiB, and the mirroring of a card is decided in blocks of 128 KiB.
const BLOCK: usize = 0x2_0000;
/// The bank switch of Street Fighter II' Champion Edition (2.5 MiB), the only commercial card over 1 MiB; a homebrew
/// card over 1 MiB uses the same one. Nothing bigger exists.
const SF2_SIZE: usize = 0x28_0000;
const ONE_MIB: usize = 0x10_0000;
/// Populous has 32 KiB of RAM at banks $40-$43.
const POPULOUS_RAM: std::ops::Range<u32> = 0x8_0000..0x8_8000;

#[derive(Clone)]
pub struct Cart {
    rom: Arc<[u8]>,
    /// Where each of the 128 banks is in the ROM.
    map: [u32; 128],
    is_sf2: bool,
    is_populous: bool,
    /// Which 512 KiB of Street Fighter II sits at banks $40-$7F.
    sf2_bank: u8,
    pub ram: Vec<u8>,
    pub hash: u64,
    /// The dump's bytes were bit-reversed, which is how a TurboGrafx card is wired: an American card.
    pub reversed: bool,
}

state!(Cart { sf2_bank, ram });

/// The file's 128 KiB blocks for each eighth of the 1 MiB a card answers on. A card with a number of blocks that is
/// not a power of two is wired by its address lines, as MAME's `rom_map_setup` sets them out; a 384 KiB one is the
/// common case and answers with its first 256 KiB twice and its last 128 KiB four times.
fn blocks(size: usize) -> [usize; 8] {
    match size {
        0x6_0000 => return [0, 1, 0, 1, 2, 2, 2, 2],
        0x3_0000 => return [0, 1, 2, 2, 0, 1, 2, 2],
        _ => {}
    }
    let mut map = [0; 8];
    let mut filled = (size / BLOCK).clamp(1, 8);
    for (i, block) in map.iter_mut().enumerate().take(filled) {
        *block = i;
    }
    while !filled.is_multiple_of(8) {
        let mut j = 0;
        while !filled.is_multiple_of(8 >> j) && j < 3 {
            j += 1;
        }
        let repeat = filled % (8 >> (j - 1));
        for k in 0..repeat {
            map[filled + k] = map[filled + k - repeat];
        }
        filled += repeat;
    }
    map
}

impl Cart {
    pub fn parse(file: &[u8]) -> Result<Self, Error> {
        // A copier's header makes a dump 512 bytes longer than a whole number of banks.
        let image = if file.len() % 0x2000 == 512 { &file[512..] } else { file };
        if image.len() < 0x2000 || image.len() > SF2_SIZE {
            return Err(Error::NotRom);
        }
        let mut rom = image.to_vec();
        // The reset vector is at the top of bank 0 and points into the top of the address space, so its high byte is
        // at least $E0. A dump where it is not has every byte's bits reversed.
        let reversed = rom[0x1fff] < 0xe0;
        if reversed {
            rom.iter_mut().for_each(|byte| *byte = byte.reverse_bits());
        }
        let is_sf2 = rom.len() > ONE_MIB;
        let is_populous = rom.get(0x1f26..0x1f2e) == Some(b"POPULOUS");
        let block = blocks(rom.len());
        let mut map = [0; 128];
        for (bank, entry) in map.iter_mut().enumerate() {
            let offset = block[bank >> 4] * BLOCK + ((bank & 15) << 13);
            *entry = (offset % rom.len()) as u32;
        }
        let hash = Self::hash(&rom);
        let ram = vec![0; if is_populous { 0x8000 } else { 0 }];
        Ok(Self { rom: rom.into(), map, is_sf2, is_populous, sf2_bank: 0, ram, hash, reversed })
    }

    pub fn hash(image: &[u8]) -> u64 {
        image.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
    }

    pub fn reset(&mut self) {
        self.sf2_bank = 0;
    }

    pub fn has_ram(&self) -> bool {
        self.is_populous
    }

    pub fn validate(&self) -> bool {
        self.sf2_bank < 4
    }

    #[inline(always)]
    pub fn read(&self, addr: u32) -> u8 {
        let bank = (addr >> 13) as usize & 0x7f;
        if self.is_sf2 && bank >= 0x40 {
            let offset = 0x8_0000 + usize::from(self.sf2_bank) * 0x8_0000 + ((bank - 0x40) << 13);
            return self.rom[(offset + (addr as usize & 0x1fff)) % self.rom.len()];
        }
        if self.is_populous && POPULOUS_RAM.contains(&addr) {
            return self.ram[(addr & 0x7fff) as usize];
        }
        let offset = self.map[bank] as usize + (addr as usize & 0x1fff);
        // A card with less than a bank's worth left (a size no real card has) repeats.
        *self.rom.get(offset).unwrap_or(&0xff)
    }

    pub fn write(&mut self, addr: u32, value: u8) {
        if self.is_sf2 && (0x1ff0..=0x1ff3).contains(&addr) {
            self.sf2_bank = (addr & 3) as u8;
        } else if self.is_populous && POPULOUS_RAM.contains(&addr) {
            self.ram[(addr & 0x7fff) as usize] = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(size: usize) -> Vec<u8> {
        let mut rom = vec![0u8; size];
        for (i, block) in rom.chunks_mut(0x2000).enumerate() {
            block[0] = i as u8;
            block[1] = (i >> 8) as u8;
        }
        rom[0x1fff] = 0xe0;
        rom
    }

    fn bank(cart: &Cart, bank: u32) -> usize {
        usize::from(cart.read(bank << 13)) | usize::from(cart.read((bank << 13) | 1)) << 8
    }

    #[test]
    fn small_cards_mirror_by_their_size() {
        for size in [0x4000, 0x8000, 0x1_0000, 0x4_0000, 0x8_0000] {
            let cart = Cart::parse(&image(size)).unwrap();
            let banks = size / 0x2000;
            for b in 0..128 {
                assert_eq!(bank(&cart, b), b as usize % banks, "size {size:#x} bank {b}");
            }
        }
    }

    #[test]
    fn a_384k_card_has_its_address_lines_split() {
        let cart = Cart::parse(&image(0x6_0000)).unwrap();
        // The first 256 KiB twice, then the last 128 KiB four times.
        assert_eq!(bank(&cart, 0x00), 0);
        assert_eq!(bank(&cart, 0x1f), 0x1f);
        assert_eq!(bank(&cart, 0x20), 0);
        assert_eq!(bank(&cart, 0x3f), 0x1f);
        for b in [0x40, 0x50, 0x60, 0x70] {
            assert_eq!(bank(&cart, b), 0x20);
            assert_eq!(bank(&cart, b + 15), 0x2f);
        }
    }

    #[test]
    fn a_header_is_dropped_and_a_reversed_dump_is_turned_round() {
        let mut file = vec![0xaa; 512];
        file.extend(image(0x8000));
        let cart = Cart::parse(&file).unwrap();
        assert_eq!(bank(&cart, 3), 3);
        assert!(!cart.reversed);

        let mut reversed = image(0x8000);
        reversed.iter_mut().for_each(|b| *b = b.reverse_bits());
        let cart = Cart::parse(&reversed).unwrap();
        assert!(cart.reversed);
        assert_eq!(bank(&cart, 2), 2);
    }

    #[test]
    fn street_fighter_switches_its_upper_half() {
        let mut cart = Cart::parse(&image(SF2_SIZE)).unwrap();
        assert_eq!(bank(&cart, 0), 0);
        assert_eq!(bank(&cart, 0x40), 0x40);
        cart.write(0x1ff2, 0);
        assert_eq!(bank(&cart, 0x40), 0x40 + 2 * 0x40);
        assert_eq!(bank(&cart, 0x7f), 0x7f + 2 * 0x40);
        // The fixed half does not move.
        assert_eq!(bank(&cart, 0x3f), 0x3f);
    }

    #[test]
    fn too_short_a_file_is_not_a_card() {
        assert_eq!(Cart::parse(&[0; 100]).err(), Some(Error::NotRom));
    }
}
