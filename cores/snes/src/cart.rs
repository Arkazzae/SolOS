#[path = "icd.rs"]
mod icd;
use icd::Icd;
use crate::cx4::Cx4;
use crate::dsp1::Dsp1;
use crate::dsp2::Dsp2;
use crate::dsp3::Dsp3;
use crate::dsp4::Dsp4;
use crate::gsu::Gsu;
use crate::obc1;
use crate::rtc::Rtc;
use crate::sa1::Sa1;
use crate::sdd1::Sdd1;
use crate::seta::Seta;
use crate::spc7110::Spc7110;
use crate::st018::St018;
use crate::upd7725::{Upd7725, parse_firmware};
use savestate::State;

#[path = "satellaview.rs"]
mod satellaview;
#[path = "sufami.rs"]
mod sufami;
use satellaview::Satellaview;
use sufami::Sufami;

fn strip_copier(image: &[u8]) -> &[u8] {
    if image.len() % 0x8000 == 512 { &image[512..] } else { image }
}

fn identity_parts(parts: &[&[u8]]) -> u64 {
    parts.iter().fold(0xcbf29ce484222325u64, |hash, part| {
        part.iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapper {
    LoRom,
    HiRom,
    ExHiRom,
    Sdd1,
    Sa1,
    SuperFx,
    Cx4,
    Obc1,
    SufamiTurbo,
    Satellaview,
    St010,
    St011,
    St018,
    SuperGameBoy,
    Spc7110,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CartridgeInfo {
    pub title: String,
    pub mapper: Mapper,
    pub region: Region,
    pub rom_bytes: usize,
    pub ram_bytes: usize,
    pub fast_rom: bool,
    pub battery: bool,
    /// Cartridge processor image name, without the .rom extension.
    pub firmware: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRom,
    UnsupportedMapping(u8),
    UnsupportedChip(u8),
    BadSave,
    BadState,
    OtherGame,
    /// The cartridge needs a separate processor image.
    MissingFirmware(&'static str),
    BadFirmware,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRom => write!(f, "invalid SNES cartridge image or header"),
            Self::UnsupportedMapping(v) => write!(f, "unsupported SNES ROM mapping {v:02x}"),
            Self::UnsupportedChip(v) => write!(f, "unsupported SNES cartridge hardware {v:02x}"),
            Self::BadSave => write!(f, "invalid SRAM or clock data for this cartridge"),
            Self::BadState => write!(f, "invalid or unsupported SNES save state"),
            Self::OtherGame => write!(f, "save state belongs to another cartridge"),
            Self::MissingFirmware(name) => write!(f, "missing SNES cartridge firmware {name}.rom"),
            Self::BadFirmware => write!(f, "invalid firmware image for this SNES cartridge"),
        }
    }
}
impl std::error::Error for Error {}
impl From<savestate::BadState> for Error {
    fn from(_: savestate::BadState) -> Self {
        Self::BadState
    }
}

#[derive(Clone)]
pub(crate) struct Cart {
    pub info: CartridgeInfo,
    rom: Vec<u8>,
    pub ram: Vec<u8>,
    pub hash: u64,
    chip: Chip,
    pub rtc: Option<Box<Rtc>>,
}

// A board can also carry a separate clock. Keep large working state
// out of the main CPU's hot bus data, including on ordinary cartridges.
#[derive(Clone)]
enum Chip {
    Plain(Box<AddressMap>),
    /// The decoder, and its banks' pages for reads it does not decompress.
    Sdd1(Box<Sdd1>, Box<AddressMap>),
    Sa1(Box<Sa1>),
    SuperFx(Box<Gsu>),
    Cx4(Box<Cx4>),
    Obc1,
    Sufami(Box<Sufami>),
    Satellaview(Box<Satellaview>),
    Seta(Box<Seta>, u64),
    Icd(Box<Icd>, Box<AddressMap>, u64),
    St018(Box<St018>, Box<AddressMap>, u64),
    Spc7110(Box<Spc7110>),
    /// A µPD77C25 beside a plain board's ROM and RAM, its ports where the
    /// board wires them, and the master clock of the last CPU access.
    Dsp(Box<Upd7725>, Box<AddressMap>, DspPorts, u64),
    /// A DSP-n board without its firmware: the program's commands done in
    /// place.
    Hle(Hle, Box<AddressMap>, DspPorts),
}

/// The DSP-n programs this core does itself, for boards given no firmware.
#[derive(Clone)]
pub(crate) enum Hle {
    Dsp1(Box<Dsp1>),
    Dsp2(Box<Dsp2>),
    Dsp3(Box<Dsp3>),
    Dsp4(Box<Dsp4>),
}

impl Hle {
    fn read_status(&self) -> u8 {
        match self {
            Self::Dsp1(chip) => chip.read_status(),
            Self::Dsp2(chip) => chip.read_status(),
            Self::Dsp3(chip) => chip.read_status(),
            Self::Dsp4(chip) => chip.read_status(),
        }
    }

    fn peek_data(&self) -> u8 {
        match self {
            Self::Dsp1(chip) => chip.peek_data(),
            Self::Dsp2(chip) => chip.peek_data(),
            Self::Dsp3(chip) => chip.peek_data(),
            Self::Dsp4(chip) => chip.peek_data(),
        }
    }

    fn read_data(&mut self) -> u8 {
        match self {
            Self::Dsp1(chip) => chip.read_data(),
            Self::Dsp2(chip) => chip.read_data(),
            Self::Dsp3(chip) => chip.read_data(),
            Self::Dsp4(chip) => chip.read_data(),
        }
    }

    fn write_data(&mut self, value: u8) {
        match self {
            Self::Dsp1(chip) => chip.write_data(value),
            Self::Dsp2(chip) => chip.write_data(value),
            Self::Dsp3(chip) => chip.write_data(value),
            Self::Dsp4(chip) => chip.write_data(value),
        }
    }

    fn valid_state(&self) -> bool {
        match self {
            Self::Dsp1(chip) => chip.valid_state(),
            Self::Dsp2(chip) => chip.valid_state(),
            Self::Dsp3(chip) => chip.valid_state(),
            Self::Dsp4(chip) => chip.valid_state(),
        }
    }
}

impl State for Hle {
    fn save(&self, out: &mut Vec<u8>) {
        match self {
            Self::Dsp1(chip) => chip.save(out),
            Self::Dsp2(chip) => chip.save(out),
            Self::Dsp3(chip) => chip.save(out),
            Self::Dsp4(chip) => chip.save(out),
        }
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        match self {
            Self::Dsp1(chip) => chip.load(input),
            Self::Dsp2(chip) => chip.load(input),
            Self::Dsp3(chip) => chip.load(input),
            Self::Dsp4(chip) => chip.load(input),
        }
    }
}

/// Where a DSP-n board puts DR and SR (fullsnes, DSP Mapping).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum DspPorts {
    /// 00-1F/80-9F:6000-7FFF, SR at 7000.
    HiRom,
    /// From bank 20 (with RAM) or 30 to 3F, and 80+ alike, 8000-FFFF; SR at C000.
    LoRom(u8),
    /// 60-6F/E0-EF:0000-7FFF, SR at 4000.
    LoRom2M,
}

impl DspPorts {
    /// Some(true) for SR, Some(false) for DR.
    fn decode(self, addr: u32) -> Option<bool> {
        let bank = (addr >> 16) as u8 & 0x7f;
        let offset = addr as u16;
        match self {
            Self::HiRom => (bank < 0x20 && (0x6000..0x8000).contains(&offset)).then_some(offset & 0x1000 != 0),
            Self::LoRom(first) => (bank >= first && bank < 0x40 && offset >= 0x8000).then_some(offset & 0x4000 != 0),
            Self::LoRom2M => ((0x60..0x70).contains(&bank) && offset < 0x8000).then_some(offset & 0x4000 != 0),
        }
    }
}

/// The firmware a DSP-n game needs, by the header's title bytes: the header
/// does not tell DSP-1 from 2, 3 or 4 (fullsnes). SD Gundam GX's title is
/// in half-width katakana (JIS X 0201). Pilotwings relies on the first
/// DSP-1's behaviour; the others take the bug-fixed DSP-1B.
fn dsp_firmware(title: &[u8]) -> &'static str {
    let title = title.to_ascii_uppercase();
    if title.starts_with(b"DUNGEON MASTER") {
        "dsp2"
    } else if title.starts_with(b"SD\xb6\xde\xdd\xc0\xde\xd1GX") {
        "dsp3"
    } else if title.starts_with(b"TOP GEAR 3000") || title.starts_with(b"PLANETS CHAMP") {
        "dsp4"
    } else if title.starts_with(b"PILOTWINGS") {
        "dsp1"
    } else {
        "dsp1b"
    }
}

const PAGE_SHIFT: usize = 13;
const PAGE_COUNT: usize = 1 << (24 - PAGE_SHIFT);
const PAGE_MASK: usize = (1 << PAGE_SHIFT) - 1;
const RAM_PAGE: u32 = 1 << 31;
const OPEN_PAGE: u32 = u32::MAX;

// Plain boards have immutable address wiring. Eight KiB pages also cover
// their SRAM windows; a mask handles RAM chips smaller than a page.
#[derive(Clone)]
struct AddressMap {
    pages: [u32; PAGE_COUNT],
    ram_mask: usize,
}

impl AddressMap {
    fn new(mapper: Mapper, rom_bytes: usize, ram_bytes: usize) -> Self {
        debug_assert!(ram_bytes == 0 || ram_bytes.is_power_of_two());
        Self::with(mapper, rom_bytes, ram_bytes, |addr| {
            let bank = (addr >> 16) as usize & 0x7f;
            let offset = addr as usize & 0xffff;
            Some(match mapper {
                Mapper::LoRom | Mapper::St018 => bank * 0x8000 + (offset & 0x7fff),
                Mapper::HiRom => (bank & 0x3f) * 0x10000 + offset,
                Mapper::ExHiRom => (addr as usize & 0x3fffff) | if addr & 0x800000 == 0 { 0x400000 } else { 0 },
                _ => unreachable!("enhancement chips have their own address decoder"),
            })
        })
    }

    /// The pages as `Cart::read_memory` decodes them, with `rom_index` the
    /// ROM byte before mirroring. Pages it leaves open (and RAM that is not
    /// a power of two) are for the caller to decode itself.
    fn with(mapper: Mapper, rom_bytes: usize, ram_bytes: usize, rom_index: impl Fn(u32) -> Option<usize>) -> Self {
        let mut map = Self {
            pages: [OPEN_PAGE; PAGE_COUNT],
            ram_mask: ram_bytes.saturating_sub(1),
        };
        for (page, entry) in map.pages.iter_mut().enumerate() {
            let addr = (page << PAGE_SHIFT) as u32;
            if let Some(index) = Cart::ram_index_for(mapper, ram_bytes, addr) {
                if ram_bytes.is_power_of_two() {
                    *entry = RAM_PAGE | index as u32;
                }
                continue;
            }
            let bank = (addr >> 16) as usize & 0x7f;
            let offset = addr as usize & 0xffff;
            if bank < 0x40 && offset < 0x8000 {
                continue;
            }
            let Some(index) = rom_index(addr) else {
                continue;
            };
            let index = mirror(index, rom_bytes);
            // ROM images contain whole 32 KiB blocks, so mirroring cannot
            // split an aligned 8 KiB page.
            debug_assert!(index + PAGE_MASK < rom_bytes);
            *entry = index as u32;
        }
        map
    }

    /// The S-DD1's pages for its current ROM banks.
    fn sdd1(chip: &Sdd1, rom_bytes: usize, ram_bytes: usize) -> Self {
        Self::with(Mapper::Sdd1, rom_bytes, ram_bytes, |addr| chip.rom_index(addr))
    }

    #[inline]
    fn read(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        let page = self.pages[(addr as usize >> PAGE_SHIFT) & (PAGE_COUNT - 1)];
        let offset = addr as usize & PAGE_MASK;
        if page & RAM_PAGE == 0 {
            Some(rom[page as usize + offset])
        } else if page != OPEN_PAGE {
            Some(ram[((page & !RAM_PAGE) as usize + offset) & self.ram_mask])
        } else {
            None
        }
    }

    fn write(&self, addr: u32, value: u8, ram: &mut [u8]) {
        let page = self.pages[(addr as usize >> PAGE_SHIFT) & (PAGE_COUNT - 1)];
        if page & RAM_PAGE != 0 && page != OPEN_PAGE {
            let index = ((page & !RAM_PAGE) as usize + (addr as usize & PAGE_MASK)) & self.ram_mask;
            ram[index] = value;
        }
    }
}

// The cartridge is identified by its immutable ROM, including its chip.
// Ordinary cartridges keep their existing state layout; chip state is only
// present when that hardware is physically part of the loaded cartridge.
impl State for Cart {
    fn save(&self, out: &mut Vec<u8>) {
        self.ram.save(out);
        if let Some(rtc) = &self.rtc {
            rtc.save(out);
        }
        match &self.chip {
            Chip::Plain(_) | Chip::Obc1 | Chip::Sufami(_) => {}
            Chip::Satellaview(chip) => chip.save(out),
            Chip::Seta(chip, _) => chip.save(out),
            Chip::Icd(chip, ..) => chip.save(out),
            Chip::St018(chip, ..) => chip.save(out),
            Chip::Spc7110(chip) => chip.save(out),
            Chip::Sdd1(chip, _) => chip.save(out),
            Chip::Sa1(chip) => chip.save(out),
            Chip::SuperFx(chip) => chip.save(out),
            Chip::Cx4(chip) => chip.save(out),
            Chip::Dsp(chip, ..) => chip.save(out),
            Chip::Hle(chip, ..) => chip.save(out),
        }
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.ram.load(input)?;
        if let Some(rtc) = &mut self.rtc {
            rtc.load(input)?;
        }
        match &mut self.chip {
            Chip::Plain(_) | Chip::Obc1 | Chip::Sufami(_) => {}
            Chip::Satellaview(chip) => chip.load(input)?,
            Chip::Seta(chip, _) => chip.load(input)?,
            Chip::Icd(chip, ..) => chip.load(input)?,
            Chip::St018(chip, ..) => chip.load(input)?,
            Chip::Spc7110(chip) => chip.load(input)?,
            Chip::Sdd1(chip, map) => {
                chip.load(input)?;
                **map = AddressMap::sdd1(chip, self.rom.len(), self.ram.len());
            }
            Chip::Sa1(chip) => {
                chip.load(input)?;
                chip.map_pages(&self.rom);
            }
            Chip::SuperFx(chip) => chip.load(input)?,
            Chip::Cx4(chip) => chip.load(input)?,
            Chip::Dsp(chip, ..) => chip.load(input)?,
            Chip::Hle(chip, ..) => chip.load(input)?,
        }
        Ok(())
    }
}

impl Cart {
    #[cfg(test)]
    pub fn parse(image: &[u8]) -> Result<Self, Error> {
        Self::parse_with(image, None)
    }

    /// A cartridge whose processor takes `firmware`; others ignore it.
    pub fn parse_with(image: &[u8], firmware: Option<&[u8]>) -> Result<Self, Error> {
        // Copier headers precede the ROM and do not change its identity.
        let rom = strip_copier(image);
        if rom.len() < 0x8000 || rom.len() > 0x800000 || !rom.len().is_multiple_of(0x8000) {
            return Err(Error::InvalidRom);
        }
        if let Some(cart) = Sufami::detect(rom, firmware).or_else(|| Satellaview::detect(rom, firmware)) {
            return cart;
        }
        let score = |offset: usize, mapping: u8| -> Option<(i32, usize)> {
            let h = rom.get(offset..offset + 64)?;
            let reset = u16::from_le_bytes([h[60], h[61]]);
            if reset < 0x8000 {
                return None;
            }
            let mut score = 0;
            if h[21] & 0x2f == mapping
                || offset == 0x7fc0 && matches!(h[21], 0x23 | 0x32)
                || offset == 0xffc0 && h[21] == 0x3a
            {
                score += 8;
            }
            let checksum = u16::from_le_bytes([h[30], h[31]]);
            let complement = u16::from_le_bytes([h[28], h[29]]);
            if checksum != 0 && checksum ^ complement == 0xffff {
                score += 4;
            }
            if h[..21]
                .iter()
                .all(|&c| (0x20..=0x7e).contains(&c) || c == 0)
            {
                score += 2;
            }
            if h[23] <= 13 && h[24] <= 9 {
                score += 1;
            }
            Some((score, offset))
        };
        let (_, header) = [
            score(0x7fc0, 0x20),
            score(0xffc0, 0x21),
            score(0x40ffc0, 0x25),
        ]
        .into_iter()
        .flatten()
        .max_by_key(|&(score, _)| score)
        .ok_or(Error::InvalidRom)?;
        let h = &rom[header..header + 64];
        let mapper = match h[21] {
            0x20 | 0x30 if header == 0x7fc0 => {
                if matches!(h[22], 0x13..=0x15 | 0x1a) {
                    Mapper::SuperFx
                } else if h[22] == 0xf3 && rom[0x7fbf] == 0x10 {
                    // Capcom Cx4 (fullsnes): custom chip F3h, subtype 10h.
                    Mapper::Cx4
                } else if h[22] == 0x25 {
                    Mapper::Obc1
                } else if h[22] == 0xf6 && rom[0x7fbf] == 1 {
                    if h.starts_with(b"2DAN MORITA SHOUGI") { Mapper::St011 } else { Mapper::St010 }
                } else if h[22] == 0xf5 && rom[0x7fbf] == 2 {
                    Mapper::St018
                } else {
                    Mapper::LoRom
                }
            }
            0x21 | 0x31 if header == 0xffc0 => Mapper::HiRom,
            0x25 | 0x35 if header == 0x40ffc0 && rom.len() > 0x400000 => Mapper::ExHiRom,
            0x3a if header == 0xffc0 => Mapper::Spc7110,
            0x32 if header == 0x7fc0 => Mapper::Sdd1,
            0x23 if header == 0x7fc0 => Mapper::Sa1,
            v => return Err(Error::UnsupportedMapping(v)),
        };
        if rom.len() > 0x400000 && !matches!(mapper, Mapper::ExHiRom | Mapper::Sdd1 | Mapper::Sa1 | Mapper::Spc7110) {
            return Err(Error::UnsupportedMapping(h[21]));
        }
        if matches!(mapper, Mapper::SuperFx | Mapper::Obc1) && rom.len() > 0x200000
            || mapper == Mapper::Spc7110 && !(0x100001..=0x700000).contains(&rom.len())
        {
            return Err(Error::UnsupportedMapping(h[21]));
        }
        let supported_chip = match mapper {
            Mapper::SufamiTurbo | Mapper::Satellaview => unreachable!("separate base cartridge header"),
            Mapper::SuperGameBoy => false, // explicit dual-cartridge constructor
            Mapper::Sdd1 => matches!(h[22], 0x43 | 0x45),
            Mapper::Sa1 => matches!(h[22], 0x32 | 0x34 | 0x35),
            Mapper::Spc7110 => matches!(h[22], 0xf5 | 0xf9),
            Mapper::LoRom | Mapper::HiRom => h[22] <= 5,
            Mapper::ExHiRom => h[22] <= 2 || h[22] == 0x55,
            // Already identified by the chip byte and subtype above.
            Mapper::SuperFx | Mapper::Cx4 | Mapper::Obc1 | Mapper::St010 | Mapper::St011 | Mapper::St018 => true,
        };
        if !supported_chip {
            return Err(Error::UnsupportedChip(h[22]));
        }
        if h[24] > 9 {
            return Err(Error::InvalidRom);
        }
        let ram_bytes = if mapper == Mapper::SuperFx {
            // Super FX uses the extended expansion-RAM byte. Early boards
            // have no extended header and carry 32 KiB instead.
            let size = if h[26] == 0x33 { rom[0x7fbd] } else { 5 };
            if !(5..=7).contains(&size) {
                return Err(Error::InvalidRom);
            }
            1024usize << size
        } else if matches!(mapper, Mapper::St010 | Mapper::St011) {
            4096 // battery-backed µPD96050 RAM, omitted from the header
        } else if matches!(mapper, Mapper::Obc1 | Mapper::Spc7110 | Mapper::St018) {
            8192
        } else if matches!(h[22], 0 | 0x43) || h[24] == 0 {
            0
        } else {
            1024usize << h[24]
        };
        let mut info = CartridgeInfo {
            title: String::from_utf8_lossy(&h[..21])
                .trim_end_matches([' ', '\0'])
                .to_string(),
            mapper,
            region: if (2..=12).contains(&h[25]) {
                Region::Pal
            } else {
                Region::Ntsc
            },
            rom_bytes: rom.len(),
            ram_bytes,
            fast_rom: h[21] & 0x10 != 0,
            battery: matches!(h[22], 2 | 5 | 0x15 | 0x1a | 0x25 | 0x35 | 0x45 | 0x55 | 0xf5 | 0xf6 | 0xf9),
            firmware: None,
        };
        let hash = identity_parts(&[rom]);
        let pal = info.region == Region::Pal;
        Ok(Self {
            rtc: matches!(h[22], 0x55 | 0xf9).then(|| Box::new(Rtc::new(h[22] == 0xf9, pal))),
            chip: match mapper {
                Mapper::SufamiTurbo | Mapper::Satellaview => unreachable!("separate base cartridge header"),
                Mapper::Obc1 => Chip::Obc1,
                Mapper::Spc7110 => Chip::Spc7110(Box::new(Spc7110::new())),
                Mapper::St010 | Mapper::St011 => {
                    let shogi = mapper == Mapper::St011;
                    info.firmware = Some(if shogi { "st011" } else { "st010" });
                    Chip::Seta(Box::new(Seta::new(shogi, pal, firmware)?), 0)
                }
                Mapper::SuperGameBoy => return Err(Error::InvalidRom),
                Mapper::St018 => {
                    info.firmware = Some("st018");
                    let image = firmware.ok_or(Error::MissingFirmware("st018"))?;
                    let chip = St018::new(image, pal).ok_or(Error::BadFirmware)?;
                    Chip::St018(Box::new(chip), Box::new(AddressMap::new(mapper, rom.len(), ram_bytes)), 0)
                }
                Mapper::SuperFx => {
                    let mut chip = Gsu::new(h[26] != 0x33);
                    chip.map_pages(rom.len());
                    Chip::SuperFx(Box::new(chip))
                }
                Mapper::Sa1 => {
                    let mut chip = Sa1::new(info.region == Region::Pal);
                    chip.map_pages(rom);
                    Chip::Sa1(Box::new(chip))
                }
                Mapper::Cx4 => {
                    let mut chip = Cx4::new(info.region == Region::Pal);
                    chip.map_pages(rom.len());
                    Chip::Cx4(Box::new(chip))
                }
                Mapper::Sdd1 => {
                    let chip = Sdd1::new();
                    let map = AddressMap::sdd1(&chip, rom.len(), ram_bytes);
                    Chip::Sdd1(Box::new(chip), Box::new(map))
                }
                Mapper::LoRom | Mapper::HiRom if (3..=5).contains(&h[22]) => {
                    let name = dsp_firmware(&h[..21]);
                    info.firmware = Some(name);
                    let ports = if mapper == Mapper::HiRom {
                        DspPorts::HiRom
                    } else if rom.len() > 0x100000 {
                        DspPorts::LoRom2M
                    } else {
                        DspPorts::LoRom(if ram_bytes != 0 { 0x20 } else { 0x30 })
                    };
                    let map = AddressMap::new(mapper, rom.len(), ram_bytes);
                    match firmware {
                        Some(image) => {
                            let (program, data) = parse_firmware(image).ok_or(Error::BadFirmware)?;
                            let dsp = Upd7725::new(program, data, info.region == Region::Pal);
                            Chip::Dsp(Box::new(dsp), Box::new(map), ports, 0)
                        }
                        // Without the firmware, the program's commands done here.
                        None => {
                            let hle = match name {
                                "dsp1" | "dsp1b" => Hle::Dsp1(Box::new(Dsp1::new(name == "dsp1b"))),
                                "dsp2" => Hle::Dsp2(Box::new(Dsp2::new())),
                                "dsp3" => Hle::Dsp3(Box::new(Dsp3::new())),
                                "dsp4" => Hle::Dsp4(Box::new(Dsp4::new())),
                                _ => return Err(Error::MissingFirmware(name)),
                            };
                            Chip::Hle(hle, Box::new(map), ports)
                        }
                    }
                }
                Mapper::LoRom | Mapper::HiRom | Mapper::ExHiRom => {
                    Chip::Plain(Box::new(AddressMap::new(mapper, rom.len(), ram_bytes)))
                }
            },
            info,
            rom: rom.to_vec(),
            ram: vec![0; ram_bytes],
            hash,
        })
    }

    fn ram_index(&self, addr: u32) -> Option<usize> {
        Self::ram_index_for(self.info.mapper, self.ram.len(), addr)
    }

    fn ram_index_for(mapper: Mapper, ram_bytes: usize, addr: u32) -> Option<usize> {
        if ram_bytes == 0 {
            return None;
        }
        let bank = (addr >> 16) as usize & 0x7f;
        let offset = addr as usize & 0xffff;
        let index = match mapper {
            Mapper::St018 if bank >= 0x70 => offset,
            Mapper::LoRom if (0x70..=0x7d).contains(&bank) && offset < 0x8000 => {
                (bank - 0x70) * 0x8000 + offset
            }
            Mapper::LoRom if addr >= 0xfe0000 && offset < 0x8000 => (bank - 0x70) * 0x8000 + offset,
            Mapper::HiRom | Mapper::ExHiRom
                if (0x20..=0x3f).contains(&bank) && (0x6000..0x8000).contains(&offset) =>
            {
                (bank & 0x1f) * 0x2000 + offset - 0x6000
            }
            Mapper::Sdd1 if bank < 0x40 && (0x6000..0x8000).contains(&offset) => {
                bank * 0x2000 + offset - 0x6000
            }
            Mapper::Sdd1 if addr & 0x800000 == 0 && (0x70..=0x73).contains(&bank) => {
                (bank - 0x70) * 0x10000 + offset
            }
            _ => return None,
        };
        Some(index % ram_bytes)
    }

    pub fn satellite_io(&mut self, addr: u32, open: u8, clocks: u64) -> u8 {
        if let Chip::Satellaview(board) = &mut self.chip {
            board.io_read(addr, &self.ram, open, clocks)
        } else {
            open
        }
    }

    pub fn set_satellite_clock(&mut self, local_seconds: u64, now: u64) {
        if let Chip::Satellaview(board) = &mut self.chip {
            board.receiver.set_clock(local_seconds, now);
        }
    }

    pub fn pass_satellite_time(&mut self, seconds: u64) {
        if let Chip::Satellaview(board) = &mut self.chip {
            board.receiver.pass_time(seconds);
        }
    }

    pub fn valid_state(&self) -> bool {
        if self.rtc.as_ref().is_some_and(|rtc| !rtc.valid_state()) {
            return false;
        }
        match &self.chip {
            Chip::Plain(_) | Chip::Obc1 | Chip::Sufami(_) => true,
            Chip::Satellaview(chip) => chip.valid(),
            Chip::Spc7110(chip) => chip.valid_state(),
            Chip::Seta(chip, _) => chip.valid_state(),
            Chip::Icd(chip, ..) => chip.valid(),
            Chip::St018(chip, ..) => chip.valid_state(),
            Chip::Sdd1(chip, _) => chip.valid(),
            Chip::Sa1(chip) => chip.valid(),
            Chip::SuperFx(chip) => chip.valid_state(),
            Chip::Cx4(chip) => chip.valid_state(),
            Chip::Dsp(chip, ..) => chip.valid_state(),
            Chip::Hle(chip, ..) => chip.valid_state(),
        }
    }

    pub fn finish_frame(&mut self, clocks: u64) {
        self.sync(clocks);
        if let Some(rtc) = &mut self.rtc {
            rtc.sync(clocks);
        }
        match &mut self.chip {
            Chip::Satellaview(chip) => chip.receiver.sync(clocks),
            Chip::Seta(chip, _) => chip.run_until(clocks, &mut self.ram),
            Chip::Icd(chip, ..) => chip.sync(clocks),
            Chip::St018(chip, ..) => chip.run_until(clocks),
            _ => {}
        }
    }

    #[inline]
    pub fn sync(&mut self, clocks: u64) {
        match &mut self.chip {
            Chip::Plain(_) | Chip::Obc1 | Chip::Sufami(_) | Chip::Sdd1(..) | Chip::Hle(..) => {}
            Chip::Satellaview(chip) => chip.sync(clocks),
            Chip::Spc7110(chip) => chip.sync(clocks),
            Chip::Seta(_, now) | Chip::Icd(_, _, now) | Chip::St018(_, _, now) => *now = clocks,
            Chip::SuperFx(chip) if chip.idle() => chip.pass(clocks),
            // Already there: running it would do nothing.
            Chip::SuperFx(chip) if chip.clocks() >= clocks => {}
            Chip::Cx4(chip) if chip.idle() => chip.pass(clocks),
            // The DSP runs at its own ports, up to this clock.
            Chip::Dsp(_, _, _, now) => *now = clocks,
            Chip::Sa1(_) | Chip::SuperFx(_) | Chip::Cx4(_) => self.sync_clocked_chip(clocks),
        }
    }

    /// Before a CPU read from the cartridge: a parked SA-1 changes nothing a
    /// read can see, so it runs at the next write or IRQ check that needs it.
    /// Nor does a stopped GSU's clock: the write that starts it, and the
    /// frame's end, move it on.
    #[inline]
    pub fn sync_read(&mut self, clocks: u64) {
        match &mut self.chip {
            Chip::Plain(_) | Chip::Obc1 | Chip::Sufami(_) | Chip::Sdd1(..) | Chip::Hle(..) => {}
            Chip::Satellaview(chip) => chip.sync(clocks),
            Chip::Spc7110(chip) => chip.sync(clocks),
            Chip::Seta(_, now) | Chip::Icd(_, _, now) | Chip::St018(_, _, now) => *now = clocks,
            Chip::SuperFx(chip) if chip.idle() => {}
            Chip::SuperFx(chip) if chip.clocks() >= clocks => {}
            Chip::Sa1(chip) if chip.parked() => {}
            Chip::Cx4(chip) if chip.idle() => chip.pass(clocks),
            Chip::Dsp(_, _, _, now) => *now = clocks,
            Chip::Sa1(_) | Chip::SuperFx(_) | Chip::Cx4(_) => self.sync_clocked_chip(clocks),
        }
    }

    /// Running the chip could raise the CPU's IRQ.
    pub fn may_interrupt(&self) -> bool {
        match &self.chip {
            Chip::Satellaview(chip) => chip.may_interrupt(),
            Chip::SuperFx(chip) => chip.may_interrupt(),
            Chip::Sa1(chip) => chip.may_interrupt(),
            Chip::Cx4(chip) => chip.may_interrupt(),
            _ => false,
        }
    }

    /// Before the CPU samples the cartridge's IRQ: a GSU that is stopped or
    /// runs with IRQ masked, or an SA-1 whose SIE masks it, cannot raise it
    /// by running. Otherwise the chips run only before CPU accesses that
    /// reach the cartridge: they see only its own lines, and running them
    /// in pieces is the same as running them all at once.
    #[inline]
    pub fn sync_irq(&mut self, clocks: u64) {
        if self.may_interrupt() {
            self.sync(clocks);
        }
    }

    // The interpreters are large. Keep their stack frame off the path
    // taken by every CPU bus access on a cartridge without a clocked chip.
    #[inline(never)]
    fn sync_clocked_chip(&mut self, clocks: u64) {
        match &mut self.chip {
            Chip::Sa1(chip) => chip.run_until(clocks, &self.rom, &mut self.ram),
            Chip::SuperFx(chip) => chip.run_until(clocks, &self.rom, &mut self.ram),
            Chip::Cx4(chip) => chip.run_until(clocks, &self.rom),
            _ => {}
        }
    }

    #[inline]
    pub fn irq(&self) -> bool {
        match &self.chip {
            Chip::Satellaview(chip) => chip.irq(),
            Chip::Sa1(chip) => chip.irq(),
            Chip::SuperFx(chip) => chip.irq(),
            Chip::Cx4(chip) => chip.irq(),
            _ => false,
        }
    }

    /// A CPU read with the chip caught up first (`sync_read`), in one
    /// dispatch for a plain cartridge or a GSU with nothing to catch up.
    #[inline(always)]
    pub fn read_cpu_synced(&mut self, addr: u32, clocks: u64) -> Option<u8> {
        match &mut self.chip {
            Chip::Plain(map) => map.read(addr, &self.rom, &self.ram),
            Chip::SuperFx(chip) if chip.idle() || chip.clocks() >= clocks => {
                chip.read_cpu(addr, &self.rom, &self.ram)
            }
            // Nothing to catch up.
            Chip::Obc1 | Chip::Sufami(_) | Chip::Sdd1(..) | Chip::Hle(..) => self.read_chip_cpu(addr),
            _ => {
                self.sync_read(clocks);
                self.read_cpu(addr)
            }
        }
    }

    #[inline(always)]
    pub fn read_cpu(&mut self, addr: u32) -> Option<u8> {
        match &mut self.chip {
            Chip::Plain(map) => map.read(addr, &self.rom, &self.ram),
            // Its ROM and RAM pages without the other chips' frame.
            Chip::SuperFx(chip) => chip.read_cpu(addr, &self.rom, &self.ram),
            _ => self.read_chip_cpu(addr),
        }
    }

    #[inline(never)]
    fn read_chip_cpu(&mut self, addr: u32) -> Option<u8> {
        match &mut self.chip {
            Chip::SuperFx(chip) => chip.read_cpu(addr, &self.rom, &self.ram),
            Chip::Sa1(chip) => chip.read_cpu(addr, &self.rom, &mut self.ram),
            Chip::Cx4(chip) => chip.read_cpu(addr, &self.rom),
            Chip::Sufami(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Satellaview(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Obc1 => obc1::read(addr, &self.rom, &self.ram),
            Chip::Spc7110(chip) => chip.read_cpu(addr, &self.rom, &self.ram),
            Chip::Seta(chip, now) => seta_rom(addr, &self.rom)
                .or_else(|| chip.read_cpu(addr, &mut self.ram, *now)),
            Chip::Icd(chip, map, now) => {
                if Icd::port(addr) { chip.read(addr, *now) } else { map.read(addr, &self.rom, &self.ram) }
            }
            Chip::St018(chip, map, now) => {
                if addr & 0x40ff00 == 0x3800 {
                    chip.run_until(*now);
                    chip.read_cpu(addr)
                } else {
                    map.read(addr, &self.rom, &self.ram)
                }
            }
            Chip::Dsp(chip, map, ports, now) => match ports.decode(addr) {
                Some(sr) => {
                    chip.run_until(*now);
                    Some(if sr { chip.read_status() } else { chip.read_data() })
                }
                None => map.read(addr, &self.rom, &self.ram),
            },
            Chip::Hle(chip, map, ports) => match ports.decode(addr) {
                Some(sr) => Some(if sr { chip.read_status() } else { chip.read_data() }),
                None => map.read(addr, &self.rom, &self.ram),
            },
            Chip::Sdd1(chip, _) if addr & 0xc00000 == 0xc00000 && chip.decompressing() => {
                Some(chip.read_stream(addr, &self.rom))
            }
            Chip::Sdd1(_, map) => match map.read(addr, &self.rom, &self.ram) {
                None => self.read(addr),
                value => value,
            },
            Chip::Plain(map) => map.read(addr, &self.rom, &self.ram),
        }
    }

    pub fn read(&self, addr: u32) -> Option<u8> {
        if let Some(value) = self.rtc.as_ref().and_then(|rtc| rtc.peek(addr)) {
            return Some(value);
        }
        match &self.chip {
            Chip::Sufami(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Satellaview(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Obc1 => obc1::read(addr, &self.rom, &self.ram),
            Chip::Spc7110(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Seta(chip, _) => seta_rom(addr, &self.rom).or_else(|| chip.read(addr, &self.ram)),
            Chip::Icd(chip, map, _) => {
                if Icd::port(addr) { chip.peek(addr) } else { map.read(addr, &self.rom, &self.ram) }
            }
            Chip::St018(chip, map, _) => {
                if addr & 0x40ff00 == 0x3800 { chip.read(addr) } else { map.read(addr, &self.rom, &self.ram) }
            }
            Chip::Plain(map) => map.read(addr, &self.rom, &self.ram),
            Chip::SuperFx(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Sa1(chip) => chip.read(addr, &self.rom, &self.ram),
            Chip::Cx4(chip) => chip.read_cpu(addr, &self.rom),
            // A look that changes nothing: SR, or DR's next byte.
            Chip::Dsp(chip, map, ports, _) => match ports.decode(addr) {
                Some(true) => Some(chip.read_status()),
                Some(false) => Some(chip.peek_data()),
                None => map.read(addr, &self.rom, &self.ram),
            },
            Chip::Hle(chip, map, ports) => match ports.decode(addr) {
                Some(true) => Some(chip.read_status()),
                Some(false) => Some(chip.peek_data()),
                None => map.read(addr, &self.rom, &self.ram),
            },
            Chip::Sdd1(chip, _) if addr & 0x40fff0 == 0x004800 => {
                Some(chip.read_register(addr as u16, &self.rom))
            }
            _ => self.read_memory(addr),
        }
    }

    fn read_memory(&self, addr: u32) -> Option<u8> {
        if let Some(index) = self.ram_index(addr) {
            return Some(self.ram[index]);
        }
        let bank = (addr >> 16) as usize & 0x7f;
        let offset = addr as usize & 0xffff;
        if bank < 0x40 && offset < 0x8000 {
            return None;
        }
        let index = match self.info.mapper {
            Mapper::LoRom => (bank * 0x8000) + (offset & 0x7fff),
            Mapper::HiRom => ((bank & 0x3f) * 0x10000) + offset,
            Mapper::Sdd1 => {
                let Chip::Sdd1(chip, _) = &self.chip else {
                    unreachable!("S-DD1 cartridge has no decoder")
                };
                chip.rom_index(addr)?
            }
            Mapper::Sa1 | Mapper::SuperFx | Mapper::Cx4 | Mapper::Spc7110
            | Mapper::SufamiTurbo | Mapper::Satellaview
            | Mapper::SuperGameBoy | Mapper::Obc1 | Mapper::St010 | Mapper::St011 | Mapper::St018 => {
                unreachable!("coprocessor has its own address decoder")
            }
            // The inverted CPU A23 selects the extra ROM chip. Reset and
            // interrupt vectors in bank 00 therefore come from file $40xxxx.
            Mapper::ExHiRom => {
                (addr as usize & 0x3fffff) | if addr & 0x800000 == 0 { 0x400000 } else { 0 }
            }
        };
        Some(self.rom[mirror(index, self.rom.len())])
    }

    pub fn write(&mut self, addr: u32, value: u8) {
        match &mut self.chip {
            Chip::Plain(map) => {
                map.write(addr, value, &mut self.ram);
                return;
            }
            Chip::SuperFx(chip) => {
                chip.write(addr, value, &mut self.ram);
                return;
            }
            Chip::Sa1(chip) => {
                chip.write(addr, value, &self.rom, &mut self.ram);
                return;
            }
            Chip::Cx4(chip) => {
                chip.write_cpu(addr, value);
                return;
            }
            Chip::Sufami(chip) => {
                chip.write(addr, value, &mut self.ram);
                return;
            }
            Chip::Satellaview(chip) => {
                chip.write(addr, value, &mut self.ram);
                return;
            }
            Chip::Obc1 => {
                obc1::write(addr, value, &mut self.ram);
                return;
            }
            Chip::Spc7110(chip) => {
                chip.write(addr, value, &self.rom, &mut self.ram);
                return;
            }
            Chip::Seta(chip, now) => {
                chip.write(addr, value, &mut self.ram, *now);
                return;
            }
            Chip::Icd(chip, _, now) => {
                if Icd::port(addr) { chip.write(addr, value, *now); }
                return;
            }
            Chip::St018(chip, map, now) => {
                if addr & 0x40ff00 == 0x3800 {
                    chip.run_until(*now);
                    chip.write(addr, value);
                } else {
                    map.write(addr, value, &mut self.ram);
                }
                return;
            }
            Chip::Dsp(chip, map, ports, now) => {
                match ports.decode(addr) {
                    Some(false) => {
                        chip.run_until(*now);
                        chip.write_data(value);
                    }
                    Some(true) => {}
                    None => map.write(addr, value, &mut self.ram),
                }
                return;
            }
            Chip::Hle(chip, map, ports) => {
                match ports.decode(addr) {
                    Some(false) => chip.write_data(value),
                    Some(true) => {}
                    None => map.write(addr, value, &mut self.ram),
                }
                return;
            }
            Chip::Sdd1(chip, map) if addr & 0x400000 == 0 => match addr & 0xffff {
                0x4800..=0x480f => {
                    let banks = chip.banks();
                    chip.write_register(addr as u16, value);
                    if chip.banks() != banks {
                        **map = AddressMap::sdd1(chip, self.rom.len(), self.ram.len());
                    }
                    return;
                }
                0x4300..=0x437f => {
                    chip.observe_dma_write(addr as u16, value);
                    return;
                }
                _ => {}
            },
            _ => {}
        }
        if let Some(index) = self.ram_index(addr) {
            self.ram[index] = value;
        }
    }
}

fn seta_rom(addr: u32, rom: &[u8]) -> Option<u8> {
    (addr & 0x8000 != 0).then(|| {
        let offset = ((addr as usize >> 16) & 127) * 0x8000 + (addr as usize & 0x7fff);
        rom[mirror(offset, rom.len())]
    })
}

/// Address lines mirror each power-of-two chip, including a 3 MB ROM's
/// final 1 MB at 3..4 MB (plain modulo would select the wrong chip).
pub(crate) fn mirror(mut addr: usize, mut size: usize) -> usize {
    let mut base = 0;
    let mut mask = 1usize << (usize::BITS - 1 - addr.max(1).leading_zeros());
    while addr >= size {
        while addr & mask == 0 {
            mask >>= 1;
        }
        addr -= mask;
        if size > mask {
            size -= mask;
            base += mask;
        }
        mask >>= 1;
    }
    base + addr
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(map: u8, len: usize) -> Vec<u8> {
        let mut rom = vec![0; len];
        for (i, bank) in rom.chunks_mut(0x8000).enumerate() {
            bank.fill(i as u8);
        }
        let header = if map & 15 == 5 {
            0x40ffc0
        } else if map & 1 == 0 {
            0x7fc0
        } else {
            0xffc0
        };
        rom[header..header + 21].fill(b' ');
        rom[header + 21] = map;
        rom[header + 22] = 2;
        rom[header + 23] = 12;
        rom[header + 24] = 3;
        rom[header + 28..header + 32].copy_from_slice(&[0xcb, 0xed, 0x34, 0x12]);
        rom[header + 60..header + 62].copy_from_slice(&[0, 0x80]);
        rom
    }

    #[test]
    fn plain_page_maps_match_the_direct_decoder_at_every_cpu_page_and_sram_alias() {
        for (map, rom_bytes, ram_size) in [
            (0x20, 0x8000, 0),
            (0x20, 0x18000, 1),
            (0x20, 0x300000, 3),
            (0x20, 0x280000, 5),
            (0x30, 0x200000, 9),
            (0x21, 0x10000, 0),
            (0x21, 0x18000, 1),
            (0x31, 0x200000, 3),
            (0x21, 0x300000, 5),
            (0x31, 0x280000, 9),
            (0x25, 0x500000, 0),
            (0x25, 0x500000, 1),
            (0x35, 0x600000, 3),
            (0x35, 0x800000, 5),
            (0x35, 0x600000, 9),
        ] {
            let mut rom = image(map, rom_bytes);
            let header = if map & 15 == 5 {
                0x40ffc0
            } else if map & 1 == 0 {
                0x7fc0
            } else {
                0xffc0
            };
            rom[header + 24] = ram_size;
            let mut cart = Cart::parse(&rom).unwrap();
            // Each ROM word carries its physical byte address, including
            // low bits that a bank-filled fixture cannot distinguish.
            for (i, word) in cart.rom.chunks_exact_mut(4).enumerate() {
                word.copy_from_slice(&((i * 4) as u32).to_le_bytes());
            }
            for (i, byte) in cart.ram.iter_mut().enumerate() {
                *byte = (i.wrapping_mul(37) ^ (i >> 8) ^ (i >> 16)) as u8;
            }
            let mut expected_ram = cart.ram.clone();
            for page in 0..PAGE_COUNT {
                let base = (page << PAGE_SHIFT) as u32;
                for offset in [0, 4, 0x7fc, 0x1000, 0x1ffc] {
                    for byte in 0..4 {
                        let addr = base + offset + byte;
                        let expected = cart.read_memory(addr);
                        assert_eq!(cart.read(addr), expected, "map {map:x}, address {addr:06x}");
                        assert_eq!(
                            cart.read_cpu(addr),
                            expected,
                            "CPU map {map:x}, address {addr:06x}"
                        );
                    }
                }
                let addr = base + 0x1234;
                let value = (page ^ (page >> 8)) as u8;
                if let Some(index) = cart.ram_index(addr) {
                    expected_ram[index] = value;
                }
                cart.write(addr, value);
            }
            assert!(cart.ram == expected_ram, "map {map:x}, RAM size {ram_size}");
        }
    }

    #[test]
    fn lorom_hirom_and_non_power_of_two_rom_mirroring() {
        let lo = Cart::parse(&image(0x20, 0x300000)).unwrap();
        assert_eq!(lo.read(0x018000), Some(1));
        assert_eq!(lo.read(0x818000), Some(1));
        assert_eq!(lo.read(0x408000), Some(64));
        assert_eq!(lo.read(0x608000), Some(64));
        assert_eq!(lo.read(0x7d8000), Some(93));
        let mut hi = Cart::parse(&image(0x31, 0x200000)).unwrap();
        assert_eq!(hi.info.mapper, Mapper::HiRom);
        assert!(hi.info.fast_rom);
        assert_eq!(hi.read(0x008000), Some(1));
        assert_eq!(hi.read(0x418000), Some(3));
        assert_eq!(hi.read(0xc10000), Some(2));
        hi.write(0x306123, 0xa5);
        assert_eq!(hi.read(0xb06123), Some(0xa5));
        hi.write(0x208123, 0);
        assert_eq!(hi.read(0x208123), Some(1), "ROM writes ignored");
    }

    #[test]
    fn superfx_uses_expansion_ram_header_and_both_cpu_rom_windows() {
        let mut rom = image(0x20, 0x200000);
        rom[0x7fd6] = 0x15;
        rom[0x7fd8] = 0;
        rom[0x7fda] = 0x33;
        rom[0x7fbd] = 7;
        let mut cart = Cart::parse(&rom).unwrap();
        assert_eq!(cart.info.mapper, Mapper::SuperFx);
        assert_eq!(cart.info.ram_bytes, 0x20000);
        assert!(cart.info.battery);
        assert_eq!(cart.read(0x008000), Some(0));
        assert_eq!(cart.read(0x018000), Some(1));
        assert_eq!(cart.read(0x410000), Some(2));
        cart.write(0x700123, 0xa5);
        cart.write(0x710123, 0x5a);
        assert_eq!(cart.read(0x006123), Some(0xa5));
        assert_eq!(cart.read(0xf10123), Some(0x5a));
        rom[0x7fbd] = 0xff;
        assert!(matches!(Cart::parse(&rom), Err(Error::InvalidRom)));
        rom[0x7fda] = 0;
        rom[0x7fd6] = 0x13;
        let mut old = Cart::parse(&rom).unwrap();
        assert_eq!(old.info.ram_bytes, 0x8000);
        assert!(!old.info.battery);
        old.write(0x600123, 0x91);
        assert_eq!(old.read(0x700123), Some(0x91));
        assert_eq!(
            old.read(0x208000),
            None,
            "early board has only 1 MiB LoROM windows"
        );
    }

    #[test]
    fn bad_headers_and_unsupported_hardware_are_rejected() {
        assert!(matches!(Cart::parse(&[]), Err(Error::InvalidRom)));
        assert!(matches!(
            Cart::parse(&vec![0xff; 0x8000]),
            Err(Error::UnsupportedMapping(0xff))
        ));
        let mut rom = image(0x20, 0x8000);
        rom[0x7fd6] = 0x06;
        assert!(matches!(
            Cart::parse(&rom),
            Err(Error::UnsupportedChip(0x06))
        ));
        rom[0x7fd6] = 2;
        rom[0x7fd8] = 255;
        assert!(matches!(Cart::parse(&rom), Err(Error::InvalidRom)));
        rom[0x7fd8] = 3;
        rom[0x7ffc] = 0;
        rom[0x7ffd] = 0;
        assert!(matches!(Cart::parse(&rom), Err(Error::InvalidRom)));
    }

    #[test]
    fn sdd1_page_maps_match_the_direct_decoder_for_every_bank_setting_and_after_a_state_load() {
        for (rom_bytes, ram_size) in [(0x600000, 3), (0x400000, 0), (0x280000, 5)] {
            let mut rom = image(0x32, rom_bytes);
            rom[0x7fd6] = 0x45;
            rom[0x7fd8] = ram_size;
            let mut cart = Cart::parse(&rom).unwrap();
            for (i, word) in cart.rom.chunks_exact_mut(4).enumerate() {
                word.copy_from_slice(&((i * 4) as u32).to_le_bytes());
            }
            for (i, byte) in cart.ram.iter_mut().enumerate() {
                *byte = (i.wrapping_mul(37) ^ (i >> 8)) as u8;
            }
            let check = |cart: &mut Cart, banks: [u8; 4]| {
                for page in 0..PAGE_COUNT {
                    let base = (page << PAGE_SHIFT) as u32;
                    for offset in [0, 5, 0x800, 0x1804, 0x1fff] {
                        let addr = base + offset;
                        let expected = cart.read(addr);
                        assert_eq!(cart.read_cpu(addr), expected, "ROM {rom_bytes:x}, banks {banks:x?}, {addr:06x}");
                    }
                }
            };
            let mut seed = 0x2f6e_2b1du32;
            for _ in 0..12 {
                let mut banks = [0; 4];
                for (n, bank) in banks.iter_mut().enumerate() {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    *bank = seed as u8;
                    cart.write(0x4804 + n as u32, *bank);
                }
                check(&mut cart, banks);
            }
            let mut state = Vec::new();
            cart.save(&mut state);
            let mut fresh = Cart::parse(&rom).unwrap();
            fresh.rom.clone_from(&cart.rom);
            fresh.load(&mut state.as_slice()).unwrap();
            check(&mut fresh, [0xff; 4]);
        }
    }

    #[test]
    fn sdd1_maps_registers_banks_sram_and_the_two_independent_lorom_alias_controls() {
        let mut rom = image(0x32, 0x600000);
        rom[0x7fd6] = 0x45;
        let mut cart = Cart::parse(&rom).unwrap();
        assert_eq!(cart.info.mapper, Mapper::Sdd1);
        assert!(cart.info.battery);
        assert_eq!(cart.ram.len(), 8192);
        for (addr, block) in [
            (0x008000, 0),
            (0x208000, 32),
            (0x808000, 0),
            (0xa08000, 32),
            (0xc00000, 0),
            (0xd00000, 32),
            (0xe00000, 64),
            (0xf00000, 96),
        ] {
            assert_eq!(cart.read(addr), Some(block));
        }
        for (reg, value) in [(0x4804, 4), (0x4805, 5), (0x4806, 6), (0x4807, 7)] {
            cart.write(reg, value);
        }
        for (addr, block) in [
            (0xc00000, 128),
            (0xd00000, 160),
            (0xe00000, 128),
            (0xf00000, 160),
        ] {
            assert_eq!(cart.read(addr), Some(block));
        }
        cart.write(0x804805, 0x85);
        assert_eq!(cart.read(0x208000), Some(0));
        assert_eq!(cart.read(0xa08000), Some(32));
        cart.write(0x3f4807, 0x87);
        assert_eq!(cart.read(0xa08000), Some(0));
        cart.write(0x4804, 0xff);
        assert_eq!(cart.read(0xbf4804), Some(0x8f));
        assert_eq!(
            cart.read(0x4802),
            Some(0),
            "undocumented registers fall through to ROM"
        );
        assert_eq!(cart.read(0x404800), None);
        assert_eq!(cart.read(0x408000), None);
        cart.write(0x006123, 0xa5);
        assert_eq!(cart.read(0xb06123), Some(0xa5));
        cart.write(0x700123, 0x5a);
        assert_eq!(cart.read(0x708123), Some(0x5a));
        assert_eq!(
            cart.read(0xf00123),
            Some(160),
            "high banks remain ROM, never SRAM"
        );
        let mut saved = Vec::new();
        cart.save(&mut saved);
        let mut restored = Cart::parse(&rom).unwrap();
        restored.load(&mut saved.as_slice()).unwrap();
        assert!(restored.valid_state());
        assert_eq!(restored.read(0xd00000), Some(160));
        assert_eq!(restored.read(0xa08000), Some(0));
        assert_eq!(restored.read(0x006123), Some(0x5a));
    }

    /// A Cx4 board (custom chip F3h, subtype 10h): LoROM, data RAM and the
    /// chip's ports at 6000-7FFF of the low banks, no SRAM (reads 0).
    #[test]
    fn cx4_board_maps_rom_data_ram_and_ports() {
        let mut rom = image(0x20, 0x180000);
        rom[0x7fd6] = 0xf3;
        rom[0x7fd8] = 0;
        rom[0x7fbf] = 0x10;
        let mut cart = Cart::parse(&rom).unwrap();
        assert_eq!(cart.info.mapper, Mapper::Cx4);
        assert_eq!(cart.info.ram_bytes, 0);
        assert_eq!(cart.read(0x018000), Some(1));
        assert_eq!(cart.read(0xc20000), Some(2), "C0-FF read as LoROM, A15 ignored");
        assert_eq!(cart.read(0xc28000), Some(2));
        assert_eq!(cart.read(0x3f8000), Some(47), "1.5 MiB mirrors its last 512 KiB");
        cart.write(0x006123, 0xa5);
        assert_eq!(cart.read(0x807123), Some(0xa5), "data RAM at 6000-6BFF, mirrored at 7000");
        cart.write(0x007f80, 0x5a);
        assert_eq!(cart.read(0x007f80), Some(0x5a), "R0's low byte through the ports");
        assert_eq!(cart.read(0x700000), Some(0));
        rom[0x7fbf] = 0;
        assert!(matches!(Cart::parse(&rom), Err(Error::UnsupportedChip(0xf3))));
    }

    /// A µPD77C25 image whose program answers each DR write with SR's RQM
    /// and the byte back (little-endian, "JRQM $" first, as fullsnes says
    /// every original ROM has).
    fn echo_firmware() -> Vec<u8> {
        let ops: [u32; 5] = [
            0x97c000,             // 0: JRQM 0, waiting for the S-CPU
            0xc0_0000 | 0x400 << 6 | 7, // LD SR, 8-bit DR
            0x97c008,             // 2: JRQM 2
            0x00_0086,            // MOV DR, DR: take it, give it back, RQM set
            0x80_0000 | 0x100 << 13 | 2 << 2, // JMP 2
        ];
        let mut image = vec![0; 8192];
        for (i, op) in ops.iter().enumerate() {
            image[i * 3..i * 3 + 3].copy_from_slice(&op.to_le_bytes()[..3]);
        }
        image
    }

    /// DSP-n boards: the optional firmware identified by name, then DR and SR where
    /// each board wires them, the ROM and SRAM around them as on a plain
    /// board.
    #[test]
    fn dsp_boards_accept_optional_firmware_and_wire_dr_and_sr() {
        let mut hirom = image(0x31, 0x80000);
        hirom[0xffc0..0xffd0].copy_from_slice(b"SUPER MARIO KART");
        hirom[0xffd6] = 5;
        hirom[0xffd8] = 1;
        assert!(matches!(Cart::parse(&hirom).map(|c| matches!(c.chip, Chip::Hle(..))), Ok(true)), "DSP-1 in place");
        assert_eq!(Cart::parse_with(&hirom, Some(&[0; 100])).err(), Some(Error::BadFirmware));
        let firmware = echo_firmware();
        let mut cart = Cart::parse_with(&hirom, Some(&firmware)).unwrap();
        assert!(cart.info.battery);
        let talk = |cart: &mut Cart, clocks: u64, value: u8| {
            cart.sync(clocks);
            cart.write(0x006000, value);
            cart.sync(clocks + 2000);
            (cart.read_cpu(0x807000), cart.read_cpu(0x9f6fff))
        };
        assert_eq!(talk(&mut cart, 100, 0x42), (Some(0x84), Some(0x42)), "RQM set, the byte back");
        assert_eq!(talk(&mut cart, 5000, 0x17), (Some(0x84), Some(0x17)));
        cart.write(0x206000, 0xa5);
        assert_eq!(cart.read(0xa06000), Some(0xa5), "SRAM at 20-3F");
        assert_eq!(cart.read(0x008000), Some(1));

        let mut lorom = image(0x20, 0x80000);
        lorom[0x7fc0..0x7fca].copy_from_slice(b"PILOTWINGS");
        lorom[0x7fd6] = 3;
        lorom[0x7fd8] = 0;
        lorom[0x7fc0..0x7fce].copy_from_slice(b"DUNGEON MASTER");
        assert!(matches!(Cart::parse(&lorom).unwrap().chip, Chip::Hle(Hle::Dsp2(_), ..)));
        lorom[0x7fc0..0x7fcd].copy_from_slice(b"TOP GEAR 3000");
        let cart = Cart::parse(&lorom).unwrap();
        assert_eq!(cart.info.firmware, Some("dsp4"));
        assert!(matches!(cart.chip, Chip::Hle(Hle::Dsp4(_), ..)));
        lorom[0x7fc0..0x7fcd].copy_from_slice(b"SD\xb6\xde\xdd\xc0\xde\xd1GX   ");
        let cart = Cart::parse(&lorom).unwrap();
        assert_eq!(cart.info.firmware, Some("dsp3"));
        assert!(matches!(cart.chip, Chip::Hle(Hle::Dsp3(_), ..)));
        let mut cart = Cart::parse_with(&lorom, Some(&firmware)).unwrap();
        cart.sync(100);
        cart.write(0x308000, 0x99);
        cart.sync(3000);
        assert_eq!((cart.read_cpu(0xbfc000), cart.read_cpu(0x3fbfff)), (Some(0x84), Some(0x99)));
        assert_eq!(cart.read(0x2f8000), Some(15), "below bank 30, ROM");
        assert_eq!(cart.read(0x018000), Some(1));
    }

    #[test]
    fn extended_hirom_selects_chips_by_inverted_a23_and_mirrors_each_chip() {
        for (map, size) in [(0x25, 0x500000), (0x35, 0x600000), (0x35, 0x800000)] {
            let mut cart = Cart::parse(&image(map, size)).unwrap();
            assert_eq!(cart.info.mapper, Mapper::ExHiRom);
            assert_eq!(cart.info.fast_rom, map & 0x10 != 0);
            // Each 32 KiB block is marked with its file block number.
            for (addr, expected) in [
                (0xc00000, 0),
                (0xc08000, 1),
                (0x808000, 1),
                (0xffffff, 127),
                (0x400000, 128),
                (0x408000, 129),
                (0x008000, 129),
                (0x500000, if size == 0x500000 { 128 } else { 160 }),
                (0x600000, if size < 0x800000 { 128 } else { 192 }),
            ] {
                assert_eq!(
                    cart.read(addr),
                    Some(expected),
                    "map={map:02x}, size={size:x}, {addr:06x}"
                );
            }
            assert_eq!(cart.read(0x00fffc), Some(0));
            assert_eq!(cart.read(0x00fffd), Some(0x80));
            assert_eq!(cart.read(0x001000), None);
            assert_eq!(cart.read(0x801000), None);
            cart.write(0x206123, 0xa5);
            assert_eq!(cart.read(0xa06123), Some(0xa5));
            cart.write(0xc00000, 0xff);
            assert_eq!(cart.read(0xc00000), Some(0));
        }
    }
}
