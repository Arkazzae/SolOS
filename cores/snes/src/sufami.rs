//! Bandai Sufami Turbo base cassette (PT-923). The console's reset vectors
//! come from the base. Mini cartridges have their own header at offset zero.
//! See fullsnes, Sufami Turbo ROM/RAM Headers, and the ares ST-LOROM map.

use super::{Cart, CartridgeInfo, Chip, Error, Mapper, Region, identity_parts, strip_copier};

const BASE: usize = 0x40000;
const WINDOW: usize = 0x100000;
const ID: &[u8] = b"BANDAI SFC-ADX";

fn is_base(image: &[u8]) -> bool {
    image.starts_with(ID)
        && image
            .get(16..)
            .is_some_and(|s| s.starts_with(b"SFC-ADX BACKUP"))
}

#[derive(Clone, Copy, Default)]
struct Slot {
    rom_offset: usize,
    rom_len: usize,
    ram_offset: usize,
    ram_len: usize,
}

#[derive(Clone)]
pub(super) struct Sufami {
    slots: [Slot; 2],
}

impl crate::Snes {
    /// Start a Sufami Turbo game with the 256 KiB base ROM and, optionally,
    /// another game in slot B. Battery data holds slot A followed by slot B.
    pub fn sufami_turbo(bios: &[u8], slot_a: &[u8], slot_b: Option<&[u8]>) -> Result<Self, Error> {
        Self::from_cart(Sufami::cart(strip_copier(bios), [Some(slot_a), slot_b])?)
    }

    /// Byte lengths of the two SRAMs, in the order used by save_data().
    pub fn sufami_ram_sizes(&self) -> Option<[usize; 2]> {
        match &self.bus.cart.chip {
            Chip::Sufami(board) => Some(board.slots.map(|slot| slot.ram_len)),
            _ => None,
        }
    }
}

impl Sufami {
    pub(super) fn detect(rom: &[u8], firmware: Option<&[u8]>) -> Option<Result<Cart, Error>> {
        if !rom.starts_with(ID) {
            return None;
        }
        if !is_base(rom) {
            return Some(match firmware {
                Some(bios) => Self::cart(strip_copier(bios), [Some(rom), None]),
                None => Err(Error::MissingFirmware("sufami")),
            });
        }
        // Older dumps include the base mirrored to 1 MiB and one or two
        // games at whole-MiB boundaries, often with their own mirrors.
        if rom.len() > WINDOW * 3 || (rom.len() < WINDOW && rom.len() != BASE) {
            return Some(Err(Error::InvalidRom));
        }
        let game = |start: usize| {
            rom.get(start..rom.len().min(start + WINDOW))
                .filter(|r| !r.is_empty())
        };
        Some(Self::cart(&rom[..BASE], [game(WINDOW), game(2 * WINDOW)]))
    }

    fn cart(bios: &[u8], games: [Option<&[u8]>; 2]) -> Result<Cart, Error> {
        if bios.len() != BASE || !is_base(bios) {
            return Err(Error::BadFirmware);
        }
        let mut rom = bios.to_vec();
        let mut ram_bytes = 0;
        let mut slots = [Slot::default(); 2];
        let mut title = String::from("Sufami Turbo");
        for (i, game) in games.into_iter().enumerate() {
            let Some(game) = game.map(strip_copier) else {
                continue;
            };
            if game.len() < 64 || game.len() > WINDOW || !game.starts_with(ID) || is_base(game) {
                return Err(Error::InvalidRom);
            }
            let size = usize::from(game[0x36]) * 128 * 1024;
            let save = usize::from(game[0x37]) * 2048;
            if size == 0 || size > game.len() || save > 128 * 1024 {
                return Err(Error::InvalidRom);
            }
            if i == 0 {
                title = String::from_utf8_lossy(&game[16..30])
                    .trim_end_matches([' ', '\0'])
                    .to_owned();
            }
            slots[i] = Slot {
                rom_offset: rom.len(),
                rom_len: size,
                ram_offset: ram_bytes,
                ram_len: save,
            };
            rom.extend_from_slice(&game[..size]);
            ram_bytes += save;
        }
        Ok(Cart {
            info: CartridgeInfo {
                title,
                mapper: Mapper::SufamiTurbo,
                region: Region::Ntsc,
                rom_bytes: rom.len(),
                ram_bytes,
                fast_rom: true,
                battery: ram_bytes != 0,
                firmware: Some("sufami"),
            },
            hash: identity_parts(&[&rom]),
            chip: Chip::Sufami(Box::new(Self { slots })),
            rom,
            ram: vec![0; ram_bytes],
            rtc: None,
        })
    }

    fn offset(addr: u32) -> usize {
        ((addr as usize >> 16) & 31) << 15 | (addr as usize & 0x7fff)
    }

    fn ram_index(&self, addr: u32) -> Option<usize> {
        let slot = self.slots[((addr >> 20) & 1) as usize];
        (slot.ram_len != 0).then(|| slot.ram_offset + Self::offset(addr) % slot.ram_len)
    }

    pub(super) fn read(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        // A23 and A15 are not wired to the adapter. The system bus
        // claims the lower halves of banks 00-3F before the adapter.
        let bank = (addr >> 16) & 0x7f;
        if bank < 0x40 && addr & 0x8000 == 0 {
            return None;
        }
        match bank {
            0..=0x1f => Some(rom[Self::offset(addr) & (BASE - 1)]),
            0x20..=0x5f => {
                let slot = self.slots[usize::from(bank >= 0x40)];
                (slot.rom_len != 0)
                    .then(|| rom[slot.rom_offset + Self::offset(addr) % slot.rom_len])
            }
            _ => self.ram_index(addr).map(|i| ram[i]),
        }
    }

    pub(super) fn write(&self, addr: u32, value: u8, ram: &mut [u8]) {
        if addr & 0x600000 == 0x600000
            && let Some(i) = self.ram_index(addr)
        {
            ram[i] = value;
        }
    }
}

#[cfg(test)]
#[path = "sufami_tests.rs"]
mod tests;
