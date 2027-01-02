//! A78 header, linear ROM and SuperGame boards.

use savestate::state;

const BANK: usize = 0x4000;

/// Wiring of the $4000–$7fff window.
#[derive(Clone, Copy, PartialEq)]
enum Low {
    Unmapped,
    Ram,
    Prefix,
    Penultimate,
}

#[derive(Clone)]
pub(super) struct Cartridge {
    rom: Box<[u8]>,
    low: Low,
    mask: u8, // zero for linear ROM
    bank: u8,
    ram: Vec<u8>,
}

state!(Cartridge { bank, ram });

impl Cartridge {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        let (rom, switched, low) = if image.get(1..10) == Some(b"ATARI7800") {
            let (h, rom) = image.split_at_checked(128).ok_or("truncated A78 header")?;
            if u32::from_be_bytes(h[49..53].try_into().unwrap()) as usize != rom.len() {
                return Err("A78 payload length disagrees with header".into());
            }
            if h[57] & 1 != 0 {
                return Err("only NTSC Atari 7800 cartridges are supported".into());
            }
            // V4 replaces the two legacy cart-type bytes. Reject other
            // wiring instead of silently running it against a linear ROM.
            let (switched, low) = match h[0] {
                1..=3 => match u16::from_be_bytes([h[53], h[54]]) {
                    0 => (false, Low::Unmapped),
                    4 => (false, Low::Ram),
                    2 => (true, Low::Unmapped),
                    6 => (true, Low::Ram),
                    10 => (true, Low::Prefix),
                    18 => (true, Low::Penultimate),
                    _ => return Err("unsupported A78 cartridge hardware".into()),
                },
                4 => {
                    if h[66..70] != [0; 4] {
                        return Err("unsupported A78 expansion audio or interrupts".into());
                    }
                    match (h[64], h[65]) {
                        (0, 0) => (false, Low::Unmapped),
                        (0, 1) => (false, Low::Ram),
                        (1, 0) => (true, Low::Unmapped),
                        (1, 1) => (true, Low::Ram),
                        (1, 4) => (true, Low::Prefix),
                        (1, 5) => (true, Low::Penultimate),
                        _ => return Err("unsupported A78 mapper or memory option".into()),
                    }
                }
                _ => return Err("unsupported A78 header version".into()),
            };
            (rom, switched, low)
        } else {
            // Explicitly selected headerless homebrew. Do not guess banking.
            if !matches!(image.len(), 4096 | 8192 | 16384 | 32768 | 49152) {
                return Err("expected an A78 image or a linear Atari 7800 ROM".into());
            }
            (image, false, Low::Unmapped)
        };

        let mask = if switched {
            let banks = rom.len() / BANK;
            let prefix = usize::from(low == Low::Prefix);
            if !rom.len().is_multiple_of(BANK) || !matches!(banks.checked_sub(prefix), Some(4 | 8 | 16 | 32))
            {
                return Err("invalid SuperGame ROM size".into());
            }
            (banks - prefix - 1) as u8
        } else {
            let max = if low == Low::Ram { 2 * BANK } else { 3 * BANK };
            if !(4096..=max).contains(&rom.len()) || !rom.len().is_multiple_of(1024) {
                return Err("invalid linear Atari 7800 ROM size".into());
            }
            0
        };
        Ok(Self {
            rom: rom.into(),
            low,
            mask,
            bank: 0,
            ram: if low == Low::Ram {
                vec![0; BANK]
            } else {
                Vec::new()
            },
        })
    }

    pub fn valid(&self) -> bool {
        self.bank <= self.mask
    }

    pub fn read(&self, addr: u16) -> u8 {
        let offset = usize::from(addr) & (BANK - 1);
        if addr < 0x8000 && self.low == Low::Ram {
            return self.ram[offset];
        }
        if self.mask == 0 {
            let base = 0x10000 - self.rom.len();
            return if usize::from(addr) < base {
                0xff
            } else {
                self.rom[usize::from(addr) - base]
            };
        }

        let block = match addr {
            0xc000.. => self.rom.len() / BANK - 1,
            0x8000.. => usize::from(self.bank) + usize::from(self.low == Low::Prefix),
            _ if self.low == Low::Prefix => 0,
            _ if self.low == Low::Penultimate => self.rom.len() / BANK - 2,
            _ => return 0xff,
        };
        self.rom[block * BANK + offset]
    }

    pub fn write(&mut self, addr: u16, data: u8) {
        match addr {
            0x4000..=0x7fff if self.low == Low::Ram => self.ram[usize::from(addr - 0x4000)] = data,
            0x8000..=0xbfff => self.bank = data & self.mask,
            _ => {}
        }
    }
}
