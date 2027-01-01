//! ICD2, the bridge between the two processors on an SGB cartridge.
//! See fullsnes "SNES Cart Super Gameboy", Pan Docs "Power-Up Sequence".
//! The handheld core skips boot, so deliver its six header packets here.
use super::{AddressMap, Cart, CartridgeInfo, Chip, Error, Mapper, Region};
use crate::{Snes, sgb::encode_row};
use savestate::state;

const FIELD: u64 = 456 * 154;
const SGB2_CLOCK: u64 = 20_971_520;

#[derive(Clone)]
pub(super) struct Icd {
    pub handheld: gb::Sgb,
    master: u64,
    oscillator: u64,
    now: u64,
    fraction: u64,
    debt: u64,
    control: u8,
    pads: [u8; 4],
    header: [u8; 76],
    boot: u64,
    packet: [u8; 16],
    ready: bool,
    rows: [[u8; 320]; 4],
    writing: u8,
    row: u8,
    selected: u8,
    pos: usize,
}

state!(Icd {
    handheld,
    now,
    fraction,
    debt,
    control,
    pads,
    boot,
    packet,
    ready,
    rows,
    writing,
    row,
    selected,
    pos
});

impl Snes {
    /// The cartridge inside the adapter, for Game Boy memory inspection.
    pub fn handheld(&self) -> Option<&gb::Gb> {
        self.bus.cart.handheld()
    }

    /// Run an SGB or SGB2 system cartridge and a monochrome-compatible
    /// Game Boy game together. The adapter BIOS is supplied by the caller.
    pub fn super_game_boy(bios: &[u8], game: &[u8]) -> Result<Self, Error> {
        let bios = super::strip_copier(bios);
        if bios.len() < 0x8000
            || bios.len() > 0x400000
            || !bios.len().is_multiple_of(0x8000)
            || !matches!(bios[0x7fd5], 0x20 | 0x30)
            || bios[0x7fd6] != 0xe3
            || bios[0x7ffd] < 0x80
        {
            return Err(Error::BadFirmware);
        }
        let title = String::from_utf8_lossy(&bios[0x7fc0..0x7fd5])
            .trim_end_matches([' ', '\0'])
            .to_string();
        let second = title.contains('2') || &bios[0x7fb2..0x7fb6] == b"042J";
        let pal = (2..=12).contains(&bios[0x7fd9]);
        let master = if pal { 21_281_370 } else { 21_477_272 };
        let handheld = gb::Sgb::new(game, second).map_err(|_| Error::InvalidRom)?;
        let info = CartridgeInfo {
            title,
            mapper: Mapper::SuperGameBoy,
            region: if pal { Region::Pal } else { Region::Ntsc },
            rom_bytes: bios.len(),
            ram_bytes: handheld.game().cart_ram().len(),
            fast_rom: bios[0x7fd5] & 16 != 0,
            battery: handheld.game().save_data(0).is_some(),
            firmware: None,
        };
        let chip = Icd {
            handheld,
            master,
            oscillator: if second { SGB2_CLOCK } else { master },
            now: 0,
            fraction: 0,
            debt: 0,
            control: 0,
            pads: [0; 4],
            header: game[0x104..0x150].try_into().unwrap(),
            boot: 0,
            packet: [0; 16],
            ready: false,
            rows: [[0; 320]; 4],
            writing: 0,
            row: 0,
            selected: 0,
            pos: 0,
        };
        let map = AddressMap::new(Mapper::LoRom, bios.len(), 0);
        let hash = super::identity_parts(&[bios, game]);
        Self::from_cart(Cart {
            info,
            rom: bios.to_vec(),
            ram: vec![],
            hash,
            chip: Chip::Icd(Box::new(chip), Box::new(map), 0),
            rtc: None,
        })
    }
}

impl Cart {
    pub fn handheld(&self) -> Option<&gb::Gb> {
        if let Chip::Icd(chip, ..) = &self.chip {
            Some(chip.handheld.game())
        } else {
            None
        }
    }

    pub fn handheld_mut(&mut self) -> Option<&mut gb::Sgb> {
        if let Chip::Icd(chip, ..) = &mut self.chip {
            Some(&mut chip.handheld)
        } else {
            None
        }
    }

    pub fn mix_handheld(&mut self, audio: &mut [i16]) {
        if let Chip::Icd(chip, ..) = &mut self.chip {
            let gb = chip.handheld.game().audio();
            // The speeds selected through $6003 also affect the handheld APU.
            let pairs = audio.len() / 2;
            if !gb.is_empty() {
                for (i, pair) in audio.chunks_exact_mut(2).enumerate() {
                    let src = (i * (gb.len() / 2) / pairs) * 2;
                    pair[0] = pair[0].saturating_add(gb[src]);
                    pair[1] = pair[1].saturating_add(gb[src + 1]);
                }
            }
            chip.handheld.clear_audio();
        }
    }
}

impl Icd {
    pub fn valid(&self) -> bool {
        self.fraction < self.master
            && self.debt < 256
            && self.boot <= FIELD * 25
            && self.writing < 4
            && self.row < 18
            && self.selected < 4
            && self.pos < 512
    }
    pub fn port(addr: u32) -> bool {
        addr & 0x40e000 == 0x6000
    }

    fn header_packet(&mut self, n: usize) {
        self.packet = [0; 16];
        self.packet[0] = 0xf1 + 2 * n as u8;
        for (out, &b) in self.packet[2..].iter_mut().zip(&self.header[n * 14..]) {
            *out = b;
        }
        self.packet[1] = self.packet[2..].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        self.ready = true;
    }

    pub fn sync(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.now);
        self.now = now;
        if self.control & 128 == 0 {
            return;
        }
        let ticks = elapsed % self.master * self.oscillator + self.fraction;
        self.fraction = ticks % self.master;
        let budget = elapsed / self.master * self.oscillator + ticks / self.master;
        let divider = [4, 5, 7, 9][usize::from(self.control & 3)];
        while self.debt < budget {
            if self.boot < FIELD * 25 {
                // Initial header report at one field, then four fields
                // apart. The SM83 starts at $0100 after the last interval.
                let next = (self.boot / FIELD + 1) * FIELD;
                let step = (next - self.boot).min((budget - self.debt).div_ceil(divider));
                self.boot += step;
                self.debt += step * divider;
                let line = self.boot % FIELD / 456;
                self.row = (line / 8).min(17) as u8;
                self.writing = ((self.boot / FIELD * 18 + u64::from(self.row)) % 4) as u8;
                if self.boot == next && (next / FIELD) % 4 == 1 && next / FIELD < 25 {
                    self.header_packet((next / FIELD / 4) as usize);
                }
                continue;
            }
            let old = self.handheld.line();
            self.debt += self.handheld.step() * divider;
            if let Some(packet) = self.handheld.packet() {
                self.packet = packet;
                self.ready = true;
            }
            let line = self.handheld.line();
            if line != old && line <= 144 && line.is_multiple_of(8) {
                if line != 0 {
                    let start = usize::from(line - 8) * gb::WIDTH;
                    encode_row(
                        &self.handheld.game().frame()[start..],
                        &mut self.rows[usize::from(self.writing)],
                    );
                }
                if line < 144 {
                    self.row = line / 8;
                    self.writing = (self.writing + 1) & 3;
                }
            }
        }
        self.debt -= budget;
    }

    pub fn peek(&self, addr: u32) -> Option<u8> {
        match addr & 0x780f {
            0x6000 => Some(self.row << 3 | self.writing),
            0x6002 => Some(u8::from(self.ready)),
            0x600f => Some(0x61),
            0x7000..=0x700f => Some(self.packet[addr as usize & 15]),
            0x7800..=0x780f => Some(
                self.rows[usize::from(self.selected)]
                    .get(self.pos)
                    .copied()
                    .unwrap_or(255),
            ),
            _ => None,
        }
    }

    pub fn read(&mut self, addr: u32, now: u64) -> Option<u8> {
        self.sync(now);
        let result = self.peek(addr);
        match addr & 0x780f {
            0x7000 => self.ready = false,
            0x7800..=0x780f => self.pos = (self.pos + 1) & 511,
            _ => {}
        }
        result
    }

    pub fn write(&mut self, addr: u32, value: u8, now: u64) {
        self.sync(now);
        match addr & 0x780f {
            0x6001 => {
                self.selected = value & 3;
                self.pos = 0;
            }
            0x6003 => {
                if value & 128 == 0 && self.control & 128 != 0 {
                    self.handheld.reset();
                    self.boot = 0;
                    self.fraction = 0;
                    self.debt = 0;
                    self.ready = false;
                    self.packet.fill(0);
                    self.rows.fill([0; 320]);
                    self.pos = 0;
                    self.row = 0;
                    self.writing = 0;
                    self.selected = 0;
                }
                self.control = value;
                self.handheld.set_pads(self.pads, (value >> 4) & 3);
            }
            0x6004..=0x6007 => {
                self.pads[(addr & 3) as usize] = !value;
                self.handheld.set_pads(self.pads, (self.control >> 4) & 3);
            }
            _ => {}
        }
    }
}
