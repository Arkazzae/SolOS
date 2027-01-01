//! BS-X base cartridge, MCC and removable Memory Pack. Mapping follows
//! ikari_01 and nocash's MCC measurements at wiki.superfamicom.org/bs-x-mmio.
//! The software image boots through the base ROM, including its menu and
//! checks on the flash header. The host ROM files remain immutable.

use super::{Cart, CartridgeInfo, Chip, Error, Mapper, Region, identity_parts, strip_copier};
use savestate::state;

#[path = "bsx_flash.rs"]
mod flash;
#[path = "bsx_receiver.rs"]
mod receiver;
use flash::Flash;
use receiver::Receiver;

const MIB: usize = 0x100000;
const BLOCK: usize = 0x20000;
const SRAM: usize = 0x8000;
const PSRAM: usize = 0x80000;
const RESET: u16 = 0x0bec;
const APPLY: u16 = 0x3ffc;

#[derive(Clone)]
pub(super) struct Satellaview {
    pending: u16,
    active: u16,
    hidden: u8,
    irq: bool,
    psram: Vec<u8>,
    flash: Flash,
    pub(super) receiver: Receiver,
    now: u64,
}

state!(Satellaview {
    pending,
    active,
    hidden,
    irq,
    psram,
    flash,
    receiver,
    now
});

enum Target {
    Bios(usize),
    Psram(usize),
    Pack(usize),
    Sram(usize),
    Mcc(u32),
    Receiver(usize),
    Open,
}

impl crate::Snes {
    /// Start the 1 MiB BS-X base cartridge with an optional Memory Pack.
    /// The battery record contains 32 KiB of SRAM, then the writable pack.
    pub fn satellaview(bios: &[u8], pack: Option<&[u8]>) -> Result<Self, Error> {
        Self::from_cart(Satellaview::cart(
            strip_copier(bios),
            pack.map(strip_copier),
        )?)
    }

    /// Deliver one 22-byte receiver frame from an external source. Both
    /// enabled streams tuned to this hardware channel receive the frame.
    /// Returns true if at least one of the queues accepted it.
    pub fn receive_satellaview_frame(&mut self, channel: u16, status: u8, data: [u8; 22]) -> bool {
        if let Chip::Satellaview(board) = &mut self.bus.cart.chip {
            board.receiver.sync(self.bus.clocks);
            board.receiver.receive(channel, status, &data)
        } else {
            false
        }
    }
}

fn base(image: &[u8]) -> bool {
    image.len() == MIB && matches!(image[0x7fd5], 0x20 | 0x30) && image[0x7fd6] == 0xe5
}

// In a BS file the mapping byte is at FFD8, where normal cartridges
// specify their SRAM size. A full pack may start with empty blocks.
fn header(pack: &[u8]) -> Option<&[u8]> {
    pack.chunks_exact(BLOCK).find_map(|block| {
        [0x7fc0, 0xffc0].into_iter().find_map(|offset| {
            let h = &block[offset..offset + 32];
            let mode = h[24] & !0x10;
            (mode == if offset == 0x7fc0 { 0x20 } else { 0x21 }
                && h[26] == 0x33
                && h[25] & 15 == 0
                && (h[22] & 15 == 0 || h[22] == 0xff))
                .then_some(h)
        })
    })
}

impl Satellaview {
    pub(super) fn detect(rom: &[u8], firmware: Option<&[u8]>) -> Option<Result<Cart, Error>> {
        if base(rom) {
            return Some(Self::cart(rom, None));
        }
        if rom.len() > 4 * MIB || !rom.len().is_multiple_of(BLOCK) {
            return None;
        }
        header(rom)?;
        Some(match firmware {
            Some(bios) => Self::cart(strip_copier(bios), Some(rom)),
            None => Err(Error::MissingFirmware("bsx")),
        })
    }

    fn cart(bios: &[u8], pack: Option<&[u8]>) -> Result<Cart, Error> {
        if !base(bios) {
            return Err(Error::BadFirmware);
        }
        let mut ram = vec![0; SRAM];
        let mut title = String::from("BS-X");
        if let Some(data) = pack {
            if data.is_empty() || data.len() > 4 * MIB || !data.len().is_multiple_of(BLOCK) {
                return Err(Error::InvalidRom);
            }
            // Commercial packs are 8 Mbit. A smaller file is an extracted
            // program. Restore its original allocation when known, e.g.
            // flags F0h place four blocks in the upper half of the pack.
            let capacity = data.len().max(MIB).next_power_of_two();
            ram.resize(SRAM + capacity, 0xff);
            let mut start = 0;
            if let Some(h) = header(data) {
                title = String::from_utf8_lossy(&h[..16])
                    .trim_end_matches([' ', '\0'])
                    .to_owned();
                let flags = u32::from_le_bytes(h[16..20].try_into().unwrap());
                let blocks = data.len() / BLOCK;
                if data.len() < capacity && flags.count_ones() as usize == blocks {
                    let first = flags.trailing_zeros() as usize;
                    if first + blocks <= capacity / BLOCK && flags >> first == (1 << blocks) - 1 {
                        start = first * BLOCK;
                    }
                }
            }
            ram[SRAM + start..SRAM + start + data.len()].copy_from_slice(data);
        }
        Ok(Cart {
            info: CartridgeInfo {
                title,
                mapper: Mapper::Satellaview,
                region: Region::Ntsc,
                rom_bytes: bios.len(),
                ram_bytes: ram.len(),
                fast_rom: bios[0x7fd5] & 0x10 != 0,
                battery: true,
                firmware: Some("bsx"),
            },
            hash: identity_parts(&[bios, &ram[SRAM..]]),
            chip: Chip::Satellaview(Box::new(Self {
                pending: RESET,
                active: RESET,
                hidden: 0x3f,
                irq: false,
                psram: vec![0; PSRAM],
                flash: Flash::default(),
                receiver: Receiver::new(),
                now: 0,
            })),
            rom: bios.to_vec(),
            ram,
            rtc: None,
        })
    }

    pub(super) fn valid(&self) -> bool {
        self.active & !APPLY == 0
            && self.pending & 0x4001 == 0
            && self.flash.valid()
            && self.receiver.valid()
    }

    pub(super) fn irq(&self) -> bool {
        self.irq && self.pending & 2 != 0
    }

    pub(super) fn may_interrupt(&self) -> bool {
        self.pending & 2 != 0 && self.flash.busy()
    }

    pub(super) fn sync(&mut self, now: u64) {
        self.irq |= self.flash.sync(now.saturating_sub(self.now));
        self.now = now;
    }

    fn mcc_read(&self, n: u32) -> u8 {
        let bit = if self.pending & 0x8000 != 0 {
            self.hidden >> (n & 7) & 1
        } else {
            match n {
                0 => u8::from(self.irq),
                1 => (self.pending >> 1) as u8 & 1,
                _ => (self.active >> n) as u8 & 1,
            }
        };
        bit << 7
    }

    fn mcc_write(&mut self, n: u32, byte: u8) {
        let bit = byte >> 7;
        if self.pending & 0x8000 != 0 {
            let i = n & 7;
            self.hidden = (self.hidden & !(1 << i)) | bit << i;
        }
        match n {
            0 => self.irq = false,
            14 => self.active = self.pending & APPLY,
            _ => self.pending = (self.pending & !(1 << n)) | u16::from(bit) << n,
        }
    }

    fn target(&self, addr: u32) -> Target {
        let bank = (addr >> 16) & 0x7f;
        let fast = addr >> 23 & 1;
        let offset = addr & 0xffff;
        let hirom = self.active & 4 != 0;
        let psram = self.active & (8 << fast) != 0;
        let linear = addr as usize & 0x3fffff;
        let lo = ((bank as usize) << 15) | (addr as usize & 0x7fff);
        if bank < 0x40 {
            match offset {
                0x2188..=0x2199 => return Target::Receiver((offset - 0x2188) as usize),
                0x5000..=0x5fff if fast == 0 && bank <= 15 => return Target::Mcc(bank),
                0x5000..=0x5fff if fast == 0 && (16..=23).contains(&bank) => {
                    return Target::Sram((bank as usize & 7) << 12 | (offset as usize & 0xfff));
                }
                0x6000..=0x7fff if bank >= 0x20 && hirom && psram => {
                    return Target::Psram(linear & (PSRAM - 1));
                }
                0..=0x7fff => return Target::Open,
                _ if self.active & (0x80 << fast) != 0 => return Target::Bios(lo & (MIB - 1)),
                _ => {}
            }
        }
        // BIOS has priority, then PSRAM, the unpopulated EXTMEM window,
        // and finally the memory pack. The location selects a 512 KiB
        // region in one of four 1 MiB segments.
        let index = if hirom { linear } else { lo };
        let location = usize::from(self.active >> 5 & 3);
        if psram && (index >> 19 == location * 2 || !hirom && bank >= 0x70 && offset < 0x8000) {
            return Target::Psram(index & (PSRAM - 1));
        }
        if self.active & (0x200 << fast) != 0
            && index >> 20 == usize::from(self.active >> 11 & 1) * 2
        {
            return Target::Open;
        }
        Target::Pack(index)
    }

    pub(super) fn read(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        Some(match self.target(addr) {
            Target::Bios(i) => rom[i],
            Target::Psram(i) => self.psram[i],
            Target::Pack(i) if ram.len() > SRAM => {
                let pack = &ram[SRAM..];
                self.flash.read(i & (pack.len() - 1), pack)
            }
            Target::Sram(i) => ram[i],
            Target::Mcc(n) => self.mcc_read(n),
            Target::Receiver(port) => self.receiver.peek(port),
            _ => return None,
        })
    }

    pub(super) fn io_read(&mut self, addr: u32, ram: &[u8], open: u8, now: u64) -> u8 {
        match self.target(addr) {
            Target::Receiver(port) => {
                self.receiver.sync(now);
                self.receiver.read(port)
            }
            Target::Sram(i) => ram[i],
            Target::Mcc(n) => {
                self.sync(now);
                self.mcc_read(n) | (open & 0x7f)
            }
            _ => open,
        }
    }

    pub(super) fn write(&mut self, addr: u32, value: u8, ram: &mut [u8]) {
        match self.target(addr) {
            Target::Psram(i) => self.psram[i] = value,
            Target::Sram(i) => ram[i] = value,
            Target::Mcc(n) => self.mcc_write(n, value),
            Target::Receiver(port) => {
                self.receiver.sync(self.now);
                self.receiver.write(port, value);
            }
            Target::Pack(i) if self.active & 0x1000 != 0 && ram.len() > SRAM => {
                let pack = &mut ram[SRAM..];
                self.flash.write(i & (pack.len() - 1), value, pack);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "satellaview_tests.rs"]
mod tests;
